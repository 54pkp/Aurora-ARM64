//! 1:1 SteamOS Game Mode Library (`sp.js` `mod 62645` / `mod 19390` / `mod 39287` / `@ 10834874`).
//!
//! Empirical Odin 3 / Steam Deck specifications enforced here:
//! - Library backplate: darker category band, soft seam, and a diagonal navy
//!   gallery gradient (flat `#060a0e` in high-contrast mode).
//! - `58px` top category tab bar (`SpMetrics::LIBRARY_TAB_BAR_HEIGHT`) centered via
//!   a single CSS rail and fixed screen-edge input-family badges.
//!   Exact official order: `GreatOnDeck`, `AllGames`, `Installed`, `Favorites`,
//!   `RemotePlay` (read-only notice, zero dead streaming buttons), `Collections`
//!   (2×2 collage grid, zero VDF mutation), `NonSteam`, `Soundtracks`.
//! - **ZERO Aurora 3-button toolbar pills** (`[A-Z]`, `[Search games]`, `[Filter & Sort]`)
//!   above the grid — a non-default sort or active filters retain the thin separator
//!   (`1px` `FILTER_LINE` rules + centered `12px bold uppercase` status) plus an inline
//!   SteamOS search bar strictly while `search_open || !search_query.is_empty()`.
//! - Gamepad shortcuts: `LB`/`RB` step visible tabs, `X` toggles the `348px` right
//!   Slide-Over Filter & Sort Drawer (`LibraryFilterDrawerState` / `draw_filter_drawer`),
//!   `Y` opens Sort By; `☰` opens options for the current card or the Library.
//! - Two-pass `2:3` cover grid (5 cols at the narrow reference; 6 in a wide standard-scale view; 2px radius,
//!   `1.04x` focus zoom + 4-stage `.FocusRing` + sheen + minimal `16px` pure-vector
//!   bottom-right badges). No text over painted cover art; an empty poster shows its title.
//! - Recent-sort portrait tiles may show their account-scoped play date below the cover.

#[path = "gap15.rs"]
pub(super) mod gap15;
#[path = "gap16_filter.rs"]
mod gap16_filter;
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[path = "library/mixed_collection.rs"]
mod mixed_collection;
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) use mixed_collection::{
    Candidate as MixedCollectionCandidate, MixedMembers, Rank as MixedCollectionRank, Source as MixedCollectionSource,
};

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
use super::super::gap8::CollectionGrid;
use super::super::input::{ButtonHintMode, Press};
use super::super::menu;
use super::super::osk;
use super::super::paint::{self, GlyphFamily};
pub(crate) use super::super::screens::library_search::LibraryInstallScope as InstallScope;
use super::super::screens::library_search::{LibrarySortMode, SteamOsFilter};
use super::super::steam_skin::{SpMetrics, SpMotion, SpPalette, SpTypography};
use super::super::{BigPicture, DEFAULT_HEADER_BG_OPACITY, Frame};
use super::chrome;
use super::content_transition::{self, BodyPaint};
use super::glyphs::SteamGlyph;
use super::library_backplate_paint as gallery_paint;
use super::primitives::{self, SpButtonKind, SpCapsuleStyle};

// Reference: the 1280x800 Valve software-library (EN/ZH) and verified-library images.
// These are the portrait gallery's edges, NOT the tabs' page gutter or the shortcut action grid.
const LIBRARY_REFERENCE_WIDTH: f32 = 1280.0;
const GALLERY_GUTTER: f32 = 48.0;
const GALLERY_COLUMN_GAP: f32 = 47.0;
const GALLERY_ROW_GAP_PER_CARD_WIDTH: f32 = 63.0 / 200.0;
// o-34/o-36, same-machine Steam: gallery x=69..1852, six 255-wide covers.
const WIDE_GALLERY_REFERENCE_WIDTH: f32 = 1920.0;
const WIDE_GALLERY_GUTTER: f32 = 69.0;
const WIDE_GALLERY_COLUMN_GAP: f32 = 51.0;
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

// Scoped catalog entries take priority. Until the locale batch adds them, keep
// the filter's local copy rather than dropping existing locales back to English.
fn library_filter_catalog_or(text: &'static str, english: &'static str, fallback: &'static str) -> &'static str {
    if text == english { fallback } else { text }
}

fn steamos_filter_labels(lang: i18n::Lang) -> [&'static str; 4] {
    let [heading, only, mixed, all] = match lang {
        i18n::Lang::English => ["SteamOS compatibility:", "Compatible only", "Compatible or untested", "All games"],
        i18n::Lang::SimplifiedChinese => ["SteamOS 兼容性：", "仅限兼容游戏", "兼容或未经测试", "所有游戏"],
        i18n::Lang::French => ["Compatibilité SteamOS\u{a0}:", "Jeux compatibles uniquement", "Compatibles ou non testés", "Tous les jeux"],
        i18n::Lang::Spanish => ["Compatibilidad con SteamOS:", "Solo juegos compatibles", "Compatibles o no probados", "Todos los juegos"],
        i18n::Lang::Russian => ["Совместимость со SteamOS:", "Только совместимые игры", "Совместимые или непроверенные", "Все игры"],
    };
    [
        heading,
        library_filter_catalog_or(t!("Compatible only|library-filter", @lang lang), "Compatible only", only),
        library_filter_catalog_or(t!("Compatible or untested|library-filter", @lang lang), "Compatible or untested", mixed),
        all,
    ]
}

fn steamos_compatible_or_untested_filter_description(lang: i18n::Lang) -> &'static str {
    const EN: &str = "Show games that are compatible or have not been tested.";
    let fallback = match lang {
        i18n::Lang::English => EN,
        i18n::Lang::SimplifiedChinese => "显示与 SteamOS 兼容或尚未测试的游戏。",
        i18n::Lang::French => "Afficher les jeux compatibles avec SteamOS ou non testés.",
        i18n::Lang::Spanish => "Mostrar juegos compatibles con SteamOS o aún sin probar.",
        i18n::Lang::Russian => "Показывать игры, совместимые со SteamOS или ещё не проверенные.",
    };
    library_filter_catalog_or(
        t!("Show games that are compatible or have not been tested.|library-filter", @lang lang),
        EN,
        fallback,
    )
}

fn steamos_filter_id(mode: SteamOsFilter) -> Id {
    Id::unique(("bp-library-steamos-filter", mode))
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
    /// Ordinary game grids that own the wide F3 sheet. Do not hijack special
    /// views (collections, Remote Play, soundtracks, etc.) or their controls.
    pub(crate) fn has_gap16_filter_sheet(self) -> bool {
        matches!(self, Self::AllGames | Self::Installed)
    }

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

    fn official_token(self) -> &'static str {
        match self {
            Self::GreatOnDeck => "#LibraryTab_SteamOSCompatibleGames",
            Self::AllGames => "#LibraryTab_AllGames",
            Self::Installed => "#LibraryTab_Installed",
            Self::Favorites => "#LibraryTab_Favorites",
            Self::RemotePlay => "#LibraryTab_RemotePlay",
            Self::Collections => "#LibraryTab_Collections",
            Self::NonSteam => "#LibraryTab_NonSteam",
            Self::Soundtracks => "#LibraryTab_Soundtracks",
        }
    }

    pub(crate) fn label(self) -> String {
        // The shared Steam localization service owns the eight-token offline
        // catalog as well as installed-bundle lookup.
        let fallback = match self {
            Self::GreatOnDeck => "SteamOS Compatible",
            Self::AllGames => "All Games",
            Self::Installed => "Installed",
            Self::Favorites => "Favorites",
            Self::RemotePlay => "Great For Remote Play",
            Self::Collections => "Collections",
            Self::NonSteam => "Non-Steam",
            Self::Soundtracks => "Soundtracks",
        };
        i18n::steam_loc_or(self.official_token(), fallback)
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

    fn recent_rail_category(self) -> gallery_paint::RecentRailCategory {
        use gallery_paint::RecentRailCategory as C;
        match self {
            Self::GreatOnDeck => C::GreatOnDeck,
            Self::AllGames => C::AllGames,
            Self::Installed => C::Installed,
            Self::Favorites => C::Favorites,
            Self::RemotePlay => C::RemotePlay,
            Self::Collections => C::Collections,
            Self::NonSteam => C::NonSteam,
            Self::Soundtracks => C::Soundtracks,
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

/// Real Deck metadata only; no badge from installation state.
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
    /// Already scoped to the selected account by the Library model builder.
    pub last_played_unix: Option<u64>,
    pub acquired_unix: Option<u64>,
    pub size_fact: super::super::screens::library_search::LibrarySizeFact,
    /// True only for confirmed zero playtime, never for missing account history.
    pub never_played: bool,
    pub deck_badge: CapsuleDeckBadge,
    /// Positive Full Controller Support from the resolved app metadata.
    pub full_controller: bool,
}

impl LibraryCapsuleItem {
    /// Return the verified, account-scoped total from the live family pool.
    /// Zero means unknown/ineligible, not a claim about ownership. Keeping
    /// this derived makes existing external struct literals source-compatible
    /// and prevents a cached card from carrying a number across account changes.
    pub(crate) fn family_copy_count(&self, state: Option<&client::state::State>) -> usize {
        if self.soundtrack || self.app_id == 0 { return 0; }
        state.and_then(|state| client::family::inspect(state, self.app_id).copy_counts())
            .map_or(0, |(_, total)| total)
    }
}

/// Source, active account, and durable collection id; the display name is never an identity.
#[derive(Clone, Debug, Hash, PartialEq, Eq)]
pub(crate) enum CollectionKey {
    AccountStatic { owner: model::SteamId, id: String },
    /// A held local row is not an acknowledgement from Steam.
    LocalStaticSnapshot { owner: model::SteamId, id: String },
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    LocalGroup { owner: model::SteamId, id: u64 },
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    AccountDynamic { owner: model::SteamId, id: String },
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    DeviceDynamic { owner: model::SteamId, id: String },
}

impl CollectionKey {
    pub(crate) fn owner(&self) -> model::SteamId {
        match self {
            Self::AccountStatic { owner, .. } | Self::LocalStaticSnapshot { owner, .. } => *owner,
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::LocalGroup { owner, .. } | Self::AccountDynamic { owner, .. }
                | Self::DeviceDynamic { owner, .. } => *owner,
        }
    }

    // Keep the persistent id's native ordering within each source (especially
    // numeric LocalGroup ids), without ordering or comparing names as identity.
    fn sort_identity(&self) -> (u8, model::SteamId, Option<u64>, Option<&str>) {
        match self {
            Self::AccountStatic { owner, id } => (0, *owner, None, Some(id.as_str())),
            Self::LocalStaticSnapshot { owner, id } => (1, *owner, None, Some(id.as_str())),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::LocalGroup { owner, id } => (2, *owner, Some(*id), None),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::AccountDynamic { owner, id } => (3, *owner, None, Some(id.as_str())),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::DeviceDynamic { owner, id } => (4, *owner, None, Some(id.as_str())),
        }
    }

    pub(super) fn is_explicit_dynamic(&self) -> bool {
        match self {
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::AccountDynamic { .. } | Self::DeviceDynamic { .. } => true,
            _ => false,
        }
    }

    fn supports_edits(&self) -> bool {
        match self {
            Self::AccountStatic { .. } | Self::LocalStaticSnapshot { .. } => false,
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::LocalGroup { .. } => true,
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            Self::AccountDynamic { .. } | Self::DeviceDynamic { .. } => false,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum CollectionCollageTile {
    Steam(AppId),
    Shortcut { title: String, cover: Option<String> },
}

/// Read-only 2×2 collage card in the `Collections` tab.
#[derive(Clone, Debug)]
pub(crate) struct LibraryCollectionCard {
    pub key: CollectionKey,
    pub name: String,
    pub count: usize,
    /// Eligible same-owner catalogue population before this root filter.
    /// None means unknown; never substitute raw membership or missing rows.
    pub eligible_total: Option<usize>,
    pub read_only_steam: bool,
    /// Up to 4 AppIds for the 2×2 cover collage thumbnail.
    pub collage_apps: Vec<AppId>,
    pub typed_collage: Vec<CollectionCollageTile>,
    pub typed_missing: usize,
}

// A total is usable only when the producer has actually supplied the
// eligible same-scope denominator. The current projection knows the filtered
// count; never synthesize its total from artwork, names or unavailable rows.
pub(super) fn collection_count_text(matched: usize, eligible: Option<usize>) -> String {
    match eligible.filter(|&total| total > matched) {
        Some(total) => format!("{matched}/{total}"),
        None => matched.to_string(),
    }
}

pub(super) fn collection_accessible_name(card: &LibraryCollectionCard) -> String {
    if card.key.is_explicit_dynamic() {
        format!("{} · {} · {}", card.name, t!("Dynamic collections"), collection_count_text(card.count, card.eligible_total))
    } else { card.name.clone() }
}

// Paint-only explicit dynamic-rule badge, never a second hit region. Both
// typed dynamic sources are read-only; LocalGroup or display text alone is
// not evidence of a dynamic rule.
pub(super) fn paint_collection_dynamic_badge(p: &Painter, key: &CollectionKey,
    area: Rect, unit: f32) -> Option<Rect> {
    if !key.is_explicit_dynamic() || !primitives::rect_is_finite(area) || !area.is_positive()
        || !unit.is_finite() || unit <= 0.0 { return None; }
    let pad = (5.0 * unit).min(area.height() * 0.1).min(area.width() * 0.05);
    let side = (34.0 * unit).min(area.height() - 2.0*pad).min(area.width() * 0.24);
    if side <= 0.0 { return None; }
    let rect = Rect::from_min_size(pos2(area.right()-pad-side,area.bottom()-pad-side),vec2(side,side));
    let p = p.with_clip_rect(p.clip_rect().intersect(area));
    let c = rect.center();
    let radius = side * 0.5;
    let ink = Color32::WHITE;
    let stroke = Stroke::new((side * 0.065).max(1.0), ink);
    p.circle_filled(c,radius,Color32::from_black_alpha(210));
    p.circle_stroke(c,radius*0.48,stroke);
    for i in 0..8 {
        let angle = i as f32 * std::f32::consts::TAU / 8.0;
        let dir = vec2(angle.cos(),angle.sin());
        p.line_segment([c+dir*(radius*0.48),c+dir*(radius*0.73)],stroke);
    }
    Some(rect)
}

/// Cards and their detail memberships are built from the same scoped key.
#[derive(Default)]
pub(crate) struct CollectionIndex {
    pub cards: Vec<LibraryCollectionCard>,
    pub members: std::collections::HashMap<CollectionKey, std::collections::BTreeSet<AppId>>,
}

impl CollectionIndex {
    pub fn insert(&mut self, key: CollectionKey, name: String, members: std::collections::BTreeSet<AppId>, may_edit: bool) {
        use std::collections::hash_map::Entry;
        if let Entry::Vacant(entry) = self.members.entry(key.clone()) {
            self.cards.push(LibraryCollectionCard {
                read_only_steam: !(may_edit && key.supports_edits()),
                key, name, count: members.len(), eligible_total: None,
                collage_apps: members.iter().copied().take(4).collect(),
                typed_collage: Vec::new(),
                typed_missing:0,
            });
            entry.insert(members);
        }
    }

    pub fn resolve(&self, selected: Option<&(CollectionKey, String)>, owner: model::SteamId) -> Option<(CollectionKey, String)> {
        let (key, _) = selected?;
        if key.owner() != owner { return None; }
        self.cards.iter().find(|card| &card.key == key).map(|card| (card.key.clone(), card.name.clone()))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum ShortcutStop {
    Ready { owner: u64, launch_id: u64 },
    Pending { launch_id: u64 },
    Unconfirmed { launch_id: u64 },
}

impl ShortcutStop {
    fn receipt_serial(self) -> Option<u64> {
        match self {
            Self::Pending { launch_id } | Self::Unconfirmed { launch_id } => Some(launch_id),
            Self::Ready { .. } => None,
        }
    }

    fn notice(self) -> Option<&'static str> {
        match self {
            Self::Pending { .. } => Some(t!("Stopping…")),
            Self::Unconfirmed { .. } => Some(t!("Not confirmed")),
            Self::Ready { .. } => None,
        }
    }
}

fn same_shortcut_options_stop(shown: Option<ShortcutStop>, current: Option<ShortcutStop>) -> bool {
    shown == current || shown.and_then(ShortcutStop::receipt_serial).is_some_and(|serial| {
        current == Some(ShortcutStop::Unconfirmed { launch_id: serial })
    })
}

#[cfg(test)]
#[test]
fn lepton_unconfirmed_options_keeps_only_the_original_disabled_receipt() {
    let pending = Some(ShortcutStop::Pending { launch_id: 42 });
    let unconfirmed = Some(ShortcutStop::Unconfirmed { launch_id: 42 });
    assert!(same_shortcut_options_stop(pending, unconfirmed));
    assert!(same_shortcut_options_stop(unconfirmed, unconfirmed));
    assert!(!same_shortcut_options_stop(pending, None));
    assert!(!same_shortcut_options_stop(pending, Some(ShortcutStop::Unconfirmed { launch_id: 43 })));
    assert!(!same_shortcut_options_stop(pending, Some(ShortcutStop::Ready { owner: 7, launch_id: 42 })));
    assert!(!same_shortcut_options_stop(unconfirmed, pending));
    assert_ne!(pending.unwrap().notice(), unconfirmed.unwrap().notice());
}

/// Read-only `2:3` card for the `Non-Steam` tab.
#[derive(Clone, Debug)]
pub(crate) struct LibraryShortcutItem {
    pub owner: u64,
    pub needs_import: bool,
    pub import_source: Option<super::super::shortcuts::ImportSourceKey>,
    pub index: usize,
    pub focus_id: Id,
    pub name: String,
    /// Source title, before a display-only duplicate ordinal is applied.
    pub sort_name: String,
    pub cover_path: Option<String>,
    pub has_custom_cover: bool,
    pub stop: Option<ShortcutStop>,
    /// Same-owner launch evidence only; None is unknown, not zero play time.
    pub history: Option<crate::bigpicture::shortcuts::NonSteamLaunchHistory>,
}

/// Shortcut filters never consume Steam facets or source ordinals.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ShortcutScope { #[default] All, Added, Importable }
impl ShortcutScope {
    fn label(self) -> String {
        match self { Self::All => t!("All").into(), Self::Added => t!("Added").into(), Self::Importable => t!("Available to import").into() }
    }
    fn includes(self, needs_import: bool) -> bool {
        match self { Self::All => true, Self::Added => !needs_import, Self::Importable => needs_import }
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum ShortcutSort {
    #[default]
    Library,
    Alphabetical,
    Recent,
}

impl ShortcutSort {
    fn label(self) -> &'static str {
        match self {
            Self::Library => t!("Library order"),
            Self::Alphabetical => t!("Alphabetical"),
            Self::Recent => t!("Last played date|library-sort"),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct ShortcutView {
    pub scope: ShortcutScope,
    pub sort: ShortcutSort,
}
impl ShortcutView {
    pub(crate) fn project(self, items: &mut Vec<LibraryShortcutItem>) {
        items.retain(|item| self.scope.includes(item.needs_import));
        if self.sort == ShortcutSort::Alphabetical {
            items.sort_by_cached_key(|item| (item.sort_name.to_lowercase(), item.sort_name.clone(),
                item.needs_import, item.owner, item.focus_id.value()));
        }
        // Recent needs the authenticated owner and the current UI wall time;
        // apply it once in the grid plan, not in the cached host model.
    }
    pub(crate) fn active_count(self) -> usize { usize::from(self.scope != ShortcutScope::All) }
}

/// Per-tab counts used to compute visible tabs (`Favorites`/`RemotePlay`/`Collections`/`Soundtracks`
/// appear only when `count > 0 || active`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibraryTabCounts {
    pub great_on_deck: usize,
    pub steamos_coverage:client::StoreOsCoverage,
    pub steamos_resume:Option<client::StoreOsResumeOffer>,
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

    /// Only a complete current catalogue can certify the exact compatibility
    /// total (including zero). Rows already proved compatible remain visible.
    fn display_count(self,tab:LibraryTab)->Option<usize>{
        (tab!=LibraryTab::GreatOnDeck || self.steamos_coverage==client::StoreOsCoverage::Complete)
            .then(||self.count_for(tab))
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
            if always_visible || (tab != LibraryTab::RemotePlay && tab == active) || self.count_for(tab) > 0 {
                out.push(tab);
            }
        }
        out
    }
}

/// One authenticated Library visit; not a title, AppID, or focus index.
#[derive(Clone,Copy,Debug,PartialEq,Eq,Hash)]
pub(crate) struct FilterScope {pub owner:u64,pub visit:u64,pub epoch:u64}

/// Complete read-only presentation model built by `screens::build_library_model`.
#[derive(Clone, Debug)]
pub(crate) struct LibraryModel {
    pub filter_scope:Option<FilterScope>,
    pub ready_only: bool,
    pub shortcut_view: ShortcutView,
    pub shortcut_revision: u64,
    pub import_scope: Option<super::super::shortcuts::LibraryImportScope>,
    pub active_tab: LibraryTab,
    pub counts: LibraryTabCounts,
    pub sort_mode: LibrarySortMode,
    /// An explicit sort for this retained query; otherwise matching uses relevance.
    pub explicit_search_sort: Option<LibrarySortMode>,
    pub active_filter_count: usize,
    pub search_open: bool,
    pub search_query: String,
    pub deck_filter: DeckFilter,
    pub steamos_filter: SteamOsFilter,
    pub controller_full_only: bool,
    pub install_scope: InstallScope,
    pub selected_tag: Option<String>,
    pub gap16_facets: super::super::screens::library_search::Gap16Facets,
    pub gap16_languages: Vec<String>,
    pub available_tags: Vec<String>,
    /// Active drilled-in collection name when browsing inside a specific collection.
    pub drilled_collection: Option<(CollectionKey, String)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub typed_members: MixedMembers,
    pub games: Vec<LibraryCapsuleItem>,
    pub collections: Vec<LibraryCollectionCard>,
    pub shortcuts: Vec<LibraryShortcutItem>,
    /// True on ARM64 when `Page::DeviceCollections` management shortcut is available.
    pub can_manage_local_collections: bool,
    /// Non-empty read-only notice shown on `RemotePlay` tab (`remote_play::FILTER_NOTICE`).
    pub remote_play_notice: Option<&'static str>,
    pub loading_library: bool,
    pub offline_library_empty: bool,
}

impl LibraryModel {
    fn current_sort(&self) -> LibrarySortMode {
        effective_sort(self.explicit_search_sort.unwrap_or(self.sort_mode))
    }

    fn root_collection_sort_scope(&self) -> Option<FilterScope> {
        if self.active_tab == LibraryTab::Collections && self.drilled_collection.is_none() {
            self.filter_scope
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum CollectionSort {
    #[default]
    NameAscending,
    NameDescending,
    CountDescending,
    CountAscending,
}

impl CollectionSort {
    fn label(self) -> &'static str {
        match self {
            Self::NameAscending => t!("Name (A to Z)"),
            Self::NameDescending => t!("Name (Z to A)"),
            Self::CountDescending => t!("Member count (most first)"),
            Self::CountAscending => t!("Member count (fewest first)"),
        }
    }
}

fn root_collection_sort_id(owner: model::SteamId) -> Id {
    Id::unique(("bp-root-collection-sort", owner))
}

fn root_collection_sort(ctx: &egui::Context, owner: model::SteamId) -> CollectionSort {
    ctx.data(|d| d.get_temp(root_collection_sort_id(owner))).unwrap_or_default()
}

pub(crate) fn set_root_collection_sort(ctx: &egui::Context, owner: model::SteamId, sort: CollectionSort) {
    ctx.data_mut(|d| d.insert_temp(root_collection_sort_id(owner), sort));
}

fn root_collection_order(cards: &[LibraryCollectionCard], sort: CollectionSort) -> Vec<usize> {
    let mut order: Vec<_> = cards.iter().enumerate()
        .map(|(index, card)| (index, card.name.to_lowercase()))
        .collect();
    order.sort_unstable_by(|(a_index, a_name), (b_index, b_name)| {
        let (a, b) = (&cards[*a_index], &cards[*b_index]);
        let primary = match sort {
            CollectionSort::NameAscending => a_name.cmp(b_name),
            CollectionSort::NameDescending => b_name.cmp(a_name),
            // The card count includes all displayed members, not the sampled covers.
            CollectionSort::CountDescending => b.count.cmp(&a.count),
            CollectionSort::CountAscending => a.count.cmp(&b.count),
        };
        primary
            .then_with(|| a_name.cmp(b_name))
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.key.sort_identity().cmp(&b.key.sort_identity()))
    });
    order.into_iter().map(|(index, _)| index).collect()
}

struct RootCollectionPlan {
    order: Vec<usize>,
    // Keep the first focus position, and separately remember owner admission.
    positions: std::collections::HashMap<Id, (usize, bool)>,
    first_owned: Option<Id>,
    supports_responsive: bool,
    sort: Option<CollectionSort>,
}

impl RootCollectionPlan {
    fn build(model: &LibraryModel, sort: Option<CollectionSort>) -> Self {
        let cards = &model.collections;
        let order = sort.map_or_else(|| (0..cards.len()).collect(), |sort| root_collection_order(cards, sort));
        let mut positions: std::collections::HashMap<Id, (usize, bool)> =
            std::collections::HashMap::with_capacity(order.len());
        let mut first_owned = None;
        let mut supports_responsive = !cards.is_empty();
        for (position, &index) in order.iter().enumerate() {
            let card = &cards[index];
            let id = collection_card_id(&card.key);
            let owned = model.filter_scope.is_some_and(|scope| card.key.owner() == scope.owner);
            positions.entry(id).and_modify(|(_, prior_owned)| *prior_owned |= owned)
                .or_insert((position, owned));
            if owned && first_owned.is_none() {
                first_owned = Some(id);
            }
            supports_responsive = supports_responsive && card.typed_missing == 0
                && !card.typed_collage.iter().any(|tile| matches!(tile, CollectionCollageTile::Shortcut { .. }));
        }
        Self { order, positions, first_owned, supports_responsive, sort }
    }
}

#[derive(Clone, Copy, PartialEq)]
struct RootCollectionStamp {
    scope: Option<FilterScope>,
    sort: Option<CollectionSort>,
}

struct RootCollectionCache {
    source: std::sync::Weak<LibraryModel>,
    stamp: RootCollectionStamp,
    plan: std::sync::Arc<RootCollectionPlan>,
}

impl RootCollectionCache {
    fn matches(&self, source: &std::sync::Arc<LibraryModel>, stamp: RootCollectionStamp) -> bool {
        // Do not accept an equal card count, signature, or recycled address.
        self.stamp == stamp
            && self.source.upgrade().is_some_and(|old| std::sync::Arc::ptr_eq(&old, source))
    }
}

fn root_collection_sort_for_model(ctx: &egui::Context, model: &LibraryModel) -> Option<CollectionSort> {
    model.root_collection_sort_scope().map(|scope| root_collection_sort(ctx, scope.owner))
}

fn root_collection_plan(
    ui: &Ui, in_game: bool, source: &std::sync::Arc<LibraryModel>,
) -> std::sync::Arc<RootCollectionPlan> {
    let key = Id::unique(("bp-library-root-collection-plan", ui.ctx().viewport_id(), in_game));
    // The plan is only the order and identity index. The live draw still
    // computes clips, hit rectangles and strip geometry on every frame.
    let stamp = RootCollectionStamp {
        scope: source.root_collection_sort_scope(),
        sort: root_collection_sort_for_model(ui.ctx(), source),
    };
    // The retained allocation is the exact, immutable filtered model.
    if let Some(entry) = ui.data(|d| d.get_temp::<std::sync::Arc<RootCollectionCache>>(key))
        && entry.matches(source, stamp)
    {
        return std::sync::Arc::clone(&entry.plan);
    }
    let plan = std::sync::Arc::new(RootCollectionPlan::build(source, stamp.sort));
    ui.data_mut(|d| d.insert_temp(key, std::sync::Arc::new(RootCollectionCache {
        source: std::sync::Arc::downgrade(source), stamp, plan: std::sync::Arc::clone(&plan),
    })));
    plan
}

#[derive(Clone, Copy)]
pub(super) struct RootCollectionView<'a> {
    model: &'a LibraryModel,
    plan: &'a RootCollectionPlan,
}

impl<'a> RootCollectionView<'a> {
    pub(super) fn len(self) -> usize {
        self.plan.order.len()
    }

    fn is_empty(self) -> bool {
        self.len() == 0
    }

    pub(super) fn get(self, index: usize) -> Option<&'a LibraryCollectionCard> {
        self.plan.order.get(index).map(|&i| &self.model.collections[i])
    }

    pub(super) fn iter(self) -> impl ExactSizeIterator<Item = &'a LibraryCollectionCard> {
        self.plan.order.iter().map(move |&i| &self.model.collections[i])
    }

    pub(super) fn can_manage_local_collections(self) -> bool {
        self.model.can_manage_local_collections
    }
}

#[derive(Clone, Copy)]
struct RootCollectionAnchor {
    scope: FilterScope,
    id: Id,
    index: usize,
    following: Option<Id>,
    preceding: Option<Id>,
}

fn root_collection_fallback(cards: RootCollectionView<'_>) -> Id {
    if let Some(id) = cards.plan.first_owned {
        id
    } else if cards.can_manage_local_collections() {
        Id::unique("bp-steam-lib-manage-local-collections")
    } else if EmptyClearSelection::from_model(cards.model).is_some() {
        Id::unique("bp-steam-lib-empty-clear-filters")
    } else {
        LibraryTab::Collections.id() // active tab remains present at zero count
    }
}

fn root_collection_has_target(cards: RootCollectionView<'_>, target: Id) -> bool {
    cards.plan.positions.get(&target).is_some_and(|&(_, owned)| owned)
        || (cards.can_manage_local_collections() && target == Id::unique("bp-steam-lib-manage-local-collections"))
        || (cards.is_empty() && EmptyClearSelection::from_model(cards.model).is_some()
            && target == Id::unique("bp-steam-lib-empty-clear-filters"))
        || target == LibraryTab::Collections.id()
}

impl RootCollectionAnchor {
    fn replacement(self, cards: RootCollectionView<'_>, current: Option<Id>) -> Option<Id> {
        if cards.model.root_collection_sort_scope() != Some(self.scope) || current != Some(self.id)
            || root_collection_has_target(cards, self.id)
        {
            return None;
        }
        // Prefer a surviving previously adjacent *identity*, never the
        // newly occupying ordinal after a delete, sort, or filter change.
        [self.following, self.preceding].into_iter().flatten()
            .find(|id| root_collection_has_target(cards, *id))
            .or_else(|| Some(root_collection_fallback(cards)))
    }
}

fn recover_missing_root_collection(
    bp: &mut BigPicture, ui: &Ui, cards: RootCollectionView<'_>,
) -> Option<Id> {
    if bp.library_filter_drawer.is_some() || !grid_focus_interactive(ui, cards.model, ui.clip_rect()) {
        return None;
    }
    let slot = Id::unique(("bp-root-collection-focus-order", bp.in_game()));
    let anchor = ui.data(|data| data.get_temp::<RootCollectionAnchor>(slot))?;
    let id = anchor.replacement(cards, bp.focus.current)?;
    bp.focus.take_press();
    bp.focus.suppress_drawer_pointer();
    bp.focus.current = Some(id);
    bp.focus.by_pointer = false;
    bp.focus.moved = true;
    ui.ctx().request_repaint();
    Some(id)
}

fn reveal_reordered_root_collection(
    scroll: &mut Scroller,
    previous: Option<RootCollectionAnchor>,
    current: RootCollectionAnchor,
    rect: Rect,
    clip: Rect,
) -> bool {
    let moved = previous.is_some_and(|old| {
        old.scope == current.scope && old.id == current.id && old.index != current.index
    });
    if !moved || !clip.is_positive() || !rect.is_positive()
        || (rect.top() >= clip.top() && rect.bottom() <= clip.bottom())
    {
        return false;
    }
    let old_target = scroll.target;
    let start = scroll.pos + rect.top() - clip.top();
    scroll.reveal(start, start + rect.height(), clip.height(), 0.0);
    scroll.target != old_target
}

fn follow_root_collection_order(bp: &mut BigPicture, ui: &Ui, cards: RootCollectionView<'_>, clip: Rect) {
    if !ui.is_enabled() || !ui.is_visible() || ui.opacity() < 0.99 { return; }
    let (Some(scope), Some(id), Some((rect, Place::Page))) =
        (cards.model.root_collection_sort_scope(), bp.focus.current, bp.focus.focused())
    else { return; };
    let Some(&(index, _)) = cards.plan.positions.get(&id) else { return; };
    let preceding = index.checked_sub(1).and_then(|i| cards.get(i)).map(|c| collection_card_id(&c.key));
    let following = cards.get(index + 1).map(|c| collection_card_id(&c.key));
    let anchor = RootCollectionAnchor { scope, id, index, following, preceding };
    let slot = Id::unique(("bp-root-collection-focus-order", bp.in_game()));
    let previous = ui.data_mut(|d| {
        let previous = d.get_temp::<RootCollectionAnchor>(slot);
        d.insert_temp(slot, anchor);
        previous
    });
    if reveal_reordered_root_collection(bp.scroller("page"), previous, anchor, rect, clip) {
        ui.ctx().request_repaint();
    }
}

// The normal host snapshot lasts for one page visit. A game detail hop
// from a drilled collection advances the epoch twice, but that collection
// is still open. Track only a dispatched direct member hop and its exact B
// return; never transfer an anchor across accounts, tabs or new visits.
#[derive(Clone, Copy)]
struct CollectionReturnWindow {
    origin: u64,
    drilled: u64,
    expected_back: Option<u64>,
}

impl CollectionReturnWindow {
    fn new(visit: u64) -> Self {
        Self { origin: visit, drilled: visit, expected_back: None }
    }

    fn departure(&mut self) {
        self.expected_back = Some(self.drilled.wrapping_add(2));
    }

    fn observe_drill(&mut self, visit: u64, back: bool) -> bool {
        if visit == self.drilled {
            return true;
        }
        if !back || self.expected_back != Some(visit) {
            return false;
        }
        self.drilled = visit;
        self.expected_back = None;
        true
    }

    fn restore(self, visit: u64, back: bool) -> bool {
        visit != self.origin && (self.drilled == visit || (back && self.expected_back == Some(visit)))
    }
}

#[derive(Clone)]
struct NestedCollectionReturn {
    owner: model::SteamId,
    login: u64,
    key: CollectionKey,
    window: CollectionReturnWindow,
    scroll: Scroller,
}

fn collection_return_slots() -> (Id, Id) {
    (Id::unique("w42-nested-collection-return"), Id::unique("w42-nested-collection-recovered"))
}

fn take_nested_collection_return(
    bp: &mut BigPicture, ui: &Ui, model: &LibraryModel, owner: model::SteamId, login: u64,
    cards: Option<RootCollectionView<'_>>,
) -> Option<Id> {
    let (ticket_slot, frame_slot) = collection_return_slots();
    let visit = bp.page_focus_epoch;
    let frame = ui.ctx().cumulative_frame_nr();
    if model.active_tab != LibraryTab::Collections {
        ui.data_mut(|data| { data.remove::<NestedCollectionReturn>(ticket_slot); });
        return None;
    }
    if model.drilled_collection.is_none()
        && let Some(cards) = cards
        && let Some((seen, seen_owner, seen_login, seen_visit, id)) =
            ui.data(|data| data.get_temp::<(u64, model::SteamId, u64, u64, Id)>(frame_slot))
        && (seen, seen_owner, seen_login, seen_visit) == (frame, owner, login, visit)
    {
        // A discarded/repeated layout pass can observe a new projection
        // in the same frame. Do not reinstall a deleted card.
        if root_collection_has_target(cards, id) { return Some(id); }
        let fallback = root_collection_fallback(cards);
        *bp.scroller("page") = Scroller::default();
        ui.data_mut(|data| data.insert_temp(frame_slot, (frame, owner, login, visit, fallback)));
        return Some(fallback);
    }
    let ticket = ui.data_mut(|data| {
        let mut ticket = data.get_temp::<NestedCollectionReturn>(ticket_slot)?;
        data.remove::<NestedCollectionReturn>(ticket_slot);
        if ticket.owner != owner || ticket.login != login { return None; }
        if let Some((key, _)) = model.drilled_collection.as_ref() {
            if key == &ticket.key && ticket.window.observe_drill(visit, bp.slide < 0.0) {
                data.insert_temp(ticket_slot, ticket);
            }
            return None;
        }
        ticket.window.restore(visit, bp.slide < 0.0).then_some(ticket)
    })?;
    let cards = cards?;
    let id = collection_card_id(&ticket.key);
    let exact = cards.iter().any(|card| card.key == ticket.key);
    let id = if exact { id } else { root_collection_fallback(cards) };
    *bp.scroller("page") = if exact { ticket.scroll } else { Scroller::default() };
    ui.data_mut(|data| data.insert_temp(frame_slot, (frame, owner, login, visit, id)));
    Some(id)
}

fn record_nested_collection_action(
    bp: &mut BigPicture, ui: &Ui, model: &LibraryModel,
    owner: model::SteamId, login: u64, action: Option<&LibraryAction>,
) {
    let (slot, _) = collection_return_slots();
    if let Some(LibraryAction::OpenCollection(key, _)) = action
        && model.drilled_collection.is_none() && key.owner() == owner
    {
        let ticket = NestedCollectionReturn {
            owner, login, key: key.clone(), window: CollectionReturnWindow::new(bp.page_focus_epoch),
            scroll: *bp.scroller("page"),
        };
        ui.data_mut(|data| data.insert_temp(slot, ticket));
    } else if matches!(action, Some(LibraryAction::SelectTab(_))) {
        ui.data_mut(|data| { data.remove::<NestedCollectionReturn>(slot); });
    } else if let Some((key, _)) = model.drilled_collection.as_ref() {
        let member_hop = matches!(action, Some(LibraryAction::OpenGame(_) | LibraryAction::OpenShortcut { .. }));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let member_hop = member_hop || matches!(action, Some(LibraryAction::OpenCollectionMember { .. }));
        if member_hop {
            ui.data_mut(|data| {
                if let Some(mut ticket) = data.get_temp::<NestedCollectionReturn>(slot)
                    && ticket.owner == owner && ticket.login == login && &ticket.key == key
                    && ticket.window.drilled == bp.page_focus_epoch
                {
                    ticket.window.departure();
                    data.insert_temp(slot, ticket);
                }
            });
        }
    }
}

/// Small, account-visit-scoped filter draft, deliberately excluding game
/// vectors, artwork, search, sort and all unrelated host view preferences.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FilterDraft {
    pub ready_only: bool,
    pub deck_filter: DeckFilter,
    pub steamos_filter: SteamOsFilter,
    pub controller_full_only: bool,
    pub install_scope: InstallScope,
    pub selected_tag: Option<String>,
    pub gap16_facets: super::super::screens::library_search::Gap16Facets,
}

impl FilterDraft {
    fn from_model(model: &LibraryModel) -> Self {
        let mut draft = Self {
            ready_only: model.ready_only,
            deck_filter: model.deck_filter, steamos_filter: model.steamos_filter,
            controller_full_only: model.controller_full_only, install_scope: model.install_scope,
            selected_tag: model.selected_tag.clone(), gap16_facets: model.gap16_facets.clone(),
        };
        draft.normalize_categories();
        draft
    }

    fn normalize_categories(&mut self) {
        self.gap16_facets.categories.sort_unstable();
        self.gap16_facets.categories.dedup();
    }

    fn stage(&mut self, action: LibraryAction) {
        match action {
            LibraryAction::ToggleReady => self.ready_only = !self.ready_only,
            LibraryAction::SetSteamOsFilter(mode) => self.steamos_filter = mode,
            LibraryAction::ToggleDeckFilter(mode) => {
                self.deck_filter = if self.deck_filter == mode { DeckFilter::Any } else { mode };
            }
            LibraryAction::ToggleControllerFull => self.controller_full_only = !self.controller_full_only,
            LibraryAction::SetInstallScope(value) => self.install_scope = value,
            LibraryAction::ToggleCategory(id) => {
                self.gap16_facets.toggle_category(id);
                self.normalize_categories();
            }
            LibraryAction::SetPlayed(value) => self.gap16_facets.played = value,
            LibraryAction::SetFacetLanguage(value) => self.gap16_facets.language = value,
            LibraryAction::ToggleTag(value) => self.selected_tag = value,
            LibraryAction::ClearFilters => *self = Self::default(),
            _ => {}
        }
    }
}

struct FilterSession {
    tab: LibraryTab,
    scope: Option<FilterScope>,
    expected: FilterDraft,
    draft: FilterDraft,
    ready: Option<(bool, bool)>,
    consumed: bool,
}

/// Scope and original (un-normalized) draft captured before the host opens
/// its naming/review page. The host holds this only for its verified return.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Clone)]
pub(crate) struct DynamicFilterReturn {
    scope: FilterScope,
    tab: LibraryTab,
    expected: FilterDraft,
    draft: FilterDraft,
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MixedShortcutTicket {
    pub scope: FilterScope,
    pub collection: CollectionKey,
    pub member: client::collections::local::Member,
    pub key: Id,
    pub generation: u64,
    pub login:u64,
    pub opened_stamp:(u64,u64),
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
impl MixedShortcutTicket {
    pub(crate) fn target<'a>(&self, model: &'a LibraryModel) -> Option<&'a LibraryShortcutItem> {
        use crate::bigpicture::collections::CollectionMemberRoute;
        if model.filter_scope != Some(self.scope) || model.active_tab != LibraryTab::Collections
            || model.drilled_collection.as_ref().map(|(k,_)|k) != Some(&self.collection)
            || model.typed_members.generation != Some(self.generation) || self.login==0 || model.typed_members.login!=self.login
            || self.collection.owner() != self.scope.owner
        { return None; }
        let focus = Id::unique(("bp-lib-mixed-catalog-card", &self.collection, &self.member));
        if !model.typed_members.contains_visible_member(focus,&self.member,self.scope.owner,
            CollectionMemberRoute::Shortcut(self.key), &model.games,&model.shortcuts) { return None; }
        // Use exact owner and unique current key, but do NOT widen the
        // normal Non-Steam-tab drawer predicate or import authority.
        let mut rows=model.shortcuts.iter().filter(|r|r.owner==self.scope.owner && r.focus_id==self.key);
        let row=rows.next()?;
        (rows.next().is_none() && !row.needs_import).then_some(row)
    }
}

/// Pure user intent returned by [`draw`] and [`draw_filter_drawer`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LibraryAction {
    SelectTab(LibraryTab),
    ResumeStoreOs {scope:FilterScope,offer:client::StoreOsResumeOffer},
    OpenGame(AppId),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    OpenCollectionMember { collection: CollectionKey, member: client::collections::local::Member },
    GameOptions(AppId),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    OpenMixedShortcutOptions(MixedShortcutTicket),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    MixedShortcutCommand { ticket: MixedShortcutTicket, command: Box<LibraryAction> },
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    EditMixedMembership(MixedShortcutTicket),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    EditRootCollection { scope: FilterScope, key: CollectionKey, generation: u64, login:u64 },
    OpenCollection(CollectionKey, String),
    ExitCollection,
    OpenLocalCollectionsManager,
    OpenShortcut { owner: u64, key: Id },
    StopShortcut { key: Id, owner: u64, launch_id: u64 },
    SetShortcutCover { owner: u64, key: Id },
    ClearShortcutCover { owner: u64, key: Id },
    OpenImportShortcuts(super::super::shortcuts::LibraryImportTicket),
    ToggleFilterDrawer,
    OpenSort,
    LibraryOptions,
    OpenSearch,
    CloseSearch,
    UpdateSearchQuery(String),
    SetSort(LibrarySortMode),
    SetCollectionSort(CollectionSort),
    ToggleDeckFilter(DeckFilter),
    SetSteamOsFilter(SteamOsFilter),
    ToggleControllerFull,
    ToggleReady,
    SetShortcutView { expected: ShortcutView, revision: u64, next: ShortcutView },
    ToggleCategory(u32),
    SetPlayed(Option<bool>),
    SetFacetLanguage(Option<String>),
    SetInstallScope(InstallScope),
    ToggleTag(Option<String>),
    ClearFilters,
    ApplyFilters(FilterDraft),
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    SaveDynamic { draft: FilterDraft },
    ScopedFilter { scope:FilterScope, collection:Option<CollectionKey>, change:Box<LibraryAction> },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryOverlayView {
    Filters,
    Sort,
    Options,
}

/// The session-owned F3 transaction stores selections, not a sequence of
/// clicks. Toggling a checkbox twice cancels it; choosing a radio row replaces
/// only that field. The live collection/model is never edited while drafting.
#[derive(Clone, Debug, PartialEq, Eq)]
struct FilterValues {
    deck: DeckFilter,
    steamos: SteamOsFilter,
    controller_full: bool,
    install: InstallScope,
    categories: std::collections::BTreeSet<u32>,
    played: Option<bool>,
    language: Option<String>,
    tag: Option<String>,
    ready: Option<bool>,
}

impl FilterValues {
    fn from_model(model: &LibraryModel, live: Option<W08View>) -> Self {
        Self {
            deck: model.deck_filter,
            steamos: model.steamos_filter,
            controller_full: model.controller_full_only,
            install: model.install_scope,
            categories: model.gap16_facets.categories.iter().copied().collect(),
            played: model.gap16_facets.played,
            language: model.gap16_facets.language.clone(),
            tag: model.selected_tag.clone(),
            ready: live.map(|_| model.ready_only),
        }
    }

    fn cleared(ready: Option<bool>) -> Self {
        Self {
            deck: DeckFilter::Any,
            steamos: SteamOsFilter::All,
            controller_full: false,
            install: InstallScope::All,
            categories: Default::default(),
            played: None,
            language: None,
            tag: None,
            ready: ready.map(|_| false),
        }
    }

    fn stage(&mut self, action: LibraryAction) -> bool {
        match action {
            LibraryAction::ToggleDeckFilter(value) => {
                self.deck = if self.deck == value { DeckFilter::Any } else { value };
            }
            LibraryAction::SetSteamOsFilter(value) => self.steamos = value,
            LibraryAction::ToggleControllerFull => self.controller_full = !self.controller_full,
            LibraryAction::SetInstallScope(value) => self.install = value,
            LibraryAction::ToggleCategory(value) => {
                if !self.categories.remove(&value) {
                    self.categories.insert(value);
                }
            }
            LibraryAction::SetPlayed(value) => self.played = value,
            LibraryAction::SetFacetLanguage(value) => self.language = value,
            LibraryAction::ToggleTag(value) => self.tag = value,
            LibraryAction::ToggleReady => {
                let Some(ready) = self.ready.as_mut() else { return false; };
                *ready = !*ready;
            }
            _ => return false,
        }
        true
    }

    fn actions_from(&self, previous: &Self) -> Vec<LibraryAction> {
        let mut out = Vec::new();
        if self.deck != previous.deck {
            let value = if self.deck == DeckFilter::Any { previous.deck } else { self.deck };
            out.push(LibraryAction::ToggleDeckFilter(value));
        }
        if self.steamos != previous.steamos {
            out.push(LibraryAction::SetSteamOsFilter(self.steamos));
        }
        if self.controller_full != previous.controller_full {
            out.push(LibraryAction::ToggleControllerFull);
        }
        if self.install != previous.install {
            out.push(LibraryAction::SetInstallScope(self.install));
        }
        for &category in self.categories.symmetric_difference(&previous.categories) {
            out.push(LibraryAction::ToggleCategory(category));
        }
        if self.played != previous.played {
            out.push(LibraryAction::SetPlayed(self.played));
        }
        if self.language != previous.language {
            out.push(LibraryAction::SetFacetLanguage(self.language.clone()));
        }
        if self.tag != previous.tag {
            out.push(LibraryAction::ToggleTag(self.tag.clone()));
        }
        out
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BatchFilterDraft {
    owner: Option<model::SteamId>,
    tab: LibraryTab,
    base: FilterValues,
    selected: FilterValues,
    clear_host: bool,
}

impl BatchFilterDraft {
    fn fresh(model: &LibraryModel, live: Option<W08View>) -> Self {
        let base = FilterValues::from_model(model, live);
        Self { owner: live.map(|view| view.owner), tab: model.active_tab,
            selected: base.clone(), base, clear_host: false }
    }

    fn matches_live(&self, fresh: &Self) -> bool {
        self.owner == fresh.owner && self.tab == fresh.tab && self.base == fresh.base
    }

    fn dirty(&self) -> bool {
        self.clear_host || self.selected != self.base
    }

    fn clear(&mut self, host_active: bool) {
        self.selected = FilterValues::cleared(self.base.ready);
        self.clear_host = host_active || !self.selected.actions_from(&self.base).is_empty();
    }

    fn actions(&self) -> Vec<LibraryAction> {
        if self.clear_host {
            let mut actions = vec![LibraryAction::ClearFilters];
            actions.extend(self.selected.actions_from(&FilterValues::cleared(self.base.ready)));
            actions
        } else {
            self.selected.actions_from(&self.base)
        }
    }
}

// All overlay variants, including Sort and the shortcut menu, belong to
// the committed query that was visible when their controls were painted.
// Preedit is owned by the editor and is deliberately not part of this proof.
fn library_overlay_query_matches(bound: &mut Option<(bool, String)>, editing: bool, query: &str) -> bool {
    match bound.as_ref() {
        Some((was_editing, committed)) => *was_editing == editing && committed == query,
        None => {
            *bound = Some((editing, query.to_owned()));
            true
        }
    }
}

/// State for the exclusive Library overlay slot: `X` opens Filters, `Y` opens Sort and `☰` opens Options.
/// Each instance has its own focus and scroll; the library grid remains paused.
pub(crate) struct LibraryFilterDrawerState {
    pub focus: Focus,
    pub scroll: Scroller,
    pub opened_at: f64,
    view: LibraryOverlayView,
    sort_cancel_pointer: Option<Rect>,
    sort_cancel_painted: Option<(Rect, Rect)>,
    sort_choice_painted: Option<SortChoicePaint>,
    sort_choice_pointer: Option<SortChoiceRow>,
    sort_choice_frame: Option<u64>,
    sort_choice_finished: bool,
    shortcut_sort_painted: Option<ShortcutSortPaint>,
    shortcut_sort_pointer: Option<SortChoiceRow<usize>>,
    sort_scroll_input: bool,
    // Library tab switches can retain a page epoch; bind a sort session
    // separately from the filter draft and its timing.
    sort_tab: Option<LibraryTab>,
    sort_current: Option<SortMenuEntry>,
    gap16: gap16_filter::Navigation,
    w08_controls: bool,
    center_fallback: bool,
    w08_touch: W08Touch,
    stage_filters: bool,
    batch_filter_draft: Option<BatchFilterDraft>,
    accepts_filter_batch: bool,
    filter_batch: Vec<LibraryAction>,
    filter_scope: Option<FilterScope>,
    // Outer None = not yet bound; Some(None) = explicitly opened at root.
    filter_collection: Option<Option<CollectionKey>>,
    filter_query: Option<(bool, String)>,
    filter_draft: Option<FilterSession>,
    shortcut_draft: Option<(FilterScope,u64,ShortcutView,ShortcutView)>,
    shortcut_options_anchor: Option<(Id, Option<ShortcutStop>)>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    mixed_shortcut: Option<MixedShortcutTicket>,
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
            view: LibraryOverlayView::Filters,
            sort_cancel_pointer: None,
            sort_cancel_painted: None,
            sort_choice_painted: None,
            sort_choice_pointer: None,
            sort_choice_frame: None,
            sort_choice_finished: false,
            shortcut_sort_painted: None,
            shortcut_sort_pointer: None,
            sort_scroll_input: false,
            sort_tab: None,
            sort_current: None,
            gap16: Default::default(),
            w08_controls: false,
            center_fallback: false,
            w08_touch: W08Touch::default(),
            stage_filters: false,
            batch_filter_draft: None,
            accepts_filter_batch: false,
            filter_batch: Vec::new(),
            filter_scope: None,
            filter_collection: None,
            filter_query: None,
            filter_draft: None,
            shortcut_draft: None,
            shortcut_options_anchor: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            mixed_shortcut: None,
            dir: None,
            press: false,
        }
    }

    fn filter_selection(&mut self, draft: &BatchFilterDraft) -> FilterValues {
        if self.batch_filter_draft.as_ref().is_some_and(|current| !current.matches_live(draft)) {
            self.batch_filter_draft = None;
        }
        self.batch_filter_draft.as_ref().unwrap_or(draft).selected.clone()
    }

    fn stage_batch_filter(
        &mut self,
        fresh: BatchFilterDraft,
        action: Option<LibraryAction>,
        ready: Option<bool>,
        host_active: bool,
    ) {
        let mut draft = self.batch_filter_draft.take().filter(|current| current.matches_live(&fresh))
            .unwrap_or(fresh);
        match action {
            Some(LibraryAction::ClearFilters) => draft.clear(host_active),
            Some(action) => { draft.selected.stage(action); }
            None => {}
        }
        if let Some(ready) = ready && draft.selected.ready.is_some() {
            draft.selected.ready = Some(ready);
        }
        self.batch_filter_draft = draft.dirty().then_some(draft);
    }

    fn filter_apply_available(&self, draft: &BatchFilterDraft) -> bool {
        if draft.selected.ready != draft.base.ready {
            return self.filter_scope.is_some();
        }
        self.accepts_filter_batch || draft.actions().len() <= 1
    }

    fn filter_apply(&mut self, ui: &Ui, live: Option<W08View>) -> (Option<LibraryAction>, bool) {
        let Some(draft) = self.batch_filter_draft.as_ref() else { return (None, false) };
        if !self.filter_apply_available(draft) { return (None, false); }
        if draft.selected.ready != draft.base.ready {
            let Some(scope) = self.filter_scope else { return (None, false); };
            if !live.is_some_and(|view| view.owner == scope.owner && view.tab == draft.tab
                && view.frame == ui.ctx().cumulative_frame_nr() && Some(view.ready) == draft.base.ready)
            {
                return self.finish_filter(false);
            }
            let selected = &draft.selected;
            let mut facets = super::super::screens::library_search::Gap16Facets::default();
            facets.categories = selected.categories.iter().copied().collect();
            facets.played = selected.played;
            facets.language = selected.language.clone();
            let exact = FilterDraft {
                ready_only: selected.ready.unwrap_or(false), deck_filter: selected.deck,
                steamos_filter: selected.steamos, controller_full_only: selected.controller_full,
                install_scope: selected.install, selected_tag: selected.tag.clone(), gap16_facets: facets,
            };
            self.batch_filter_draft = None;
            self.filter_batch.clear();
            return (Some(LibraryAction::ApplyFilters(exact)), true);
        }
        // Preserve the old fixture's explicit non-Ready action contract. The
        // production centered overlay exclusively uses finish_filter_live.
        let mut actions = draft.actions();
        self.batch_filter_draft = None;
        if actions.len() > 1 {
            self.filter_batch = actions;
            (None, true)
        } else {
            (actions.pop(), true)
        }
    }

    pub(crate) fn sort_menu(now: f64) -> Self {
        Self { view: LibraryOverlayView::Sort, focus: Focus::default(), ..Self::new(now) }
    }

    pub(crate) fn options_menu(now: f64) -> Self {
        Self { view: LibraryOverlayView::Options, focus: Focus::default(), ..Self::new(now) }
    }

    pub(crate) fn bind_scope(&mut self,scope:FilterScope){
        self.filter_scope=Some(scope);self.filter_collection=None;self.filter_query=None;
        self.dir=None;self.press=false;self.focus=Focus::default();
        self.sort_cancel_pointer = None;
        self.sort_cancel_painted = None;
        self.reset_sort_choice();
        self.gap16=Default::default();self.scroll=Scroller::default();self.filter_draft=None;
        self.shortcut_draft=None;
        self.shortcut_options_anchor=None;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        { self.mixed_shortcut=None; }
        self.batch_filter_draft=None; self.filter_batch.clear(); self.w08_touch=W08Touch::default();
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    pub(crate) fn bind_mixed_shortcut(&mut self, ticket: MixedShortcutTicket) {
        self.mixed_shortcut=Some(ticket);
    }

    pub(crate) fn bind_collection_scope(&mut self, collection: Option<&CollectionKey>) {
        self.filter_collection=Some(collection.cloned());
    }

    fn collection_scope_matches(&mut self, collection: Option<&CollectionKey>) -> bool {
        match self.filter_collection.as_ref() {
            Some(saved) => saved.as_ref()==collection,
            None => { self.bind_collection_scope(collection); true }
        }
    }

    fn draft_for(&mut self, model: &LibraryModel) -> Option<FilterDraft> {
        let live = FilterDraft::from_model(model);
        let session = self.filter_draft.get_or_insert_with(|| FilterSession {
            tab: model.active_tab, scope: model.filter_scope, expected: live.clone(),
            draft: live.clone(),
            ready: model.active_tab.has_gap16_filter_sheet().then_some((model.ready_only, model.ready_only)),
            consumed: false,
        });
        // Tab/account/visit changes or an independent committed update retire
        // the old transaction. Ordinary catalog refreshes preserve it.
        if session.consumed || session.tab != model.active_tab
            || session.scope != model.filter_scope || session.expected != live
            || self.filter_scope.is_some_and(|scope| Some(scope) != model.filter_scope)
        {
            session.consumed = true;
            return None;
        }
        Some(session.draft.clone())
    }

    // Ready lives in the same exact FilterDraft as every other host facet.
    // W08 supplies an owner/frame mirror, never an independent write target.
    fn draft_for_live(&mut self, model: &LibraryModel, live: Option<W08View>) -> Option<FilterDraft> {
        let draft = self.draft_for(model)?;
        let session = self.filter_draft.as_mut()?;
        if live.is_some_and(|view| view.tab != session.tab
            || session.scope.is_none_or(|scope| scope.owner != view.owner)
            || session.ready.is_some_and(|(expected, _)| expected != view.ready))
        {
            session.consumed = true;
            return None;
        }
        Some(draft)
    }

    fn draft_ready(&self) -> Option<bool> {
        self.filter_draft.as_ref().filter(|s| !s.consumed)
            .and_then(|s| s.ready.map(|_| s.draft.ready_only))
    }

    fn draft_dirty(&self) -> bool {
        self.filter_draft.as_ref().is_some_and(|s| !s.consumed && s.draft != s.expected)
    }

    /// Return a copy for the host's explicit name/review flow. Unlike Apply,
    /// Save never changes the Library's live filters or consumes this editor.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    fn dynamic_save_draft(&self, model: &LibraryModel, view: Option<W08View>, frame: u64) -> Option<FilterDraft> {
        let scope = model.filter_scope.filter(|scope| scope.owner != 0)?;
        let session = self.filter_draft.as_ref()?;
        let view = view?;
        if self.view != LibraryOverlayView::Filters || !model.can_manage_local_collections
            || !model.active_tab.has_gap16_filter_sheet() || model.search_open
            || !model.search_query.is_empty() || model.drilled_collection.is_some()
            || self.filter_scope != Some(scope) || session.scope != Some(scope)
            || session.tab != model.active_tab || session.consumed
            || session.expected != FilterDraft::from_model(model)
            || view.owner != scope.owner || view.tab != session.tab || view.frame != frame
            || view.ready != session.expected.ready_only
        {
            return None;
        }
        let mut draft = session.draft.clone();
        // Installed is a real implicit filter in this drawer. Persisting
        // "All" here would widen the user's explicitly visible selection.
        if model.active_tab == LibraryTab::Installed && draft.install_scope == InstallScope::All {
            draft.install_scope = InstallScope::InstalledLocal;
        }
        Some(draft)
    }

    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn dynamic_filter_return(&self, source: FilterScope) -> Option<DynamicFilterReturn> {
        let session = self.filter_draft.as_ref()?;
        if source.owner == 0 || self.view != LibraryOverlayView::Filters
            || self.filter_scope != Some(source) || session.scope != Some(source)
            || session.consumed || !session.tab.has_gap16_filter_sheet()
        {
            return None;
        }
        Some(DynamicFilterReturn { scope: source, tab: session.tab,
            expected: session.expected.clone(), draft: session.draft.clone() })
    }

    /// Only the host can authorize the intended return to a new Library
    /// visit. A different account/epoch/tab or committed filter retires it.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(crate) fn restore_dynamic_filter(now: f64, model: &LibraryModel, saved: &DynamicFilterReturn) -> Option<Self> {
        let scope = model.filter_scope?;
        let returned_scope = scope == saved.scope || (scope.visit != saved.scope.visit
            && scope.epoch == saved.scope.epoch.wrapping_add(2));
        if scope.owner == 0 || scope.owner != saved.scope.owner || !returned_scope
            || model.active_tab != saved.tab || !model.can_manage_local_collections
            || model.search_open || !model.search_query.is_empty() || model.drilled_collection.is_some()
            || saved.expected != FilterDraft::from_model(model)
        {
            return None;
        }
        let mut state = Self::new(now);
        state.bind_scope(scope);
        state.filter_draft = Some(FilterSession { tab: saved.tab, scope: Some(scope),
            expected: saved.expected.clone(), draft: saved.draft.clone(),
            ready: Some((saved.expected.ready_only, saved.draft.ready_only)), consumed: false });
        Some(state)
    }

    fn stage_ready(&mut self, ready: bool) {
        if let Some(session) = &mut self.filter_draft && !session.consumed
            && let Some((_, selected)) = &mut session.ready
        {
            *selected = ready;
            session.draft.ready_only = ready;
        }
    }

    fn stage_filter(&mut self, action: LibraryAction) {
        if let Some(session) = &mut self.filter_draft && !session.consumed {
            session.draft.stage(action);
            if let Some((_, selected)) = &mut session.ready {
                *selected = session.draft.ready_only;
            }
        }
    }

    fn reset_sort_choice(&mut self) {
        self.sort_choice_painted = None;
        self.sort_choice_pointer = None;
        self.sort_choice_frame = None;
        self.sort_choice_finished = false;
        self.shortcut_sort_painted = None;
        self.shortcut_sort_pointer = None;
        self.sort_scroll_input = false;
        self.sort_tab = None;
        self.sort_current = None;
    }

    fn finish_filter(&mut self, apply: bool) -> (Option<LibraryAction>, bool) {
        self.press = false; self.dir = None;
        if !apply {
            self.batch_filter_draft = None;
            self.filter_batch.clear();
            self.shortcut_draft = None;
            self.sort_cancel_pointer = None;
            self.sort_cancel_painted = None;
            self.reset_sort_choice();
        }
        let action = self.filter_draft.as_mut().and_then(|session| {
            if std::mem::replace(&mut session.consumed, true) || !apply
                || session.draft == session.expected { return None; }
            Some(LibraryAction::ApplyFilters(session.draft.clone()))
        });
        (action, true)
    }

    fn finish_filter_live(&mut self, ui: &Ui, live: Option<W08View>, apply: bool) -> (Option<LibraryAction>, bool) {
        if !apply { return self.finish_filter(false); }
        let Some(session) = self.filter_draft.as_ref() else { return self.finish_filter(false); };
        if session.consumed || session.scope.is_none()
            || self.filter_scope.is_some_and(|scope| Some(scope) != session.scope)
            || live.is_some_and(|view| view.tab != session.tab
                || view.frame != ui.ctx().cumulative_frame_nr()
                || session.scope.is_none_or(|scope| scope.owner != view.owner)
                || session.ready.is_some_and(|(expected, _)| expected != view.ready))
        {
            return self.finish_filter(false);
        }
        // The caller revalidates the actual model this frame and the host
        // rechecks the enclosing FilterScope. Emit one intent; no optimistic temp write.
        self.finish_filter(true)
    }

    pub(crate) fn is_sort_menu(&self) -> bool {
        self.view == LibraryOverlayView::Sort
    }

    pub(crate) fn cancels(&self, press: Press) -> bool {
        matches!(press, Press::B)
            || match self.view {
                LibraryOverlayView::Filters => press == Press::X,
                LibraryOverlayView::Sort => matches!(press, Press::Y | Press::Start),
                LibraryOverlayView::Options => press == Press::Start,
            }
    }

    pub(crate) fn handle_press_with_feedback(
        &mut self, press: Press, now: f64, policy: crate::bigpicture::nav_sound::PlaybackPolicy,
    ) -> bool {
        use crate::bigpicture::nav_sound::{Cue, play_with_policy};
        // Movement is resolved during layout, after the list filters directions.
        if press == Press::A {
            play_with_policy(Cue::Confirm, policy);
        } else if self.cancels(press) {
            play_with_policy(Cue::Back, policy);
        }
        self.handle_press(press, now)
    }

    /// Handle overlay-exclusive controller/keyboard presses and report cancellation.
    pub(crate) fn handle_press(&mut self, press: Press, now: f64) -> bool {
        let _ = now;
        if self.view == LibraryOverlayView::Filters {
            if press == Press::X {
                self.finish_filter(false);
                return true;
            }
            if self.gap16.suppress_input { return false; }
            if press == Press::B {
                if let Some(group) = self.gap16.edit.take() {
                    self.focus.current = Some(group.id());
                    self.gap16.reveal = Some(group.id());
                } else if self.gap16.advanced {
                    self.gap16.advanced = false;
                    self.gap16.started = true;
                    let deck = gap16_filter::deck_options_id();
                    self.focus.current = Some(deck);
                    self.gap16.reveal = Some(deck);
                } else {
                    self.finish_filter(false);
                    return true;
                }
                self.gap16.suppress_input = true;
                self.focus.by_pointer = false;
                self.focus.pause_frame(); self.press = false; self.dir = None;
                return false;
            }
        }
        if self.cancels(press) { self.finish_filter(false); return true; }
        match press {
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
                self.sort_scroll_input |= self.is_sort_menu() && ticks != 0;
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
    pub row_gap: f32,
    pub card_w: f32,
    pub card_h: f32,
}

// One CSS rail: 40..98 CSS independent of shelf, zoom and category count.
const RECENT_RAIL_START_CSS: f32 = 40.0;

fn recent_rail_flow_height(css: f32) -> f32 {
    (58.0 * css).max(1.0)
}

fn gallery_body_height(view: Rect, _scale: f32) -> f32 {
    (view.height() - recent_rail_flow_height(view.width()/gallery_paint::RECENT_REFERENCE_WIDTH)).max(1.0)
}

/// Interpolate the narrow five-column and wide six-column reference
/// geometries in egui viewport coordinates. Column count is derived from
/// layout width and UI scale, never set from a screenshot's pixel width.
pub(crate) fn compute_library_grid_metrics(viewport: Rect, scale: f32) -> LibraryGridMetrics {
    let s = primitives::sanitize_scale(scale);
    let width = if primitives::rect_is_finite(viewport) { viewport.width().max(1.0) }
        else { LIBRARY_REFERENCE_WIDTH };
    let spacing = (width / LIBRARY_REFERENCE_WIDTH).min(s);
    // Beyond the design width, use available space for extra columns at low zoom.
    // Do not double every cover and gutter solely because the dock has a 4K panel.
    let wide_unit = (width / WIDE_GALLERY_REFERENCE_WIDTH).min(s / 1.5);
    let wide_mix = ((width - LIBRARY_REFERENCE_WIDTH)
        / (WIDE_GALLERY_REFERENCE_WIDTH - LIBRARY_REFERENCE_WIDTH)).clamp(0.0, 1.0);
    let blend = |small: f32, wide: f32| small + (wide - small) * wide_mix;
    let gutter = blend(GALLERY_GUTTER * spacing, WIDE_GALLERY_GUTTER * wide_unit);
    let gap = blend(GALLERY_COLUMN_GAP * spacing, WIDE_GALLERY_COLUMN_GAP * wide_unit);
    let available = (width - 2.0 * gutter).max(1.0);
    // At wider layouts allow the measured six-cover pitch, until the user
    // enlarges the UI enough to need fewer and larger cards. 1.8 is a layout
    // calibration point for Aurora, not an inference of Steam's zoom setting.
    let wide_scale = (s / (1.8 * wide_unit).max(f32::MIN_POSITIVE)).max(1.0);
    let max_card_w = blend(212.0 * s, 270.0 * wide_unit * wide_scale);
    let preferred = ((available + gap) / (max_card_w + gap)).ceil() as usize;
    // A dock at 720p and large zoom can otherwise produce a poster taller than
    // the area below the pinned tabs. Scrolling alone cannot reveal both edges.
    // Budget for the maximum focus animation and for either shelf gutter.
    let vertical = if primitives::rect_is_finite(viewport) {
        let fit = gallery_body_height(viewport, s) * SpMetrics::CAPSULE_PORTRAIT_ASPECT
            / super::super::ui_motion::CARD_SCALE_FOCUSED;
        ((width + gap) / (fit + gap)).ceil() as usize
    } else { 1 };
    // A resized logical viewport (including a desktop at fractional DPI) can
    // still fit five legible covers even when the zoom-based ideal asks for four.
    // Do not force five below the minimum card width or cap genuinely wide grids.
    let readable = ((available + gap) / (128.0 * s + gap)).floor() as usize;
    let max_hit_cols = ((available + gap) / (paint::MIN_HIT_TARGET_PX + gap)).floor().max(1.0) as usize;
    let cols = preferred.max(readable.min(5)).max(vertical).min(max_hit_cols).clamp(1, 10);
    let card_w = ((available - gap * (cols - 1) as f32) / cols as f32).max(1.0);
    LibraryGridMetrics {
        gutter, cols, gap, row_gap: card_w * GALLERY_ROW_GAP_PER_CARD_WIDTH,
        card_w, card_h: card_w / SpMetrics::CAPSULE_PORTRAIT_ASPECT,
    }
}

// Standard Auto uses the official six-column center pitch when it actually
// fits. Fixed zoom, large text and other galleries retain their density rules.
fn standard_auto_library_grid(
    view: Rect,
    scale: f32,
    standard_auto: bool,
    model: &LibraryModel,
) -> Option<LibraryGridMetrics> {
    if !standard_auto
        || !matches!(model.active_tab, LibraryTab::Installed | LibraryTab::AllGames | LibraryTab::GreatOnDeck | LibraryTab::Soundtracks)
        || model.loading_library
        || model.games.is_empty()
        || model.active_filter_count != 0
        || model.ready_only
        || model.search_open
        || !model.search_query.is_empty()
        || model.drilled_collection.is_some()
        || !primitives::rect_is_finite(view)
        || view.width() <= LIBRARY_REFERENCE_WIDTH
        || !scale.is_finite()
        || scale <= 0.0
    {
        return None;
    }

    use super::library_material_paint::{INSTALLED_RECENT_CONTENT_WIDTH, installed_recent_metrics,soundtrack_six_metrics};
    let logical_width = view.width() / scale;
    let reference = installed_recent_metrics(INSTALLED_RECENT_CONTENT_WIDTH)?;
    let logical = installed_recent_metrics(logical_width)?;
    let pitch = reference.width + reference.gap;
    // The 1.42-DPR reference rounds the captured viewport and layout points
    // independently. Allow up to two logical points at the fit boundary.
    let fit = ((logical_width - 2.0 * logical.edge + reference.gap + 2.0) / pitch).floor();
    if fit != 6.0 {
        return None;
    }
    let measured = if model.active_tab==LibraryTab::Soundtracks{soundtrack_six_metrics(view.width())?}
        else{installed_recent_metrics(view.width())?};
    if measured.height * super::super::ui_motion::CARD_SCALE_FOCUSED
        > gallery_body_height(view, scale)
    {
        return None;
    }
    Some(LibraryGridMetrics {
        gutter: measured.edge,
        cols: 6,
        gap: measured.gap,
        row_gap: measured.row_gap,
        card_w: measured.width,
        card_h: measured.height,
    })
}

fn library_page_gutter(width: f32, scale: f32) -> f32 {
    (width * SpMetrics::PAGE_GUTTER_VW).clamp(12.0 * scale, (width * 0.08).max(12.0 * scale))
}

/// A shelf uses the same page origin as its labels, hit regions and painted cover.
fn shelf_metrics(view: Rect, scale: f32) -> LibraryGridMetrics {
    let mut m = compute_library_grid_metrics(view, scale);
    m.gutter = library_page_gutter(view.width(), primitives::sanitize_scale(scale));
    let available = (view.width() - 2.0 * m.gutter).max(1.0);
    let max_hit_cols = ((available + m.gap) / (paint::MIN_HIT_TARGET_PX + m.gap)).floor().max(1.0) as usize;
    m.cols = m.cols.min(max_hit_cols).max(1);
    m.card_w = ((available - (m.cols - 1) as f32 * m.gap) / m.cols as f32).max(1.0);
    m.card_h = m.card_w / SpMetrics::CAPSULE_PORTRAIT_ASPECT;
    m.row_gap = m.card_w * GALLERY_ROW_GAP_PER_CARD_WIDTH;
    m
}

// R48 #09/#11/#12/#13 independently record the same ordinary Recent
// six-column geometry. Do not turn Collections, shortcut management, a
// filtered/search grid or a not-yet-loaded catalog into a Recent shelf.
fn r48_ordinary_recent_candidate(model: &LibraryModel) -> bool {
    show_recent_gallery(model) && !model.loading_library && !model.games.is_empty()
        && model.drilled_collection.is_none()
}

fn measured_recent_css(view: Rect, cols: usize, model: &LibraryModel) -> Option<f32> {
    (cols == 6 && r48_ordinary_recent_candidate(model)
        && primitives::rect_is_finite(view) && view.width() > 0.0)
        .then(|| view.width() / super::library_material_paint::INSTALLED_RECENT_CONTENT_WIDTH)
}

fn shelf_metrics_for_model(view: Rect, scale: f32, model: &LibraryModel) -> LibraryGridMetrics {
    let mut m = shelf_metrics(view, scale);
    if measured_recent_css(view, m.cols, model).is_none() { return m; }
    let Some(g) = super::library_material_paint::installed_recent_metrics(view.width()) else { return m; };

    // Same unrounded CSS geometry and measured narrow gate as capture.
    m.gutter = g.edge;
    m.gap = g.gap;
    m.card_w = g.width;
    m.card_h = g.height;
    m.row_gap = g.row_gap;
    m
}

fn shelf_grid_for_model(
    view: Rect,
    scale: f32,
    unit: f32,
    model: &LibraryModel,
    standard_auto_grid: Option<LibraryGridMetrics>,
) -> gap15::Gallery {
    let m = standard_auto_grid.unwrap_or_else(|| shelf_metrics_for_model(view, scale, model));
    let mut grid = gap15::shelf_grid(&m, unit, model.active_tab == LibraryTab::Soundtracks);
    grid.installed_recent_css = measured_recent_css(view, m.cols, model);
    grid
}

// Non-Steam cards include an action footer: keep their prior density and hit geometry.
// The official references are ordinary game galleries, not shortcut management screens.
fn shortcut_grid_metrics(view: Rect, s: f32) -> LibraryGridMetrics {
    let gutter = library_page_gutter(view.width(), s);
    let available = (view.width() - 2.0 * gutter).max(64.0 * s);
    let gap = 14.0 * s;
    let cols = (((available + gap) / (188.0 * s + gap)).floor() as usize).clamp(1, 10);
    let card_w = ((available - gap * (cols - 1) as f32) / cols as f32).max(48.0 * s);
    LibraryGridMetrics {
        gutter, cols, gap, row_gap: gap, card_w, card_h: card_w / SpMetrics::CAPSULE_PORTRAIT_ASPECT,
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
        LibrarySortMode::FriendsPlaying => "friends-playing",
        LibrarySortMode::AchievementCompletion => "achievement-completion",
        LibrarySortMode::AddedDate => "date-added",
        LibrarySortMode::Metacritic => "metacritic",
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
    // Same identity rule as selected_tag: a catalog refresh may change its casing.
    Id::unique(("bp-steam-lib-drawer-tag", tag.to_ascii_lowercase()))
}

/// An active facet must remain individually removable even when inventory
/// refresh drops it from the bounded candidates.
pub(crate) fn retain_selected_facet(available: &mut Vec<String>, selected: Option<&str>) {
    if let Some(active) = selected.filter(|v| !v.trim().is_empty())
        && !available.iter().any(|known| known.trim().eq_ignore_ascii_case(active.trim()))
    {
        available.push(active.to_owned());
    }
}

fn drawer_tags<'a>(available: &'a [String], selected: Option<&'a str>) -> Vec<&'a str> {
    let mut shown = Vec::<&str>::with_capacity(MAX_VISIBLE_DRAWER_TAGS);
    for tag in available.iter().take(MAX_VISIBLE_DRAWER_TAGS).map(String::as_str) {
        if !tag.is_empty() && !shown.iter().any(|known| known.eq_ignore_ascii_case(tag)) {
            shown.push(tag);
        }
    }
    // Keep a live selection reachable and removable when top tags get reordered.
    if let Some(tag) = selected.filter(|t| !t.is_empty())
        && !shown.iter().any(|known| known.eq_ignore_ascii_case(tag))
    {
        if shown.len() == MAX_VISIBLE_DRAWER_TAGS { shown.pop(); }
        shown.push(tag);
    }
    shown
}

fn drawer_clear_filters_id() -> Id {
    Id::unique("bp-steam-lib-drawer-clear")
}

pub(crate) fn collection_card_id(key: &CollectionKey) -> Id {
    Id::unique(("bp-steam-lib-collection-v2", key))
}

#[inline]
fn is_high_contrast_ctx(ctx: &egui::Context) -> bool {
    ctx.data(|d| {
        d.get_temp::<bool>(Id::unique("aurora_decky_live_high_contrast"))
            .unwrap_or(false)
    })
}

// ---------- Authoritative SteamOS Library Renderer ----------

// Only the paint witness is shared with headless hosts. The native offer
// itself (and its current() authority) remains in the ARM64 renderer's host.
struct HiddenRootFrame {
    scope: (model::SteamId,u64,u64,u64,Option<usize>),
    active: bool,
    recovering: bool,
    accepted: std::cell::Cell<Option<(u64,u64)>>,
    registered: std::cell::Cell<Option<(Rect,Rect)>>,
}

fn hidden_root_paint_id() -> Id {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { crate::bigpicture::collections::library_hidden_root_id() }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    {
        // Same paint identity in synthetic frames, never an offer or native
        // action. The collection host is not linked on these platforms.
        Id::unique("bp-steam-lib-account-hidden-preview")
    }
}

struct LibraryDrawInput<'a> {
    view: Rect,
    top: f32,
    scale: f32,
    now: f64,
    wall_unix: Option<u64>,
    model_source: Option<&'a std::sync::Arc<LibraryModel>>,
    root_collections: Option<RootCollectionView<'a>>,
    theme: &'a Theme,
    // Frame-local UI intent: never leaks into another tab/identity or into the default skin.
    create_program: Option<&'a std::cell::Cell<bool>>,
    hidden_root: Option<&'a HiddenRootFrame>,
    shortcut_recent_options: bool,
    x: bool,
    y: bool,
    lb: bool,
    rb: bool,
    lt: bool,
    rt: bool,
    stick_scroll: f32,
    glyph_family: GlyphFamily,
    reduced_motion: bool,
    /// Present only for the verified, uncovered Odin launcher gallery. Its
    /// own accessibility choice is distinct from the Decky FPS ink flag.
    gallery_contrast: Option<bool>,
    standard_auto_grid: Option<LibraryGridMetrics>,
    strip_unit: Option<f32>,
    shelf: Option<gap15::Reference<'a>>,
    game_art: Option<gap15::PortraitArt<'a>>,
    family_state: Option<&'a client::state::State>,
    remote_active_count: Option<usize>,
    caret_scope: Option<osk::LauncherCaretScope>,
    // Production-only MT-14 owner proof plus non-consuming interruption flag.
    motion: Option<(Id, bool)>,
}

impl<'a> LibraryDrawInput<'a> {
    // The disk artwork context remains available during search. Only the shelf
    // layout (including its negative group-heading offsets) must be disabled.
    fn layout_shelf(&self, model: &LibraryModel) -> Option<gap15::Reference<'a>> {
        self.shelf.filter(|_| !model.search_open && model.search_query.is_empty())
    }
}

/// F9 never targets the first game as a fallback. Tabs, shortcuts and collection
/// cards have their own focus IDs and must not open a different game's menu.
fn options_card(model: &LibraryModel, focused: Option<Id>) -> Option<AppId> {
    let focused = focused?;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if is_typed_collection(model) {
        return model.typed_members.steam_target(focused, &model.games);
    }
    model.games.iter().find(|item| item.focus_id == focused).map(|item| item.app_id)
}

fn painted_options_card(model: &LibraryModel, focus: &Focus, clip: Rect) -> Option<AppId> {
    let (rect, _) = focus.focused()?;
    rect.intersect(clip).is_positive().then(|| options_card(model, focus.current)).flatten()
}

/// Move only the final focus owner; keep the old relative order of all
/// other painted rows. Registration order remains unchanged.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn paint_focus_last<T>(cells: &mut [T], is_focused: impl FnMut(&T) -> bool) {
    if let Some(index) = cells.iter().position(is_focused) {
        cells[index..].rotate_left(1);
    }
}

/// An input-only registration (including a visible caption) cannot prove the
/// actual cover was submitted inside the gallery painter's body clip.
pub(super) fn cover_was_painted(cover: Rect, body: Rect) -> bool {
    cover.is_finite() && body.is_finite() && cover.intersect(body).is_positive()
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct CurrentGridMenuCard {
    pass: u64,
    card: Gap6PaintedCard,
    complete: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Gap6PaintedCard {
    frame: u64,
    focus: Id,
    app: AppId,
    index: usize,
    rect: Rect,
}

impl Gap6PaintedCard {
    fn current(self, frame: u64, model: &LibraryModel, focus: Option<Id>) -> Option<Self> {
        (self.frame == frame && Some(self.focus) == focus
            && model.games.get(self.index)
                .is_some_and(|item| item.focus_id == self.focus && item.app_id == self.app))
            .then_some(self)
    }

    fn interaction_id(self) -> Id {
        Id::new((self.focus, self.app, self.rect.min.x.to_bits(), self.rect.min.y.to_bits(),
            self.rect.max.x.to_bits(), self.rect.max.y.to_bits()))
    }
}

// A window/frame/tab observation, not a saved selection. Filter and Sort use
// the existing X/Y routes, both of which require a live FilterScope.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Gap6LibraryFooter {
    frame: u64,
    tab: LibraryTab,
    focus: Option<Id>,
    scope: Id,
    pub(super) filter_sort: bool,
    card: Option<Gap6PaintedCard>,
}

impl Gap6LibraryFooter {
    fn from_library(frame: u64, model: &LibraryModel, focus: Option<Id>, card: Option<Gap6PaintedCard>,
        ready: bool) -> Option<Self>
    {
        if !ready || model.search_open || model.loading_library
            || !ordinary_game_gallery(model.active_tab) || model.drilled_collection.is_some()
        {
            return None;
        }
        Some(Self { frame, tab: model.active_tab, focus,
            scope: Id::new((model.active_tab, model.filter_scope, &model.search_query)),
            filter_sort: model.filter_scope.is_some(),
            card: card.and_then(|card| card.current(frame, model, focus)) })
    }

    pub(super) fn options(self) -> Option<AppId> {
        self.card.map(|card| card.app)
    }

    pub(super) fn interaction_id(self, options: bool) -> Id {
        if options {
            self.scope.with(self.card.map(Gap6PaintedCard::interaction_id))
        } else {
            self.scope
        }
    }
}

fn gap6_library_paint_key(ui: &Ui) -> Id {
    Id::unique(("w28-library-painted-card", ui.ctx().viewport_id()))
}

fn current_grid_menu_card(ui: &Ui, model: &LibraryModel, focus: Option<Id>) -> Option<CurrentGridMenuCard> {
    let key = gap6_library_paint_key(ui);
    ui.data(|d| d.get_temp::<CurrentGridMenuCard>(key))
        .filter(|proof| proof.pass == ui.ctx().cumulative_pass_nr() && !ui.ctx().will_discard())
        .filter(|proof| proof.card.current(ui.ctx().cumulative_frame_nr(), model, focus).is_some())
}

fn gap6_library_footer_key(ui: &Ui) -> Id {
    Id::unique(("w195-gap6-grid", ui.ctx().viewport_id()))
}

fn publish_gap6_library_footer(ui: &Ui, keyboard: bool, footer: Option<Gap6LibraryFooter>) {
    let key = gap6_library_footer_key(ui);
    ui.data_mut(|d| match (keyboard, footer) {
        (true, Some(footer)) => {
            d.insert_temp(key, footer);
        }
        _ => d.remove::<Gap6LibraryFooter>(key),
    });
}

pub(super) fn gap6_library_footer(ui: &Ui, tab: LibraryTab, focus: Option<Id>) -> Option<Gap6LibraryFooter> {
    let key = gap6_library_footer_key(ui);
    let stamp = ui.ctx().cumulative_frame_nr();
    ui.data(|d| d.get_temp::<Gap6LibraryFooter>(key))
        .filter(|grid| grid.frame == stamp && grid.tab == tab && grid.focus == focus)
}

fn gap6_keyboard_game_options(footer: Option<Gap6LibraryFooter>, admitted: bool,
    initial_focus: Option<Id>, current_focus: Option<Id>) -> Option<LibraryAction>
{
    if !admitted || initial_focus != current_focus {
        return None;
    }
    footer.and_then(Gap6LibraryFooter::options).map(LibraryAction::GameOptions)
}



/// Current owner/frame presentation mirror and stable cover opener; the
/// actual Ready and shortcut selections belong to the scoped host model.
#[derive(Clone, Copy)]
struct W08View {
    owner: model::SteamId,
    frame: u64,
    tab: LibraryTab,
    ready: bool,
    shortcut_scope: ShortcutScope,
    shortcut_alphabetical: bool,
    shortcut_opener: Option<Id>,
}

#[derive(Default)]
struct W08Touch {
    contact: Option<W08Contact>,
}

struct W08Contact {
    device: egui::TouchDeviceId,
    id: egui::TouchId,
    origin: Pos2,
    last: Pos2,
    scrolling: bool,
}

#[derive(Default)]
struct W08TouchSample {
    delta: f32,
    blocks_tap: bool,
}

impl W08TouchSample {
    fn apply(&self, scroll: &mut Scroller) {
        if self.delta.is_finite() && self.delta != 0.0 {
            scroll.pos = (scroll.pos + self.delta).max(0.0);
            scroll.target = scroll.pos;
        }
    }
}

impl W08Touch {
    /// Keep touch motion local to the scrollable list. A swipe that begins
    /// over a row must not commit a facet or a sort on release.
    fn read(&mut self, ui: &Ui, viewport: Rect) -> W08TouchSample {
        let mut sample = W08TouchSample::default();
        ui.input(|input| {
            for event in &input.events {
                let egui::Event::Touch { device_id, id, phase, pos, .. } = event else { continue };
                match phase {
                    egui::TouchPhase::Start if viewport.contains(*pos) && self.contact.is_none() => {
                        self.contact = Some(W08Contact {
                            device: *device_id, id: *id, origin: *pos, last: *pos, scrolling: false,
                        });
                    }
                    egui::TouchPhase::Move => {
                        if let Some(c) = &mut self.contact && c.device == *device_id && c.id == *id {
                            let offset = *pos - c.origin;
                            if !c.scrolling && offset.y.abs() >= 9.0 && offset.y.abs() >= offset.x.abs() {
                                c.scrolling = true;
                            }
                            if c.scrolling {
                                sample.delta += c.last.y - pos.y;
                                sample.blocks_tap = true;
                            }
                            c.last = *pos;
                        }
                    }
                    egui::TouchPhase::End | egui::TouchPhase::Cancel => {
                        if self.contact.as_ref().is_some_and(|c| c.device == *device_id && c.id == *id) {
                            let c = self.contact.take().unwrap();
                            sample.blocks_tap |= c.scrolling || *phase == egui::TouchPhase::Cancel;
                        }
                    }
                    _ => {}
                }
            }
        });
        sample.blocks_tap |= self.contact.as_ref().is_some_and(|c| c.scrolling);
        sample
    }
}


fn w08_native_path() -> bool {
    cfg!(any(test, all(target_os = "linux", target_arch = "aarch64")))
}

fn w08_view_id() -> Id {
    Id::unique("bp-w08-library-view")
}

fn w08_sync_view(bp: &BigPicture, ui: &Ui, f: &Frame<'_>, model: &LibraryModel) -> Option<W08View> {
    let owner = crate::offline_ui::session_owner(&f.app.state)
        .filter(|owner| bp.is_steam_skin() && !f.app.demo && w08_native_path()
            && model.filter_scope.is_some_and(|scope| scope.owner == *owner));
    let scope_key = w08_view_id().with("scope");
    let Some(owner) = owner else {
        ui.data_mut(|d| { d.remove::<W08View>(w08_view_id()); d.remove::<FilterScope>(scope_key); });
        return None;
    };
    let frame = ui.ctx().cumulative_frame_nr();
    let tab = model.active_tab;
    let previous_scope = ui.data(|d| d.get_temp::<FilterScope>(scope_key));
    let previous = ui.data(|d| d.get_temp::<W08View>(w08_view_id()));
    let mut view = previous.filter(|v| v.owner == owner && previous_scope == model.filter_scope)
        .unwrap_or(W08View { owner, frame, tab, ready: model.ready_only,
            shortcut_scope: model.shortcut_view.scope, shortcut_alphabetical: model.shortcut_view.sort == ShortcutSort::Alphabetical,
            shortcut_opener: None });
    if view.tab != tab || frame.saturating_sub(view.frame) > 1 { view.shortcut_opener = None; }
    view.tab = tab;
    view.frame = frame;
    // Mirror the authoritative session view for this exact paint.
    view.ready = model.ready_only;
    view.shortcut_scope = model.shortcut_view.scope;
    view.shortcut_alphabetical = model.shortcut_view.sort == ShortcutSort::Alphabetical;
    if let Some(scope) = model.filter_scope { ui.data_mut(|d| d.insert_temp(scope_key, scope)); }
    w08_store_view(ui, view);
    Some(view)
}

fn w08_store_view(ui: &Ui, view: W08View) {
    ui.data_mut(|d| d.insert_temp(w08_view_id(), view));
}

fn w08_live_view(ui: &Ui, m: &LibraryModel) -> Option<W08View> {
    ui.data(|d| d.get_temp::<W08View>(w08_view_id()))
        .filter(|view| view.frame == ui.ctx().cumulative_frame_nr() && view.tab == m.active_tab)
        .map(|mut view| {
            if m.filter_scope.is_some_and(|scope| scope.owner == view.owner) {
                view.ready = m.ready_only;
                view.shortcut_scope = m.shortcut_view.scope;
                view.shortcut_alphabetical = m.shortcut_view.sort == ShortcutSort::Alphabetical;
            }
            view
        })
}

fn w08_ready_action(reachable_game: bool, action: crate::builtin::library::MainAction) -> bool {
    reachable_game && action == crate::builtin::library::MainAction::Play
}




fn w08_project_shortcuts(items: &mut Vec<LibraryShortcutItem>, scope: ShortcutScope, alphabetical: bool) {
    // The existing W08 stable-source regression now exercises the actual
    // host projection, never a parallel implementation.
    let sort = if alphabetical { ShortcutSort::Alphabetical } else { ShortcutSort::Library };
    ShortcutView { scope, sort }.project(items);
}

// The host owns selection, focus, and clamping. A native SelectTab edge
// offers only its same-visit scroll position to the next active paint.
#[derive(Clone, Copy)]
struct LibraryTabScrollBookmark {
    offset: f32,
    geometry: [u32; 3],
    sort: LibrarySortMode,
    projection: u64,
}

impl LibraryTabScrollBookmark {
    fn for_view(model: &LibraryModel, view: Rect, scale: f32, offset: f32) -> Option<Self> {
        use std::hash::{Hash, Hasher};
        if model.search_open || !model.search_query.is_empty() || model.active_filter_count != 0
            || model.ready_only || model.drilled_collection.is_some() || model.loading_library
            || model.offline_library_empty || !primitives::rect_is_finite(view)
            || !view.is_positive() || !scale.is_finite() || scale <= 0.0
        {
            return None;
        }
        let mut signature = std::collections::hash_map::DefaultHasher::new();
        match model.active_tab {
            LibraryTab::NonSteam if !model.shortcuts.is_empty()
                && model.shortcut_view.scope == ShortcutScope::All =>
            {
                model.shortcut_view.hash(&mut signature);
                model.shortcut_revision.hash(&mut signature);
                for row in &model.shortcuts {
                    (row.focus_id, row.owner, row.needs_import).hash(&mut signature);
                }
            }
            LibraryTab::Installed | LibraryTab::Soundtracks if !model.games.is_empty() => {
                for card in &model.games {
                    (card.focus_id, card.app_id, card.last_played_unix, card.never_played)
                        .hash(&mut signature);
                }
            }
            _ => return None,
        }
        Some(Self {
            offset,
            geometry: [view.width().to_bits(), view.height().to_bits(), scale.to_bits()],
            sort: model.current_sort(),
            projection: signature.finish(),
        })
    }
}

#[derive(Clone, Copy)]
struct LibraryTabScrollMemory {
    scope: LibraryGridFocusScope,
    bookmarks: [Option<LibraryTabScrollBookmark>; 3],
    pending: Option<(LibraryTab, u64)>,
}

impl LibraryTabScrollMemory {
    fn new(scope: LibraryGridFocusScope) -> Self {
        Self { scope, bookmarks: [None; 3], pending: None }
    }

    fn for_scope(self, scope: LibraryGridFocusScope) -> Self {
        if self.scope == scope { self } else { Self::new(scope) }
    }

    fn slot(tab: LibraryTab) -> Option<usize> {
        match tab {
            LibraryTab::Installed => Some(0),
            LibraryTab::NonSteam => Some(1),
            LibraryTab::Soundtracks => Some(2),
            _ => None,
        }
    }

    fn record(&mut self, model: &LibraryModel, view: Rect, scale: f32, offset: f32,
        next: LibraryTab, frame: u64)
    {
        if model.active_tab == next { return; }
        if let Some(i) = Self::slot(model.active_tab) {
            self.bookmarks[i] = (offset.is_finite() && offset > 0.0)
                .then(|| LibraryTabScrollBookmark::for_view(model, view, scale, offset)).flatten();
        }
        self.pending = Self::slot(next).map(|_| (next, frame));
    }

    fn take(&mut self, model: &LibraryModel, view: Rect, scale: f32, frame: u64,
        has_new_tab_focus: bool)
        -> Option<f32>
    {
        let (next, source_frame) = self.pending?;
        if frame == source_frame && model.active_tab != next {
            return None; // repeated layout of the source tab
        }
        self.pending = None;
        if next != model.active_tab || frame.wrapping_sub(source_frame) > 1 || !has_new_tab_focus {
            return None;
        }
        let saved = self.bookmarks[Self::slot(next)?].take()?;
        let current = LibraryTabScrollBookmark::for_view(model, view, scale, 0.0)?;
        (saved.geometry == current.geometry && saved.sort == current.sort
            && saved.projection == current.projection).then_some(saved.offset)
    }
}

/// Resolve the inline shortcut only for the verified current Library visit.
fn library_filter_hint_family(
    painted_scope: Option<FilterScope>,
    live_scope: Option<FilterScope>,
    preference: ButtonHintMode,
    contextual_keyboard: bool,
    active_family: GlyphFamily,
) -> Option<GlyphFamily> {
    let scope = live_scope.filter(|scope| scope.owner != 0)?;
    if painted_scope != Some(scope) {
        return None;
    }
    match preference {
        ButtonHintMode::Keyboard => Some(GlyphFamily::Keyboard),
        ButtonHintMode::Auto if contextual_keyboard => Some(GlyphFamily::Keyboard),
        ButtonHintMode::Auto | ButtonHintMode::Controller => {
            (active_family != GlyphFamily::Keyboard).then_some(active_family)
        }
    }
}

fn publish_library_filter_hint(
    ui: &Ui,
    model: &LibraryModel,
    live_scope: Option<FilterScope>,
    preference: ButtonHintMode,
    contextual_keyboard: bool,
    active_family: GlyphFamily,
) {
    let family = library_filter_hint_family(
        model.filter_scope, live_scope, preference, contextual_keyboard, active_family,
    );
    // The existing publisher removes its viewport receipt on false/Keyboard.
    // Revoke it even on a repeat paint rather than leave a preceding pass ready.
    gap16_filter::publish_filter_hint(
        ui, model, family == Some(GlyphFamily::Keyboard),
        family.unwrap_or(GlyphFamily::Keyboard),
    );
}

/// Authoritative SteamOS Game Mode Library renderer invoked from `screens::library_tab()`.
/// Returns `(total_content_height, Option<LibraryAction>)`.
pub(crate) fn draw(
    bp: &mut BigPicture,
    ui: &mut Ui,
    f: &mut Frame<'_>,
    top: f32,
    model: &std::sync::Arc<LibraryModel>,
) -> (f32, Option<LibraryAction>) {
    let (paint_key, footer_key) = (gap6_library_paint_key(ui), gap6_library_footer_key(ui));
    // egui can lay out the same frame more than once. Never reuse the result of
    // an earlier pass when this pass does not draw a card at all.
    ui.data_mut(|d| {
        d.remove::<CurrentGridMenuCard>(paint_key);
        d.remove::<Gap6LibraryFooter>(footer_key);
    });
    // Card order, GridAnchor and footer actions all consume the same immutable
    // projection. Aliases never cause a second sort during paint.
    // A disappearing host inventory withdraws the selection before painting.
    let remote_count = super::super::remote_play::remote_play_active_count();
    // screens.rs already owns the one immutable query/sort projection.
    // Retain only the current owner/frame's W08 cover-opener mirror.
    let w08 = w08_sync_view(bp, ui, f, model);
    if model.active_tab == LibraryTab::RemotePlay && remote_count == 0 {
        return (0.0, Some(LibraryAction::SelectTab(LibraryTab::AllGames)));
    }
    let create_program = std::cell::Cell::new(false);
    let hint_preference = f.app.prefs.bigpicture_hints;
    let pad_mode = bp.effective_pad_mode(hint_preference);
    let glyph_family = bp.active_glyph_family(pad_mode);
    let reduced_motion =
        f.app.prefs.bigpicture_instant_menus || paint::is_reduced_motion_ctx(ui.ctx());
    let other_overlay = bp.in_game() || bp.menu.is_some() || bp.quick_access.is_some()
        || bp.game_gear_menu.is_some() || bp.cloud_conflict.is_open()
        || bp.activate_product.is_open() || bp.pin_modal_open() || bp.osk_open()
        || bp.shortcut_picker.is_some() || bp.launch_dialog;
    let covered = other_overlay || bp.library_filter_drawer.is_some()
        || !ui.is_enabled() || ui.opacity() < 0.99;
    let steam_layout = bp.is_steam_skin();
    // Only the live Library may supply the inline hint. Its own drawer can
    // disable the background without invalidating the same visit's paint.
    let live_hint_scope = if steam_layout && !other_overlay && bp.active && !f.app.demo
        && !f.app.exiting && ui.is_visible()
        && bp.page() == super::super::Page::Tab(super::super::Tab::Library)
    {
        super::super::identity::viewer(&f.app.state).map(|owner| FilterScope {
            owner, visit: bp.page_since.to_bits(), epoch: bp.page_focus_epoch,
        })
    } else { None };
    publish_library_filter_hint(
        ui, model, live_hint_scope, hint_preference, bp.gap6_keyboard_hints(hint_preference),
        glyph_family,
    );
    let live_collection_scope = if steam_layout && !covered && bp.active && !f.app.demo
        && ui.is_visible() && ui.ctx().viewport_id() == egui::ViewportId::ROOT
        && bp.page() == super::super::Page::Tab(super::super::Tab::Library)
    {
        super::super::identity::viewer(&f.app.state)
            .filter(|_| f.app.state.launch_epoch != 0)
            .map(|owner| (owner, f.app.state.launch_epoch))
    } else { None };
    let root = model.active_tab == LibraryTab::Collections && model.drilled_collection.is_none();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let hidden_offer = if root && steam_layout && !model.search_open && model.search_query.is_empty()
        && model.filter_scope.is_some_and(|scope| super::super::identity::viewer(&f.app.state) == Some(scope.owner))
    {
        crate::bigpicture::collections::library_hidden_root_offer(bp, f)
    } else { None };
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let returned_hidden = if root && steam_layout && !covered && bp.active
        && ui.ctx().viewport_id() == egui::ViewportId::ROOT
        && !super::super::shortcuts::library_import_transition(ui.ctx())
    {
        crate::bigpicture::collections::restore_library_preview_focus(bp,ui,f)
    } else { None };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let returned_hidden: Option<Id> = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let hidden_id = hidden_root_paint_id();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(target) = returned_hidden
        && (target != hidden_id || hidden_offer.is_none_or(|offer| offer.count.is_none()))
    {
        // No genuine opener is available: return to the real root rail,
        // not an old coordinate below a now shorter collection projection.
        let scroll = bp.scroller("page");
        scroll.cancel_drawer_gesture();
        scroll.pos = 0.0;
        scroll.target = 0.0;
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let hidden_root = hidden_offer.map(|offer| HiddenRootFrame {
        scope: offer.paint_scope(),
        active: returned_hidden.is_none() && live_collection_scope.is_some_and(|(owner,_)| owner==offer.owner)
            && super::super::handoff::focused(ui.ctx()) && !ui.ctx().will_discard()
            && !super::super::shortcuts::library_import_transition(ui.ctx())
            && !f.start && !f.x && !f.y && !f.lb && !f.rb && !f.lt && !f.rt,
        recovering: returned_hidden.is_some(),
        accepted: std::cell::Cell::new(None),
        registered: std::cell::Cell::new(None),
    });
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let hidden_root: Option<HiddenRootFrame> = None;
    let sort_open = bp.library_filter_drawer.as_ref().is_some_and(LibraryFilterDrawerState::is_sort_menu);
    let gallery_contrast = library_interface_contrast(
        steam_layout, covered, model, || bp.settings.ensure_accessibility_loaded().high_contrast,
    );
    // Shared presentation units follow logical size and UI zoom. Covered
    // views keep their normal backdrop; the shell never probes the hardware.
    let available = steam_layout && !other_overlay && !f.app.demo
        && !bp.settings.ensure_accessibility_loaded().high_contrast && !is_high_contrast_ctx(ui.ctx());
    // Read the committed view mode, not the transient value of the zoom slider.
    // Keep the grid choice stable while another UI layer covers the Library.
    let standard_auto = steam_layout && !f.app.demo
        && {
            let access = bp.settings.ensure_accessibility_loaded();
            !access.high_contrast && access.ui_text_scale_pct == 100
        }
        && bp.settings.cached_view_scale_preference(f.app.prefs.bigpicture_scale)
            .is_some_and(|mode| mode.is_auto())
        && !is_high_contrast_ctx(ui.ctx());
    let standard_auto_grid = standard_auto_library_grid(f.view, f.s, standard_auto, model);
    let responsive = super::gap14::reference(f.view, ui.ctx().pixels_per_point(), f.s, available);
    // Prove the Library body belongs to this paint pass, not a game layer,
    // another modal, or a stale root. Its controls may be disabled under the sheet.
    if bp.library_filter_drawer.is_some() && steam_layout && !other_overlay && !f.app.demo
        && ui.ctx().viewport_id() == egui::ViewportId::ROOT
    {
        let actual = bp.settings.ensure_accessibility_loaded().high_contrast;
        let pass = ui.ctx().cumulative_pass_nr();
        ui.data_mut(|d| d.insert_temp(Id::unique("bp-library-dialog-pass"), (pass, actual)));
        if sort_open {
            let frame = ui.ctx().cumulative_frame_nr();
            ui.data_mut(|d| d.insert_temp(Id::unique("bp-f4-host-ui-contrast"), (frame, actual)));
        }
    }
    let strip_unit = responsive.filter(|_| !model.search_open
        && model.search_query.is_empty() && model.drilled_collection.is_none());
    let root_plan = root.then(|| root_collection_plan(ui, bp.in_game(), model));
    let root_collections = root_plan.as_deref().map(|plan| RootCollectionView { model, plan });
    let returned_collection = if returned_hidden.is_none() {
        live_collection_scope.and_then(|(owner, login)| take_nested_collection_return(bp, ui, model, owner, login, root_collections))
    } else { None };
    let top = if let Some(id) = returned_collection {
        bp.focus.pause_frame();
        bp.focus.suppress_drawer_pointer();
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        f.view.top() - bp.scroller("page").pos
    } else if returned_hidden.is_some() {
        f.view.top() - bp.scroller("page").pos
    } else { top };
    // Always use the album's own square shelf; fallback art must identify the same AppId.
    let album = steam_layout && model.active_tab == LibraryTab::Soundtracks && !model.loading_library;
    let shelf_unit = if album {
        // Even a narrow search or high-zoom view needs the same app-only
        // disk lookup; a layout breakpoint is not a reason to switch sources.
        super::gap14::reference(f.view, ui.ctx().pixels_per_point(), f.s, true)
            .or_else(|| primitives::rect_is_finite(f.view).then(|| primitives::sanitize_scale(f.s) / 1.8))
    } else { responsive };
    // Use the same production shelf/portrait source for the four recorded
    // ordinary Recent layouts, but only when normal Odin responsive geometry
    // actually has six columns. Narrow/filtered/other views keep their path.
    let shelf = shelf_unit.filter(|_| album || gap15::candidate(model)
        || (standard_auto_grid.map_or_else(|| compute_library_grid_metrics(f.view, f.s).cols, |m| m.cols) == 6
            && r48_ordinary_recent_candidate(model)))
        .map(|u| gap15::Reference {
        grid: shelf_grid_for_model(f.view, f.s, u, model, standard_auto_grid),
        steam_root: &f.app.local.steam_root, runtime: f.app._rt.handle(),
        installed: {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let rows = if !f.app.local.installations.is_empty() {
                &f.app.local.installations
            } else { &f.app.local.games };
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let rows = &f.app.local.games;
            if f.app.demo { &[] } else { rows.as_slice() }
        },
    });
    let scroll_slot = Id::unique("bp-library-native-tab-scroll");
    let scroll_frame = ui.ctx().cumulative_frame_nr();
    // In the narrow flowing-rail fallback a deep offset would hide the host's
    // selected tab. Preserve its existing top-entry behavior rather than
    // installing an off-screen focus target.
    let tab_rail_pinned = strip_unit.is_some() || shelf.is_some();
    let mut tab_scroll = live_collection_scope.filter(|_| {
        super::super::handoff::focused(ui.ctx())
            && !super::super::shortcuts::library_import_transition(ui.ctx())
    })
        .and_then(|(owner, login)| {
            let parent = model.filter_scope.filter(|scope| scope.owner == owner)?;
            let scope = LibraryGridFocusScope { parent, login };
            Some(ui.data(|d| d.get_temp::<LibraryTabScrollMemory>(scroll_slot))
                .map_or_else(|| LibraryTabScrollMemory::new(scope), |old| old.for_scope(scope)))
        });
    let tab_restored = tab_scroll.as_mut().and_then(|memory| memory.take(
        model, f.view, f.s, scroll_frame, tab_rail_pinned && returned_collection.is_none()
            && returned_hidden.is_none() && bp.focus.current == Some(model.active_tab.id())
            && bp.scroller("page").pos == 0.0,
    ));
    let top = if let Some(offset) = tab_restored {
        let scroll = bp.scroller("page");
        scroll.cancel_drawer_gesture();
        scroll.pos = offset;
        scroll.target = offset;
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        bp.focus.moved = false;
        f.view.top() - offset
    } else { top };
    let options_available = !covered && returned_hidden.is_none()
        && !model.search_open && super::super::handoff::focused(ui.ctx());
    let keyboard_ready = options_available && ui.is_visible() && !chrome::footer_cover_owns_input(bp, ui.ctx());
    let keyboard_options = keyboard_ready && super::super::input::take_footer_key(ui.ctx(), egui::Key::F9);
    let page_options = steam_layout && options_available && f.start;
    let (before_grid, moving_before_grid) = (bp.focus.current, bp.focus.moved);
    if keyboard_options {
        bp.gap6_keyboard_edge();
    }
    let motion = (steam_layout && !covered && returned_hidden.is_none() && !reduced_motion && !model.search_open
        && bp.slide.abs() < 0.001 && super::super::handoff::focused(ui.ctx()))
        .then(|| {
            let scope = Id::new(("mt14-library", f.app.state.steam_id, bp.page_since.to_bits(),
                f.app.demo, &model.search_query));
            let interrupt = bp.focus.moved
                || bp.focus.current.is_some_and(|id| bp.focus.controller_press_on(id))
                || content_transition::pointer_or_key(ui.ctx())
                || f.x || f.y || f.lt || f.rt || f.start || f.stick_scroll.abs() > 0.0;
            (scope, interrupt)
        });
    let caret_scope = (steam_layout && bp.active && !bp.in_game() && bp.library_search_open
        && bp.page() == super::super::Page::Tab(super::super::Tab::Library))
        .then_some(osk::LauncherCaretScope {
            field: osk::LauncherCaretField::Library,
            owner: f.app.state.steam_id,
            login_epoch: f.app.state.launch_epoch,
            visit: bp.page_focus_epoch,
        });
    let (height, action) = draw_inner(
        bp,
        ui,
        LibraryDrawInput {
            view: f.view,
            top,
            scale: f.s,
            now: f.now,
            wall_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_secs()),
            model_source: Some(model),
            root_collections,
            theme: &f.t,
            create_program: Some(&create_program),
            hidden_root: hidden_root.as_ref(),
            shortcut_recent_options: w08.is_some() && steam_layout,
            x: f.x,
            y: f.y,
            lb: f.lb,
            rb: f.rb,
            lt: f.lt,
            rt: f.rt,
            stick_scroll: f.stick_scroll,
            glyph_family,
            reduced_motion,
            gallery_contrast,
            standard_auto_grid,
            strip_unit,
            shelf,
            game_art: (!f.app.demo).then_some((
                &f.app.local.steam_root, f.app._rt.handle(), model::steam_id_to_account(f.app.state.steam_id),
            )),
            family_state: (!covered && !f.app.demo).then_some(&f.app.state),
            remote_active_count: Some(remote_count),
            caret_scope,
            motion,
        },
        model,
    );
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(target) = returned_hidden {
        let mut target = target;
        if target == hidden_id {
            if let Some((rect, clip)) = hidden_root.as_ref().and_then(|root| root.registered.get())
                && bp.focus.exists(hidden_id) && rect.is_positive() && clip.is_positive()
                && rect.height() <= clip.height() && rect.left() >= clip.left() && rect.right() <= clip.right()
            {
                if !clip.contains_rect(rect) {
                    // The same actual opener may move after a root reflow.
                    // Retain the saved offset whenever it is still visible.
                    let scroll = bp.scroller("page");
                    let start = scroll.pos + rect.top() - clip.top();
                    scroll.reveal(start,start+rect.height(),clip.height(),0.0);
                }
            } else {
                target = LibraryTab::Collections.id();
                let scroll = bp.scroller("page");
                scroll.cancel_drawer_gesture();
                scroll.pos = 0.0;
                scroll.target = 0.0;
            }
        }
        crate::bigpicture::collections::finish_library_preview_focus(bp,target);
        ui.ctx().request_repaint();
        return (height,None);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let Some(root) = hidden_root.as_ref()
        && action.is_none() && !ui.ctx().will_discard()
        && root.accepted.get() == Some((ui.ctx().cumulative_frame_nr(),ui.ctx().cumulative_pass_nr()))
        && hidden_offer.is_some_and(|offer| offer.current(bp,f))
        && crate::bigpicture::collections::open_hidden_from_library(bp,ui,f)
    {
        // The actual root button already consumed this input. The host must
        // not dispatch another LibraryAction after the page transition.
        return (height,None);
    }
    if create_program.get() && !covered && steam_layout && model.active_tab == LibraryTab::NonSteam
        && !super::super::shortcuts::library_import_transition(ui.ctx())
    {
        super::super::shortcuts::open_create_program(bp, ui, f);
        return (height, None);
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let menu_card = current_grid_menu_card(ui, model, bp.focus.current);
    let footer = Gap6LibraryFooter::from_library(
        frame, model, bp.focus.current, menu_card.filter(|proof| proof.complete).map(|proof| proof.card),
        steam_layout && keyboard_ready && action.is_none(),
    );
    publish_gap6_library_footer(ui, bp.gap6_keyboard_hints(f.app.prefs.bigpicture_hints), footer);
    // Ordinary keyboard F9 shares the label/touch projection. Physical Start
    // can target a partially shown cover, as before, but never a virtual row
    // or a different focus owner acquired during this paint.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mixed_options = is_typed_collection(model).then(|| {
        // Both the physical/key action and a secondary click consume the one
        // proof made by the actual mixed painter. Never use a registered but
        // clipped, moved or virtual row as an options opener.
        let requested = !moving_before_grid && !bp.focus.moved && before_grid == bp.focus.current
            && (page_options || keyboard_options);
        mixed_collection::painted_options_card(bp, ui, model, requested)
            .or_else(|| (page_options && !bp.focus.moved && !model.typed_members.has_focus(bp.focus.current)).then_some(LibraryAction::LibraryOptions))
    });
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let mixed_options: Option<Option<LibraryAction>> = None;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let root_edit = if model.active_tab==LibraryTab::Collections && model.drilled_collection.is_none() {
        let proof_id=root_edit_proof_id(bp,ui);
        let proof=ui.data(|d|d.get_temp::<RootEditProof>(proof_id));
        proof.and_then(|p| {
            if p.stamp!=(ui.ctx().cumulative_frame_nr(),ui.ctx().cumulative_pass_nr())
                || p.scope.owner!=f.app.state.steam_id || p.login!=f.app.state.launch_epoch
                || ui.ctx().will_discard() || bp.focus.moved {return None;}
            if p.secondary {bp.focus.current=Some(p.focus);bp.focus.by_pointer=true;}
            else if !(page_options||keyboard_options) || moving_before_grid || before_grid!=Some(p.focus) || bp.focus.current!=Some(p.focus) {return None;}
            Some(LibraryAction::EditRootCollection{scope:p.scope,key:p.key,generation:p.generation,login:p.login})
        })
    }else{None};
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let root_edit:Option<LibraryAction>=None;
    let options = if root_edit.is_some() {root_edit} else if let Some(options) = mixed_options {
        options
    } else if page_options && !bp.focus.moved {
        let game = if ordinary_game_gallery(model.active_tab) {
            menu_card.filter(|_| !moving_before_grid && before_grid == bp.focus.current).map(|proof| proof.card.app)
        } else {
            painted_options_card(model, &bp.focus, ui.clip_rect())
        };
        game.map(LibraryAction::GameOptions).or(Some(LibraryAction::LibraryOptions))
    } else if keyboard_options && ordinary_game_gallery(model.active_tab) {
        gap6_keyboard_game_options(footer,
            !moving_before_grid && !bp.focus.moved && !ui.ctx().will_discard(),
            before_grid, bp.focus.current)
    } else if keyboard_options && !bp.focus.moved {
        if model.active_tab == LibraryTab::NonSteam && w08.is_some() {
            Some(LibraryAction::LibraryOptions)
        } else {
            painted_options_card(model, &bp.focus, ui.clip_rect()).map(LibraryAction::GameOptions)
        }
    } else { None };
    let mut action = choose_library_options(model.active_tab, action, options);
    if matches!(&action, Some(LibraryAction::ClearFilters)) {
        // Carry the actual host scope; Non-Steam clears only the committed
        // shortcut scope, never the Steam facets or the shortcut sort.
        action = model.filter_scope.and_then(|scope| {
            let change = if model.active_tab == LibraryTab::NonSteam {
                let expected = model.shortcut_view;
                let next = ShortcutView { scope: ShortcutScope::All, ..expected };
                if next == expected { return None; }
                LibraryAction::SetShortcutView { expected, revision: model.shortcut_revision, next }
            } else {
                LibraryAction::ClearFilters
            };
            Some(LibraryAction::ScopedFilter { scope, collection:model.drilled_collection.as_ref().map(|(key,_)|key.clone()), change: Box::new(change) })
        });
    }
    if let Some(mut view) = w08
        && matches!(&action, Some(LibraryAction::LibraryOptions)) && model.active_tab == LibraryTab::NonSteam
    {
        view.shortcut_opener = bp.focus.current.filter(|id| {
            bp.focus.focused().is_some_and(|(rect, place)| place == Place::Page
                && rect.intersect(f.view).intersect(ui.clip_rect()).is_positive())
                && model.shortcuts.iter().any(|shortcut| shortcut.focus_id == *id && shortcut.owner == view.owner)
        });
        w08_store_view(ui, view);
    }
    if let Some(id) = returned_collection {
        if bp.focus.exists(id) && let Some((rect, Place::Page)) = bp.focus.focused() {
            let clip = f.view.intersect(ui.clip_rect());
            if clip.is_positive() && rect.is_positive()
                && (rect.top() < clip.top() || rect.bottom() > clip.bottom())
            {
                let scroll = bp.scroller("page");
                let start = scroll.pos + rect.top() - clip.top();
                scroll.reveal(start, start + rect.height(), clip.height(), 0.0);
            }
        } else {
            bp.focus.current = None;
        }
        ui.ctx().request_repaint();
        return (height, None); // Retired member input cannot reopen the collection.
    }
    if let Some((owner, login)) = live_collection_scope {
        record_nested_collection_action(bp, ui, model, owner, login, action.as_ref());
    }
    if let Some(mut memory) = tab_scroll {
        if let Some(LibraryAction::SelectTab(next)) = action.as_ref()
            && tab_rail_pinned && !ui.ctx().will_discard()
        {
            let max = (height - f.view.height()).max(0.0);
            let offset = (f.view.top() - top).clamp(0.0, max);
            memory.record(model, f.view, f.s, offset, *next, scroll_frame);
        }
        ui.data_mut(|d| d.insert_temp(scroll_slot, memory));
    }
    (height, action)
}

// A concrete Non-Steam button that already accepted the actual input owns
// this frame. Preserve the existing Start/F9 priority for other navigation.
fn choose_library_options(tab: LibraryTab, action: Option<LibraryAction>,
    options: Option<LibraryAction>) -> Option<LibraryAction>
{
    let native_button = tab == LibraryTab::NonSteam && matches!(action.as_ref(),
        Some(LibraryAction::OpenShortcut { .. } | LibraryAction::StopShortcut { .. }
            | LibraryAction::SetShortcutCover { .. } | LibraryAction::ClearShortcutCover { .. }
            | LibraryAction::OpenImportShortcuts(_) | LibraryAction::LibraryOptions
            | LibraryAction::ClearFilters));
    if native_button { action.or(options) } else { options.or(action) }
}

// Guard activation even if another widget already consumed this frame's smooth delta.
fn library_vertical_wheel_active(i: &egui::InputState) -> bool {
    i.smooth_scroll_delta.y != 0.0
        || i.raw.events.iter().any(|event| matches!(event,
            egui::Event::MouseWheel { delta, phase: egui::TouchPhase::Move, .. }
            if delta.y != 0.0))
}

fn draw_inner(
    bp: &mut BigPicture,
    ui: &mut Ui,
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
    let high_contrast = input.gallery_contrast
        .unwrap_or_else(|| is_high_contrast_ctx(ui.ctx()));
    let scroll_y = (view.top() - top).max(0.0);

    bp.set_header_bg_opacity(DEFAULT_HEADER_BG_OPACITY);

    let counts = LibraryTabCounts {
        remote_play: input.remote_active_count.unwrap_or(model.counts.remote_play),
        ..model.counts
    };
    let visible_tabs = counts.visible_tabs(model.active_tab);
    let active_tab_idx = visible_tabs
        .iter()
        .position(|&t| t == model.active_tab)
        .unwrap_or(0);

    // 2. Page shortcuts. The live host consumes the Y opening frame before grid activation.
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
            action = Some(LibraryAction::OpenSort);
        }
    }

    let shelf = input.layout_shelf(model).map(|scene| scene.grid);
    let measured = shelf.and_then(|g| g.installed_recent_css)
        .filter(|_| input.gallery_contrast == Some(false) && !high_contrast);
    let pinned_unit = input.strip_unit.or(shelf.map(|g| g.u));
    let metrics = if let Some(grid) = input.standard_auto_grid {
        grid
    } else if let Some(g) = shelf {
        LibraryGridMetrics { gutter: g.edge, cols: compute_library_grid_metrics(view,s).cols, gap: g.gap, row_gap: g.row_gap,
            card_w: g.width, card_h: g.height }
    } else if model.active_tab == LibraryTab::NonSteam {
        shortcut_grid_metrics(view, s)
    } else {
        let mut grid = compute_library_grid_metrics(view, s);
        if model.active_tab == LibraryTab::Soundtracks { grid.card_h = grid.card_w; }
        grid
    };
    let cover_left = view.left() + metrics.gutter;
    let cover_width = (view.width() - 2.0 * metrics.gutter).max(1.0);
    let page_gutter = library_page_gutter(view.width(), s);
    let content_left = view.left() + page_gutter;
    let content_w = (view.width() - 2.0 * page_gutter).max(1.0);
    let clip = ui.clip_rect();

    // 3. Top Category Tab Bar flanked by `[LB]` / `[RB]` (`mod 62645`).
    // The measured shelf's first heading and card both start from this flow
    // bottom, regardless of which painter can fit the live category list.
    let css_unit = view.width() / gallery_paint::RECENT_REFERENCE_WIDTH;
    let tab_bar_h = recent_rail_flow_height(css_unit);
    let tab_top = top;
    let tab_bar_full = Rect::from_min_size(pos2(view.left(), tab_top), vec2(view.width(), tab_bar_h));
    let (shown_tabs, body_clip) = super::gap14::strip(tab_bar_full, view, clip, pinned_unit);
    if let Some(unit) = measured {
        let full = ui.ctx().content_rect();
        gallery_paint::paint_recent_backplate(ui.painter(), full, unit, true);
    } else {
        paint_library_backplate(ui.painter(), view, shown_tabs, high_contrast, s);
    }
    if high_contrast && scroll_y > 4.0 * s {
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

    let labels: Vec<_> = visible_tabs.iter()
        .map(|&tab| {
            let label=tab.label().to_uppercase();
            if tab==LibraryTab::GreatOnDeck && model.active_tab==tab{
                if let Some(status)=compatibility_status(model.counts.steamos_coverage){
                    return format!("{label} · {status}");
                }
            }
            label
        })
        .collect();
    let tabs: Vec<_> = visible_tabs.iter().zip(&labels).map(|(&tab, label)| gallery_paint::RailTab {
        category: tab.recent_rail_category(), label,
        count: counts.display_count(tab),
    }).collect();
    let reveal = visible_tabs.iter().position(|tab| bp.focus.current == Some(tab.id()))
        .unwrap_or(active_tab_idx);
    let mut clicked = None;
    let family = input.glyph_family;
    let origin = pos2(view.left(), shown_tabs.top() - RECENT_RAIL_START_CSS * css_unit);
    let rail_motion = input.motion.map(|(scope, _)| scope)
        .filter(|_| ui.is_visible() && !input.reduced_motion);
    gallery_paint::paint_library_rail(
        ui.painter(), origin, css_unit, &tabs, active_tab_idx, reveal, family,
        [SteamGlyph::from_press(Press::Lb, family), SteamGlyph::from_press(Press::Rb, family)],
        rail_motion, high_contrast,
        |idx, rect, rail_clip| {
            let hit = bp.focus.item(ui, visible_tabs[idx].id(), rect, clip.intersect(rail_clip), Place::Page);
            if hit.activated { clicked = Some(idx); }
            if let Some(resp) = hit.response {
                resp.on_hover_cursor(egui::CursorIcon::PointingHand);
            }
            if hit.focused { bp.focus.hide_ring(); }
            hit.focused
        },
    );
    if let Some(clicked_idx) = clicked && let Some(&chosen) = visible_tabs.get(clicked_idx)
        && chosen != model.active_tab
        && action.is_none()
    {
        action = Some(LibraryAction::SelectTab(chosen));
    }

    // Hit registration, cover painting and focus reveals share the exact same body viewport.
    let mut child;
    let ui = if pinned_unit.is_some() {
        child = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()));
        child.set_clip_rect(body_clip);
        &mut child
    } else { ui };
    let clip = ui.clip_rect();
    // Snapshot only this body on the existing SelectTab edge. The outer
    // screens.rs action is still the sole owner of selection and focus.
    let switch = match action.as_ref() {
        Some(LibraryAction::SelectTab(tab)) => visible_tabs.iter().position(|t| t == tab)
            .map(|to| (*tab as u32, content_transition::direction(
                active_tab_idx, to, visible_tabs.len(), input.lb, input.rb))),
        _ => None,
    };
    let body_view = clip.intersect(Rect::from_min_max(
        pos2(view.left(), shown_tabs.bottom()), view.right_bottom()));
    let (transition, block_pointer) = BodyPaint::begin(ui, Id::new("mt14-library"), input.motion.map(|m| m.0), None,
        view, body_view, input.now, model.active_tab as u32, switch,
        input.motion.is_some_and(|m| m.1));
    // Existing Focus retains its controller/semantic path. Only prevent the
    // real pointer from clicking a static rect under previously shifted ink.
    let mut settled_body;
    let ui = if block_pointer {
        settled_body = ui.new_child(egui::UiBuilder::new().max_rect(ui.max_rect()).disabled());
        settled_body.set_clip_rect(clip);
        &mut settled_body
    } else { ui };
    // Standalone drawn fixtures have no retained model; build once for that
    // draw, not once per consumer. Production passes the same view used by Back.
    let standalone_plan;
    let root_collections = if model.active_tab == LibraryTab::Collections && model.drilled_collection.is_none() {
        if let Some(cards) = input.root_collections {
            Some(cards)
        } else {
            standalone_plan = RootCollectionPlan::build(model, root_collection_sort_for_model(ui.ctx(), model));
            Some(RootCollectionView { model, plan: &standalone_plan })
        }
    } else { None };
    let collection_reference = input.strip_unit.filter(|_| root_collections.is_some_and(|cards| cards.plan.supports_responsive));
    let recent_group = show_recent_gallery(model);
    let (before_recent, after_recent) = recent_gallery_padding(view, s, recent_group);
    let y = tab_bar_full.bottom() + 4.0 * s + before_recent;

    // 4. Ultra-thin `.AppGridFilterHeader` hairline separator ONLY (ZERO Aurora 3-button toolbar pills!).
    let filter_header_h = FILTER_HEADER_HEIGHT_PX * s;
    let mut filter_header_rect = Rect::from_min_size(
        pos2(content_left, y),
        vec2(content_w, filter_header_h),
    );
    // Both Valve gallery variants leave this strip clear for an unfiltered,
    // ordinary grid. Keep the space and any non-default status; toggling a facet
    // should not move the cards or silently hide an active filter.
    let sort = model.current_sort();
    let local_filter = if model.active_tab == LibraryTab::NonSteam && model.shortcut_view.scope != ShortcutScope::All {
        Some(model.shortcut_view.scope.label())
    } else if model.active_tab.has_gap16_filter_sheet() && model.ready_only && model.active_filter_count == 1 {
        Some(t!("Ready to play").to_owned())
    } else { None };
    if let Some(label) = local_filter.or_else(|| applied_filter_label(model)) {
        // Only committed, explicit filter state creates a chip. Visiting a
        // drawer, canceling with Esc or browsing Installed is not a change.
        let chip_left = cover_left.clamp(filter_header_rect.left(),
            (filter_header_rect.right() - 1.0).max(filter_header_rect.left()));
        let available = (filter_header_rect.right() - chip_left).max(0.0);
        let ink = SpPalette::HIGH_EMPHASIS;
        let font = w::font(SpTypography::FIELD_LABEL * s);
        let text = library_filter_text(ui.painter(), &label, font, ink, 0.0, available - 16.0*s);
        filter_header_rect.max.y = filter_header_rect.top()
            + filter_header_rect.height().max(text.size().y + 6.0*s);
        let chip = Rect::from_min_size(pos2(chip_left, filter_header_rect.top()),
            vec2((text.size().x + 16.0*s).min(available), filter_header_rect.height()));
        let p = ui.painter().with_clip_rect(clip.intersect(chip));
        p.rect_filled(chip, primitives::corner_radius(4.0*s), SpPalette::GREYNEUTRAL_6);
        p.galley(chip.center()-text.size()/2.0, text, ink);
    } else if model.active_tab == LibraryTab::Soundtracks {
        // No engineering Read-only badge in the native soundtrack gallery.
        // Dated sections still paint on their own shelf, search controls keep
        // their independent header strip. This is not a change of authority.
    } else if shelf.is_some() {
        // The shelf paints the headings belonging to its actual sort order.
    } else if recent_group {
        // Same-machine Steam's recent sort uses a leading group label.
        let entry = gap16_installed_entry(bp, ui, &input, model);
        paint_recent_section_header(ui.painter(), filter_header_rect, high_contrast, s, entry);
    } else if model.active_tab == LibraryTab::NonSteam {
        let order=model.shortcut_view.sort.label();
        let status=if model.shortcut_view.active_count()>0 {format!("{order} · {}",model.shortcut_view.scope.label())} else {order.to_string()};
        filter_header_rect = paint_filter_header(ui.painter(), filter_header_rect, &status, model.shortcut_view.active_count()>0, s);
    } else if let Some(sort) = root_collections.and_then(|cards| cards.plan.sort) {
        if collection_reference.is_none() {
            let mode = sort.label();
            let status = t!("Sorted by {mode}", mode = mode).to_uppercase();
            filter_header_rect = paint_filter_header(ui.painter(), filter_header_rect, &status, false, s);
        }
    } else if collection_reference.is_none() && uses_steam_facets(model.active_tab)
        && (!ordinary_game_gallery(model.active_tab) || model.active_filter_count != 0 || sort != LibrarySortMode::Title) {
        let status_text = format_filter_header_status(sort, model.active_filter_count);
        filter_header_rect = paint_filter_header(ui.painter(), filter_header_rect, &status_text, model.active_filter_count > 0, s);
    }
    let extra_filter_height = filter_header_rect.height() - filter_header_h;
    let mut y = shelf.map_or(filter_header_rect.bottom() + 8.0 * s + after_recent,
        |g| g.top(tab_bar_full.bottom()) + extra_filter_height);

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

    let (next_y,resume_action)=draw_store_os_resume(bp,ui,content_left,y,content_w,clip,&input,model,s,action.is_none());
    y=next_y;
    if action.is_none(){action=resume_action;}

    // 6. Tab-specific content (`RemotePlay` notice, `Collections`, `NonSteam`, or `2:3` game/soundtrack grid).
    if model.active_tab == LibraryTab::RemotePlay
        && let Some(notice) = model.remote_play_notice
        && !notice.trim().is_empty()
    {
        y = paint_remote_play_notice(ui.painter(), content_left, y, content_w, notice, s);
    }

    let (body_bottom, body_action) = match model.active_tab {
        LibraryTab::Collections => {
            if let Some((key, col_name)) = &model.drilled_collection {
                let crumb = collection_back_id(key, library_grid_focus_scope(&input, model));
                let mut back_gate = LibraryCardActivation::begin(bp, ui, &input, model, "collection-back", false);
                let (grid_top, crumb_action) = draw_collection_breadcrumb(
                    bp,
                    ui,
                    content_left,
                    y,
                    content_w,
                    clip,
                    crumb,
                    col_name,
                    &mut back_gate,
                    {
                        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                        { if is_typed_collection(model) { model.typed_members.len() } else { model.games.len() } }
                        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                        { model.games.len() }
                    },
                    s,
                );
                back_gate.finish(ui);
                let (bottom, grid_action) = {
                    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                    {
                        if is_typed_collection(model) {
                            mixed_collection::draw(bp, ui, cover_left, grid_top, cover_width, clip, &input, &metrics, model, s)
                        } else {
                            draw_capsule_grid(bp, ui, cover_left, grid_top, cover_width, clip, &input, &metrics, model, s)
                        }
                    }
                    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
                    { draw_capsule_grid(bp, ui, cover_left, grid_top, cover_width, clip, &input, &metrics, model, s) }
                };
                (bottom, crumb_action.or(grid_action))

            } else {
                let cards = root_collections.expect("collection root has a projection");
                let recovered = if action.is_none() { recover_missing_root_collection(bp, ui, cards) } else { None };
                let source = if collection_reference.is_some() { "responsive-collections" } else { "collections" };
                let mut activation = LibraryCardActivation::begin(bp, ui, &input, model, source, false);
                let result = if let Some(u) = collection_reference {
                    super::gap14::collections(bp, ui, view, super::gap14::collection_body_top(top, tab_bar_h, u),
                        clip, cards, &mut activation, u, s)
                } else {
                    draw_collections_grid(
                        bp,
                        ui,
                        view,
                        content_left,
                        y,
                        content_w,
                        clip,
                        model,
                        cards,
                        &mut activation,
                        input.reduced_motion,
                        s,
                        None,
                    )
                };
                let body = clip.intersect(view);
                let result = if let Some(root) = input.hidden_root {
                    (draw_hidden_root_entry(bp,ui,root,&mut activation,content_left,result.0,content_w,
                        body,s,action.is_none() && result.1.is_none()),result.1)
                } else { result };
                #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
                {
                    let candidate=activation.root_secondary.or(bp.focus.current);
                    let proof=candidate.and_then(|focus|{
                        let scope=model.filter_scope?;
                        let card=cards.iter().find(|card|collection_card_id(&card.key)==focus)?;
                        let CollectionKey::LocalGroup{owner,id}=&card.key else{return None;};
                        if *owner!=scope.owner || !activation.active || !activation.resting || bp.focus.moved
                            || result.1.is_some() || ui.ctx().will_discard(){return None;}
                        let rect=*activation.paint.current.complete.get(&focus)?;
                        if !body.contains_rect(rect) || activation.paint.previous.complete.get(&focus)!=Some(&rect){return None;}
                        let login=input.family_state?.launch_epoch;
                        if login==0{return None;}
                        Some(RootEditProof{scope,key:card.key.clone(),generation:bp.local_groups.group_generation(*owner,*id)?,
                            login,stamp:(ui.ctx().cumulative_frame_nr(),ui.ctx().cumulative_pass_nr()),focus,
                            secondary:activation.root_secondary==Some(focus)})
                    });
                    let proof_id=root_edit_proof_id(bp,ui);
                    ui.data_mut(|d|{let id=proof_id;d.remove::<RootEditProof>(id);
                        if let Some(proof)=proof{d.insert_temp(id,proof);} });
                }
                activation.finish(ui);
                follow_root_collection_order(bp, ui, cards, body);
                if recovered.is_some() && recovered == bp.focus.current
                    && let Some((rect, Place::Page)) = bp.focus.focused()
                    && body.is_positive() && rect.is_positive() && !body.contains_rect(rect)
                {
                    let sc = bp.scroller("page");
                    let start = sc.pos + rect.top() - body.top();
                    sc.reveal(start, start + rect.height(), body.height(), 0.0);
                }
                result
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
            cover_left,
            y,
            cover_width,
            clip,
            &input,
            &metrics,
            model,
            s,
        ),
    };

    if action.is_none() || (model.active_tab == LibraryTab::NonSteam
        && body_action.is_some()
        && matches!(action.as_ref(), Some(LibraryAction::ToggleFilterDrawer | LibraryAction::OpenSort)))
    {
        // An explicit Non-Steam button beats a same-frame fallback X/Y intent.
        // Actual shoulder/tab navigation still owns its own route.
        action = body_action;
    }
    if let Some(transition) = transition {
        transition.finish(ui, action.as_ref().is_some_and(|a| !matches!(a, LibraryAction::SelectTab(_))));
    }

    // The last tile's hit rect ends at the unzoomed art/date. Keep the
    // normal scrolling gutter *below* the zoom envelope, even on a short last row.
    let capsule_grid = match model.active_tab {
        LibraryTab::Collections => model.drilled_collection.is_some(),
        LibraryTab::NonSteam => false,
        _ => true,
    };
    let tail = if capsule_grid && !model.games.is_empty() {
        capsule_scroll_tail(metrics.card_h, recent_date_strip_height(metrics.card_w, metrics.row_gap), s)
    } else { 40.0 * s };
    let total_height = (body_bottom - top + tail).max(view.height());
    (total_height, action)
}

fn capsule_scroll_tail(height: f32, strip: f32, s: f32) -> f32 {
    // Art grows about its center; when focused, the attached date strip drops
    // below the enlarged cover with its separation gap so the bottom row never clips.
    let overhang = (height * 0.5 + strip) * (super::super::ui_motion::CARD_SCALE_FOCUSED - 1.0);
    let date_gap = if strip > 0.0 { 4.5 * s } else { 0.0 };
    40.0 * s + overhang.max(0.0) + date_gap
}

// The Steam category strip stays darker through the tab bar's trailing gutter
// (o-33, o-34, o-36). Its short feather follows the tabs when the page scrolls;
// the underlying gallery color is anchored to the viewport, not the library size.
fn paint_library_backplate(p: &Painter, view: Rect, tabs: Rect, high_contrast: bool, scale: f32) {
    let header_h = chrome::header_height(view, primitives::sanitize_scale(scale));
    super::library_backplate_paint::paint_library_backplate(p, view, tabs, high_contrast, scale, header_h);
}

// ---------- Filter Header & Inline Search ----------

fn compatibility_view(model:&LibraryModel)->bool{
    model.active_tab==LibraryTab::GreatOnDeck
        || (ordinary_game_gallery(model.active_tab)&&model.steamos_filter==SteamOsFilter::Compatible)
}

/// Only the exact incomplete current compatible view offers a continuation.
pub(crate) fn store_os_resume_action(model:&LibraryModel)->Option<(FilterScope,client::StoreOsResumeOffer)>{
    if !compatibility_view(model)||model.counts.steamos_coverage!=client::StoreOsCoverage::Incomplete
        ||model.drilled_collection.is_some(){return None;}
    let scope=model.filter_scope.filter(|s|s.owner!=0)?;
    let offer=model.counts.steamos_resume?;
    offer.valid_at(std::time::Instant::now()).then_some((scope,offer))
}

#[derive(Clone,Copy,PartialEq,Eq)]
struct StoreOsResumePress{
    scope:FilterScope, offer:client::StoreOsResumeOffer, frame:u64, viewport:egui::ViewportId,
}

pub(crate) fn take_store_os_resume_press(ui:&Ui,scope:FilterScope,offer:client::StoreOsResumeOffer)->bool{
    let frame=ui.ctx().cumulative_frame_nr();
    let viewport=ui.ctx().viewport_id();
    let key=Id::unique(("bp-store-os-resume-press",viewport));
    ui.data_mut(|d|{
        let actual=d.get_temp::<StoreOsResumePress>(key);
        d.remove::<StoreOsResumePress>(key);
        actual==Some(StoreOsResumePress{scope,offer,frame,viewport})
    })
}

#[allow(clippy::too_many_arguments)]
fn draw_store_os_resume(bp:&mut BigPicture,ui:&Ui,left:f32,top:f32,width:f32,clip:Rect,
    input:&LibraryDrawInput<'_>,model:&LibraryModel,s:f32,can_activate:bool)->(f32,Option<LibraryAction>){
    let frame=ui.ctx().cumulative_frame_nr();
    let viewport=ui.ctx().viewport_id();
    let key=Id::unique(("bp-store-os-resume-press",viewport));
    ui.data_mut(|d|d.remove::<StoreOsResumePress>(key));
    if !compatibility_view(model)||model.counts.steamos_coverage!=client::StoreOsCoverage::Incomplete
        ||model.drilled_collection.is_some(){return(top,None);}
    let Some((scope,offer))=store_os_resume_action(model) else {
        let h=paint::row_height(40.0,s);
        paint::line(ui.painter(),pos2(left,top+h*0.5),Align2::LEFT_CENTER,
            t!("This compatibility check cannot be resumed."),w::font(SpTypography::FIELD_LABEL*s),
            SpPalette::GREYNEUTRAL_11,width.max(1.0));
        return(top+h+8.0*s,None);
    };
    let label=t!("Resume compatibility check");
    let h=paint::row_height(44.0,s);
    let bw=(paint::text_width(ui.painter(),label,w::font_semibold(15.0*s))+52.0*s).max(168.0*s).min(width);
    let rect=Rect::from_min_size(pos2(left,top),vec2(bw,h));
    let id=Id::unique(("bp-steamos-resume",scope,offer));
    let mut gate=LibraryCardActivation::begin(bp,ui,input,model,"store-os-resume",!can_activate);
    let previous=(bp.focus.current,bp.focus.by_pointer);
    let hit=primitives::sp_button(ui,&mut bp.focus,id,rect,clip,None,label,SpButtonKind::Neutral,None,s);
    let allowed=gate.allow(bp,ui,id,rect,clip,&hit)&&can_activate&&!ui.ctx().will_discard();
    if model.games.is_empty()&&clip.contains_rect(rect)&&gate.active&&can_activate {
        bp.preferred=Some(id);
    }
    if !allowed&&hit.response.as_ref().is_some_and(|r|r.clicked())&&previous.0!=Some(id){
        bp.focus.current=previous.0;bp.focus.by_pointer=previous.1;
        ui.ctx().request_repaint();
    }
    gate.finish(ui);
    ui.ctx().request_repaint_after(offer.remaining(std::time::Instant::now()));
    let action=allowed.then(||{
        ui.data_mut(|d|d.insert_temp(key,StoreOsResumePress{scope,offer,frame,viewport}));
        LibraryAction::ResumeStoreOs{scope,offer}
    });
    (rect.bottom()+16.0*s,action)
}

fn ordinary_game_gallery(tab: LibraryTab) -> bool {
    matches!(tab, LibraryTab::GreatOnDeck | LibraryTab::AllGames | LibraryTab::Installed | LibraryTab::Favorites)
}

fn library_interface_contrast(
    steam_layout: bool, covered: bool, model: &LibraryModel, read: impl FnOnce() -> bool,
) -> Option<bool> {
    (steam_layout && !covered && ordinary_game_gallery(model.active_tab)
        && model.active_filter_count == 0 && !model.search_open && model.search_query.is_empty())
        .then(read)
}

pub(in crate::bigpicture) fn uses_steam_facets(tab: LibraryTab) -> bool {
    tab != LibraryTab::NonSteam
}

fn applied_filter_label(model: &LibraryModel) -> Option<String> {
    if !uses_steam_facets(model.active_tab) || model.active_filter_count == 0 {
        return None;
    }
    if model.active_filter_count == 1 && model.install_scope != InstallScope::All {
        Some(model.install_scope.localized_label().to_owned())
    } else {
        Some(t!("Filters ({n})", n = model.active_filter_count).to_string())
    }
}

fn show_recent_gallery(model: &LibraryModel) -> bool {
    ordinary_game_gallery(model.active_tab) && model.current_sort() == LibrarySortMode::Recent
        && model.active_filter_count == 0 && !model.search_open && model.search_query.is_empty()
}

fn recent_gallery_padding(view: Rect, s: f32, show_group: bool) -> (f32, f32) {
    if !show_group {
        return (0.0, 0.0);
    }
    // At the 1920 reference the recent group title is centered at y230 and
    // the first row starts at y281. Leave the ordinary name/filter state
    // alone, and taper the extra air in a tall-font, short viewport.
    let room = (view.height() / 420.0).clamp(0.0, 1.0) * s;
    (12.0 * room, 6.0 * room)
}

fn gap16_installed_entry(bp: &mut BigPicture, ui: &Ui, input: &LibraryDrawInput<'_>, model: &LibraryModel) -> Option<f32> {
    let u = input.strip_unit?;
    let first = model.games.first().filter(|g| g.app_id != 0 && !g.soundtrack)?;
    let ordinary = model.active_tab == LibraryTab::Installed && show_recent_gallery(model) && !model.loading_library;
    super::home::gap16::installed_entry(Some(u), ui.ctx().content_rect().height(), input.view.top()-input.top,
        ordinary, bp.focus.current == Some(first.focus_id), bp.settings.ensure_accessibility_loaded().ui_text_scale_pct == 100)
}

fn paint_recent_section_header(p: &Painter, rect: Rect, high_contrast: bool, s: f32, entry: Option<f32>) {
    paint_library_section_header(p, rect, t!("Recent"), high_contrast, s, entry);
}

fn paint_library_section_header(p: &Painter, rect: Rect, label: &str, high_contrast: bool, s: f32, entry: Option<f32>) {
    if !primitives::rect_is_finite(rect) {
        return;
    }
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
    let color = SpPalette::GREYNEUTRAL_12;
    let cy = rect.center().y;
    // Shape to the section width rather than cropping a long collection name
    // mid-glyph; the divider starts after the shaped (possibly elided) text.
    let text = paint::line(&p, rect.left_center(), Align2::LEFT_CENTER, label,
        w::font(SpTypography::FIELD_LABEL * s), color, rect.width());
    let start = text.right() + 10.0 * s;
    if start < rect.right() {
        let thickness = entry.map_or(s.max(1.0), |u| 2.0*u);
        if high_contrast {
            p.line_segment([pos2(start, cy), pos2(rect.right(), cy)],
                Stroke::new(thickness, SpPalette::FILTER_LINE));
        } else {
            // Match SteamOS `.AppGridSectionHeader` hairline rule (`recent_rule_mesh`)
            // across all 7 Library tabs for seamless visual consistency.
            let rule = Rect::from_min_max(
                pos2(start, cy - 0.5 * thickness),
                pos2(rect.right(), cy + 0.5 * thickness),
            );
            primitives::sp_horizontal_gradient(
                &p, rule, CornerRadius::ZERO,
                if entry.is_some() { Color32::from_white_alpha(19) }
                else { Color32::from_rgba_unmultiplied(126, 102, 102, 51) }, Color32::TRANSPARENT,
            );
        }
    }
}

/// The actual dated soundtrack heading occupies the complete clipped band.
fn paint_soundtrack_heading(p:&Painter,band:Rect,label:Option<&str>,contrast:bool,s:f32){
    if !band.is_positive() || !primitives::rect_is_finite(band){return;}
    if let Some(label)=label{
        paint_library_section_header(&p.with_clip_rect(p.clip_rect().intersect(band)),band,label,contrast,s,None);
    }
}

fn library_filter_text(p: &Painter, text: &str, font: egui::FontId,
    ink: Color32, tracking: f32, width: f32) -> std::sync::Arc<egui::Galley>
{
    let mut job = LayoutJob::default();
    job.append(text, 0.0, TextFormat {
        font_id: font, extra_letter_spacing: tracking, color: ink, ..Default::default()
    });
    job.wrap.max_width = width.max(1.0);
    p.layout_job(job)
}

fn paint_filter_header(p: &Painter, mut rect: Rect, text: &str, has_filters: bool, s: f32) -> Rect {
    if !primitives::rect_is_finite(rect) || !rect.is_positive() {
        return rect;
    }
    let text_color = if has_filters { SpPalette::BLUE_8 } else { SpPalette::GREYNEUTRAL_11 };
    let galley = library_filter_text(p, text, w::font_bold(SpTypography::FIELD_DESC * s),
        text_color, 0.6 * s, rect.width() - 8.0*s);
    rect.max.y = rect.top() + rect.height().max(galley.size().y + 4.0*s);
    let p = p.with_clip_rect(rect.intersect(p.clip_rect()));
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
    rect
}

/// Keep the established single row where it fits; wrap the controls below
/// the editor on narrow surfaces instead of clipping their hit rectangles.
fn inline_search_rects(band: Rect, minimum_field: f32, maximum_field: f32, gap: f32,
    actions: [Option<f32>; 2]) -> (Rect, [Option<Rect>; 2], f32)
{
    let trailing: f32 = actions.iter().flatten().map(|&width| width + gap).sum();
    let inline = band.width() >= minimum_field + trailing || trailing == 0.0;
    let field_w = (if inline { band.width() - trailing } else { band.width() }).min(maximum_field);
    let field = Rect::from_min_size(band.min, vec2(field_w, band.height()));
    let (mut x, mut y) = if inline { (field.right(), field.top()) }
        else { (band.left(), field.bottom() + gap) };
    let mut bottom = field.bottom();
    let buttons = actions.map(|preferred| preferred.map(|preferred| {
        let w = preferred.min(band.width());
        if x > band.left() && x + gap + w > band.right() {
            x = band.left();
            y += band.height() + gap;
        }
        if x > band.left() { x += gap; }
        let rect = Rect::from_min_size(pos2(x, y), vec2(w, band.height()));
        x = rect.right();
        bottom = bottom.max(rect.bottom());
        rect
    }));
    (field, buttons, bottom)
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
    let band = Rect::from_min_size(pos2(left, top), vec2(width, h));
    let btn_font = w::font_bold(SpTypography::FIELD_LABEL * s);
    let clear_w = show_clear.then(|| {
        let icon = paint::text_width(p, icons::X, w::font(16.0 * s));
        (paint::text_width(p, t!("Clear"), btn_font.clone()) + icon + 36.0 * s).max(88.0 * s)
    });
    let close_w = show_close.then(|| {
        (paint::text_width(p, t!("Close"), btn_font) + 28.0 * s).max(88.0 * s)
    });
    let (field_rect, [clear_rect, close_rect], bottom) = inline_search_rects(
        band, 160.0 * s, SpMetrics::CONTENT_MAX_WIDTH * s, btn_gap, [clear_w, close_w]);
    p.with_clip_rect(clip).rect_filled(
        Rect::from_min_max(band.min, pos2(band.right(), bottom)),
        CornerRadius::ZERO, SpPalette::GREYNEUTRAL_3);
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
    let font = w::font_medium(SpTypography::HEADER_SEARCH * s);
    let field_painter = p.with_clip_rect(clip.intersect(field_rect));
    if model.search_open && bp.library_search_open
        && bp.library_query == model.search_query
        && inner.width() >= 4.0 && inner.height() >= 4.0
        && let Some(scope) = input.caret_scope
        && let Some(at) = bp.osk.launcher_caret_release(
            ui, scope, &model.search_query, inner.intersect(field_painter.clip_rect()), s, input.now,
        )
    {
        let caret = osk::library_launcher_caret_at(
            &field_painter, inner, &model.search_query, font.clone(), input.theme.text, bp.osk.caret, at,
        );
        bp.osk.apply_launcher_caret(ui.ctx(), caret);
    }
    osk::paint_single_line_field(
        &field_painter,
        inner,
        &model.search_query,
        t!("Filter your library…"),
        font,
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

    if let Some(clear_rect) = clear_rect {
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
    }

    if let Some(close_rect) = close_rect {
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

    (bottom + 14.0 * s, action)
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


// Focus deliberately registers virtual items for navigation. Only this local
// presentation receipt can turn an A/Enter or a genuine pointer click into a
// Library action. Never queue an intent to replay when the card is revealed.
#[derive(Clone, Default)]
struct CardPaintFrame {
    epoch: Option<(u64, Id)>,
    complete: std::collections::HashMap<Id, Rect>,
    empty_clear: Option<EmptyClearSelection>,
}

// Stable logical focus IDs do not certify a changed filter. The exact
// committed selection can change while the empty label and rectangle stay.
#[derive(Clone, Debug, PartialEq, Eq)]
enum EmptyClearSelection {
    Steam(FilterDraft),
    Shortcut(ShortcutView, u64),
}

impl EmptyClearSelection {
    fn from_model(model: &LibraryModel) -> Option<Self> {
        model.filter_scope.filter(|scope| scope.owner != 0)?;
        if loading_local_collection(model) { return None; }
        if model.active_tab == LibraryTab::NonSteam {
            (model.shortcut_view.active_count() > 0)
                .then_some(Self::Shortcut(model.shortcut_view, model.shortcut_revision))
        } else {
            (model.active_filter_count > 0).then(|| Self::Steam(FilterDraft::from_model(model)))
        }
    }
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(Clone)]
struct RootEditProof { scope:FilterScope, key:CollectionKey, generation:u64, login:u64,
    stamp:(u64,u64), focus:Id, secondary:bool }
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn root_edit_proof_id(bp:&BigPicture,ui:&Ui)->Id {
    Id::unique(("root-local-collection-edit",bp.in_game(),ui.ctx().viewport_id()))
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn take_root_edit_receipt(bp:&BigPicture,ui:&Ui,scope:FilterScope,key:&CollectionKey,generation:u64,login:u64)->bool {
    let id=root_edit_proof_id(bp,ui);
    let stamp=(ui.ctx().cumulative_frame_nr(),ui.ctx().cumulative_pass_nr());
    if ui.ctx().will_discard(){return false;}
    let proof=ui.data_mut(|d|{let p=d.get_temp::<RootEditProof>(id);d.remove::<RootEditProof>(id);p});
    proof.is_some_and(|p|p.scope==scope && &p.key==key && p.generation==generation && p.login==login
        && p.stamp==stamp && Some(p.focus)==bp.focus.current)
}

#[derive(Clone, Default)]
struct CardPaintHistory {
    previous: CardPaintFrame,
    current: CardPaintFrame,
    pointer: Option<(Id, Rect)>,
    consumed: Option<u64>,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    root_contact:Option<(Id,Rect,crate::bigpicture::RecordingContactDown)>,
}

impl CardPaintHistory {
    fn begin(&mut self, frame: u64, scope: Id) {
        let epoch = Some((frame, scope));
        if self.current.epoch == epoch {
            // Multiple layout passes are still only one presentation frame.
            self.current.complete.clear();
            self.current.empty_clear = None;
            return;
        }
        if self.current.epoch == frame.checked_sub(1).map(|before| (before, scope)) {
            self.previous = std::mem::take(&mut self.current);
        } else {
            self.previous = CardPaintFrame::default();
            self.pointer = None;
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            {self.root_contact=None;}
        }
        self.current = CardPaintFrame { epoch, ..Default::default() };
    }

    fn visible(&mut self, key: Id, rect: Rect, fully_settled: bool) -> bool {
        if !fully_settled {
            if self.pointer.is_some_and(|(id, _)| id == key) {
                self.pointer = None;
            }
            return false;
        }
        self.current.complete.insert(key, rect);
        self.previous.complete.get(&key) == Some(&rect)
    }
}

/// Shared by ordinary Library cards and both root collection painters.
pub(super) struct LibraryCardActivation {
    key: Id,
    frame: u64,
    owner: Option<u64>,
    active: bool,
    manual: bool,
    paging: bool,
    resting: bool,
    press: Option<Pos2>,
    release: Option<Pos2>,
    down: bool,
    pointer_busy: bool,
    paint: CardPaintHistory,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    root_edit:bool,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    root_secondary:Option<Id>,
}

impl LibraryCardActivation {
    fn begin(
        bp: &mut BigPicture, ui: &Ui, input: &LibraryDrawInput<'_>,
        model: &LibraryModel, source: &'static str, paging: bool,
    ) -> Self {
        // The breadcrumb and the grid both paint every frame. Their receipts
        // cannot share a history or they would evict each other before input.
        let slot = match source {
            "store-os-resume" => "bp-store-os-resume-input",
            "collection-back" => "bp-library-collection-back-input",
            _ => "bp-library-card-input",
        };
        let key = Id::unique((slot, bp.in_game(), ui.ctx().viewport_id()));
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let local_revision = if model.active_tab==LibraryTab::Collections {bp.local_groups.revision()}else{0};
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        let local_revision = 0u64;
        let scope = Id::new((
            source, model.filter_scope, bp.page_since.to_bits(), bp.page_focus_epoch,
            (model.active_tab, input.shelf.is_some()), model.drilled_collection.as_ref().map(|(key, _)| key),
            (&model.search_query, model.search_open),
            (model.shortcut_revision, (source == "non-steam").then_some(model.shortcut_view), local_revision),
            model.import_scope.map(|scope| (scope.parent, scope.login, scope.viewport)),
            input.family_state.map(|state| state.launch_epoch),
            input.hidden_root.map(|root| root.scope),
        ));
        let frame = ui.ctx().cumulative_frame_nr();
        let mut history = ui.data(|d| d.get_temp::<CardPaintHistory>(key)).unwrap_or_default();
        history.begin(frame, scope);

        let (press, release, down, pointer_busy, wheel, ambiguous) = ui.input(|i| {
            let (mut press, mut release) = (None, None);
            let mut ambiguous = false;
            for event in &i.raw.events {
                if let egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } = event {
                    if *pressed {
                        ambiguous |= press.replace(*pos).is_some() || release.is_some();
                    } else {
                        ambiguous |= release.replace(*pos).is_some();
                    }
                }
            }
            let down = i.pointer.primary_down();
            let busy = down || i.pointer.primary_pressed() || i.pointer.primary_released()
                || press.is_some() || release.is_some();
            let wheel = library_vertical_wheel_active(i);
            if ambiguous {
                (None, None, down, busy, wheel, true)
            } else {
                (press, release, down, busy, wheel, false)
            }
        });
        let manual = input.stick_scroll != 0.0 || (wheel && ui.rect_contains_pointer(input.view));
        let scrolling = {
            let sc = bp.scroller("page");
            (sc.pos - sc.target).abs()
        };
        let active = ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
            && super::super::handoff::focused(ui.ctx()) && bp.library_filter_drawer.is_none();
        let resting = scrolling < 0.5 && !manual && !paging;
        if !active || !resting || ambiguous || press.is_some() {
            history.pointer = None;
        }
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if !active || !resting || ambiguous {history.root_contact=None;}
        Self { key, frame, owner: model.filter_scope.map(|scope| scope.owner), active, manual,
            paging, resting, press, release, down, pointer_busy, paint: history,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            root_edit:matches!(source,"collections"|"responsive-collections"),
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            root_secondary:None,
        }
    }

    pub(super) fn accepts_owner(&self, owner: u64) -> bool {
        self.owner.unwrap_or(0) == owner
    }

    pub(super) fn allow(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id,
        rect: Rect, clip: Rect, hit: &Hit) -> bool
    {
        let visible = rect.intersect(clip);
        let full = primitives::rect_is_finite(rect)
            && rect.is_positive()
            && visible.is_positive()
            && if rect.width() <= clip.width() && rect.height() <= clip.height() {
                clip.contains_rect(rect)
            } else {
                let x_ok = if rect.width() <= clip.width() {
                    rect.left() >= clip.left() && rect.right() <= clip.right()
                } else {
                    visible.width() >= (clip.width() - 0.5).max(1.0)
                };
                let y_ok = if rect.height() <= clip.height() {
                    rect.top() >= clip.top() && rect.bottom() <= clip.bottom()
                } else {
                    visible.height() >= (clip.height() - 0.5).max(1.0)
                };
                x_ok && y_ok
            };
        let ready = self.paint.visible(id, rect, self.active && self.resting && full);
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        if self.root_edit {
            let prior=self.paint.root_contact.filter(|(old,shown,_)|*old==id && *shown==rect);
            let start=ui.input(|i|i.raw.events.iter().any(|event|match event {
                egui::Event::PointerButton{pos,button:egui::PointerButton::Secondary,pressed:true,..}
                | egui::Event::Touch{pos,phase:egui::TouchPhase::Start,..}=>rect.contains(*pos),
                _=>false,
            }));
            if ready && clip.contains_rect(rect) && (prior.is_some()||start) {
                let (down,released)=ui.input(|i|crate::bigpicture::collections::membership_menu_contact(&i.raw.events,rect,prior.map(|(_,_,d)|d)));
                self.paint.root_contact=down.map(|d|(id,rect,d));
                if hit.response.as_ref().is_some_and(|r|r.enabled()&&r.secondary_clicked()) && (released||down.is_some()){
                    self.root_secondary=Some(id);
                    self.paint.root_contact=None;
                    return false;
                }
            } else if self.paint.root_contact.is_some_and(|(old,_,_)|old==id) {
                self.paint.root_contact=None;
            }
        }

        if ready && self.press.is_some_and(|p| visible.contains(p))
            && hit.response.as_ref().is_some_and(|r| r.enabled())
        {
            self.paint.pointer = Some((id, rect));
        }
        if !hit.activated {
            return false;
        }
        let clicked = hit.response.as_ref().is_some_and(|r| r.clicked());
        let pointer = self.release.is_some_and(|p| visible.contains(p))
            && self.paint.pointer == Some((id, rect))
            && hit.response.as_ref().is_some_and(|r| r.clicked_by(egui::PointerButton::Primary));
        let controller = !clicked && !self.pointer_busy && hit.focused;
        if ready && (pointer || controller) && self.paint.consumed != Some(self.frame) {
            self.paint.consumed = Some(self.frame);
            self.paint.pointer = None;
            return true;
        }

        // First A on a hidden card only reveals it using this body's actual
        // clip (including its pinned strip). Manual input and RT/LT still own
        // scrolling. A release never causes a reveal or invokes the old row.
        if self.active && !clicked && hit.focused && !full && !self.paging {
            if !self.manual && !self.pointer_busy && clip.is_positive() && rect.is_positive()
                && primitives::rect_is_finite(rect)
            {
                let sc = bp.scroller("page");
                let y = rect.top() - clip.top() + sc.pos;
                sc.reveal(y, y + rect.height(), clip.height(), 1.0);
                ui.ctx().request_repaint();
            }
            bp.focus.moved = false;
        } else if self.active && full && !ready && !self.manual {
            // An input on the first settled frame was consumed. Show the next
            // stable frame without replaying that input.
            ui.ctx().request_repaint();
        }
        false
    }

    fn allow_empty_clear(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id,
        rect: Rect, clip: Rect, hit: &Hit, selection: EmptyClearSelection) -> bool
    {
        let same = self.paint.previous.empty_clear.as_ref() == Some(&selection);
        let discard = ui.ctx().will_discard();
        if !same || discard {
            // Retire the old paint/press even when the new filter has exactly
            // the same count and rectangle. Do not carry its pointer capture.
            self.paint.previous.complete.remove(&id);
            if self.paint.pointer.is_some_and(|(old, _)| old == id) {
                self.paint.pointer = None;
            }
        }
        if discard {
            self.paint.current.complete.remove(&id);
            self.paint.current.empty_clear = None;
            return false;
        }
        self.paint.current.empty_clear = Some(selection);
        self.allow(bp, ui, id, rect, clip, hit) && same
    }

    fn finish(mut self, ui: &Ui) {
        if self.release.is_some() || !self.down
            || self.paint.pointer.is_some_and(|(id, rect)| self.paint.current.complete.get(&id) != Some(&rect))
        {
            self.paint.pointer = None;
        }
        ui.data_mut(|d| d.insert_temp(self.key, self.paint));
    }
}

// ---------- Two-Pass 2:3 Game & Soundtrack Cover Grid ----------

fn trigger_page_target(
    bp: &BigPicture,
    input: &LibraryDrawInput<'_>,
    search_open: bool,
    cols: usize,
    stride: f32,
    ids: &[Id],
    lookup: impl FnOnce(Id) -> Option<usize>,
) -> Option<Id> {
    if search_open || input.lt == input.rt || ids.is_empty() || cols == 0 || stride <= 0.0 {
        return None;
    }
    let rows = ((input.view.height() / stride).floor() as usize).max(1);
    let index = bp.focus.current.and_then(lookup);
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LibraryGridFocusScope {
    parent: FilterScope,
    login: u64,
}

fn collection_back_id(key: &CollectionKey, scope: Option<LibraryGridFocusScope>) -> Id {
    Id::unique(("bp-steam-lib-collection-back", key, scope.map(|s| (s.parent, s.login))))
}

fn library_grid_focus_scope(input: &LibraryDrawInput<'_>, model: &LibraryModel) -> Option<LibraryGridFocusScope> {
    let parent = model.filter_scope?;
    let state = input.family_state?;
    (state.launch_epoch != 0 && super::super::identity::viewer(state) == Some(parent.owner))
        .then_some(LibraryGridFocusScope { parent, login: state.launch_epoch })
}

#[derive(Clone)]
struct LibraryGridFocusObservation {
    scope: Option<LibraryGridFocusScope>,
    tab: LibraryTab,
    collection: Option<CollectionKey>,
    focused: Option<(Id, f32)>,
    // The last presented tile and its actual body clip, not the outer page
    // viewport. A resize can clip the same row without changing its ordinal.
    geometry: Option<(Rect, Rect)>,
    anchor: Option<super::super::screens::library_search::GridAnchor<Id>>,
    revealing: Option<Id>,
    opened_detail: bool,
    // A manual scroll can keep animating after its last wheel/stick event.
    manual_owner: Option<Id>,
    // A real empty frame may own focus without erasing the last exact card.
    empty: bool,
}

impl LibraryGridFocusObservation {
    fn matches(
        &self,
        scope: Option<LibraryGridFocusScope>,
        tab: LibraryTab,
        collection: Option<&CollectionKey>,
    ) -> bool {
        self.scope == scope && self.tab == tab && self.collection.as_ref() == collection
    }

    /// The host opens the exact painted detail and restores its remembered grid
    /// ID on a direct Back. Each navigation advances the page epoch once.
    /// Do not accept a stale anchor on a fresh visit, account, or collection.
    fn is_detail_return(
        &self,
        scope: Option<LibraryGridFocusScope>,
        tab: LibraryTab,
        collection: Option<&CollectionKey>,
        current: Option<Id>,
    ) -> bool {
        let (Some(from), Some(to), Some((opener, _))) = (self.scope, scope, self.focused) else {
            return false;
        };
        self.opened_detail && self.tab == tab && self.collection.as_ref() == collection
            && from.login == to.login && from.parent.owner == to.parent.owner
            && from.parent.epoch.wrapping_add(2) == to.parent.epoch
            && current == Some(opener)
    }

    fn after_empty(&self, current: Option<Id>, by_pointer: bool) -> Option<Id> {
        let id = self.focused?.0;
        let empty_control = current == Some(Id::unique("bp-steam-lib-empty-clear-filters"))
            || self.collection.as_ref().is_some_and(|key| current == Some(collection_back_id(key, self.scope)));
        // Do not replace a tab, a search control, or a new card that the
        // user actually picked. An empty view has no neighboring item.
        (self.empty && self.scope.is_some()
            && (empty_control || (!by_pointer && current.is_none_or(|current| current == id))))
            .then_some(id)
    }
}

fn loading_local_collection(model: &LibraryModel) -> bool {
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    {
        model.loading_library && !model.offline_library_empty && model.active_tab==LibraryTab::Collections
            && matches!(model.drilled_collection.as_ref(), Some((CollectionKey::LocalGroup {..}, _)))
    }
    #[cfg(not(any(test, all(target_os = "linux", target_arch = "aarch64"))))]
    {
        // Ordinary desktop has no LocalGroup source or identity to retain.
        let _ = model;
        false
    }
}

// A verified surviving LocalGroup can have a temporarily unavailable current
// catalog. Preserve only the old identity position, not any row or action.
fn retain_loading_local_identity(model: &LibraryModel, scope: Option<LibraryGridFocusScope>,
    old: &LibraryGridFocusObservation, current: Option<Id>) -> bool {
    let Some((key,_))=model.drilled_collection.as_ref() else { return false; };
    loading_local_collection(model)
        && scope.is_some_and(|s|s.parent.owner==key.owner() && s.login!=0)
        && (old.matches(scope,model.active_tab,Some(key))
            || old.is_detail_return(scope,model.active_tab,Some(key),current))
}

/// Preserve a real, scoped row across an empty projection. Transfer its
/// outstanding input only on the boundary, never on later empty frames:
/// Clear and Back must accept a fresh press once their paint is settled.
fn observe_empty_grid(
    bp: &mut BigPicture, ui: &Ui, model: &LibraryModel, scope: Option<LibraryGridFocusScope>,
    observation_key: Id, old: Option<LibraryGridFocusObservation>,
) {
    let Some(mut old) = old.filter(|old| scope.is_some() && old.focused.is_some()
        && !model.offline_library_empty
        && (!model.loading_library || retain_loading_local_identity(model,scope,old,bp.focus.current))) else {
        ui.data_mut(|d| d.remove::<LibraryGridFocusObservation>(observation_key));
        return;
    };
    if !old.empty && old.focused.map(|(id, _)| id) == bp.focus.current {
        let next = EmptyClearSelection::from_model(model).map(|_| Id::unique("bp-steam-lib-empty-clear-filters"))
            .or_else(|| old.collection.as_ref().map(|key| collection_back_id(key, scope)));
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        if let Some(id) = next {
            bp.focus.redirect_direction(id);
            ui.ctx().request_repaint();
        }
    }
    old.scope = scope;
    old.empty = true;
    old.geometry = None;
    old.opened_detail = false;
    old.revealing = None;
    old.manual_owner = None;
    ui.data_mut(|d| d.insert_temp(observation_key, old));
}

fn quiet_grid_refill(bp: &BigPicture, ui: &Ui, input: &LibraryDrawInput<'_>) -> bool {
    !bp.focus.moved && !ui.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released())
        && !input.x && !input.y && !input.lb && !input.rb && !input.lt && !input.rt
}

fn grid_focus_interactive(ui: &Ui, model: &LibraryModel, clip: Rect) -> bool {
    ui.is_enabled() && ui.is_visible() && ui.opacity() >= 0.99
        && super::super::handoff::focused(ui.ctx()) && !ui.ctx().will_discard()
        && !model.search_open && clip.is_positive()
}

pub(crate) fn forget_grid_focus(ui: &Ui, in_game: bool) {
    let key = Id::unique(("bp-steam-library-repacked-focus", in_game));
    ui.ctx().data_mut(|d| d.remove::<LibraryGridFocusObservation>(key));
}

/// A facet/catalog repack can retain an AppId but move it out of the view.
/// Keep that focus and reveal it, rather than opening a virtual-only item.
/// Manual scrolling is passive until the user confirms its now-hidden selection.
#[allow(clippy::too_many_arguments)]
fn recover_repacked_game_focus(
    bp: &mut BigPicture, ui: &Ui, previous: Option<&LibraryGridFocusObservation>,
    focus: Option<(Id, usize)>, card: impl Fn(usize) -> Rect, grid_top: f32,
    interact: Rect, manual_scroll: bool, paging: bool, relocated_on_return: bool,
) -> (Option<Id>, Option<Id>) {
    // A wheel/stick scroll keeps priority through its animation and does not
    // inherit ownership from a different focus selected in this frame.
    let manual_owner = focus.map(|(id, _)| id).filter(|&id|
        !paging && (manual_scroll || previous.is_some_and(|p| p.manual_owner == Some(id))));
    let revealing = focus.and_then(|(id, index)| {
        let rect = card(index);
        let outside = !rect.intersect(interact).is_positive()
            || (rect.height() <= interact.height()
                && (rect.top() < interact.top() || rect.bottom() > interact.bottom()));
        let relocated = previous.and_then(|p| p.focused).is_some_and(|(old_id, old_y)|
            old_id == id && (old_y - (rect.top() - grid_top)).abs() > 0.5);
        // A previously whole tile may lose its lower edge when the body
        // shrinks, or grow in place at a different zoom. Its row offset can
        // remain bit-for-bit identical (especially on a short final row).
        // Do not infer a resize from scrolling the tile alone, and never
        // wrest control from a deliberate manual scroll of this owner.
        let reflowed = manual_owner != Some(id) && previous.is_some_and(|p| {
            p.focused.is_some_and(|(old_id, _)| old_id == id)
                && p.geometry.is_some_and(|(old_rect, old_clip)| {
                    old_clip.contains_rect(old_rect)
                        && ((old_rect.height() - rect.height()).abs() > 0.5
                            || (old_clip.top() - interact.top()).abs() > 0.5
                            || (old_clip.bottom() - interact.bottom()).abs() > 0.5)
                })
        });
        let manual_confirm = manual_owner == Some(id) && bp.focus.controller_press_on(id);
        if !outside || (!manual_confirm && !relocated_on_return && !relocated && !reflowed
            && !previous.is_some_and(|p| p.revealing == Some(id))) {
            return None;
        }
        if !manual_scroll && !paging {
            let sc = bp.scroller("page");
            let y = rect.top() - interact.top() + sc.pos;
            sc.reveal(y, y + rect.height(), interact.height(), interact.height() * 0.2);
            if (sc.target - sc.pos).abs() >= 0.5 { ui.ctx().request_repaint(); }
        }
        // A is still consumed by Focus::item itself; this newly revealed card
        // needs its own later edge on a fully presented, settled target.
        Some(id)
    });
    (revealing, manual_owner)
}

// Isolated legacy-skin fixture only; excluded from ordinary and compact Steam dialogs.
const MAX_LEGACY_SORT_POSTERS: usize = 16;

struct LegacySortArt {
    remaining: usize,
    spread: f32,
}

impl LegacySortArt {
    fn new(open: bool, may_soften: bool, s: f32) -> Self {
        let remaining = if open && may_soften { MAX_LEGACY_SORT_POSTERS } else { 0 };
        Self { remaining, spread: 5.0 * primitives::sanitize_scale(s) }
    }

    fn for_card(&mut self, art: Rect, clip: Rect) -> f32 {
        if self.remaining == 0 || !art.intersect(clip).is_positive() {
            return 0.0;
        }
        self.remaining -= 1;
        self.spread
    }
}

// One plan per viewport and Library body. It owns only positions and focus
// identities, never a strong reference to an old account/catalog projection.
#[derive(PartialEq)]
struct LibraryGridStamp {
    metrics: LibraryGridMetrics,
    view: Rect,
    scale: u32,
    pixels: u32,
    shelf: Option<[u32; 9]>,
    contrast: Option<bool>,
    language: &'static str,
    // Only dated shelf packing depends on the local calendar.
    calendar: Option<(RecentCalendarDay, i64)>,
    tz: Option<std::ffi::OsString>,
    host_zone: Option<String>,
}

fn shelf_geometry(g: gap15::Gallery) -> [u32; 9] {
    [
        g.u.to_bits(), u32::from(g.album), g.edge.to_bits(), g.gap.to_bits(),
        g.width.to_bits(), g.height.to_bits(), g.row_gap.to_bits(),
        u32::from(g.installed_recent_css.is_some()),
        g.installed_recent_css.unwrap_or_default().to_bits(),
    ]
}

struct LibraryGridPlan {
    ids: Vec<Id>,
    app_ids: Vec<AppId>,
    shelf_dates: Option<Vec<(Option<u64>, bool)>>,
    index: std::collections::HashMap<Id, usize>,
    shelves: Option<gap15::ShelfRows>,
    rows: Vec<(usize, f32)>,
    future_at: Option<u64>,
}

impl LibraryGridPlan {
    fn build(
        model: &LibraryModel, cols: usize, stride: f32, shelf: Option<gap15::Gallery>,
        shelf_recent: bool, today: Option<RecentCalendarDay>, now: Option<u64>,
    ) -> Self {
        let ids: Vec<_> = model.games.iter().map(|game| game.focus_id).collect();
        let mut index = std::collections::HashMap::with_capacity(ids.len());
        for (i, &id) in ids.iter().enumerate() {
            // Match the first `position` if a producer ever presents duplicate IDs.
            index.entry(id).or_insert(i);
        }
        let mut future_at = None;
        let shelves = shelf.map(|grid| {
            let day = today.map(|d| (d.year, d.month));
            // An absent or future time is not evidence that a title was never played.
            let all_undated_never = shelf_recent && model.games.iter()
                .filter(|item| recent_card_timestamp(item.last_played_unix, now).is_none())
                .all(|item| item.never_played);
            let undated = if all_undated_never { gap15::Section::Never } else { gap15::Section::Unknown };
            let keys = model.games.iter().map(|item| {
                if !shelf_recent { return gap15::Section::Flat; }
                let raw = item.last_played_unix;
                if let Some((next, _)) = raw.zip(now).filter(|(stamp, limit)| stamp > limit) {
                    future_at = Some(future_at.map_or(next, |old: u64| old.min(next)));
                }
                let date = recent_card_timestamp(raw, now).and_then(local_recent_day)
                    .map(|d| (d.year, d.month));
                let fallback = if raw.is_some() { gap15::Section::Unknown } else { undated };
                gap15::dated_bucket(date, day, fallback)
            });
            gap15::ShelfRows::pack(grid, cols, keys)
        });
        let rows = if let Some(packed) = &shelves {
            packed.cells().iter().enumerate().filter_map(|(i, cell)|
                (cell.col == 0).then_some((i, cell.y))).collect()
        } else {
            (0..ids.len()).step_by(cols).enumerate().map(|(row, i)| (i, row as f32 * stride)).collect()
        };
        let app_ids = model.games.iter().map(|game| game.app_id).collect();
        let shelf_dates = shelf_recent.then(|| model.games.iter()
            .map(|game| (game.last_played_unix, game.never_played)).collect());
        Self { ids, app_ids, shelf_dates, index, shelves, rows, future_at }
    }

    /// Compare the ordered geometry inputs, not display titles, sort metrics
    /// that did not change the order, or a hash of the old provider snapshot.
    fn has_same_rows(&self, games: &[LibraryCapsuleItem], shelf_recent: bool) -> bool {
        self.ids.len() == games.len()
            && self.shelf_dates.is_some() == shelf_recent
            && games.iter().enumerate().all(|(i, game)| {
                self.ids[i] == game.focus_id && self.app_ids[i] == game.app_id
                    && self.shelf_dates.as_ref().is_none_or(|dates|
                        dates[i] == (game.last_played_unix, game.never_played))
            })
    }

    fn index_of(&self, id: Id) -> Option<usize> { self.index.get(&id).copied() }

    /// Resolve a controller-owned return only after the old view and focus have
    /// been checked. An empty projection cannot supply an ordinal or neighbor:
    /// use the anchor from the last nonempty frame if the original ID is gone.
    fn resume_after_empty(
        &self, old: &LibraryGridFocusObservation, current: Option<Id>, by_pointer: bool,
    ) -> Option<(Id, usize)> {
        let original = old.after_empty(current, by_pointer)?;
        if let Some(index) = self.index_of(original) {
            return Some((original, index));
        }
        let replacement = old.anchor.as_ref()?.replacement(Some(original), self.ids.len(), |i| self.ids[i])?;
        self.index_of(replacement).map(|index| (replacement, index))
    }

    fn row_range(&self, start: usize, end: usize) -> std::ops::Range<usize> {
        let first = |row| self.rows.get(row).map_or(self.ids.len(), |&(i, _)| i);
        first(start)..first(end)
    }

    // A conservative dated-cover bound locates the viewport's row interval
    // without measuring any off-screen card; the original exact test still
    // runs within that interval. Keep the first row, focus neighbours and
    // the lone RT/LT destination even when they are virtual/off screen.
    fn registration_ranges(
        &self, top: f32, clip: Rect, height: f32, strip: f32, stride: f32,
        focus_row: Option<usize>, jump_index: Option<usize>,
    ) -> [std::ops::Range<usize>; 4] {
        let start = self.rows.partition_point(|&(_, y)| ((top + y) + height) + strip + stride <= clip.top());
        let end = self.rows.partition_point(|&(_, y)| (top + y) - stride < clip.bottom());
        [
            self.row_range(start.min(end), end),
            self.row_range(0, 1),
            focus_row.map_or(0..0, |r| self.row_range(r.saturating_sub(1), r + 2)),
            jump_index.map_or(0..0, |i| i..i + 1),
        ]
    }
}

fn sparse_library_indices(mut ranges: [std::ops::Range<usize>; 4]) -> impl Iterator<Item = usize> {
    // Keep the full-scan source order and register each hit only once.
    ranges.sort_unstable_by_key(|r| r.start);
    ranges.into_iter().scan(0, |end, r| {
        let start = r.start.max(*end);
        *end = (*end).max(r.end);
        Some(start..r.end)
    }).flatten()
}

struct LibraryGridCache {
    source: std::sync::Weak<LibraryModel>,
    stamp: LibraryGridStamp,
    scope: Option<LibraryGridFocusScope>,
    tab: LibraryTab,
    collection: Option<CollectionKey>,
    built_at: Option<u64>,
    plan: std::sync::Arc<LibraryGridPlan>,
}

impl LibraryGridCache {
    fn matches(
        &self, source: &std::sync::Arc<LibraryModel>, stamp: &LibraryGridStamp, now: Option<u64>,
    ) -> bool {
        self.stamp == *stamp && self.clock_matches(now)
            && self.source.upgrade().is_some_and(|old| std::sync::Arc::ptr_eq(&old, source))
    }

    fn clock_matches(&self, now: Option<u64>) -> bool {
        match (self.built_at, now) {
            (None, None) => true,
            (Some(built), Some(now)) => now >= built && self.plan.future_at.is_none_or(|n| now < n),
            _ => false,
        }
    }
}

fn dated_shelf_host_zone() -> Option<String> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        return super::super::system::clock_recovery::wake_readback::cached_snapshot()
            .map(|(_, zone)| zone);
    }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    None
}

fn library_grid_cache_key(ui: &Ui, in_game: bool) -> Id {
    Id::unique(("bp-library-grid-plan", ui.ctx().viewport_id(), in_game))
}

#[allow(clippy::too_many_arguments)]
fn library_grid_plan(
    ui: &Ui, in_game: bool, input: &LibraryDrawInput<'_>, metrics: &LibraryGridMetrics, model: &LibraryModel,
    grid: Option<gap15::Gallery>, shelf_recent: bool, calendar: Option<(RecentCalendarDay, i64)>,
    now: Option<u64>, row_h: f32, s: f32,
) -> std::sync::Arc<LibraryGridPlan> {
    let build = || std::sync::Arc::new(LibraryGridPlan::build(
        model, metrics.cols, row_h, grid, shelf_recent, calendar.map(|(day, _)| day), now,
    ));
    let Some(source) = input.model_source else { return build(); };
    let key = library_grid_cache_key(ui, in_game);
    let stamp = LibraryGridStamp {
        metrics: *metrics, view: input.view, scale: s.to_bits(), pixels: ui.pixels_per_point().to_bits(),
        shelf: grid.map(shelf_geometry), contrast: input.gallery_contrast, language: i18n::language().code(),
        calendar: shelf_recent.then_some(calendar).flatten(),
        tz: shelf_recent.then(|| std::env::var_os("TZ")).flatten(),
        host_zone: shelf_recent.then(dated_shelf_host_zone).flatten(),
    };
    let build_clock = if shelf_recent { now } else { None };
    let scope = library_grid_focus_scope(input, model);
    let collection = model.drilled_collection.as_ref().map(|(key, _)| key);
    let cached = ui.data(|d| d.get_temp::<std::sync::Arc<LibraryGridCache>>(key));
    if let Some(entry) = cached.as_ref()
        && entry.matches(source, &stamp, build_clock)
    {
        // The normal repaint path never walks the projected rows.
        return std::sync::Arc::clone(&entry.plan);
    }
    let (plan, built_at) = if let Some(entry) = cached.filter(|entry| {
        scope.is_some() && entry.scope == scope && entry.tab == model.active_tab
            && entry.collection.as_ref() == collection
            && entry.stamp == stamp && entry.clock_matches(build_clock)
            && entry.plan.has_same_rows(&model.games, shelf_recent)
    }) {
        // An asynchronous model refresh can change metadata without
        // moving a single tile. Rebind the weak source after an exact,
        // once-per-replacement scan; paint and input still use live rows.
        (std::sync::Arc::clone(&entry.plan), entry.built_at)
    } else {
        (build(), build_clock)
    };
    ui.data_mut(|d| d.insert_temp(key, std::sync::Arc::new(LibraryGridCache {
        source: std::sync::Arc::downgrade(source), stamp, scope, tab: model.active_tab,
        collection: collection.cloned(), built_at, plan: std::sync::Arc::clone(&plan),
    })));
    plan
}

// Registration includes virtual focus/return targets. It is deliberately
// broader than the set whose pixels can contribute to the current body.
// Do not send an invisible card through the resident painter: an offscreen
// empty/Pending probe would mark it Loading and refresh the shared art LRU.
fn library_cover_paint_intersects(rect: Rect, clip: Rect, glow: f32, focused: bool,
    reduced: bool, scale: f32, date_h: f32) -> bool
{
    if !rect.is_positive() || !rect.is_finite() || !clip.is_positive() { return false; }
    let shown = primitives::sp_capsule_card_rect(rect, glow, reduced);
    let s = primitives::sanitize_scale(scale);
    // Include the actual resting 5+3 shadow, focus bloom/drop shadow and
    // rounding fringe. Date/metric strips may remain visible after the art
    // itself scrolls past the edge; retain those real paint contributions.
    let shadow = if focused || glow > 0.01 { 64.0 * s } else { 8.0 * s };
    let extent = shown.expand(shadow + 1.0)
        .union(recent_date_strip_rect(shown, date_h * (shown.width() / rect.width())));
    extent.intersect(clip).is_positive()
}

// This is only a short-lived bounded schedule, not a second texture cache.
// Source lookup on the real visible paint path always remains authoritative.
// No URI, private paths, decoded image or GPU handle is retained here.
const LIBRARY_WARM_PER_FRAME: usize = 4;
const LIBRARY_WARM_CANDIDATES: usize = 64;
const LIBRARY_WARM_RECENT: usize = 96;
#[derive(Clone, Default)]
struct LibraryCoverWarm {
    scope: Option<Id>,
    frame: Option<u64>,
    remaining: usize,
    clock: Option<f64>,
    recent: std::collections::VecDeque<(Id, f64)>,
}
impl LibraryCoverWarm {
    fn bind(&mut self, scope: Id, frame: u64, now: f64) {
        if self.scope != Some(scope) || self.frame.is_none_or(|old| frame < old || frame.saturating_sub(old) > 1)
            || self.clock.is_some_and(|old| now < old) || !now.is_finite()
        {
            *self = Self { scope: Some(scope), ..Default::default() };
        }
        if self.frame != Some(frame) {
            self.remaining = LIBRARY_WARM_PER_FRAME;
            self.frame = Some(frame);
        }
        self.clock = Some(now);
    }

    fn reserve(&mut self, key: Id, now: f64) -> bool {
        if self.remaining == 0 || !now.is_finite() { return false; }
        if let Some(index) = self.recent.iter().position(|(k,_)| *k == key) {
            let (_, next) = self.recent.remove(index).unwrap();
            if now < next {
                self.recent.push_back((key,next));
                return false;
            }
        }
        self.remaining -= 1;
        if self.recent.len() >= LIBRARY_WARM_RECENT { self.recent.pop_front(); }
        self.recent.push_back((key,now + 0.15));
        true
    }

    fn finish(&mut self, key: Id, now: f64, loading: bool) {
        if let Some((_,next)) = self.recent.iter_mut().find(|(k,_)| *k == key) {
            // A pending resolver can be polled again soon. A completed miss
            // or hit only throttles speculative rework, never visible lookup.
            *next = now + if loading { 0.15 } else { 2.0 };
        }
    }
}

fn library_art_language() -> &'static str {
    client::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name())
}

fn library_warm_art_scope(scope: Option<LibraryGridFocusScope>, art: Option<gap15::PortraitArt<'_>>) -> Option<Id> {
    let scope=scope?;
    let (root,_,account)=art?;
    if account==0 || !root.is_absolute() || model::steam_id_to_account(scope.parent.owner)!=account {
        return None;
    }
    // Deliberately not tab, collection, focus ID or scroll origin: the same
    // authenticated game in another group uses the same checked art route.
    Some(Id::new(("library-art-owner",root,scope.parent.owner,account,scope.login,library_art_language())))
}

fn library_warm_bucket(app: AppId, px: egui::Vec2) -> Id {
    // Ask the real widget URL size policy, rather than reimplement its
    // quantization. This string is only hashed, not fetched or stored.
    let uri = w::sized_url(&art::capsule_for_locale(app,library_art_language(),true),px,true);
    Id::new((app,uri))
}

fn library_cover_warm_key(ui: &Ui, in_game: bool) -> Id {
    Id::unique(("library-cover-warm-schedule",ui.ctx().viewport_id(),in_game))
}

fn library_focus_art_slot(ui: &Ui, in_game: bool) -> Id {
    Id::new(("steam-library-recent-focus-portraits",ui.ctx().viewport_id(),in_game))
}

fn library_warm_indices(plan: &LibraryGridPlan, top: f32, clip: Rect, height: f32,
    strip: f32, stride: f32, shift: f32, focus: Option<usize>) -> Vec<usize>
{
    let near = plan.registration_ranges(top,clip,height,strip,stride,None,None)[0].clone();
    // The real clamped destination wins over the near rows on an RT/LT jump.
    let incoming = if shift.is_finite() && shift.abs() >= 0.5 {
        let target = top + shift;
        let start = plan.rows.partition_point(|&(_,y)| target+y+height+strip<=clip.top());
        let end = plan.rows.partition_point(|&(_,y)| target+y<clip.bottom());
        plan.row_range(start.min(end), end)
    } else { 0..0 };
    prioritized_cover_rows(focus, incoming, near, shift > 0.0)
}

// Exactly the original priority (focus, real destination, near rows), with
// constant-time dedup between the two contiguous row ranges. No full-grid walk.
fn prioritized_cover_rows(focus: Option<usize>, incoming: std::ops::Range<usize>,
    near: std::ops::Range<usize>, backwards: bool) -> Vec<usize>
{
    fn ordered(range: std::ops::Range<usize>, backwards: bool) -> impl Iterator<Item=usize> {
        let (start, end) = (range.start, range.end);
        (0..range.len().min(LIBRARY_WARM_CANDIDATES))
            .map(move |n| if backwards { end - 1 - n } else { start + n })
    }
    // Only the prefix selected from incoming participates in dedup.
    let from_incoming = if backwards {
        incoming.end.saturating_sub(LIBRARY_WARM_CANDIDATES).max(incoming.start)..incoming.end
    } else {
        incoming.start..incoming.start.saturating_add(LIBRARY_WARM_CANDIDATES).min(incoming.end)
    };
    focus.into_iter()
        .chain(ordered(incoming, backwards).filter(|&i| Some(i) != focus))
        .chain(ordered(near, backwards).filter(|i| Some(*i) != focus && !from_incoming.contains(i)))
        .take(LIBRARY_WARM_CANDIDATES).collect()
}

#[test]
fn w52_grid_warm_priority_matches_old_sequence_with_thousand_game_ranges() {
    let old = |focus, incoming: std::ops::Range<usize>, near: std::ops::Range<usize>, backwards| {
        let mut output: Vec<usize> = Option::<usize>::into_iter(focus).collect();
        for range in [incoming, near] {
            let picks: Vec<_> = if backwards { range.rev().take(64).collect() }
                else { range.take(64).collect() };
            for i in picks {
                if output.len() < 64 && !output.contains(&i) { output.push(i); }
            }
        }
        output
    };
    for backwards in [false, true] {
        for incoming in [0..0, 1000..1008, 1000..1080, 9000..12000] {
            for near in [0..0, 998..1020, 980..1110, 11950..11999] {
                for focus in [None, Some(998), Some(1001), Some(11999)] {
                    assert_eq!(prioritized_cover_rows(focus, incoming.clone(), near.clone(), backwards),
                        old(focus, incoming.clone(), near.clone(), backwards));
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn prewarm_library_covers<'a>(ui: &Ui, in_game: bool, art_scope: Option<Id>, art: Option<gap15::PortraitArt<'_>>,
    cards: impl IntoIterator<Item=(&'a LibraryCapsuleItem, Rect)>, clip: Rect,
    painted: &std::collections::HashSet<AppId>, now: f64)
{
    let slot=library_cover_warm_key(ui,in_game);
    let Some(scope)=art_scope.filter(|_| ui.is_visible() && ui.is_enabled() && !ui.ctx().will_discard()) else {
        ui.data_mut(|d| d.remove::<LibraryCoverWarm>(slot));
        return;
    };
    let frame=ui.ctx().cumulative_frame_nr();
    let ppp=ui.pixels_per_point();
    let mut remaining=ui.data_mut(|d| {
        let warm=d.get_temp_mut_or_default::<LibraryCoverWarm>(slot);
        warm.bind(scope,frame,now);
        warm.remaining
    });
    for (item, rect) in cards {
        if remaining==0 {break;}
        if item.app_id==0 || item.soundtrack || model::art::is_shortcut_app_id(item.app_id)
            || painted.contains(&item.app_id) {continue;}
        if !rect.is_finite() || !rect.is_positive() || rect.intersect(clip).is_positive() {continue;}
        let key=library_warm_bucket(item.app_id,rect.size()*ppp);
        let admitted=ui.data_mut(|d|d.get_temp_mut_or_default::<LibraryCoverWarm>(slot).reserve(key,now));
        if !admitted {continue;}
        remaining-=1;
        // Exactly the existing per-AppId custom/local/CDN portrait resolver,
        // including its real source/density, permission and bounded worker.
        // Unlike a virtual card paint, this does not mark resident Loading.
        let lookup=gap15::prefetch_portrait_urls(ui,art,item.app_id,rect);
        let urls:Vec<_>=lookup.urls.iter().map(String::as_str).collect();
        let (status,_)=w::cover_texture_first_for_size(ui,rect.size(),&urls);
        let loading=lookup.pending.is_pending() || matches!(status,w::CoverStatus::Loading);
        ui.data_mut(|d|d.get_temp_mut_or_default::<LibraryCoverWarm>(slot).finish(key,now,loading));
    }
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
    let scope = library_grid_focus_scope(input, model);
    let collection = model.drilled_collection.as_ref().map(|(key, _)| key);
    let observation_key = Id::unique(("bp-steam-library-repacked-focus", bp.in_game()));
    let interactive = bp.library_filter_drawer.is_none()
        && grid_focus_interactive(ui, model, clip.intersect(input.view));
    let cached = ui.ctx().data(|d| d.get_temp::<LibraryGridFocusObservation>(observation_key));
    let returning = interactive && cached.as_ref().is_some_and(|old|
        old.is_detail_return(scope, model.active_tab, collection, bp.focus.current));
    let old = cached.filter(|old| returning || old.matches(scope, model.active_tab, collection));
    if returning {
        // Neither the Back edge nor an overlapping contact belongs to the
        // returned grid, even if a new card already occupies the old rect.
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
    }
    if model.games.is_empty() {
        let key = library_grid_cache_key(ui, bp.in_game());
        let warm_key = library_cover_warm_key(ui,bp.in_game());
        let focus_art_slot=library_focus_art_slot(ui,bp.in_game());
        ui.data_mut(|data| {
            data.remove::<std::sync::Arc<LibraryGridCache>>(key);
            data.remove::<LibraryCoverWarm>(warm_key);
            data.remove::<FocusArtCache>(focus_art_slot);
        });
        if interactive {
            observe_empty_grid(bp, ui, model, scope, observation_key, old);
        }
        // A typed collection can still show shortcuts after losing its last
        // Steam game. Keep its original layout without dropping the game anchor.
        return if is_typed_collection(model) && !model.shortcuts.is_empty() {
            (top, None)
        } else {
            let mut activation = LibraryCardActivation::begin(bp, ui, input, model, "empty-capsules", false);
            let result = draw_empty_state(bp, ui, left, top, width, clip.intersect(input.view), model, s, &mut activation);
            activation.finish(ui);
            result
        };
    }

    let cols = metrics.cols;
    let gap = metrics.gap;
    let card_size = vec2(metrics.card_w, metrics.card_h);
    let row_h = card_size.y + metrics.row_gap;
    let reference = input.layout_shelf(model);
    let shelf_recent = reference.is_some() && model.current_sort() == LibrarySortMode::Recent;
    let measured = reference.and_then(|scene| scene.grid.installed_recent_css)
        .filter(|_| input.gallery_contrast == Some(false));
    let recent_now = input.wall_unix.filter(|_| show_recent_gallery(model) || shelf_recent);
    let calendar = recent_now.and_then(local_recent_context);
    let today = calendar.map(|(day, _)| day);
    let date_h = recent_date_strip_height(metrics.card_w, metrics.row_gap);
    let timestamp = |idx: usize| recent_card_timestamp(model.games[idx].last_played_unix, recent_now);
    let metric_mode = (model.explicit_search_sort.is_some() || model.search_query.trim().is_empty()).then(|| model.current_sort())
        .filter(|mode| matches!(mode, LibrarySortMode::Size | LibrarySortMode::AddedDate));
    let metric_caption = |idx: usize| metric_mode.and_then(|mode|
        library_metric_caption(&model.games[idx], mode, input.wall_unix));

    // Focus::end assigns the default after this grid paints. On that first frame do not
    // decorate the combined cover-and-caption hit box; the next frame draws the cover rim.
    if bp.focus.current.is_none() && ui.is_enabled() && !model.search_open && bp.library_filter_drawer.is_none() {
        bp.focus.hide_ring();
        ui.ctx().request_repaint();
    }
    let plan = library_grid_plan(ui, bp.in_game(), input, metrics, model,
        reference.map(|scene| scene.grid), shelf_recent, calendar, recent_now, row_h, s);
    let ids = &plan.ids;
    let shelves = plan.shelves.as_ref();
    if let (Some(scene), Some(packed)) = (reference, shelves) {
        let bands = packed.headings();
        let half = 21.0 * scene.grid.u;
        let first = bands.partition_point(|&(_, y)| top + y + half <= clip.top());
        let last = bands.partition_point(|&(_, y)| top + y - half < clip.bottom());
        for i in first.min(last)..last {
            let (key, offset) = bands[i];
            let cy = top + offset;
            let band = Rect::from_min_max(pos2(input.view.left() + 54.0 * scene.grid.u, cy - half),
                pos2(input.view.right() - 54.0 * scene.grid.u, cy + half));
            if band.intersect(clip).is_positive() && let Some(label) = gap15::heading(key) {
                let contrast = input.gallery_contrast.unwrap_or_else(|| is_high_contrast_ctx(ui.ctx()));
                if scene.grid.album && i == 0 {
                    paint_soundtrack_heading(ui.painter(), band, Some(&label), contrast, s);
                } else {
                    if let Some(unit) = measured.filter(|&unit| key == gap15::Section::Recent && !contrast
                        && gallery_paint::recent_heading_fits(ui.painter(), unit, &label))
                    {
                        gallery_paint::paint_recent_heading(ui.painter(),
                            pos2(input.view.left(), cy - (112.0 + 9.25) * unit), unit, &label);
                    } else {
                        paint_library_section_header(ui.painter(), band, &label, contrast, s, None);
                    }
                }
            }
        }
    }
    let pointer_in_view = ui.rect_contains_pointer(input.view);
    let reported_scroll = input.stick_scroll != 0.0 || ui.input(|i| i.is_scrolling()
        || (pointer_in_view && (i.smooth_scroll_delta.y != 0.0
            || i.raw.events.iter().any(|event| matches!(event,
                egui::Event::MouseWheel { delta, phase: egui::TouchPhase::Move, .. } if delta.y != 0.0)))));
    let manual_tail = !bp.focus.moved && old.as_ref().is_some_and(|old| old.manual_owner.is_some())
        && {
            let sc = bp.scroller("page");
            (sc.pos - sc.target).abs() > 0.5
        };
    let manual_scroll = reported_scroll || manual_tail;
    let mut focused = bp.focus.current.and_then(|id| plan.index_of(id).map(|index| (id, index)));
    let pointer_gesture = ui.input(|i| i.pointer.any_down() || i.pointer.any_pressed() || i.pointer.any_released());
    // The host can still hold the original ID when an empty body has no
    // controls. Treat that case as a return too: the empty frame may have
    // reset the page scroller, even if the ID and row have not moved.
    let resumed = if interactive && quiet_grid_refill(bp, ui, input) {
        old.as_ref().and_then(|old| plan.resume_after_empty(old, bp.focus.current, bp.focus.by_pointer))
    } else {
        None
    };
    let mut replaced = resumed.is_some();
    if let Some((id, _)) = resumed {
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        bp.focus.current = Some(id);
        bp.focus.by_pointer = false;
        bp.focus.moved = false;
        focused = resumed;
    } else if focused.is_none() && interactive && (!pointer_gesture || returning)
        && let Some(current) = bp.focus.current
        && let Some(anchor) = old.as_ref().filter(|old| !old.empty).and_then(|old| old.anchor.as_ref())
        && let Some(next) = anchor.replacement(Some(current), ids.len(), |i| ids[i])
    {
        bp.focus.take_press();
        bp.focus.suppress_drawer_pointer();
        bp.focus.redirect_direction(next);
        focused = plan.index_of(next).map(|i| (next, i));
        replaced = true;
    }
    let jump = if let Some(packed) = shelves {
        if input.lt == input.rt || model.search_open { None } else {
            let page_rows = (clip.height() / row_h).floor().max(1.0) as usize;
            packed.page(focused.map(|(_, i)| i), input.rt, page_rows).and_then(|i| ids.get(i)).copied()
        }
    } else { trigger_page_target(bp, input, model.search_open, cols, row_h, ids, |id| plan.index_of(id)) };
    let row_of = |index: usize| shelves.map_or(index / cols, |p| p.cells()[index].row);
    let focused_row = focused.map(|(_, index)| row_of(index));
    let card = |index: usize| {
        let (col, y) = shelves.map_or((index % cols, (index / cols) as f32 * row_h),
            |p| (p.cells()[index].col, p.cells()[index].y));
        let offset = col as f32 * (card_size.x + gap);
        let x = if input.standard_auto_grid.is_some() {
            offset
        } else {
            measured.map_or(offset, |unit| gallery_paint::recent_column_offset(col, unit))
        };
        Rect::from_min_size(pos2(left + x, top + y), card_size)
    };
    let tile = |index: usize| recent_tile_target(card(index), date_h,
        metric_mode.is_some() || timestamp(index).is_some());
    // Keep the saved identity while physical scrolling or its tail owns the
    // offset. An off-screen returned card reveals only after motion settles.
    let (recovering, manual_owner) = if interactive {
        recover_repacked_game_focus(bp, ui, old.as_ref(), focused, tile, top,
            clip.intersect(input.view), manual_scroll, jump.is_some(), replaced || returning)
    } else {
        (None, None)
    };
    if !model.search_open {
        bp.preferred = Some(resumed.map_or(model.games[0].focus_id, |(id, _)| id));
    }

    // A parent painter can narrow the gallery body. A partially painted tile
    // may still be navigated, but it cannot certify a complete keyboard target.
    let paint_clip = clip.intersect(input.view).intersect(ui.clip_rect());
    let mut activation = LibraryCardActivation::begin(bp, ui, input, model, "capsules", jump.is_some());
    // Registration pass (register visible rows + 1 neighbor row + row 0 + jump target for D-pad).
    let mut visible_cells: Vec<(usize, Rect, Hit)> = Vec::new();
    let mut action = None;

    let ranges = plan.registration_ranges(top, clip, card_size.y, date_h, row_h,
        focused_row, jump.and_then(|id| plan.index_of(id)));
    for idx in sparse_library_indices(ranges) {
        let item = &model.games[idx];
        let row = row_of(idx);
        let rect = card(idx);
        let cell_top = rect.top();
        let hit_rect = tile(idx);
        let near = hit_rect.bottom() + row_h > clip.top() && cell_top - row_h < clip.bottom();
        if !near
            && row != 0
            && Some(item.focus_id) != jump
            && focused_row.is_none_or(|fr| row.abs_diff(fr) > 1)
        {
            continue;
        }
        let hit = bp.focus.item(ui, item.focus_id, hit_rect, clip, Place::Page);
        if let Some(resp) = &hit.response {
            resp.widget_info(|| {
                egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &item.title)
            });
        }
        let qa_rect = hit_rect.intersect(clip);
        if qa_rect.is_positive() {
            super::super::qa_state::record_focus_label(item.focus_id, qa_rect, &item.title);
        }
        if recovering == Some(item.focus_id) && manual_scroll && hit.focused {
            // A on a virtual card can set Focus::moved. Don't let the host's
            // generic focus reveal undo the manual-scroll priority either.
            bp.focus.moved = false;
        }
        let allowed = activation.allow(bp, ui, item.focus_id.with(item.app_id), hit_rect, paint_clip, &hit);
        if allowed && !returning && !replaced && action.is_none() && recovering != Some(item.focus_id) {
            action = collection_member_action(model, item.focus_id, LibraryAction::OpenGame(item.app_id));
        }
        if near {
            visible_cells.push((idx, rect, hit));
        }
    }

    // A simultaneous RT/LT keeps its navigation but did not authorize an OpenGame.
    if action.is_none() && let Some(target_id) = jump
        && bp.focus.exists(target_id)
    {
        bp.focus.current = Some(target_id);
        bp.focus.by_pointer = false;
        bp.focus.moved = true;
    }

    // The host still owns wheel/stick, page clamping and easing. Consume only the generic
    // focus reveal for a registered shelf card: its art clears the pinned strip and footer
    // without counting a date caption as part of the poster or overriding manual scrolling.
    if let Some(scene) = reference && bp.focus.moved
        && let Some(index) = bp.focus.current.and_then(|id| plan.index_of(id))
    {
        if !manual_scroll && !bp.focus.by_pointer {
            let sc = bp.scroller("page");
            if let Some(next) = scene.grid.reveal(sc.target, sc.pos, card(index).top(), clip.top(), clip.bottom()) {
                sc.target = next;
                if (sc.target - sc.pos).abs() >= 0.5 { ui.ctx().request_repaint(); }
            }
        }
        bp.focus.moved = false;
    }

    // Registration snapshots can still mark the previous card focused after
    // pointer takeover or a trigger page jump. Paint each card once, with the
    // final owner last. Keep the ordinary zoom fade on cards that lost focus.
    let paint_focus = bp.focus.current;
    let paint_focus_index = paint_focus.and_then(|id| plan.index_of(id));
    if interactive {
        // Pointer registration and an RT/LT jump may pick a different item
        // this very frame. Store what was actually focused, not its predecessor.
        let index = paint_focus_index;
        let anchor = index.and_then(|index| super::super::screens::library_search::GridAnchor::at(
            index, ids.len(), |i| ids[i]));
        ui.ctx().data_mut(|data| data.insert_temp(observation_key, LibraryGridFocusObservation {
            scope, tab: model.active_tab, collection: collection.cloned(),
            focused: paint_focus.zip(index.map(|i| tile(i).top() - top)),
            geometry: index.map(|i| (tile(i), clip.intersect(input.view))),
            anchor,
            revealing: recovering.filter(|id| Some(*id) == paint_focus),
            manual_owner: manual_owner.filter(|id| Some(*id) == paint_focus),
            empty: false,
            opened_detail: action.is_some() && !input.x && !input.y && !input.lb && !input.rb,
        }));
    }
    let menu_registration = (activation.active && ordinary_game_gallery(model.active_tab))
        .then(|| paint_focus.zip(paint_focus_index)).flatten()
        .and_then(|(focus, index)| {
            let item = model.games.get(index)?;
            let complete = activation.paint.current.complete.get(&focus.with(item.app_id)).copied();
            Some((focus, index, complete))
        });
    activation.finish(ui);
    let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
    for (idx, _, hit) in &mut visible_cells {
        hit.focused = paint_focus == Some(ids[*idx]);
        if reduced_motion {
            hit.glow = if hit.focused { 1.0 } else { 0.0 };
        }
    }

    let paint_date_h=date_h.max(measured.map_or(0.0,|unit|45.0*unit));
    // Preserve the virtual hit graph (including the previous manual focus)
    // while retiring only genuinely invisible paint and resident accesses.
    visible_cells.retain(|(index,rect,hit)| {
        let has_date=metric_mode.is_some() || timestamp(*index).is_some();
        let paints=library_cover_paint_intersects(*rect,paint_clip,hit.glow,hit.focused,reduced_motion,
            s,if has_date {paint_date_h}else{0.0});
        if !paints && hit.focused {
            bp.focus.hide_ring();
            bp.bg_want=Some(model.games[*index].app_id);
        }
        paints
    });
    let art_scope=library_warm_art_scope(scope,input.game_art)
        .filter(|_| interactive && !ui.ctx().will_discard());
    let focus_art_slot=library_focus_art_slot(ui,bp.in_game());
    let sort_open = bp.library_filter_drawer.as_ref().is_some_and(LibraryFilterDrawerState::is_sort_menu);
    // Steam (including compact/fallback layouts) always submits one sharp
    // body under the dialog. Spatially offset capsule copies must never stand
    // in for sampling this frame, not even when a Glow capture is unavailable.
    let mut backdrop = LegacySortArt::new(sort_open && !bp.is_steam_skin(),
        !is_high_contrast_ctx(ui.ctx()) && ui.opacity() >= 0.99, s);
    // The ordinary Odin gallery keeps its quieter edge on ready portraits.
    // Modal, accessible and legacy paint styles stay distinct.
    let quiet_portrait_edge = input.gallery_contrast == Some(false)
        && bp.library_filter_drawer.is_none();
    // The W135 six-column All Games reference dims only stable portrait artwork,
    // not newly focused items, badges, headers, fewer-column galleries, or placeholders.
    let gap5_idle = quiet_portrait_edge && ui.is_enabled() && (reference.is_some()
        || (model.active_tab == LibraryTab::AllGames && cols == 6
            && super::gap5_picker::unit(bp,ui,ui.ctx().content_rect(),s).is_some()));
    // Draw the focused portrait's material behind all cards. At most one
    // private cache job is outstanding; absent or revoked art uses ordinary paint.
    let mut focused_portrait = None;
    let mut observing_material = false;
    let material = measured.zip(paint_focus_index).and_then(|(unit,index)| {
        let entry = visible_cells.iter().find(|(i, _, hit)| *i == index && hit.focused)?;
        let resting = entry.1;
        if !resting.intersect(paint_clip).is_positive() { return None; }
        let game = &model.games[index];
        let art = input.game_art?;
        // The focused fallback and its material use the same frame-local
        // resolver result, including Loading/Failed and the exact base size.
        let lookup = gap15::portrait_art(ui, Some(art), game.app_id, resting);
        let textures = art_scope.and_then(|owner| {
            let uri = lookup.urls.first()?.as_str();
            if !uri.starts_with("file://") || !library_cover_uri_live(uri) { return None; }
            let source_key = Id::new((owner, game.app_id, uri));
            let frame = ui.ctx().cumulative_frame_nr();
            ui.data_mut(|d| d.get_temp_mut_or_default::<FocusArtCache>(focus_art_slot)
                .observe(owner, source_key, frame));
            observing_material = true;
            recent_focus_textures(ui, art, owner, focus_art_slot, source_key, resting, uri)
        });
        focused_portrait = Some((index, lookup));
        let (capsule, glow) = textures?;
        let owner = Id::unique((art.2, bp.page_since.to_bits(), model.active_tab, game.app_id, glow.id()));
        Some((index, unit, capsule, owner, glow, resting))
    });
    if !observing_material {
        ui.data_mut(|d| d.remove::<FocusArtCache>(focus_art_slot));
    }
    let material = material.filter(|_| focused_portrait.as_ref()
        .and_then(|(_, lookup)| lookup.urls.first())
        .is_some_and(|uri| library_cover_uri_live(uri)));
    // MT-12: fade only resolved local art. Neither its arrival nor its timer
    // changes the card's input rectangle, focus clock or 550 ms capsule settle.
    let ready = material.as_ref()
        .filter(|(_, _, _, _, glow, _)| super::library_material_paint::portrait_texture_live(
            ui.ctx(),
            egui::load::SizedTexture::new(glow.id(), vec2(glow.size()[0] as f32, glow.size()[1] as f32)),
        ))
        .map(|(_, unit, _, owner, glow, rect)| (*owner, glow.id(), *rect, *unit));
    paint_ready_library_glow(ui.painter(), ready, input.now, input.motion.is_some() && !input.reduced_motion);
    // Source evidence is borrowed once from the current album grid's actual
    // near-screen registration. Use input.shelf (not layout_shelf) so narrow
    // or searched albums keep their real disk route. Both paint passes share
    // this index; ordinary game/collection paint never builds one.
    let album_index=album_index_for_visible(input.shelf,&model.games,visible_cells.iter().map(|(i,_,_)|*i));
    // Pass 1: Paint ALL unfocused `2:3` capsules first.
    let mut focused_entry: Option<usize> = None;
    for (entry_idx, &(item_idx, rect, ref hit)) in visible_cells.iter().enumerate() {
        if hit.focused {
            focused_entry = Some(entry_idx);
            continue;
        }
        let item = &model.games[item_idx];
        let spread = backdrop.for_card(rect, clip);
        let shown = paint_shelf_or_capsule(
            input.shelf, album_index.as_ref(), input.game_art, ui, rect, rect, item, hit,
            LibraryPosterPaint {
                spread, quiet_portrait_edge: quiet_portrait_edge && !item.soundtrack,
            },
            SpCapsuleStyle {
                glow_alpha: 0.0,
                sheen_e: 0.0,
                ring_sample: None,
            },
            s, gap5_idle, None,
        );
        // Tiny status marks shouldn't punch sharp holes through the soft art
        // underneath the chooser. Restore them in the next ordinary frame.
        if spread == 0.0 {
            let unit = input.view.width()/gallery_paint::RECENT_REFERENCE_WIDTH;
            let badges = live_card_badges(input.family_state, item);
            gallery_paint::paint_library_card_decorations_with_download(ui.painter(), shown, unit,
                gallery_paint::RecentCardDecor {
                    focused: false, rim: None, badges: badges.standard,
                    date: None, reserve_date_strip: false,
                }, None, badges.demo, badges.download, false);
            if let Some(text) = metric_caption(item_idx) {
                paint_library_metric_strip(ui.painter(), shown, date_h, &text, false, s);
            } else if let Some(unix) = timestamp(item_idx) {
                if let Some(unit) = measured {
                    let date = format_recent_card_date(unix, today);
                    gallery_paint::paint_recent_date_strip(ui.painter(), shown, false, unit, Some(&date));
                } else {
                    paint_recent_date_strip(ui.painter(), shown, date_h, unix, today, false, s,
                        reference.is_some() && quiet_portrait_edge && ui.is_enabled());
                }
            }
        }
    }

    // Pass 2: Paint FOCUSED `2:3` capsule LAST on top of neighbors (`1.04x` zoom + sheen + `.FocusRing`).
    if let Some(entry_idx) = focused_entry {
        let (item_idx, resting, ref hit) = visible_cells[entry_idx];
        let item = &model.games[item_idx];
        let sheen_e = if input.reduced_motion {
            1.0
        } else if focused.map(|(id, _)| id) != paint_focus {
            // This target acquired focus after begin_frame sampled its clock.
            0.0
        } else {
            ((input.now - bp.focus.changed_at) as f32 / 0.55).clamp(0.0, 1.0)
        };
        let spread = backdrop.for_card(resting, clip);
        let ppp = ui.pixels_per_point();
        let settled = input.reduced_motion || (focused.map(|(id,_)|id)==paint_focus
            && input.now - bp.focus.changed_at >= 0.55);
        let projection = measured.filter(|_| spread == 0.0 && settled)
            .map(|unit| recent_focus_projection(resting, unit, input.reduced_motion, ppp));
        let ordinary_steam = bp.is_steam_skin() && matches!(model.active_tab,
            LibraryTab::GreatOnDeck | LibraryTab::AllGames | LibraryTab::Installed);
        // The focus timer owns the shape, not the asynchronous material worker.
        // A settled matte or resident cover already occupies the measured box,
        // so the late material can change the pixels without moving the edges.
        let fallback_raster = projection
            .filter(|_| ordinary_steam && !reduced_motion && !input.reduced_motion
                && !item.soundtrack && focused.map(|(id, _)| id) == paint_focus)
            .map(|card| super::library_material_paint::focused_compositor_rect(card, ppp));
        let ready_material = material.as_ref().filter(|(i, ..)| *i == item_idx && projection.is_some());
        let mut painted_material = false;
        let shown = if let (Some(shown), Some((_, _, capsule, ..))) = (projection, ready_material)
            && gallery_paint::try_paint_recent_card_art(ui.painter(), shown, capsule.id(), capsule.size(), true)
        {
            painted_material = true;
            shown
        } else {
            let rect = if let Some(raster) = fallback_raster {
                let native = primitives::sp_capsule_card_rect(resting, hit.glow, reduced_motion);
                capsule_input_for_painted_rect(resting, native, raster)
            } else if spread == 0.0 {
                inside_pixel_cover_input(resting, clip, hit.glow, reduced_motion, ppp)
            } else { resting };
            paint_shelf_or_capsule(
                input.shelf, album_index.as_ref(), input.game_art, ui, resting, rect, item, hit,
                LibraryPosterPaint {
                    spread, quiet_portrait_edge: quiet_portrait_edge && !item.soundtrack,
                },
                SpCapsuleStyle {
                    glow_alpha: if spread > 0.0 { 0.0 } else { 0.35 },
                    sheen_e: if spread > 0.0 { 1.0 } else { sheen_e },
                    ring_sample: None,
                },
                s, false,
                focused_portrait.as_ref().filter(|(index, _)| *index == item_idx)
                    .map(|(_, lookup)| lookup),
            )
        };
        if spread == 0.0 {
            if let Some((focus, index, complete)) = menu_registration
                && index == item_idx && !ui.ctx().will_discard()
                && cover_was_painted(shown, paint_clip)
            {
                let key = gap6_library_paint_key(ui);
                let card = Gap6PaintedCard {
                    frame: ui.ctx().cumulative_frame_nr(), focus, app: item.app_id, index,
                    rect: complete.unwrap_or_else(|| tile(index)),
                };
                let pass = ui.ctx().cumulative_pass_nr();
                ui.data_mut(|d| d.insert_temp(key, CurrentGridMenuCard {
                    pass, card, complete: complete.is_some(),
                }));
            }
            let painted = egui::emath::GuiRounding::round_to_pixels(shown, ui.pixels_per_point());
            if !painted_material {
                // Fallback, accessibility and unsettled focus retain the ordinary ring,
                // painted beneath corner badges so an inside stroke never occludes them.
                paint_cover_focus(ui.painter(), painted, clip, s,
                    input.gallery_contrast.unwrap_or_else(|| is_high_contrast_ctx(ui.ctx())));
            }
            if let Some(unit) = measured {
                let badges = live_card_badges(input.family_state, item);
                let date = timestamp(item_idx).map(|unix| format_recent_card_date(unix, today));
                let rim = painted_material.then(|| {
                    let accessible = input.reduced_motion
                        || input.gallery_contrast.unwrap_or_else(|| is_high_contrast_ctx(ui.ctx()));
                    let sample = super::super::ui_motion::SteamFocusRingAnim::at_elapsed(
                        (input.now - bp.focus.changed_at) as f32, accessible);
                    if sample.animating {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(32));
                    }
                    sample
                });
                let decor = gallery_paint::RecentCardDecor {
                    focused: true, rim, badges: badges.standard,
                    date: date.as_deref(), reserve_date_strip: false,
                };
                gallery_paint::paint_library_card_decorations_with_download(ui.painter(), painted, unit, decor,
                    live_deck_status(item), badges.demo, badges.download, !painted_material);
            } else {
                let unit = input.view.width()/gallery_paint::RECENT_REFERENCE_WIDTH;
                let badges = live_card_badges(input.family_state, item);
                let decor = gallery_paint::RecentCardDecor {
                    focused: true, rim: None, badges: badges.standard,
                    date: None, reserve_date_strip: false,
                };
                gallery_paint::paint_library_card_decorations_with_download(ui.painter(), painted, unit, decor,
                    live_deck_status(item), badges.demo, badges.download, !painted_material);
                if let Some(unix) = timestamp(item_idx) {
                    let focus_date_h = date_h * (shown.width() / card_size.x);
                    paint_recent_date_strip(ui.painter(), shown, focus_date_h, unix, today, true, s,
                        reference.is_some() && quiet_portrait_edge && ui.is_enabled());
                }
            }
            if let Some(text) = metric_caption(item_idx) {
                // Keep the metric within this row's existing caption budget.
                paint_library_metric_strip(ui.painter(), shown, date_h, &text, true, s);
            }
            bp.focus.hide_ring();
        } else {
            // The still-focused grid item is obscured, not reassigned.
            bp.focus.hide_ring();
        }
        bp.bg_want = Some(item.app_id);
    }

    // Actual visible painting owns the loader first. Afterwards reserve at
    // most four speculative current-app requests for the impending viewport.
    // The schedule doesn't touch the resident LRU or hold texture handles.
    if let Some(owner)=art_scope.filter(|_|action.is_none() && !model.search_open && paint_clip.is_positive()) {
        let shift = {let sc=bp.scroller("page");sc.pos-sc.target};
        let pending=library_warm_indices(&plan,top,paint_clip,card_size.y,date_h,row_h,shift,
            paint_focus_index);
        let painted:std::collections::HashSet<_>=visible_cells.iter().map(|(i,_,_)|model.games[*i].app_id).collect();
        prewarm_library_covers(ui,bp.in_game(),Some(owner),input.game_art,
            pending.into_iter().filter_map(|i| model.games.get(i).map(|item| (item, card(i)))),
            paint_clip,&painted,input.now);
    } else {
        let key=library_cover_warm_key(ui,bp.in_game());
        ui.data_mut(|d|d.remove::<LibraryCoverWarm>(key));
    }

    // Slight viewport-edge attenuation follows the clipped shelf, not each card or the pinned controls.
    if let Some(scene) = reference && input.view.top() - input.top > scene.grid.u && clip.is_positive() {
        let edge = Rect::from_min_max(clip.min, pos2(clip.right(), (clip.top() + 36.0 * scene.grid.u).min(clip.bottom())));
        w::gradient(ui.painter(), edge, Color32::from_black_alpha(108), Color32::TRANSPARENT, false);
    }
    let last_start = plan.rows.last().map_or(0, |&(index, _)| index);
    let bottom = (last_start..model.games.len()).map(|i| tile(i).bottom())
        .fold(top, f32::max);
    (bottom, action)
}

// Official Odin o-34/o-36: 255px unzoomed art, then a 45px date strip.
// The W10 row pitch already bounds both; keep the surplus as inter-row air.
fn recent_date_strip_height(cover_width: f32, row_gap: f32) -> f32 {
    (cover_width * (45.0 / 255.0)).min(row_gap * 0.7).max(0.0)
}

// Snap the actual zoomed cover inward before the shared capsule painter
// paints it. Its texture and our rim will therefore round to the same pixels.
// Do not shrink partially visible scrolling cards to fit the viewport.
fn inside_pixel_cover_input(rect: Rect, clip: Rect, glow: f32, reduced: bool, ppp: f32) -> Rect {
    if !rect.is_positive() || !ppp.is_finite() || ppp <= 0.0 { return rect; }
    let shown = primitives::sp_capsule_card_rect(rect, glow, reduced);
    // A nominally tangent edge can fall a few float ulps outside the body
    // when zoom is computed around the center of a translated rect.
    let tol = 4.0 * f32::EPSILON * [clip.left(), clip.right(), clip.top(), clip.bottom()]
        .into_iter().map(f32::abs).fold(1.0_f32, f32::max);
    if !clip.expand(tol).contains_rect(shown) { return rect; }
    let visible = shown.intersect(clip);
    let aligned = Rect::from_min_max(
        pos2((visible.left() * ppp).ceil() / ppp, (visible.top() * ppp).ceil() / ppp),
        pos2((visible.right() * ppp).floor() / ppp, (visible.bottom() * ppp).floor() / ppp),
    );
    if !aligned.is_positive() { return rect; }
    capsule_input_for_painted_rect(rect, shown, aligned)
}

fn recent_focus_projection(resting: Rect, unit: f32, reduced_motion: bool, ppp: f32) -> Rect {
    let projected = gallery_paint::settled_recent_focus_rect(resting, unit, reduced_motion);
    egui::emath::GuiRounding::round_to_pixels(projected, ppp)
}

fn capsule_input_for_painted_rect(resting: Rect, native: Rect, target: Rect) -> Rect {
    if native == resting { return target; }
    // Undo only the primitive's visual zoom. Its input state and artwork
    // request size still come from the original resting card.
    Rect::from_center_size(target.center(), vec2(
        target.width() * resting.width() / native.width(),
        target.height() * resting.height() / native.height(),
    ))
}

fn paint_cover_focus(p: &Painter, shown: Rect, clip: Rect, scale: f32, high_contrast: bool) {
    if !shown.is_positive() || !shown.is_finite() { return; }
    let visible = shown.intersect(clip);
    if !visible.is_positive() { return; }
    let s = primitives::sanitize_scale(scale);
    let width = ((if high_contrast { 3.0 } else { 2.0 }) * s)
        .min(shown.width().min(shown.height()) * 0.5);
    p.with_clip_rect(visible).rect_stroke(shown, primitives::corner_radius(SpMetrics::RADIUS_SM*s),
        Stroke::new(width, SpPalette::FOCUS_BG), StrokeKind::Inside);
}

fn recent_date_strip_rect(cover: Rect, height: f32) -> Rect {
    Rect::from_min_size(cover.left_bottom(), vec2(cover.width(), height))
}

fn recent_tile_target(cover: Rect, height: f32, has_date: bool) -> Rect {
    if has_date { cover.union(recent_date_strip_rect(cover, height)) } else { cover }
}

fn recent_card_timestamp(last: Option<u64>, now: Option<u64>) -> Option<u64> {
    super::super::screens::library_search::validated_past_timestamp(last, now)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RecentCalendarDay {
    year: i32,
    month: u8,
    day: u8,
}

impl RecentCalendarDay {
    fn next_day(self) -> Self {
        let leap = self.year % 4 == 0 && (self.year % 100 != 0 || self.year % 400 == 0);
        let last = match self.month {
            2 if leap => 29,
            2 => 28,
            4 | 6 | 9 | 11 => 30,
            _ => 31,
        };
        if self.day < last {
            Self { day: self.day + 1, ..self }
        } else if self.month < 12 {
            Self { month: self.month + 1, day: 1, ..self }
        } else {
            Self { year: self.year + 1, month: 1, day: 1 }
        }
    }
}

fn local_recent_day(unix: u64) -> Option<RecentCalendarDay> {
    local_recent_context(unix).map(|(day, _)| day)
}

#[cfg(target_os = "linux")]
fn local_recent_context(unix: u64) -> Option<(RecentCalendarDay, i64)> {
    let unix = libc::time_t::try_from(unix).ok()?;
    let mut tm = std::mem::MaybeUninit::<libc::tm>::uninit();
    // The OS applies the timezone and DST rule for this timestamp, not today's offset.
    // localtime_r sets the caller-owned tm on success; never read it on failure.
    let local = unsafe {
        if libc::localtime_r(&unix, tm.as_mut_ptr()).is_null() { return None; }
        tm.assume_init()
    };
    let year = local.tm_year.checked_add(1900)?;
    if !(1900..=9999).contains(&year) || !(0..12).contains(&local.tm_mon)
        || !(1..=31).contains(&local.tm_mday)
    {
        return None;
    }
    let day = RecentCalendarDay { year, month: (local.tm_mon + 1) as u8, day: local.tm_mday as u8 };
    Some((day, local.tm_gmtoff as i64))
}

#[cfg(not(target_os = "linux"))]
fn local_recent_context(_unix: u64) -> Option<(RecentCalendarDay, i64)> {
    // Other platforms use the established absolute UTC date format. A
    // relative label based on the wrong timezone is worse than an absolute date.
    None
}

/// One locale-data table and one calendar formatter: local calendar dates
/// are never converted back through UTC merely to obtain translated text.
struct RecentDateLocale {
    today: &'static str,
    yesterday: &'static str,
    short_pattern: &'static str,
    long_pattern: &'static str,
}

fn recent_date_locale() -> RecentDateLocale {
    use i18n::Lang::*;
    match i18n::language() {
        English => RecentDateLocale { today: "Today", yesterday: "Yesterday", short_pattern: "{day} {month}", long_pattern: "{day} {month} {year}" },
        SimplifiedChinese => RecentDateLocale { today: "今天", yesterday: "昨天", short_pattern: "{month}{day}日", long_pattern: "{year}年{month}{day}日" },
        Russian => RecentDateLocale { today: "Сегодня", yesterday: "Вчера", short_pattern: "{day} {month}", long_pattern: "{day} {month} {year}" },
        French => RecentDateLocale { today: "aujourd'hui", yesterday: "hier", short_pattern: "{day} {month}", long_pattern: "{day} {month} {year}" },
        Spanish => RecentDateLocale { today: "Hoy", yesterday: "Ayer", short_pattern: "{day} {month}", long_pattern: "{day} {month} {year}" },
    }
}

fn relative_recent_day(played: RecentCalendarDay, today: RecentCalendarDay) -> Option<String> {
    let locale = recent_date_locale();
    if played == today { Some(i18n::steam_loc_or("#Time_Today", locale.today)) }
    else if played.next_day() == today { Some(i18n::steam_loc_or("#Time_Yesterday", locale.yesterday)) }
    else { None }
}

pub(super) fn format_recent_calendar_date(year: i64, month: u32, day: u32, include_year: bool) -> String {
    let locale = recent_date_locale();
    let months = [t!("Jan"), t!("Feb"), t!("Mar"), t!("Apr"), t!("May"), t!("Jun"),
        t!("Jul"), t!("Aug"), t!("Sep"), t!("Oct"), t!("Nov"), t!("Dec")];
    let pattern = if include_year { locale.long_pattern } else { locale.short_pattern };
    pattern.replace("{day}", &day.to_string())
        .replace("{month}", months[(month - 1) as usize])
        .replace("{year}", &year.to_string())
}

/// Read-only historical surfaces share the ordinary Library calendar and
/// localization. A single date value supplies both the year band and label.
pub(crate) fn historical_local_date(unix: u64) -> (i64, u32, u32) {
    historical_date_with(unix, local_recent_day)
}

fn historical_date_with(unix: u64, local: impl FnOnce(u64) -> Option<RecentCalendarDay>) -> (i64, u32, u32) {
    if let Some(RecentCalendarDay { year, month, day }) = local(unix) {
        (i64::from(year), u32::from(month), u32::from(day))
    } else {
        ui::calendar_date(unix)
    }
}

pub(crate) fn historical_date_label(date: (i64, u32, u32)) -> String {
    format_recent_calendar_date(date.0, date.1, date.2, true)
}

pub(crate) fn historical_year_label(year: i64) -> String {
    if i18n::language() == i18n::Lang::SimplifiedChinese { format!("{year}年") }
    else { year.to_string() }
}

#[cfg(test)]
#[test]
fn m29p_historical_local_date_boundaries_and_utc_fallback() {
    fn offset(unix: u64, seconds: i64) -> Option<RecentCalendarDay> {
        let (year, month, day) = ui::calendar_date(unix.checked_add_signed(seconds)?);
        Some(RecentCalendarDay { year: i32::try_from(year).ok()?,month:month as u8,day:day as u8 })
    }
    let new_year = 1_735_689_600;
    assert_eq!(historical_date_with(new_year-12_600, |t|offset(t,28_800)), (2025,1,1));
    assert_eq!(historical_date_with(new_year+10_800, |t|offset(t,-28_800)), (2024,12,31));
    assert_eq!(historical_date_with(new_year-12_600, |_|None),(2024,12,31));
    let leap_midnight = 1_709_164_800; // 2024-02-29 00:00 UTC
    assert_eq!(historical_date_with(leap_midnight, |t|offset(t,-3_600)),(2024,2,28));
    assert_eq!(historical_date_with(leap_midnight, |t|offset(t,3_600)),(2024,2,29));
    // Historical offset (DST) belongs to the supplied timestamp, not now.
    assert_ne!(historical_date_with(new_year-3_600, |t|offset(t,0)),
        historical_date_with(new_year-3_600, |t|offset(t,7_200)));
}

fn format_recent_card_date(unix: u64, today: Option<RecentCalendarDay>) -> std::borrow::Cow<'static, str> {
    let (Some(played), Some(today)) = (local_recent_day(unix), today) else {
        // Platforms without trusted local-calendar conversion retain the
        // established absolute UTC date rather than claiming Today/Yesterday.
        let (year, month, day) = ui::calendar_date(unix);
        return format_recent_calendar_date(year, month, day, true).into();
    };
    if let Some(day) = relative_recent_day(played, today) {
        return day.into();
    }
    let RecentCalendarDay { year, month, day } = played;
    format_recent_calendar_date(i64::from(year), u32::from(month), u32::from(day), year != today.year).into()
}

fn library_metric_caption(item: &LibraryCapsuleItem, mode: LibrarySortMode,
    now: Option<u64>) -> Option<std::borrow::Cow<'static, str>>
{
    use super::super::screens::library_search::LibrarySizeFact;
    Some(match mode {
        LibrarySortMode::Size => match item.size_fact {
            LibrarySizeFact::Known(bytes) => ui::bytes(bytes).into(),
            LibrarySizeFact::InstalledUnknown => t!("Unknown").into(),
            LibrarySizeFact::NotInstalled => t!("Not installed").into(),
        },
        LibrarySortMode::AddedDate => match recent_card_timestamp(item.acquired_unix, now) {
            Some(unix) => format_recent_card_date(unix, None),
            None => t!("Unknown").into(),
        },
        _ => return None,
    })
}

fn paint_library_metric_strip(p: &Painter, cover: Rect, height: f32,
    text: &str, focused: bool, s: f32)
{
    let rect = recent_date_strip_rect(cover, height);
    let clip = rect.intersect(p.clip_rect());
    if clip.is_positive() {
        super::library_material_paint::paint_recent_date_face(
            &p.with_clip_rect(clip), rect, s, focused, Some(text));
    }
}

fn paint_recent_date_strip(
    p: &Painter, cover: Rect, height: f32, unix: u64, today: Option<RecentCalendarDay>,
    focused: bool, s: f32, _measured: bool,
) {
    let rect = recent_date_strip_rect(cover, height);
    let clip = rect.intersect(p.clip_rect());
    if !clip.is_positive() {
        return;
    }
    let p = p.with_clip_rect(clip);
    let text = format_recent_card_date(unix, today);
    super::library_material_paint::paint_recent_date_face(&p, rect, s, focused, Some(text.as_ref()));
}

// LibraryImageBackgroundGlow: opacity 400 ms, CSS ease-in-out (.42,0,.58,1).
// No texture handles or user content are kept by the motion state.
#[derive(Clone, Copy)]
struct LibraryGlowEntrance {
    owner: Id,
    last_frame: u64,
    since: Option<f64>,
}

fn paint_ready_library_glow(
    painter: &Painter, ready: Option<(Id, egui::TextureId, Rect, f32)>, now: f64, animate: bool,
) {
    let ctx = painter.ctx();
    let key = Id::unique("steam-library-ready-glow-entrance");
    let Some((owner, texture, rect, unit)) = ready else {
        ctx.data_mut(|d| d.remove::<LibraryGlowEntrance>(key));
        return;
    };
    let frame = ctx.cumulative_frame_nr();
    let elapsed = ctx.data_mut(|d| {
        let state = d.get_temp_mut_or_insert_with(key, || LibraryGlowEntrance {
            owner, last_frame: frame, since: Some(now),
        });
        if owner != state.owner || frame.saturating_sub(state.last_frame) > 1 {
            state.owner = owner;
            state.since = Some(now);
        }
        state.last_frame = frame;
        let t = state.since.map_or(1.0, |start| (now - start) / 0.400);
        if animate && (0.0..1.0).contains(&t) { Some(t as f32) }
        else { state.since = None; None }
    });
    let mut ink = painter.clone();
    if let Some(t) = elapsed {
        // Invert Bezier x(u), then sample y(u). Smoothstep(t) alone is
        // not the measured CSS curve: e.g. its quarter point is too bright.
        let (mut lo, mut hi) = (0.0_f32, 1.0_f32);
        for _ in 0..14 {
            let u = (lo + hi) * 0.5;
            let v = 1.0 - u;
            if (3.0 * v * v * 0.42 + 3.0 * v * u * 0.58 + u * u) * u < t {
                lo = u;
            } else { hi = u; }
        }
        let u = (lo + hi) * 0.5;
        ink.multiply_opacity(u * u * (3.0 - 2.0 * u));
        ctx.request_repaint_after(std::time::Duration::from_millis(16));
    }
    gallery_paint::paint_focus_glow(&ink, rect, unit, texture);
}

/// Read only the already-resolved local portrait for this active owner/app.
/// No independent remote probing, placeholder coloring or cross-account cache.
fn recent_focus_textures(
    ui: &Ui,
    art: gap15::PortraitArt<'_>,
    owner_key: Id,
    slot: Id,
    source_key: Id,
    rect: Rect,
    uri: &str,
) -> Option<(egui::TextureHandle, egui::TextureHandle)> {
    use std::sync::Arc;
    let (_, runtime, _) = art;
    // Only the current resolver's verified local candidate can reach here.
    // Check it again before reusing/uploading any cached derivative.
    if !library_cover_uri_live(uri) { return None; }
    let ctx = ui.ctx();
    let egui::load::ImagePoll::Ready { image } = ctx.try_load_image(uri, Default::default()).ok()?
        else { return None; };
    if image.size[0] >= image.size[1] || image.pixels.len() > 4_000_000 { return None; }

    let dim = rect.size() * ctx.pixels_per_point();
    if !dim.x.is_finite() || !dim.y.is_finite() || dim.x < 1.0 || dim.y < 1.0
        || dim.x > 8192.0 || dim.y > 8192.0 || image.pixels.len() > 1_250_000
    { return None; }
    // Stable resting physical size; movement/focus zoom does not mint keys.
    let px = [dim.x.round() as u32, dim.y.round() as u32];
    let key = Id::new((source_key, px));
    // The generated surfaces are source-resolution filters, not a resize to
    // the destination rect. Reuse only the identical decoded Arc and URI
    // within the same owner/app; its pending job keeps its original size key.
    let source = Arc::downgrade(&image);
    let cached = ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_insert_with(slot, FocusArtCache::default);
        cache.bind(owner_key);
        cache.take_matching(key, &source)
            .or_else(|| cache.take_reusable_source(source_key, &source)).map(|entry| {
            let result = entry.handles.clone();
            cache.entries.push_back(entry);
            result
        })
    });
    if let Some(handles) = cached {
        return handles.filter(|_| library_cover_uri_live(uri));
    }

    let worker = ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(Id::new("steam-library-recent-focus-worker"), || {
            Arc::new(tokio::sync::Semaphore::new(1))
        }).clone()
    });
    let permit = worker.try_acquire_owned().ok()?;
    ctx.data_mut(|d| {
        let cache = d.get_temp_mut_or_insert_with(slot, FocusArtCache::default);
        cache.bind(owner_key);
        cache.entries.retain(|entry| entry.key != key);
        if cache.entries.len() == 3 { cache.entries.pop_front(); }
        cache.entries.push_back(FocusArtEntry { key, source_key, source: source.clone(), handles: None });
    });
    let ctx = ctx.clone();
    let uri = uri.to_owned();
    runtime.spawn_blocking(move || {
        let current = || {
            let frame = ctx.cumulative_frame_nr();
            library_cover_uri_live(&uri) && ctx.data(|d| {
                d.get_temp::<FocusArtCache>(slot).is_some_and(|cache|
                    cache.accepts_focused(owner_key, source_key, key, &source, frame))
            })
        };
        // A retired owner/source entry must not keep warming the obsolete
        // image. Recheck after rasterization as well, before texture upload.
        let surfaces = current().then(|| gallery_paint::focus_surfaces(image.size, &image.pixels)).flatten();
        // Texture upload takes the context lock itself; never call it inside data_mut.
        let painted = surfaces.filter(|_| current()).map(|(capsule, glow)| (
            ctx.load_texture("library-focus-capsule", capsule, egui::TextureOptions::LINEAR),
            ctx.load_texture("library-focus-glow", glow, egui::TextureOptions::LINEAR),
        ));
        let frame = ctx.cumulative_frame_nr();
        if library_cover_uri_live(&uri) {
            ctx.data_mut(|d| {
                if let Some(mut cache) = d.get_temp::<FocusArtCache>(slot)
                    && cache.accepts_focused(owner_key, source_key, key, &source, frame)
                    && let Some(entry) = cache.entries.iter_mut()
                        .find(|entry| entry.key == key && entry.source.ptr_eq(&source))
                {
                    entry.handles = painted;
                    d.insert_temp(slot, cache);
                }
            });
        }
        drop(permit);
        ctx.request_repaint();
    });
    None
}

#[derive(Clone)]
struct FocusArtEntry {
    key: Id,
    source_key: Id,
    source: std::sync::Weak<egui::ColorImage>,
    handles: Option<(egui::TextureHandle, egui::TextureHandle)>,
}

#[derive(Clone, Default)]
struct FocusArtCache {
    owner: Option<Id>,
    focus: Option<(Id, u64)>,
    entries: std::collections::VecDeque<FocusArtEntry>,
}

impl FocusArtCache {
    fn bind(&mut self, owner: Id) {
        if self.owner != Some(owner) {
            self.entries.clear();
            self.owner = Some(owner);
            self.focus = None;
        }
        self.entries.retain(|entry| entry.source.strong_count() != 0);
    }

    fn observe(&mut self, owner: Id, source_key: Id, frame: u64) {
        self.bind(owner);
        if !self.focus.is_some_and(|(active, last)| active == source_key
            && frame >= last && frame.saturating_sub(last) <= 1)
        {
            // Reuse completed textures when A → B → A, but a pending A
            // job has no right to publish after leaving A or the gallery.
            self.entries.retain(|entry| entry.handles.is_some());
        }
        self.focus = Some((source_key, frame));
    }

    fn accepts_focused(&self, owner: Id, source_key: Id, key: Id,
        source: &std::sync::Weak<egui::ColorImage>, frame: u64) -> bool
    {
        self.focus.is_some_and(|(active, last)| active == source_key
            && frame >= last && frame.saturating_sub(last) <= 1)
            && self.accepts(owner, key, source)
    }

    fn take_matching(&mut self, key: Id, source: &std::sync::Weak<egui::ColorImage>) -> Option<FocusArtEntry> {
        let index = self.entries.iter().position(|entry| entry.key == key && entry.source.ptr_eq(source))?;
        self.entries.remove(index)
    }

    fn take_reusable_source(&mut self, source_key: Id, source: &std::sync::Weak<egui::ColorImage>) -> Option<FocusArtEntry> {
        let index = self.entries.iter().position(|entry| entry.source_key == source_key && entry.source.ptr_eq(source))?;
        self.entries.remove(index)
    }

    fn accepts(&self, owner: Id, key: Id, source: &std::sync::Weak<egui::ColorImage>) -> bool {
        self.owner == Some(owner) && self.entries.iter().any(|entry| entry.key == key && entry.source.ptr_eq(source))
    }
}

struct LibraryPosterPaint {
    spread: f32,
    quiet_portrait_edge: bool,
}

/// QAM's one current album uses the same managed AppID image worker and
/// texture loader as the Soundtracks shelf. Neither a new cache nor a URL
/// fallback: if this source is pending/missing, QAM keeps its text card.
pub(super) fn qam_managed_album_cover_texture(
    ui: &Ui, app: &crate::app::SteamApp, current: AppId, rect: Rect,
) -> Option<egui::load::SizedTexture> {
    if current == 0 || app.demo || app.exiting || !rect.intersect(ui.clip_rect()).is_positive()
        || !app.state.has_current_catalog_license(current)
        || !app.state.apps.as_ref()?.get(&current).is_some_and(|row|
            row.app_id == current && local::is_music_kind(&row.kind))
    { return None; }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let installed = if !app.local.installations.is_empty() {
        &app.local.installations
    } else { &app.local.games };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let installed = &app.local.games;
    // A single album tile: the shared source lookup uses the album flag.
    let grid = gap15::Gallery {
        u: 1.0, album: true, edge: 0.0, gap: 0.0, width: rect.width(),
        height: rect.height(), row_gap: 0.0, installed_recent_css: None,
    };
    let scene = gap15::Reference {
        grid, steam_root: &app.local.steam_root, installed: installed.as_slice(), runtime: app._rt.handle(),
    };
    let index = gap15::AlbumInstallIndex::for_grid(scene, [current]);
    let lookup = gap15::album_cover_lookup(ui, scene, Some(&index), current, rect);
    let urls: Vec<_> = lookup.urls.iter().map(String::as_str).collect();
    let (_, texture) = w::cover_texture_first_for_size(ui, rect.size(), &urls);
    texture
}

fn album_index_for_visible<'a>(scene:Option<gap15::Reference<'a>>,games:&[LibraryCapsuleItem],
    visible:impl IntoIterator<Item=usize>)->Option<gap15::AlbumInstallIndex<'a>>{
    let scene=scene.filter(|r|r.grid.album)?;
    Some(gap15::AlbumInstallIndex::for_grid(scene,visible.into_iter().filter_map(|index|
        games.get(index).filter(|item|item.soundtrack).map(|item|item.app_id))))
}

#[allow(clippy::too_many_arguments)]
fn paint_shelf_or_capsule(
    scene: Option<gap15::Reference<'_>>, album_index:Option<&gap15::AlbumInstallIndex<'_>>, game_art: Option<gap15::PortraitArt<'_>>, ui: &Ui,
    base_rect: Rect, paint_rect: Rect, item: &LibraryCapsuleItem, hit: &Hit,
    poster: LibraryPosterPaint, style: SpCapsuleStyle, s: f32, idle: bool,
    portrait_lookup: Option<&gap15::CardArtLookup>,
) -> Rect {
    if let Some(scene) = scene.filter(|r| r.grid.album && item.soundtrack) {
        let lookup = gap15::album_cover_lookup(ui, scene, album_index, item.app_id, base_rect);
        let urls: Vec<&str> = lookup.urls.iter().map(String::as_str).collect();
        let account = game_art.map_or(0, |(_, _, acc)| acc);
        let meta = primitives::CapsuleCoverMeta {
            account,
            app_id: item.app_id,
            kind: primitives::CapsuleCoverKind::Album,
            request_size: base_rect.size(),
            upstream_pending: lookup.pending,
        };
        let placeholder = |p: &Painter, r: Rect| {
            // Disk-only probes are independent: a pending/missing capsule
            // must not mask an already cached header. Never use a parent AppId.
            let px = base_rect.size() * ui.ctx().pixels_per_point();
            let radius = primitives::corner_radius(SpMetrics::RADIUS_SM * s);
            let mut any_loading = false;
            for key in soundtrack_fallback_urls(item.app_id, px) {
                match w::cover_texture_first_for_size(ui, base_rect.size(), &[key.as_str()]) {
                    (w::CoverStatus::Ready, Some(texture))
                        if super::library_material_paint::portrait_texture_live(ui.ctx(), texture) =>
                    {
                        w::paint_cover_texture_at(ui, r, texture, radius);
                        return;
                    }
                    (w::CoverStatus::Loading, _) => {
                        any_loading = true;
                    }
                    _ => {}
                }
            }
            if !any_loading {
                paint_missing_game_title(p, r, &item.title, s, true);
            }
        };
        let treatment = if !hit.focused && hit.glow == 0.0 {
            primitives::CapsuleArtTreatment::OdinHomeIdle
        } else {
            primitives::CapsuleArtTreatment::Standard
        };
        return primitives::sp_capsule_card_with_meta(
            ui, paint_rect, &urls, meta, hit, style, s, 0.0, treatment, placeholder,
        );
    }
    if let Some(lookup) = portrait_lookup {
        paint_game_capsule_with_lookup(ui, base_rect, paint_rect, item, hit, poster, style, s, idle, game_art, lookup)
    } else {
        paint_game_capsule_with_base(ui, base_rect, paint_rect, item, hit, poster, style, s, idle, game_art)
    }
}

#[cfg(test)]
fn paint_game_capsule(
    ui: &Ui,
    rect: Rect,
    item: &LibraryCapsuleItem,
    hit: &Hit,
    poster: LibraryPosterPaint,
    style: SpCapsuleStyle,
    s: f32,
) -> Rect {
    paint_game_capsule_scoped(ui, rect, item, hit, poster, style, s, false, None)
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn paint_game_capsule_scoped(
    ui: &Ui, rect: Rect, item: &LibraryCapsuleItem, hit: &Hit,
    poster: LibraryPosterPaint, style: SpCapsuleStyle, s: f32, gap5_idle: bool,
    game_art: Option<gap15::PortraitArt<'_>>,
) -> Rect {
    paint_game_capsule_with_base(ui, rect, rect, item, hit, poster, style, s, gap5_idle, game_art)
}

#[allow(clippy::too_many_arguments)]
fn paint_game_capsule_with_base(
    ui: &Ui, base_rect: Rect, paint_rect: Rect, item: &LibraryCapsuleItem, hit: &Hit,
    poster: LibraryPosterPaint, style: SpCapsuleStyle, s: f32, gap5_idle: bool,
    game_art: Option<gap15::PortraitArt<'_>>,
) -> Rect {
    // Always key density (`prefer_2x`) and `#sir-fit=` sizing off the invariant
    // unzoomed base card rect so focus zoom / pixel-alignment never mints a new cache key.
    let lookup = gap15::portrait_art(ui, game_art, item.app_id, base_rect);
    paint_game_capsule_with_lookup(ui, base_rect, paint_rect, item, hit, poster, style, s, gap5_idle, game_art, &lookup)
}

const LIBRARY_CUSTOM_ART_PREFIX: &str = "file:///aurora-local-art/";

fn library_cover_uri_live(uri: &str) -> bool {
    !uri.starts_with(LIBRARY_CUSTOM_ART_PREFIX) || crate::local_art::is_registered_uri(uri)
}

fn library_portrait_probe(
    probe: gap15::CardArtProbe,
    custom: Option<&str>,
) -> gap15::CardArtProbe {
    let Some(custom) = custom else { return probe; };
    // Only the exact registered custom revision may supply a retained
    // texture across size buckets. Reset uses the original stock key;
    // sized aliases of the retired custom URI cannot supply that entry.
    let source = Id::new(("library-custom-portrait", probe.source(), custom));
    if probe.is_pending() { gap15::CardArtProbe::Pending(source) }
    else { gap15::CardArtProbe::Checked(source) }
}

#[allow(clippy::too_many_arguments)]
fn paint_game_capsule_with_lookup(
    ui: &Ui, base_rect: Rect, paint_rect: Rect, item: &LibraryCapsuleItem, hit: &Hit,
    poster: LibraryPosterPaint, style: SpCapsuleStyle, s: f32, gap5_idle: bool,
    game_art: Option<gap15::PortraitArt<'_>>, lookup: &gap15::CardArtLookup,
) -> Rect {
    // A source can retire between lookup and paint. Drop that exact URI
    // rather than asking the texture loader to return a cached alias of it.
    let chain: Vec<_> = lookup.urls.iter().map(String::as_str)
        .filter(|uri| library_cover_uri_live(uri)).collect();
    let custom = chain.first().copied().filter(|uri| uri.starts_with(LIBRARY_CUSTOM_ART_PREFIX));
    let account = game_art.map_or(0, |(_, _, acc)| acc);
    let meta = primitives::CapsuleCoverMeta {
        account,
        app_id: item.app_id,
        kind: primitives::CapsuleCoverKind::Portrait,
        request_size: base_rect.size(),
        upstream_pending: library_portrait_probe(lookup.pending, custom),
    };
    let quiet_portrait_edge = poster.quiet_portrait_edge && poster.spread == 0.0;
    let placeholder = |p: &Painter, shown: Rect| {
        if poster.spread != 0.0 {
            return;
        }
        paint_missing_game_title(p, shown, &item.title, s, item.soundtrack);
    };
    let (treatment, spread) = if quiet_portrait_edge && !hit.focused && hit.glow == 0.0 {
        // Official o-34 ordinary posters have no heavy interior rim. Reuse
        // the single-physical-pixel edge; the shared painter still requires
        // a ready portrait, so pending/placeholder/fallback art keeps its edge.
        if gap5_idle {
            (primitives::CapsuleArtTreatment::OdinLibraryMeasuredIdle, 0.0)
        } else {
            (primitives::CapsuleArtTreatment::OdinLibraryIdle, 0.0)
        }
    } else {
        (primitives::CapsuleArtTreatment::Standard, poster.spread)
    };
    primitives::sp_capsule_card_with_meta(
        ui, paint_rect, &chain, meta, hit, style, s, spread, treatment, placeholder,
    )
}

fn soundtrack_fallback_urls(app_id: AppId, px: egui::Vec2) -> [String; 2] {
    [art::capsule(app_id), art::header(app_id)].map(|url| {
        format!("{}{}", crate::image_cache::CACHED_ART_PREFIX, w::sized_url(&url, px, true))
    })
}

fn missing_title_job(_p: &Painter, title: &str, s: f32, width: f32, ink: Color32, soundtrack: bool) -> LayoutJob {
    let font = w::font_bold(18.0 * s);
    let mut job = LayoutJob::simple(title.to_owned(), font, ink, width);
    job.wrap.max_rows = if soundtrack { 3 } else { 2 };
    // The layout engine already falls back to a character boundary for a
    // truly overwide word. Do not globally split its ordinary neighbours.
    job.wrap.break_anywhere = !soundtrack;
    job.wrap.overflow_character = Some('\u{2026}');
    job.halign = egui::Align::Center;
    job
}

fn paint_missing_game_title(p: &Painter, shown: Rect, title: &str, scale: f32, soundtrack: bool) {
    if title.trim().is_empty() || !shown.is_positive() {
        return;
    }
    let s = primitives::sanitize_scale(scale);
    let inset = (12.0 * s).min(shown.width() * 0.12).min(shown.height() * 0.12);
    let area = shown.shrink(inset);
    let clip = p.clip_rect().intersect(area);
    if !clip.is_positive() {
        return;
    }
    let ink = SpPalette::HIGH_EMPHASIS;
    let title_scale = s
        .min((area.height() * 0.36) / 18.0)
        .min((area.width() * 0.34) / 18.0)
        .max(0.25);
    let galley = p.layout_job(missing_title_job(p, title, title_scale, area.width(), ink, soundtrack));
    let pos = pos2(area.center().x, (area.center().y - 0.5 * galley.size().y).max(area.top()));
    p.with_clip_rect(clip).galley(pos, galley, ink);
}

// Keep the shared Recent badge ABI for existing headless and non-Library
// users. The corner ribbon and download ring are separately derived from this live Library row.
#[derive(Clone, Copy)]
struct LiveLibraryBadges {
    standard: gallery_paint::RecentBadgeState,
    demo: bool,
    download: Option<gallery_paint::DownloadRingBadge>,
}

/// Verified live family pool and active transfer only. Missing/offline/ambiguous
/// rows never show a guessed count or progress, and installation does not imply compatibility.
fn live_card_badges(state: Option<&client::state::State>, item: &LibraryCapsuleItem) -> LiveLibraryBadges {
    let group_count = u8::try_from(item.family_copy_count(state)).ok().filter(|&n| n >= 2);
    let steam_os_compatible = !item.soundtrack && item.app_id != 0
        && !model::art::is_shortcut_app_id(item.app_id)
        && state
            .and_then(|s| s.apps.as_ref()?.get(&item.app_id))
            .is_some_and(|o| o.app_id == item.app_id && o.steamos_compat == 2);
    // Steam's real DemoBanner requires typed demo metadata and a parent.
    // A cached title, install bit, non-Steam shortcut or old account row is
    // not that evidence. The catalogue witness is read-only: never used to
    // gain launch, purchase or other permission in this paint path.
    let demo = !item.soundtrack && item.app_id != 0 && !model::art::is_shortcut_app_id(item.app_id)
        && state.is_some_and(|state| {
            state.has_current_catalog_license(item.app_id)
                && state.apps.as_ref().and_then(|apps| apps.get(&item.app_id))
                    .is_some_and(|row| row.app_id == item.app_id && row.kind == "demo"
                        && row.parent.is_some_and(|parent| parent != 0 && parent != item.app_id))
        });
    let download = if item.soundtrack || item.app_id == 0 || model::art::is_shortcut_app_id(item.app_id) {
        None
    } else {
        state.filter(|s| s.steam_id != 0 && s.phase == client::state::Phase::LoggedIn).and_then(|s| {
            if let Some(d) = s.downloads.get(&item.app_id)
                .filter(|d| d.app_id == item.app_id
                    && !matches!(d.phase, model::DownloadPhase::Done | model::DownloadPhase::Failed))
            {
                let (done, total) = d.shown();
                let progress = (total > 0 && done <= total).then(|| (done as f32 / total as f32).clamp(0.0, 1.0));
                Some(gallery_paint::DownloadRingBadge { progress, paused: d.paused })
            } else if s.download_queue.contains(&item.app_id) {
                Some(gallery_paint::DownloadRingBadge { progress: None, paused: false })
            } else {
                None
            }
        })
    };
    LiveLibraryBadges {
        standard: gallery_paint::RecentBadgeState {
            controller_full: !item.soundtrack && item.full_controller,
            steam_os_compatible,
            group_count,
        },
        demo,
        download,
    }
}

fn live_deck_status(item: &LibraryCapsuleItem) -> Option<gallery_paint::LibraryDeckMark> {
    if item.soundtrack || item.app_id == 0 || model::art::is_shortcut_app_id(item.app_id) {
        return None;
    }
    match item.deck_badge {
        CapsuleDeckBadge::Verified => Some(gallery_paint::LibraryDeckMark::Verified),
        CapsuleDeckBadge::Playable => Some(gallery_paint::LibraryDeckMark::Playable),
        CapsuleDeckBadge::Unsupported => Some(gallery_paint::LibraryDeckMark::Unsupported),
        CapsuleDeckBadge::None => None,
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
    back_id: Id,
    name: &str,
    activation: &mut LibraryCardActivation,
    count: usize,
    s: f32,
) -> (f32, Option<LibraryAction>) {
    let row_h = paint::row_height(44.0, s);
    let back_label = t!("Back");
    let back_w = (paint::text_width(ui.painter(), back_label, w::font_semibold(14.0 * s)) + 52.0 * s)
        .max(96.0 * s).min(width);
    let back_rect = Rect::from_min_size(pos2(left, top), vec2(back_w, row_h));
    let previous_focus = (bp.focus.current, bp.focus.by_pointer);
    let hit = primitives::sp_button(
        ui,
        &mut bp.focus,
        back_id,
        back_rect,
        clip,
        Some(icons::CARET_LEFT),
        back_label,
        SpButtonKind::Neutral,
        None,
        s,
    );

    // Keep the live count visible even when the title ellipsizes. At narrow
    // widths use a second row rather than competing with the Back hit target.
    let font = w::font_bold(SpTypography::PAGE_TITLE * s);
    let counter = format!("({count})");
    let gap = (16.0 * s).min(width * 0.075);
    let count_w = paint::text_width(ui.painter(), &counter, font.clone()).min(width);
    let on_same_row = width - back_w - count_w - 2.0 * gap >= 80.0 * s;
    let title_x = if on_same_row { back_rect.right() + gap } else { left };
    let title_y = if on_same_row { back_rect.center().y } else { back_rect.bottom() + gap + row_h * 0.5 };
    let count_x = left + width - count_w;
    let title_max_w = count_x - gap - title_x;
    let painter = ui.painter().with_clip_rect(clip);
    if title_max_w > 0.0 {
        paint::line(&painter, pos2(title_x, title_y), Align2::LEFT_CENTER,
            &name.to_uppercase(), font.clone(), SpPalette::HIGH_EMPHASIS, title_max_w);
    }
    paint::line(&painter, pos2(count_x, title_y), Align2::LEFT_CENTER,
        &counter, font, SpPalette::HIGH_EMPHASIS, count_w);

    // Back keeps its logical identity, but a press from an empty section
    // must not exit a refilled collection (or vice versa) before the grid
    // gets a chance to restore the member that owned focus.
    let settled = activation.allow(bp, ui, back_id.with(count == 0), back_rect, clip, &hit);
    let action = (settled && !bp.focus.moved).then_some(LibraryAction::ExitCollection);
    if !settled && hit.response.as_ref().is_some_and(|r| r.clicked()) && previous_focus.0 != Some(back_id) {
        bp.focus.current = previous_focus.0;
        bp.focus.by_pointer = previous_focus.1;
        ui.ctx().request_repaint();
    }
    let bottom = if on_same_row { back_rect.bottom() } else { title_y + row_h * 0.5 };
    (bottom + 16.0 * s, action)
}

#[allow(clippy::too_many_arguments)]
fn draw_collections_grid(
    bp: &mut BigPicture,
    ui: &Ui,
    view: Rect,
    left: f32,
    mut y: f32,
    width: f32,
    clip: Rect,
    model: &LibraryModel,
    cards: RootCollectionView<'_>,
    activation: &mut LibraryCardActivation,
    reduced_motion: bool,
    s: f32,
    reference: Option<CollectionGrid>,
) -> (f32, Option<LibraryAction>) {
    let mut action = None;

    if model.can_manage_local_collections {
        let label = t!("Local collections");
        let natural = paint::text_width(ui.painter(), label, w::font_semibold(14.0 * s)) + 56.0 * s;
        let side_slot = reference.and_then(|g| g.manager_slot(width, natural));
        let (offset, btn_w) = side_slot.unwrap_or((0.0, natural.max(180.0 * s).min(width)));
        let btn_h = paint::row_height(44.0, s);
        let btn_rect = Rect::from_min_size(pos2(left + offset, y), vec2(btn_w, btn_h));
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
        if side_slot.is_none() {
            y = btn_rect.bottom() + 14.0 * s;
        }
    }

    if cards.is_empty() {
        let (bottom, empty_action) = draw_empty_state(bp, ui, left, y, width, clip.intersect(view), model, s, activation);
        return (bottom, action.or(empty_action));
    }

    let (gap, cols, card_w, collage_h, meta_h) = if let Some(g) = reference {
        // Preserve a separate label/count/ownership band instead of compositing
        // names into cover art. The live, possibly missing, collage remains a 2x2.
        (g.gap, CollectionGrid::COLS, g.side, g.side - g.meta, g.meta)
    } else {
        let gap = 16.0 * s;
        let target_w = 280.0 * s;
        let cols = (((width + gap) / (target_w + gap)).floor() as usize).clamp(1, 5);
        let card_w = ((width - gap * (cols.saturating_sub(1) as f32)) / cols as f32).max(160.0 * s);
        (gap, cols, card_w, (card_w * 0.68).max(120.0 * s), 56.0 * s)
    };
    let card_h = collage_h + meta_h;
    let row_h = card_h + gap;
    let cr = primitives::corner_radius(SpMetrics::RADIUS_SM * s);

    if !model.search_open && let Some(first) = cards.get(0) {
        bp.preferred = Some(collection_card_id(&first.key));
    }

    // Offscreen focus rectangles still participate in controller navigation;
    // keep the second paint pass proportional only to its clipped row band.
    let mut cells = Vec::new();
    for (idx, col_card) in cards.iter().enumerate() {
        let row = idx / cols;
        let col = idx % cols;
        let rect = Rect::from_min_size(
            pos2(left + col as f32 * (card_w + gap), y + row as f32 * row_h),
            vec2(card_w, card_h),
        );
        let id = collection_card_id(&col_card.key);
        let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
        if col_card.key.is_explicit_dynamic()
            && let Some(response) = hit.response.as_ref()
        {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button,ui.is_enabled(),
                collection_accessible_name(col_card)));
        }
        let qa_rect = rect.intersect(clip);
        if qa_rect.is_positive() {
            super::super::qa_state::record_focus_label(id, qa_rect, &col_card.name);
        }
        if activation.accepts_owner(col_card.key.owner())
            && activation.allow(bp, ui, id, rect, clip.intersect(view), &hit) && action.is_none()
        {
            action = Some(LibraryAction::OpenCollection(
                col_card.key.clone(),
                col_card.name.clone(),
            ));
        }
        if rect.bottom() + row_h > clip.top() && rect.top() - row_h < clip.bottom() {
            cells.push((col_card, rect, hit));
        }
    }

    // The moving first row dims only where its *actual* live collage crosses the viewport edge.
    // Retain the original IDs, hit bounds and two-pass stacking; do not darken an unscrolled card.
    let gap7_u = if ui.is_enabled() && ui.opacity() >= 0.99 {
        super::super::settings::gap7_view_unit(bp, ui.ctx(), view, s)
    } else { None };
    let shade = |shown: Rect| {
        let Some(height) = gap7_u.and_then(|u| super::super::settings::gap7::top_shade(
            shown.top(), shown.bottom(), clip.top(), u)) else { return; };
        let bounds = Rect::from_min_max(pos2(shown.left(), clip.top()),pos2(shown.right(),clip.top()+height));
        let mut mesh = egui::Mesh::default();
        let dark = Color32::from_black_alpha(115);
        mesh.colored_vertex(bounds.left_top(), dark);
        mesh.colored_vertex(bounds.right_top(), dark);
        mesh.colored_vertex(bounds.right_bottom(), Color32::TRANSPARENT);
        mesh.colored_vertex(bounds.left_bottom(), Color32::TRANSPARENT);
        mesh.add_triangle(0, 1, 2); mesh.add_triangle(0, 2, 3);
        ui.painter().with_clip_rect(clip.intersect(shown)).add(egui::Shape::mesh(mesh));
    };
    let mut focused_idx = None;
    for (entry_idx, &(card, rect, ref hit)) in cells.iter().enumerate() {
        if hit.focused {
            focused_idx = Some(entry_idx);
            continue;
        }
        let shown = paint_collection_collage_card(ui, rect, card, hit, collage_h / card_h, cr, reduced_motion, s);
        shade(shown);
    }
    if let Some(entry_idx) = focused_idx {
        let (card, rect, ref hit) = cells[entry_idx];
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
        shade(shown);
        if reference.is_some() {
            bp.focus.ring_around_clipped(shown, SpMetrics::RADIUS_SM * s, clip);
        } else {
            bp.focus.ring_around(shown, SpMetrics::RADIUS_SM * s);
        }
    }

    let rows = cards.len().div_ceil(cols);
    (y + rows as f32 * row_h, action)
}

// One explicit entry shared by both root layouts, outside the normal
// collection cards and the manager action. Position/visual parity is still
// pending a same-state capture; no guessed official collection ID is added.
fn draw_hidden_root_entry(bp: &mut BigPicture, ui: &Ui, root: &HiddenRootFrame,
    activation: &mut LibraryCardActivation, left: f32, y: f32, width: f32,
    clip: Rect, s: f32, no_other_action: bool) -> f32 {
    let id = hidden_root_paint_id();
    let rect = Rect::from_min_size(pos2(left,y+16.0*s),
        vec2(width.min((380.0*s).max(paint::MIN_HIT_TARGET_PX)),paint::row_height(44.0,s)));
    let (owner,_,_,_,count) = root.scope;
    let actionable = root.active && count.is_some() && no_other_action && ui.is_enabled()
        && ui.is_visible() && ui.opacity() >= 0.99 && !ui.ctx().will_discard()
        && activation.accepts_owner(owner)
        && rect.width() >= paint::MIN_HIT_TARGET_PX
        && !ui.input(|i| i.key_pressed(egui::Key::Escape));
    if actionable {
        let label = format!("{} ({})",t!("Hidden"),count.unwrap_or_default());
        let hit = primitives::sp_button(ui,&mut bp.focus,id,rect,clip,None,&label,
            SpButtonKind::Neutral,None,s);
        if bp.focus.exists(id) { root.registered.set(Some((rect,clip))); }
        if activation.allow(bp,ui,id,rect,clip,&hit) {
            root.accepted.set(Some((ui.ctx().cumulative_frame_nr(),ui.ctx().cumulative_pass_nr())));
        }
    } else {
        // Retire an old pointer lease on covered/discarded/unavailable paint.
        activation.paint.visible(id,rect,false);
        if root.recovering && count.is_some() {
            let _ = bp.focus.item(ui,id,rect,Rect::NOTHING,Place::Page);
            if bp.focus.exists(id) { root.registered.set(Some((rect,clip))); }
        }
        let value = count.map(|count| count.to_string()).unwrap_or_else(|| t!("Unavailable").to_owned());
        primitives::sp_row_info(ui.painter(),rect,t!("Hidden"),&value,s);
    }
    rect.bottom()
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
        let native = |app_id| {
            let header_u = art::header(app_id);
            let cap_u = art::capsule(app_id);
            w::paint_cover_first(ui, cell, &[header_u.as_str(), cap_u.as_str()], CornerRadius::ZERO)
        };
        let painted = if !card.typed_collage.is_empty() {
            match card.typed_collage.get(slot) {
                Some(CollectionCollageTile::Steam(id)) => native(*id),
                Some(CollectionCollageTile::Shortcut { title, cover }) => {
                    if resolve_shortcut_cover_url(cover.as_deref()).is_some_and(|url|
                        w::paint_cover_first(ui, cell, &[url.as_str()], CornerRadius::ZERO)) { true }
                    else {
                        ui.painter().rect_filled(cell, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_3);
                        paint::line(ui.painter(), cell.center(), Align2::CENTER_CENTER, title,
                            w::font(12.0*s), SpPalette::FIELD_LABEL, (cell.width()-8.0*s).max(1.0));
                        true
                    }
                },
                None => false,
            }
        } else if let Some(&app_id) = card.collage_apps.get(slot).filter(|id| **id != 0) {
            native(app_id)
        } else { false };
        if !painted {
            let p = ui.painter();
            p.rect_filled(cell, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_3);
            w::gradient(p, cell, SpPalette::GREYNEUTRAL_5, SpPalette::GREYNEUTRAL_2, false);
        }
    }

    // Bottom collection metadata band (strictly outside any game capsule).
    let p = ui.painter();
    let pad_x = 12.0 * s;
    let count_text = collection_count_text(card.count,card.eligible_total);
    let count_str = if card.typed_missing > 0 {
        format!("{} · {} {}", count_text, card.typed_missing, t!("Unavailable"))
    } else { count_text };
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
            CollectionKey::LocalGroup { .. } => t!("Local"),
            #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
            CollectionKey::DeviceDynamic { .. } | CollectionKey::AccountDynamic { .. } => t!("Read-only"),
            CollectionKey::LocalStaticSnapshot { .. } => t!("Local"),
            CollectionKey::AccountStatic { .. } => "Steam",
        }
    };
    let badge = paint_collection_dynamic_badge(p,&card.key,
        Rect::from_min_max(pos2(shown.left(),mosaic_rect.bottom()+28.0*s),shown.max),s);
    let origin_right = badge.map_or(shown.right()-pad_x,|r|r.left()-6.0*s);
    paint::line(
        p,
        pos2(shown.left() + pad_x, mosaic_rect.bottom() + 33.0 * s),
        Align2::LEFT_TOP,
        origin_label,
        w::font(SpTypography::FIELD_DESC * s),
        SpPalette::LABEL_SUBTEXT,
        (origin_right-shown.left()-pad_x).max(1.0),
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

fn is_typed_collection(model: &LibraryModel) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    { matches!(model.drilled_collection.as_ref(), Some((CollectionKey::LocalGroup { .. }, _))) }
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { let _ = model; false }
}

fn collection_member_action(model: &LibraryModel, id: Id, fallback: LibraryAction) -> Option<LibraryAction> {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if is_typed_collection(model) {
        let collection = model.drilled_collection.as_ref()?.0.clone();
        return model.typed_members.get(&id).cloned().map(|member| LibraryAction::OpenCollectionMember { collection, member });
    }
    let _ = (model,id);
    Some(fallback)
}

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

// Match the neutral sp_button label face; the allowance covers both pads, icon and gap.
fn program_cta_width(p: &Painter, label: &str, s: f32, width: f32) -> f32 {
    (paint::text_width(p, label, w::font_bold(SpTypography::FIELD_LABEL * s)) + 64.0 * s)
        .max(180.0 * s).min(width)
}

// Both visible entry points issue the same observed source/revision ticket.
fn library_import_action(
    model: &LibraryModel, source: super::super::shortcuts::ImportOrigin,
) -> Option<LibraryAction> {
    use super::super::shortcuts::LibraryImportTicket;
    let scope = model.import_scope?;
    if model.filter_scope != Some(scope.parent) || scope.parent.owner == 0 {
        return None;
    }
    Some(LibraryAction::OpenImportShortcuts(LibraryImportTicket {
        scope, revision: model.shortcut_revision, source,
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShortcutHistoryFact {
    Last(u64),
    Unrecorded,
    Unknown,
    Importable,
}

impl ShortcutHistoryFact {
    fn for_card(row: &LibraryShortcutItem, owner: Option<u64>, now: Option<u64>) -> Self {
        use crate::bigpicture::shortcuts::NonSteamLaunchHistory as History;
        if row.needs_import {
            return Self::Importable;
        }
        if row.owner == 0 || owner != Some(row.owner) {
            return Self::Unknown;
        }
        match row.history {
            Some(History::LastLaunch(unix)) =>
                recent_card_timestamp(Some(unix), now).map_or(Self::Unknown, Self::Last),
            Some(History::Unrecorded) => Self::Unrecorded,
            None => Self::Unknown,
        }
    }

    fn sort_key(self) -> (u8, std::cmp::Reverse<u64>) {
        let (rank, stamp) = match self {
            Self::Last(unix) => (0, unix),
            Self::Unrecorded => (1, 0),
            Self::Unknown => (2, 0),
            Self::Importable => (3, 0),
        };
        (rank, std::cmp::Reverse(stamp))
    }

    fn caption(self, today: Option<RecentCalendarDay>) -> Option<std::borrow::Cow<'static, str>> {
        match self {
            Self::Last(unix) => Some(format_recent_card_date(unix, today)),
            Self::Unrecorded => Some(shortcut_unrecorded_label().into()),
            Self::Unknown => Some(t!("Unknown").into()),
            Self::Importable => None,
        }
    }
}

fn shortcut_unrecorded_label() -> &'static str {
    use i18n::Lang::*;
    // Absence of a local observation does NOT prove that this app never ran.
    match i18n::language() {
        English => "No local history",
        SimplifiedChinese => "本机无记录",
        Russian => "Нет локальной истории",
        French => "Aucun historique local",
        Spanish => "Sin historial local",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShortcutHistoryGroup {
    Played(gap15::Section),
    Unrecorded,
    Unknown,
    Importable,
}

impl ShortcutHistoryGroup {
    fn label(self) -> String {
        match self {
            Self::Played(section) => gap15::heading(section).unwrap_or_else(|| t!("Last played date|library-sort").into()).into_owned(),
            Self::Unrecorded => shortcut_unrecorded_label().into(),
            Self::Unknown => t!("Unknown").into(),
            Self::Importable => t!("Available to import").into(),
        }
    }
}

fn shortcut_year_month(unix: u64) -> Option<(i32, u8)> {
    if let Some(day) = local_recent_day(unix) {
        return Some((day.year, day.month));
    }
    // Same absolute-calendar fallback as the date caption on non-Linux hosts.
    let (year, month, _) = ui::calendar_date(unix);
    Some((i32::try_from(year).ok()?, u8::try_from(month).ok()?))
}

fn shortcut_cover_id(row: &LibraryShortcutItem) -> Id {
    Id::unique(("bp-steam-lib-shortcut-cover", row.owner, row.focus_id))
}

fn shortcut_clear_cover_id(row: &LibraryShortcutItem) -> Id {
    Id::unique(("bp-steam-lib-shortcut-clear", row.owner, row.focus_id))
}

fn shortcut_stop_id(row: &LibraryShortcutItem, owner: u64, launch_id: u64) -> Id {
    Id::unique(("bp-steam-lib-shortcut-stop", row.focus_id, owner, launch_id))
}

fn shortcut_footer_ids(row: &LibraryShortcutItem) -> [Option<Id>; 2] {
    if row.needs_import { return [None, None]; }
    match row.stop {
        Some(ShortcutStop::Ready { owner, launch_id }) => [
            Some(shortcut_stop_id(row, owner, launch_id)), None,
        ],
        Some(ShortcutStop::Pending { .. } | ShortcutStop::Unconfirmed { .. }) => [None, None],
        None => [Some(shortcut_cover_id(row)),
            row.has_custom_cover.then(|| shortcut_clear_cover_id(row))],
    }
}

struct ShortcutTile {
    source: usize,
    row: usize,
    col: usize,
    top: f32,
    // Only Recent uses history in the layout. Other orders read captions
    // at the current clock for the handful of painted cards.
    dated_fact: Option<ShortcutHistoryFact>,
}

struct ShortcutGridPlan {
    tiles: Vec<ShortcutTile>,
    rows: Vec<(usize, f32)>,
    headings: Vec<(ShortcutHistoryGroup, f32)>,
    height: f32,
    index: std::collections::HashMap<Id, usize>,
    footer_index: std::collections::HashMap<Id, usize>,
    future_at: Option<u64>,
}

impl ShortcutGridPlan {
    fn index_for_focus(&self, id: Id, compact: bool) -> Option<usize> {
        self.index.get(&id).or_else(|| (!compact).then(|| self.footer_index.get(&id)).flatten()).copied()
    }

    fn row_range(&self, start: usize, end: usize) -> std::ops::Range<usize> {
        let first = |row| self.rows.get(row).map_or(self.tiles.len(), |&(i, _)| i);
        first(start)..first(end)
    }

    // The true rows straddling the current viewport, first-page destination
    // and the real focused row with its adjacent rows. Use screen-space math
    // identical to the paint test, even after a far rewind or a group break.
    fn registration_ranges(
        &self, top: f32, clip: Rect, row_h: f32, focus: Option<Id>, compact: bool,
    ) -> [std::ops::Range<usize>; 4] {
        let visible = if clip.is_positive() && primitives::rect_is_finite(clip) && top.is_finite() {
            let start = self.rows.partition_point(|&(_, y)| (top + y) + row_h <= clip.top());
            let end = self.rows.partition_point(|&(_, y)| (top + y) - row_h < clip.bottom());
            self.row_range(start.min(end), end)
        } else { 0..0 };
        let focused = focus.and_then(|id| self.index_for_focus(id, compact)).map_or(0..0, |i| {
            let row = self.tiles[i].row;
            self.row_range(row.saturating_sub(1), row + 2)
        });
        [visible, self.row_range(0, 1), focused, 0..0]
    }
}

struct ShortcutGridCache {
    source: std::sync::Weak<LibraryModel>,
    stamp: ShortcutGridStamp,
    built_at: Option<u64>,
    plan: std::sync::Arc<ShortcutGridPlan>,
}

#[derive(PartialEq)]
struct ShortcutGridStamp {
    view: Rect,
    scale: u32,
    pixels: u32,
    compact: bool,
    cols: usize,
    row_h: u32,
    header_h: u32,
    scope: Option<FilterScope>,
    projection: ShortcutView,
    revision: u64,
    month: Option<(i32, u8)>,
    tz: Option<std::ffi::OsString>,
    host_zone: Option<String>,
}

fn shortcut_grid_plan(
    shortcuts: &[LibraryShortcutItem], sort: ShortcutSort, owner: Option<u64>, now: Option<u64>,
    cols: usize, row_h: f32, header_h: f32, compact: bool,
) -> ShortcutGridPlan {
    use crate::bigpicture::shortcuts::NonSteamLaunchHistory as History;
    let recent = sort == ShortcutSort::Recent;
    let month = now.and_then(shortcut_year_month);
    let group = |fact| match fact {
        ShortcutHistoryFact::Last(unix) => ShortcutHistoryGroup::Played(gap15::dated_bucket(
            shortcut_year_month(unix), month, gap15::Section::Recent,
        )),
        ShortcutHistoryFact::Unrecorded => ShortcutHistoryGroup::Unrecorded,
        ShortcutHistoryFact::Unknown => ShortcutHistoryGroup::Unknown,
        ShortcutHistoryFact::Importable => ShortcutHistoryGroup::Importable,
    };
    let mut ordered = Vec::new();
    let mut future_at = None;
    if recent {
        ordered.reserve(shortcuts.len());
        for (i, row) in shortcuts.iter().enumerate() {
            if owner == Some(row.owner) && row.owner != 0 && !row.needs_import
                && let (Some(History::LastLaunch(next)), Some(limit)) = (row.history, now)
                && next > limit
            {
                future_at = Some(future_at.map_or(next, |old: u64| old.min(next)));
            }
            ordered.push((i, ShortcutHistoryFact::for_card(row, owner, now)));
        }
        // Stable ties retain library order. Other modes keep the host's order.
        ordered.sort_by_key(|(_, fact)| fact.sort_key());
    }
    let order = ordered.into_iter().map(|(i, fact)| (i, Some(fact)))
        .chain((0..if recent { 0 } else { shortcuts.len() }).map(|i| (i, None)));
    let mut previous = None;
    let mut col = 0;
    let mut top = 0.0;
    let mut headings = Vec::new();
    let mut tiles = Vec::with_capacity(shortcuts.len());
    let mut rows = Vec::new();
    let mut index = std::collections::HashMap::with_capacity(shortcuts.len());
    let mut footer_index = std::collections::HashMap::new();
    for (source, dated_fact) in order {
        if let Some(fact) = dated_fact {
            let next = group(fact);
            if previous != Some(next) {
                if col != 0 { top += row_h; col = 0; }
                headings.push((next, top));
                top += header_h;
                previous = Some(next);
            }
        }
        if col == 0 {
            rows.push((tiles.len(), top));
        }
        let item = &shortcuts[source];
        index.entry(item.focus_id).or_insert(tiles.len());
        if !compact {
            for id in shortcut_footer_ids(item).into_iter().flatten() {
                footer_index.entry(id).or_insert(tiles.len());
            }
        }
        tiles.push(ShortcutTile { source, row: rows.len() - 1, col, top, dated_fact });
        col += 1;
        if col == cols {
            col = 0;
            top += row_h;
        }
    }
    ShortcutGridPlan {
        tiles, rows, headings, height: if col == 0 { top } else { top + row_h },
        index, footer_index, future_at,
    }
}

fn shortcut_grid_cache_key(ui: &Ui, in_game: bool) -> Id {
    Id::unique(("bp-shortcut-grid-plan", ui.ctx().viewport_id(), in_game))
}

#[allow(clippy::too_many_arguments)]
fn live_shortcut_grid_plan(
    ui: &Ui, in_game: bool, input: &LibraryDrawInput<'_>, model: &LibraryModel, owner: Option<u64>,
    cols: usize, row_h: f32, header_h: f32, scale: f32, compact: bool,
) -> std::sync::Arc<ShortcutGridPlan> {
    let recent = model.shortcut_view.sort == ShortcutSort::Recent;
    let now = input.wall_unix.filter(|_| recent);
    let build = || std::sync::Arc::new(shortcut_grid_plan(
        &model.shortcuts, model.shortcut_view.sort, owner, now, cols, row_h, header_h, compact,
    ));
    let key = shortcut_grid_cache_key(ui, in_game);
    // Retain one plan per surface and viewport; only the exact current
    // immutable projection may lend its source indexes (never a length key).
    let Some(source) = input.model_source.filter(|source| std::ptr::eq(source.as_ref(), model))
    else {
        ui.data_mut(|d| d.remove::<std::sync::Arc<ShortcutGridCache>>(key));
        return build();
    };
    let stamp = ShortcutGridStamp {
        view: input.view, scale: scale.to_bits(), pixels: ui.pixels_per_point().to_bits(), compact,
        cols, row_h: row_h.to_bits(), header_h: header_h.to_bits(),
        scope: model.filter_scope, projection: model.shortcut_view, revision: model.shortcut_revision,
        month: now.and_then(shortcut_year_month), tz: recent.then(|| std::env::var_os("TZ")).flatten(),
        host_zone: recent.then(dated_shelf_host_zone).flatten(),
    };
    if let Some(cache) = ui.data(|d| d.get_temp::<std::sync::Arc<ShortcutGridCache>>(key))
        && cache.stamp == stamp
        && cache.source.upgrade().is_some_and(|old| std::sync::Arc::ptr_eq(&old, source))
        && match (cache.built_at, now) {
            (None, None) => true,
            (Some(built), Some(now)) => now >= built && cache.plan.future_at.is_none_or(|time| now < time),
            _ => false,
        }
    {
        return cache.plan.clone();
    }
    let plan = build();
    ui.data_mut(|d| d.insert_temp(key, std::sync::Arc::new(ShortcutGridCache {
        source: std::sync::Arc::downgrade(source), stamp, built_at: now, plan: plan.clone(),
    })));
    plan
}

#[derive(Clone, Copy)]
struct ShortcutGridAnchor {
    scope: FilterScope,
    projection: ShortcutView,
    revision: u64,
    id: Id,
    content_top: f32,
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

    use super::super::shortcuts::{ImportOrigin, steam_import_id};

    let body_clip = clip.intersect(input.view);
    let mut activation = LibraryCardActivation::begin(bp, ui, input, model, "non-steam", false);
    let import_action = |source| library_import_action(model, source);
    let toolbar_import = import_action(ImportOrigin::Toolbar);

    // Only hide inline actions when this native, signed-in Recent view can
    // really open scoped Options. Empty, searching and fallback layouts keep
    // their existing explicit controls.
    let compact = input.shortcut_recent_options && !model.shortcuts.is_empty()
        && !model.search_open && model.search_query.trim().is_empty()
        && model.shortcut_view.sort == ShortcutSort::Recent
        && toolbar_import.is_some();

    let import_label = if compact { t!("Options") } else { t!("Import from Steam") };
    let add_full_label = t!("Add a non-Steam game");
    let add_label = if compact { t!("Add") } else { add_full_label };
    let label_width = |label, pad: f32, min: f32| {
        (paint::text_width(ui.painter(), label, w::font_semibold(14.0 * s)) + pad * s)
            .max(min * s).max(paint::MIN_HIT_TARGET_PX).min(width)
    };
    let import_w = if compact { label_width(import_label, 30.0, 80.0) }
        else { label_width(import_label, 56.0, 180.0) };
    let add_w = if compact { label_width(add_label, 52.0, 64.0) }
        else { program_cta_width(ui.painter(), add_full_label, s, width) };
    let control_h = paint::row_height(if compact { 38.0 } else { 44.0 }, s);
    let control_gap = 10.0 * s;
    let fits_row = import_w + control_gap + add_w <= width;
    let in_heading = compact && import_w + control_gap + add_w + 90.0 * s <= width;
    let header_right = if in_heading { width - import_w - 2.0 * control_gap - add_w } else { width };
    let control_left = if in_heading { left + width - import_w - control_gap - add_w } else { left };
    let import_rect = Rect::from_min_size(pos2(control_left, y), vec2(import_w, control_h));
    let add_origin = if fits_row { pos2(import_rect.right() + control_gap, y) }
        else { pos2(left, import_rect.bottom() + control_gap) };
    let add_rect = Rect::from_min_size(add_origin, vec2(add_w, control_h));

    // The picker already restores this exact toolbar ID. In the populated
    // view that ID is the real Options opener, not a hidden focus sentinel.
    let import_id = steam_import_id();
    if let Some(ticket) = toolbar_import {
        let import_hit = primitives::sp_button(ui, &mut bp.focus, import_id, import_rect, clip,
            (!compact).then_some(icons::DOWNLOAD), import_label, SpButtonKind::Neutral, None, s);
        if let Some(response) = &import_hit.response {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), import_label));
        }
        if activation.allow(bp, ui, import_id.with(compact), import_rect, body_clip, &import_hit) {
            action = Some(if compact { LibraryAction::LibraryOptions } else { ticket });
        }
    } else {
        // Keep the disabled explanation visible, without a gamepad item or
        // activation witness that could outlive its verified import ticket.
        let visible = import_rect.intersect(body_clip).intersect(ui.clip_rect());
        if visible.is_positive() {
            let p = ui.painter().with_clip_rect(visible);
            p.rect_filled(import_rect, primitives::corner_radius(4.0 * s), SpPalette::GREYNEUTRAL_6);
            p.text(import_rect.center(), Align2::CENTER_CENTER, import_label,
                w::font_semibold(14.0 * s), SpPalette::GREYNEUTRAL_11);
            let response = ui.interact(visible, import_id, egui::Sense::hover());
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, false, import_label));
            let _ = response.on_hover_text(t!("Unavailable"));
            paint::qa_record_control(&p, visible, import_label);
        }
    }
    let add_id = super::super::shortcuts::add_program_id();
    let add_hit = primitives::sp_button(ui, &mut bp.focus, add_id, add_rect, clip,
        Some(icons::PLUS), add_label, SpButtonKind::Neutral, None, s);
    if let Some(response) = &add_hit.response {
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), add_full_label));
        if compact { let _ = response.clone().on_hover_text(add_full_label); }
    }
    if activation.allow(bp, ui, add_id, add_rect, body_clip, &add_hit)
        && action.is_none() && let Some(request) = input.create_program
    { request.set(true); }
    if !in_heading { y = add_rect.bottom() + 16.0 * s; }

    if model.shortcuts.is_empty() {
        let key = shortcut_grid_cache_key(ui, bp.in_game());
        ui.data_mut(|d| d.remove::<std::sync::Arc<ShortcutGridCache>>(key));
        let (bottom, empty_action) = draw_empty_state(bp, ui, left, y, width, body_clip, model, s, &mut activation);
        activation.finish(ui);
        return (bottom, action.or(empty_action));
    }

    let cols = metrics.cols;
    let gap = metrics.gap;
    let card_w = metrics.card_w;
    let card_h = metrics.card_h;
    let history_owner = model.filter_scope.map(|scope| scope.owner).filter(|&owner| owner != 0);
    let show_history = history_owner.is_some();
    let meta_h = if show_history { 20.0 * s } else { 0.0 };
    let footer_h = (if compact { 29.0 } else { 74.0 }) * s + meta_h;
    let row_h = card_h + footer_h + gap;
    let header_h = if in_heading { (42.0 * s).max(control_h + 6.0 * s) } else { 42.0 * s };
    let today = input.wall_unix.and_then(local_recent_day);
    let plan = live_shortcut_grid_plan(ui, bp.in_game(), input, model, history_owner,
        cols, row_h, header_h, s, compact);

    let first_heading = plan.headings.partition_point(|&(_, offset)| y + offset + header_h <= body_clip.top());
    let last_heading = plan.headings.partition_point(|&(_, offset)| y + offset < body_clip.bottom());
    for (i, &(group, offset)) in plan.headings[first_heading.min(last_heading)..last_heading].iter().enumerate() {
        let band = Rect::from_min_size(pos2(left, y + offset),
            vec2(if first_heading == 0 && i == 0 { header_right } else { width }, header_h - 6.0 * s));
        if band.intersect(body_clip).is_positive() {
            paint_library_section_header(ui.painter(), band, &group.label(),
                is_high_contrast_ctx(ui.ctx()), s, None);
        }
    }
    if !model.search_open {
        bp.preferred = plan.tiles.first().map(|tile| model.shortcuts[tile.source].focus_id);
    }

    let ranges = plan.registration_ranges(y, body_clip, row_h, bp.focus.current, compact);
    let focus_window = ranges[2].clone();
    let mut visible_cards: Vec<(usize, Rect, Hit)> = Vec::new();
    for i in sparse_library_indices(ranges) {
        let tile = &plan.tiles[i];
        let idx = tile.source;
        let sc = &model.shortcuts[idx];
        let cell_x = left + tile.col as f32 * (card_w + gap);
        let cell_y = y + tile.top;
        let cover_rect = Rect::from_min_size(pos2(cell_x, cell_y), vec2(card_w, card_h));
        let hit = bp.focus.item(ui, sc.focus_id, cover_rect, body_clip, Place::Page);
        let compact_status = if compact {
            match sc.stop {
                Some(ShortcutStop::Ready { owner, .. }) if activation.accepts_owner(owner) => Some(t!("Options")),
                Some(stop) => stop.notice(),
                None => None,
            }
        } else { None };
        if let Some(resp) = &hit.response {
            resp.widget_info(|| {
                if let Some(status) = compact_status {
                    egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), format!("{} · {status}", sc.name))
                } else {
                    egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), &sc.name)
                }
            });
        }
        let qa_rect = cover_rect.intersect(body_clip);
        if qa_rect.is_positive() {
            super::super::qa_state::record_focus_label(sc.focus_id, qa_rect, &sc.name);
        }
        let owner = activation.accepts_owner(sc.owner);
        let show = sc.stop;
        let select_card = owner && activation.allow(bp, ui, sc.focus_id.with((sc.owner, show)),
            cover_rect, body_clip, &hit) && action.is_none();
        if compact && select_card && matches!(sc.stop,
            Some(ShortcutStop::Ready { owner, .. }) if activation.accepts_owner(owner))
        {
            action = Some(LibraryAction::LibraryOptions);
        } else if select_card && sc.stop.is_none() {
            action = if sc.needs_import {
                sc.import_source
                    .filter(|_| model.import_scope.is_some_and(|scope| scope.parent.owner == sc.owner))
                    .and_then(|source| import_action(ImportOrigin::Card(source)))
            } else {
                Some(LibraryAction::OpenShortcut { owner: sc.owner, key: sc.focus_id })
            };
        }

        let near = body_clip.is_positive() && cell_y + row_h > body_clip.top()
            && cell_y - row_h < body_clip.bottom();
        // Retained/adjacent rows register their actual footer controls,
        // not placeholders. Actual clip and the existing activation gate
        // distinguish navigation geometry from a hit or a permitted action.
        if near || (!compact && focus_window.contains(&i)) {
            // Titles and history stay strictly below the 2:3 cover.
            let label_y = cover_rect.bottom() + 8.0 * s;
            if near {
                visible_cards.push((idx, cover_rect, hit));
                paint::line(
                    ui.painter(),
                    pos2(cover_rect.left(), label_y),
                    Align2::LEFT_TOP,
                    &sc.name,
                    w::font_semibold(SpTypography::ACTIVITY_META * s),
                    SpPalette::HIGH_EMPHASIS,
                    card_w,
                );
                let caption = (compact.then(|| sc.stop.and_then(ShortcutStop::notice)).flatten())
                    .map(std::borrow::Cow::Borrowed)
                    .or_else(|| tile.dated_fact
                        .unwrap_or_else(|| ShortcutHistoryFact::for_card(sc, history_owner, input.wall_unix))
                        .caption(today));
                if show_history && let Some(caption) = caption {
                    paint::line(ui.painter(), pos2(cover_rect.left(), label_y + 19.0 * s),
                        Align2::LEFT_TOP, caption.as_ref(), w::font(SpTypography::ACTIVITY_META * s),
                        if is_high_contrast_ctx(ui.ctx()) { Color32::WHITE } else { Color32::from_rgb(174, 182, 194) }, card_w);
                }
            }

            // Compact Recent uses Options and the existing detail/Manage
            // surface. Discovery never changes covers before explicit import.
            if compact || sc.needs_import { continue; }
            let btn_y = label_y + 22.0 * s + meta_h;
            let btn_h = paint::row_height(44.0, s).min(44.0 * s);
            if let Some(stop) = sc.stop {
                let rect = Rect::from_min_size(pos2(cell_x, btn_y), vec2(card_w, btn_h));
                match stop {
                    ShortcutStop::Ready { owner, launch_id } => {
                        let key = sc.focus_id;
                        let id = shortcut_stop_id(sc, owner, launch_id);
                        let label = t!("Stop");
                        let button = primitives::sp_button(ui, &mut bp.focus, id, rect, body_clip,
                            Some(icons::STOP), label, SpButtonKind::Danger, None, s);
                        if let Some(response) = &button.response {
                            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
                        }
                        if rect.intersect(body_clip).is_positive() {
                            super::super::qa_state::record_focus_label(id, rect.intersect(body_clip), label);
                        }
                        // Observe the real stop button even on the frame when the cover
                        // consumes A and redirects focus. The shared gate still consumes
                        // only one action per frame, and the redirect takes priority.
                        let stop_allowed = activation.accepts_owner(owner)
                            && activation.allow(bp, ui, id, rect, body_clip, &button);
                        if select_card {
                            bp.focus.redirect_direction(id);
                            ui.ctx().request_repaint();
                        } else if stop_allowed && action.is_none() {
                            action = Some(LibraryAction::StopShortcut { key, owner, launch_id });
                            bp.focus.redirect_direction(key);
                        }
                    }
                    ShortcutStop::Pending { .. } | ShortcutStop::Unconfirmed { .. } => {
                        let label = stop.notice().unwrap_or_else(|| t!("Unavailable"));
                        paint::line(ui.painter(), rect.center(), Align2::CENTER_CENTER, label,
                            w::font_semibold(SpTypography::ACTIVITY_META * s), SpPalette::HIGH_EMPHASIS, card_w);
                    }
                }
                continue;
            }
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
            let cover_id = shortcut_cover_id(sc);
            let cover_hit = primitives::sp_button(
                ui,
                &mut bp.focus,
                cover_id,
                cover_btn_rect,
                body_clip,
                None,
                cover_label,
                SpButtonKind::Neutral,
                None,
                s,
            );
            if owner && activation.allow(bp, ui, cover_id.with(sc.has_custom_cover), cover_btn_rect,
                body_clip, &cover_hit) && action.is_none()
            {
                action = Some(LibraryAction::SetShortcutCover { owner: sc.owner, key: sc.focus_id });
            }

            if sc.has_custom_cover {
                let clear_rect = Rect::from_min_size(
                    pos2(cover_btn_rect.right() + 6.0 * s, btn_y),
                    vec2(clear_w, btn_h),
                );
                let clear_id = shortcut_clear_cover_id(sc);
                let clear_hit = primitives::sp_button(
                    ui,
                    &mut bp.focus,
                    clear_id,
                    clear_rect,
                    body_clip,
                    None,
                    t!("Clear"),
                    SpButtonKind::Neutral,
                    None,
                    s,
                );
                if owner && activation.allow(bp, ui, clear_id, clear_rect, body_clip, &clear_hit)
                    && action.is_none()
                {
                    action = Some(LibraryAction::ClearShortcutCover { owner: sc.owner, key: sc.focus_id });
                }
            }
        }
    }

    // Retain the current stable focus key through group/row changes. Do not
    // write a scroll anchor while covered, changing owner, or manually scrolling.
    if activation.active && !model.search_open && !bp.focus.by_pointer
        && body_clip.is_positive()
        && let (Some(scope), Some(id)) = (model.filter_scope, bp.focus.current)
        && plan.index_for_focus(id, compact).is_some()
        && let Some((target, Place::Page)) = bp.focus.focused()
    {
        let key = Id::unique(("bp-shortcut-grid-anchor", ui.ctx().viewport_id(), bp.in_game()));
        let content_top = target.top();
        let sc = bp.scroller("page");
        let old = ui.data_mut(|d| {
            let old = d.get_temp::<ShortcutGridAnchor>(key);
            d.insert_temp(key, ShortcutGridAnchor { scope, projection: model.shortcut_view,
                revision: model.shortcut_revision, id, content_top: content_top + sc.pos - body_clip.top() });
            old
        });
        let moved = old.is_some_and(|old| old.scope == scope && old.projection == model.shortcut_view && old.id == id
            && (old.revision != model.shortcut_revision
                || (old.content_top - (content_top + sc.pos - body_clip.top())).abs() > 0.5));
        let manual = input.stick_scroll != 0.0 || (ui.rect_contains_pointer(input.view)
            && ui.input(library_vertical_wheel_active));
        if moved && !manual && (content_top < body_clip.top() || target.bottom() > body_clip.bottom()) {
            let start = content_top + sc.pos - body_clip.top();
            sc.reveal(start, start + target.height(), body_clip.height(), 0.0);
            ui.ctx().request_repaint();
        }
    }

    // Focus::item snapshots are historical: a later cover or footer can take
    // focus during this same registration pass. Reproject the final owner
    // before partitioning, leaving the original hit graph and activation
    // receipts untouched. Keep a lost card's ordinary zoom fade, but never
    // let that stale focused bit hide its portrait or draw its focus sheen.
    let focused_entry = visible_cards.iter().position(|(idx, _, _)|
        bp.focus.current == Some(model.shortcuts[*idx].focus_id));
    let reduced_motion = paint::is_reduced_motion_ctx(ui.ctx());
    for (entry_idx, (_, _, hit)) in visible_cards.iter_mut().enumerate() {
        hit.focused = focused_entry == Some(entry_idx);
        if reduced_motion {
            hit.glow = if hit.focused { 1.0 } else { 0.0 };
        }
    }

    // Two-pass 2:3 cover card paint (ZERO Shape::Text inside any cover rect!).
    // All resting covers in stable registration order, then only the actual
    // final focused cover. A footer owner leaves every cover in the first pass.
    for (entry_idx, &(sc_idx, cover_rect, ref hit)) in visible_cards.iter().enumerate() {
        if focused_entry == Some(entry_idx) {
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
        bp.focus.ring_around_clipped(shown, SpMetrics::RADIUS_SM * s, body_clip);
    }

    activation.finish(ui);
    (y + plan.height, action)
}

// ---------- Empty State ----------
fn compatibility_status(coverage:client::StoreOsCoverage)->Option<&'static str>{
    use client::StoreOsCoverage as C;
    match coverage{
        C::Unknown=>Some(t!("Unknown")),
        C::Loading=>Some(t!("Checking")),
        C::Incomplete=>Some(t!("Incomplete")),
        C::Stale=>Some(t!("Stale")),
        C::Complete=>None,
    }
}
fn compatibility_empty(coverage:client::StoreOsCoverage)->Option<(&'static str,&'static str)>{
    use client::StoreOsCoverage as C;
    match coverage{
        C::Unknown=>Some((t!("SteamOS compatibility unavailable"),t!("Unknown"))),
        C::Loading=>Some((t!("Checking SteamOS compatibility…"),"")),
        C::Incomplete=>Some((t!("SteamOS compatibility incomplete"),t!("Some games could not be checked."))),
        C::Stale=>Some((t!("SteamOS compatibility unavailable"),t!("Compatibility information is out of date."))),
        C::Complete=>None,
    }
}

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
    activation: &mut LibraryCardActivation,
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

    let clear_selection = EmptyClearSelection::from_model(model);
    let compat_empty=(model.active_tab==LibraryTab::GreatOnDeck
        || (ordinary_game_gallery(model.active_tab) && model.steamos_filter==SteamOsFilter::Compatible))
        .then(||compatibility_empty(model.counts.steamos_coverage)).flatten();
    let (title, subtitle) = if let Some(status)=compat_empty { status }
    else if model.loading_library {
        (t!("Loading your library…"), "")
    } else if model.offline_library_empty {
        (t!("You're offline"), t!("No games here"))
    } else if !model.search_query.trim().is_empty() {
        (t!("No matching games"), t!("Try clearing the search filter."))
    } else if model.active_filter_count > 0 {
        (t!("No matching games"), if clear_selection.is_some() { t!("Clear filters") } else { "" })
    } else if model.drilled_collection.is_some() {
        (t!("No games in this collection."), "")
    } else {
        (t!("No games here"), t!("Switch to All games to see everything you own."))
    };

    let title = library_filter_text(p, title, w::font_bold(SpTypography::PAGE_TITLE * s),
        SpPalette::HIGH_EMPHASIS, 0.0, width - 48.0*s);
    let title_pos = Align2::CENTER_CENTER.anchor_size(
        pos2(cx, icon_y + 48.0*s), title.size()).min;
    let mut text_bottom = title_pos.y + title.size().y;
    let text_p = p.with_clip_rect(clip);
    text_p.galley(title_pos, title, SpPalette::HIGH_EMPHASIS);
    if !subtitle.is_empty() {
        let line = library_filter_text(p, subtitle, w::font(SpTypography::FIELD_LABEL * s),
            SpPalette::GREYNEUTRAL_11, 0.0, width - 64.0*s);
        let line_top = (icon_y + 80.0*s - line.size().y/2.0).max(text_bottom + 6.0*s);
        let line_pos = pos2(cx - line.size().x/2.0, line_top);
        text_bottom = line_top + line.size().y;
        text_p.galley(line_pos, line, SpPalette::GREYNEUTRAL_11);
    }

    let mut action = None;
    let mut bottom = (icon_y + 132.0 * s).max(text_bottom + 16.0*s);
    if let Some(selection) = clear_selection {
        let label = t!("Clear filters");
        let btn_w = (paint::text_width(p, label, w::font_semibold(15.0 * s)) + 52.0 * s)
            .max(168.0 * s)
            .min(width);
        let btn_h = paint::row_height(44.0, s);
        let btn_center = (icon_y + 132.0*s).max(text_bottom + 12.0*s + btn_h/2.0);
        let btn_rect = Rect::from_center_size(pos2(cx, btn_center), vec2(btn_w, btn_h));
        let id = Id::unique("bp-steam-lib-empty-clear-filters");
        let previous_focus = (bp.focus.current, bp.focus.by_pointer);
        let hit = primitives::sp_button(
            ui,
            &mut bp.focus,
            id,
            btn_rect,
            clip,
            Some(icons::X),
            label,
            SpButtonKind::Neutral,
            None,
            s,
        );
        if activation.allow_empty_clear(bp, ui, id, btn_rect, clip, &hit, selection) {
            action = Some(LibraryAction::ClearFilters);
        } else if hit.response.as_ref().is_some_and(|r| r.clicked()) && previous_focus.0 != Some(id) {
            // Generic Focus saw the raw click before its scoped receipt was
            // checked. An old release must not steal another control's focus.
            bp.focus.current = previous_focus.0;
            bp.focus.by_pointer = previous_focus.1;
            ui.ctx().request_repaint();
        }
        bottom = btn_rect.bottom() + 24.0 * s;
    }

    (bottom, action)
}

// ---------- Library Sort Menu ----------

// Same-machine official o-35 shows ten rows, each mapped to its own data key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortMenuEntry {
    Mode(LibrarySortMode),
    Collection(CollectionSort),
}

const COLLECTION_SORT_MENU_ENTRIES: [SortMenuEntry; 4] = [
    SortMenuEntry::Collection(CollectionSort::NameAscending),
    SortMenuEntry::Collection(CollectionSort::NameDescending),
    SortMenuEntry::Collection(CollectionSort::CountDescending),
    SortMenuEntry::Collection(CollectionSort::CountAscending),
];

const SORT_MENU_ENTRIES: [SortMenuEntry; 10] = [
    SortMenuEntry::Mode(LibrarySortMode::Title),
    SortMenuEntry::Mode(LibrarySortMode::FriendsPlaying),
    SortMenuEntry::Mode(LibrarySortMode::AchievementCompletion),
    SortMenuEntry::Mode(LibrarySortMode::Playtime),
    SortMenuEntry::Mode(LibrarySortMode::Recent),
    SortMenuEntry::Mode(LibrarySortMode::ReleaseDate),
    SortMenuEntry::Mode(LibrarySortMode::AddedDate),
    SortMenuEntry::Mode(LibrarySortMode::Size),
    SortMenuEntry::Mode(LibrarySortMode::Metacritic),
    SortMenuEntry::Mode(LibrarySortMode::ReviewScore),
];

impl SortMenuEntry {
    fn enabled(self) -> bool {
        matches!(self, Self::Collection(_)) || self.selectable().is_some()
    }

    fn label(self) -> &'static str {
        match self {
            Self::Collection(sort) => sort.label(),
            Self::Mode(LibrarySortMode::Title) => t!("Alphabetical"),
            Self::Mode(LibrarySortMode::Playtime) => t!("Play time"),
            Self::Mode(LibrarySortMode::Recent) => t!("Last played date|library-sort"),
            Self::Mode(LibrarySortMode::ReleaseDate) => t!("Release date"),
            Self::Mode(LibrarySortMode::Size) => t!("Disk size|library-sort"),
            Self::Mode(LibrarySortMode::ReviewScore) => t!("Steam Reviews|library-sort"),
            Self::Mode(LibrarySortMode::FriendsPlaying) => t!("Friends playing|library-sort"),
            Self::Mode(LibrarySortMode::AchievementCompletion) => t!("Achievement completion|library-sort"),
            Self::Mode(LibrarySortMode::AddedDate) => t!("Date added to library|library-sort"),
            Self::Mode(LibrarySortMode::Metacritic) => t!("Metacritic score|library-sort"),
        }
    }

    fn id(self) -> Id {
        match self {
            Self::Mode(mode) => sort_menu_id(mode),
            Self::Collection(sort) => Id::unique(("bp-root-collection-sort-row", sort as u8)),
        }
    }

    fn selectable(self) -> Option<LibrarySortMode> {
        match self {
            Self::Mode(mode) if sort_available(mode) => Some(mode),
            _ => None,
        }
    }
}

fn sort_menu_id(mode: LibrarySortMode) -> Id {
    drawer_sort_id(mode).with("bp-steam-lib-sort-dialog")
}

// Missing per-app data sorts last; it is never substituted with another metric.
fn sort_available(mode: LibrarySortMode) -> bool {
    LibrarySortMode::ALL.contains(&mode)
}

pub(crate) fn effective_sort(stored: LibrarySortMode) -> LibrarySortMode { stored }

/// Only explicit, supported choices may reach the preference write/sync path.
pub(crate) fn set_supported_sort(slot: &mut LibrarySortMode, requested: LibrarySortMode) -> bool {
    if !sort_available(requested) {
        return false;
    }
    *slot = requested;
    true
}

#[allow(clippy::too_many_arguments)]
fn draw_sort_choice(
    ui: &Ui, focus: &mut Focus, id: Id, rect: Rect, clip: Rect,
    title: &str, mode: LibrarySortMode, current: LibrarySortMode, scale: f32,
) -> Option<LibraryAction> {
    if !sort_available(mode) {
        // Paint ONLY: no egui hit area, pointer cursor, controller focus, or click sound.
        let mut p = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
        p.multiply_opacity(0.7);
        primitives::sp_row_info(&p, rect, title, t!("Unavailable"), scale);
        return None;
    }
    let hit = primitives::sp_row_action(ui, focus, id, rect, clip, title, None,
        (effective_sort(current) == mode).then_some(icons::CHECK), false, scale);
    (hit.activated && rect.intersect(clip).is_positive()).then_some(LibraryAction::SetSort(mode))
}

fn sort_menu_viewport(bounds: Rect, screen: Rect, s: f32) -> (Rect, f32) {
    // Accessible/compact fallback keeps its larger labels and full row
    // height. Include Cancel in the same content extent rather than cropping
    // the card to just the ten options.
    let inset = (12.0 * s).min(bounds.width() * 0.05);
    let width = (screen.width() * (532.0 / 1920.0)).max(220.0 * s)
        .min(bounds.width() - 2.0 * inset);
    let top = (screen.top() + screen.height() * (105.0 / 1002.0))
        .max(bounds.top() + (8.0 * s).min(bounds.height() * 0.05))
        .min(bounds.bottom());
    let rows = SORT_MENU_ENTRIES.len() as f32;
    let row = paint::row_height(50.5, s);
    let available = bounds.bottom() - top;
    let fit = available / rows;
    let row = if fit < row && fit >= paint::MIN_HIT_TARGET_PX && row - fit <= 0.9 * s {
        fit
    } else {
        row
    };
    let content = row * rows + paint::row_height(44.0, s) + (2.0 * s).max(1.0);
    let height = content.min(available);
    (Rect::from_min_size(pos2(bounds.center().x - width * 0.5, top), vec2(width, height)), row)
}

fn w201_sort_host_contrast(ctx: &egui::Context) -> Option<bool> {
    let frame = ctx.cumulative_frame_nr();
    ctx.data(|d| d.get_temp::<(u64, bool)>(Id::unique("bp-f4-host-ui-contrast")))
        .filter(|(seen, _)| *seen == frame).map(|(_, high)| high)
}

/// Share the panel's actual accessibility, scale and hit-target gate with its chrome.
pub(super) fn w201_sort_chrome_unit(ui: &Ui, full: Rect, s: f32) -> Option<f32> {
    if w201_sort_host_contrast(ui.ctx()) != Some(false) { return None; }
    let screen = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - chrome::footer_height(full, s)));
    let bounds = Rect::from_min_max(pos2(screen.left(), screen.top() + chrome::header_height(screen, s)), screen.max);
    sort_picker_reference(bounds, screen, s, ui.ctx().pixels_per_point()).map(|r| r.unit)
}

// Current official library.sort-open.default: 280×48 CSS option cells,
// 2 CSS separator, 11 rows including Cancel, 16 CSS text. Calibrate design
// units at 1.42; scale for viewport/DPI and respect accessible enlargement.
const SORT_PICKER_REFERENCE_WIDTH: f32 = 280.0 * 1.42;
const SORT_PICKER_REFERENCE_PITCH: f32 = 48.0 * 1.42;
const SORT_PICKER_REFERENCE_SEPARATOR: f32 = 2.0 * 1.42;
const W201_SORT_RASTER_PITCH: f32 = SORT_PICKER_REFERENCE_PITCH;
const SORT_PICKER_REFERENCE_FIRST_BASELINE: f32 = 42.0;
const SORT_PICKER_REFERENCE_TEXT_FACTOR: f32 = (16.0 * 1.42) / 30.4;

#[derive(Clone, Copy)]
struct SortPickerReference {
    card: Rect,
    row_h: f32,
    unit: f32,
    pixels_per_point: f32,
}

impl SortPickerReference {
    fn snap(self, value: f32) -> f32 {
        (value * self.pixels_per_point).round() / self.pixels_per_point
    }

    fn content_height(self) -> f32 {
        let nominal = self.row_h * (SORT_MENU_ENTRIES.len() as f32 + 1.0)
            + SORT_PICKER_REFERENCE_SEPARATOR * self.unit;
        (nominal * self.pixels_per_point).floor() / self.pixels_per_point
    }
}

fn sort_picker_reference(bounds: Rect, screen: Rect, s: f32, ppp: f32) -> Option<SortPickerReference> {
    sort_picker_reference_geometry(bounds, screen, s, ppp).filter(|r| {
        // A measured physical pitch does not by itself make a usable target.
        // Keep the existing minimum in logical points, at the shortest snapped row.
        (W201_SORT_RASTER_PITCH * r.unit * ppp).floor() / ppp >= paint::MIN_HIT_TARGET_PX
    })
}

/// Geometry of the measured reference, before the logical hit-target gate.
fn sort_picker_reference_geometry(bounds: Rect, screen: Rect, s: f32, ppp: f32) -> Option<SortPickerReference> {
    if !primitives::rect_is_finite(bounds) || !primitives::rect_is_finite(screen)
        || !s.is_finite() || s <= 0.0 || !ppp.is_finite() || ppp <= 0.0 { return None; }
    // These are design units, not framebuffer pixels. Text zoom sets a
    // lower bound; excess rows scroll within the available height.
    let unit = library_dialog_design_unit(screen, s);
    let row_h = SORT_PICKER_REFERENCE_PITCH * unit;
    let inset = (12.0*s).min(bounds.width()*0.05);
    let width = (SORT_PICKER_REFERENCE_WIDTH * unit).min(bounds.width()-2.0*inset);
    if width < 160.0*s { return None; }
    let head = (screen.top() + chrome::header_height(screen,s)).max(bounds.top());
    let available = bounds.bottom() - head;
    if available < row_h { return None; }
    let nominal = row_h * (SORT_MENU_ENTRIES.len() as f32 + 1.0)
        + SORT_PICKER_REFERENCE_SEPARATOR * unit;
    // Floor the content extent to a physical edge once. The visible card,
    // scroll extent and trailing Cancel use this exact same measurement.
    let content_height = (nominal * ppp).floor() / ppp;
    let height = content_height.min(available);
    let top = ((head + bounds.bottom()) * 0.5 - height * 0.5 - 19.0 * unit)
        .clamp(head, (bounds.bottom() - height).max(head));
    let x1 = (bounds.center().x - width/2.0 + unit).clamp(bounds.left(),bounds.right()-width);
    let physical = |p: Pos2| pos2((p.x*ppp).round()/ppp, (p.y*ppp).round()/ppp);
    let card = Rect::from_min_max(physical(pos2(x1,top)),physical(pos2(x1+width,top+height))).intersect(bounds);
    card.is_positive().then_some(SortPickerReference { card, row_h, unit, pixels_per_point: ppp })
}

#[derive(Clone, Copy)]
struct SortPickerRow {
    rect: Rect,
    ideal_top: f32,
}

impl SortPickerRow {
    fn new(viewport: Rect, index: usize, row_h: f32, scroll: f32, reference: Option<SortPickerReference>) -> Self {
        let top = viewport.top() + index as f32 * row_h - scroll;
        let rect = if let Some(r) = reference {
            // Current official option edges share the 48 CSS pitch. Floor
            // each physical boundary once for both the paint and hit rect,
            // while the text baseline uses the unsnapped nominal position.
            let pitch = row_h * (W201_SORT_RASTER_PITCH / SORT_PICKER_REFERENCE_PITCH);
            let edge = |i: usize| {
                let physical = (viewport.top() - scroll + i as f32 * pitch) * r.pixels_per_point;
                (physical + 0.0001).floor() / r.pixels_per_point
            };
            Rect::from_min_max(pos2(viewport.left(), edge(index)), pos2(viewport.right(), edge(index + 1)))
        } else {
            Rect::from_min_size(pos2(viewport.left(), top), vec2(viewport.width(), row_h))
        };
        Self { rect, ideal_top: top }
    }
}


// A named, local-only face for the W52 zh-CN reference role, not a UI fallback.
const W52_SORT_FRIENDS_LABEL: &str = "好友正在玩";
const W52_SORT_FRIENDS_FACE: &str = "aurora-steam-sort-friends-han-light";
const W52_SORT_FRIENDS_PX: f32 = 30.4;
const W52_SORT_FRIENDS_ADVANCE: f32 = 30.42;
const W52_SORT_FRIENDS_TTF: &[u8] = include_bytes!("sort_font_w52/DroidSansFallback-W52.ttf");

fn w52_sort_friends_family() -> egui::FontFamily {
    egui::FontFamily::Name(W52_SORT_FRIENDS_FACE.into())
}

fn w52_sort_friends_face_registered(
    fonts: &egui::FontDefinitions,
    family: &egui::FontFamily,
) -> bool {
    fonts
        .families
        .get(family)
        .is_some_and(|stack| stack.iter().any(|face| face == W52_SORT_FRIENDS_FACE))
        && fonts.font_data.contains_key(W52_SORT_FRIENDS_FACE)
}

fn w52_queue_sort_friends_face(ctx: &egui::Context) {
    use egui::epaint::text::{
        FontInsert, FontPriority, FontTweak, HintingTarget, InsertFontFamily, SmoothHinting,
    };

    let family = w52_sort_friends_family();
    if ctx.fonts(|fonts| w52_sort_friends_face_registered(fonts.definitions(), &family)) {
        return;
    }
    // Register a private family, not a new fallback for Proportional or icons.
    // The render path below keeps the original face until this one is active.
    ctx.add_font(FontInsert::new(
        W52_SORT_FRIENDS_FACE,
        egui::FontData::from_static(W52_SORT_FRIENDS_TTF)
            .tweak(FontTweak {
                hinting: Some(true),
                hinting_target: HintingTarget::Smooth(SmoothHinting {
                    light: true,
                    symmetric_rendering: true,
                    preserve_linear_metrics: true,
                }),
                ..Default::default()
            })
            .lcd(false),
        vec![InsertFontFamily {
            family,
            priority: FontPriority::Highest,
        }],
    ));
    ctx.request_repaint();
}

fn w52_sort_friends_font(p: &Painter, label: &str, unit: f32) -> Option<egui::FontId> {
    if label != W52_SORT_FRIENDS_LABEL {
        return None;
    }
    let family = w52_sort_friends_family();
    let id = egui::FontId::new(W52_SORT_FRIENDS_PX * unit, family);
    p.ctx()
        .fonts_mut(|fonts| {
            w52_sort_friends_face_registered(fonts.definitions(), &id.family)
                && fonts.has_glyphs(&id, label)
        })
        .then_some(id)
}

// A scoped approximation to the W41 measured typography, not a replacement
// font, raster table, or locale override. Unmeasured script mixtures use the
// existing single-run layout rather than being forced onto a Han grid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SortPickerReferenceLabel {
    Han,
    FriendsHan,
    BrandHan { split: usize },
}

fn sort_picker_han(c: char) -> bool {
    matches!(c, '\u{3400}'..='\u{4dbf}' | '\u{4e00}'..='\u{9fff}' | '\u{f900}'..='\u{faff}')
}

impl SortPickerReferenceLabel {
    fn for_label(entry: SortMenuEntry, label: &str) -> Option<Self> {
        let han = |s: &str| !s.is_empty() && s.chars().all(sort_picker_han);
        if han(label) {
            return Some(if entry == SortMenuEntry::Mode(LibrarySortMode::FriendsPlaying) { Self::FriendsHan } else { Self::Han });
        }
        let (prefix, suffix) = label.split_once(' ')?;
        let known_brand = matches!(
            (entry, prefix),
            (SortMenuEntry::Mode(LibrarySortMode::Metacritic), "Metacritic") | (SortMenuEntry::Mode(LibrarySortMode::ReviewScore), "Steam")
        );
        (known_brand && han(suffix)).then_some(Self::BrandHan { split: prefix.len() + 1 })
    }

    fn baseline(self, r: SortPickerReference, row: SortPickerRow) -> f32 {
        let correction = if self == Self::FriendsHan { -0.4 * SORT_PICKER_REFERENCE_TEXT_FACTOR } else { 0.0 };
        r.snap(row.ideal_top + (SORT_PICKER_REFERENCE_FIRST_BASELINE + correction) * r.unit)
    }

    fn append(
        self,
        p: &Painter,
        job: &mut LayoutJob,
        label: &str,
        ink: Color32,
        unit: f32,
        allow_friends_face: bool,
    ) {
        let friends_font = if self == Self::FriendsHan && allow_friends_face {
            w52_sort_friends_font(p, label, unit)
        } else {
            None
        };
        let (han, size, advance) = match self {
            Self::Han => (label, 30.4, 30.4),
            Self::FriendsHan if friends_font.is_some() => {
                (label, W52_SORT_FRIENDS_PX, W52_SORT_FRIENDS_ADVANCE)
            }
            Self::FriendsHan => (label, 29.4, 30.51),
            Self::BrandHan { split } => {
                // Preserve the translator's full UTF-8 string and space. epaint
                // still shapes the Latin run with the installed proportional face.
                let (brand, han) = label.split_at(split);
                job.append(brand, 0.0, TextFormat {
                    font_id: w::font(29.4 * unit),
                    extra_letter_spacing: 0.53 * unit,
                    color: ink,
                    ..Default::default()
                });
                (han, 30.4, 30.4)
            }
        };
        let font_id = friends_font.unwrap_or_else(|| w::font(size * unit));
        let extra_letter_spacing = p.ctx().fonts_mut(|fonts| {
            // This is a slight tracking correction for known monospaced Han
            // fallback advances. Never squeeze proportional or missing glyphs.
            if !fonts.has_glyphs(&font_id, han) {
                return 0.0;
            }
            let (min, max) = han.chars().map(|c| fonts.glyph_width(&font_id, c))
                .fold((f32::INFINITY, 0.0_f32), |(min, max), w| (min.min(w), max.max(w)));
            let delta = advance * unit - 0.5 * (min + max);
            if min > 0.0 && max - min <= 0.2 * unit && delta.abs() <= 1.5 * unit {
                delta
            } else {
                0.0
            }
        });
        job.append(han, 0.0, TextFormat { font_id, extra_letter_spacing, color: ink, ..Default::default() });
    }
}

#[derive(Clone, Copy)]
struct SortPickerText {
    side: f32,
    size: f32,
    lift: f32,
    badge_size: f32,
    badge_gap: f32,
    high_contrast: bool,
    reference: Option<SortPickerReference>,
}

impl SortPickerText {
    fn new(s: f32, high_contrast: bool, reference: Option<SortPickerReference>) -> Self {
        Self {
            side: reference.map_or(15.0 * s, |r| 14.0 * 1.42 * r.unit),
            size: reference.map_or(if high_contrast { 18.0 * s } else { 17.0 * s },
                |r| 30.5 * SORT_PICKER_REFERENCE_TEXT_FACTOR * r.unit),
            lift: reference.map_or(0.0, |r| -1.5 * SORT_PICKER_REFERENCE_TEXT_FACTOR * r.unit),
            badge_size: 13.0 * s,
            badge_gap: 10.0 * s,
            high_contrast,
            reference,
        }
    }

    fn max_label_width(self, row: SortPickerRow) -> f32 {
        (row.rect.width() - self.side * 2.0).max(1.0)
    }

    fn center_y(self, row: SortPickerRow) -> f32 {
        row.rect.center().y + self.lift
    }

    fn layout_label(
        self, p: &Painter, entry: SortMenuEntry, label: &str, row: SortPickerRow,
        available: f32, ink: Color32,
    ) -> (Pos2, std::sync::Arc<egui::Galley>) {
        let reference = self.reference.and_then(|r| {
            SortPickerReferenceLabel::for_label(entry, label).map(|style| (r, style))
        });
        let mut job = if let Some((r, style)) = reference {
            let mut job = LayoutJob::default();
            style.append(p, &mut job, label, ink, r.unit * SORT_PICKER_REFERENCE_TEXT_FACTOR, !self.high_contrast);
            job.wrap.max_width = available;
            job
        } else {
            LayoutJob::simple(label.to_owned(), w::font(self.size), ink, available)
        };
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        let galley = p.layout_job(job);
        let x = row.rect.left() + self.side;
        let centered = self.center_y(row) - galley.size().y * 0.5;
        let mut y = centered;
        if let Some((r, style)) = reference
            && !galley.elided
            && let Some(line) = galley.rows.first()
            && let Some(glyph) = line.glyphs.iter().find(|g| sort_picker_han(g.chr))
        {
            // Anchor the real shaped Han baseline, not the nominal galley center.
            // Use the unrounded row pitch first, then snap once to output pixels.
            let anchored = style.baseline(r, row) - (line.pos.y + glyph.pos.y);
            if galley.mesh_bounds.is_positive()
                && anchored + galley.mesh_bounds.top() >= row.rect.top()
                && anchored + galley.mesh_bounds.bottom() <= row.rect.bottom()
            {
                y = anchored;
            }
        }
        (pos2(x, y), galley)
    }
}

fn sort_picker_scroll_height(ui: &Ui, viewport: Rect, row_h: f32, text: SortPickerText) -> f32 {
    let rows = SORT_MENU_ENTRIES.len() as f32;
    let content = row_h * rows;
    let visible = viewport.height();
    if (content - visible).abs() < 0.01 {
        return visible;
    }
    if let (Some(r), Some(&last)) = (text.reference, SORT_MENU_ENTRIES.last())
        && last.selectable().is_none() && visible < content
    {
        // Steam clips the last row's blank tail. Treat it as non-scrollable
        // only when its real localized label AND status still fit. If a future
        // capability enables this row, keep its full hit target scrollable.
        let p = ui.painter();
        let row = SortPickerRow::new(viewport, SORT_MENU_ENTRIES.len() - 1, row_h, 0.0, text.reference);
        let badge = p.layout_no_wrap(t!("Unavailable").to_owned(), w::font(text.badge_size), SpPalette::GREYNEUTRAL_11);
        let width = (text.max_label_width(row) - badge.size().x - text.badge_gap).max(1.0);
        let (label_pos, label) = text.layout_label(p, last, last.label(), row, width, SpPalette::GREYNEUTRAL_12);
        let label_bottom = label_pos.y + if label.mesh_bounds.is_positive() {
            label.mesh_bounds.bottom()
        } else {
            label.size().y
        };
        let badge_bottom = text.center_y(row) + 0.5 * badge.size().y;
        if label_bottom.max(badge_bottom) + 1.0 / r.pixels_per_point <= viewport.bottom() {
            return visible;
        }
    }
    content
}

fn library_dialog_contrast(ui: &Ui) -> Option<bool> {
    let pass = ui.ctx().cumulative_pass_nr();
    ui.data(|d| d.get_temp::<(u64, bool)>(Id::unique("bp-library-dialog-pass")))
        .filter(|(seen, _)| *seen == pass).map(|(_, contrast)| contrast)
}

// Both layouts use the same CSS design units as the sort geometry, before
// clipping. The GPU kernel alone converts these logical points to pixels.
fn library_dialog_design_unit(screen: Rect, s: f32) -> f32 {
    (screen.width() / WIDE_GALLERY_REFERENCE_WIDTH).max(s / 1.8)
}

fn library_dialog_css_unit(screen: Rect, s: f32) -> f32 {
    library_dialog_design_unit(screen, s) * 1.42
}

fn paint_library_dialog_backdrop(ui: &Ui, screen: Rect, bounds: Rect, s: f32) {
    paint_library_dialog_backdrop_with(ui, screen, bounds, s, super::modal_backdrop_gl::paint_dialog_backdrop);
}

fn paint_library_dialog_backdrop_with(
    ui: &Ui, screen: Rect, bounds: Rect, s: f32, sample: impl FnOnce(&Painter, Rect, f32, f32),
) {
    let p = ui.painter().with_clip_rect(bounds);
    if ui.ctx().viewport_id() == egui::ViewportId::ROOT && library_dialog_contrast(ui) == Some(false) {
        sample(&p, bounds, library_dialog_css_unit(screen, s), 1.0);
    } else {
        // No verified same-pass launcher body: just the shared 85% dim.
        // No cached image, screenshot, animation clock or repaint request.
        super::modal_backdrop_paint::paint_power_backdrop(&p, bounds, 0.0, 1.0, |_| None);
    }
}

fn reference_sort_outside_clicked(ui: &Ui, bounds: Rect, card: Rect) -> bool {
    // Flat reference picker: click-on-release on the original four disjoint
    // strips, with no second veil, shadow, border or list-wide click catcher.
    let outer = [
        Rect::from_min_max(bounds.min, pos2(bounds.right(), card.top())),
        Rect::from_min_max(pos2(bounds.left(), card.bottom()), bounds.max),
        Rect::from_min_max(pos2(bounds.left(), card.top()), pos2(card.left(), card.bottom())),
        Rect::from_min_max(pos2(card.right(), card.top()), pos2(bounds.right(), card.bottom())),
    ];
    let mut dismissed = false;
    for (i, strip) in outer.into_iter().enumerate() {
        if strip.is_positive() {
            dismissed |= ui.interact(strip, Id::unique(("bp-steam-lib-sort-outside", i)), egui::Sense::click()).clicked();
        }
    }
    dismissed
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct SortChoiceRow<T = SortMenuEntry> {
    entry: T,
    rect: Rect,
}

#[derive(PartialEq)]
struct SortChoiceScope {
    owner: Option<FilterScope>,
    viewport: egui::ViewportId,
    clip: Rect,
    current: SortMenuEntry,
    entries: Vec<SortMenuEntry>,
}

struct SortChoicePaint {
    scope: SortChoiceScope,
    frame: u64,
    rows: Vec<SortChoiceRow>,
}

// A release cannot borrow an option that moved under a held finger or was
// newly revealed. These stamps represent exact selectable, fully visible rows.
fn sort_choice_pointer_release<T: Copy + PartialEq>(
    armed: &mut Option<SortChoiceRow<T>>, ready: &[SortChoiceRow<T>], events: &[egui::Event],
) -> Option<SortChoiceRow<T>> {
    if armed.is_some_and(|old| !ready.contains(&old)) { *armed = None; }
    let mut picked = None;
    for event in events {
        match event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                if *pressed {
                    if armed.is_some() || picked.is_some() { *armed = None; return None; }
                    *armed = ready.iter().copied().find(|row| row.rect.contains(*pos));
                } else {
                    picked = armed.take().filter(|row| ready.contains(row) && row.rect.contains(*pos));
                }
            }
            egui::Event::PointerMoved(pos) | egui::Event::Touch { pos, phase: egui::TouchPhase::Move, .. } => {
                if armed.is_some_and(|row| !row.rect.contains(*pos)) { *armed = None; }
            }
            egui::Event::PointerGone => { *armed = None; }
            egui::Event::WindowFocused(false) | egui::Event::Touch { phase: egui::TouchPhase::Cancel, .. } => {
                *armed = None; return None;
            }
            _ => {}
        }
    }
    picked
}

fn draw_sort_picker_row(
    ui: &Ui, focus: &mut Focus, entry: SortMenuEntry, row: SortPickerRow, viewport: Rect,
    current: SortMenuEntry, text: SortPickerText,
) -> Option<(SortMenuEntry, bool)> {
    let rect = row.rect;
    let selectable = entry.enabled();
    // Presentation-only entries may have stable IDs (for assertions), but
    // never register a hit area, focus target, click sound, or preference writer.
    let hit = selectable.then(|| focus.item(ui, entry.id(), rect, viewport, Place::Page));
    let focused = hit.as_ref().is_some_and(|h| h.focused);
    let label = entry.label();
    if let Some(resp) = hit.as_ref().and_then(|h| h.response.as_ref()) {
        let _ = resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
        resp.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, ui.is_enabled(), label));
    }
    let p = ui.painter().with_clip_rect(rect.intersect(viewport));
    let ink = if focused {
        focus.hide_ring();
        p.rect_filled(rect, CornerRadius::ZERO, SpPalette::HIGH_EMPHASIS);
        SpPalette::FOCUS_INK
    } else {
        // Official sort labels have one foreground shade; retain a separate
        // readable cue for our unavailable entries without looking disabled twice.
        SpPalette::GREYNEUTRAL_12
    };

    let side = text.side;
    let max_text_w = text.max_label_width(row);
    let cy = text.center_y(row);
    let right = if !selectable { Some(t!("Unavailable")) }
        else if entry == current && !focused { Some(icons::CHECK) }
        else { None };
    let mut available = max_text_w;
    if let Some(badge) = right {
        let color = if selectable { ink } else if text.high_contrast {
            SpPalette::GREYNEUTRAL_12
        } else {
            SpPalette::GREYNEUTRAL_11
        };
        let galley = p.layout_no_wrap(badge.to_owned(), w::font(text.badge_size), color);
        available = (available - galley.size().x - text.badge_gap).max(1.0);
        p.galley(pos2(rect.right() - side - galley.size().x, cy - galley.size().y * 0.5), galley, color);
    }
    let (label_pos, galley) = text.layout_label(&p, entry, label, row, available, ink);
    p.galley(label_pos, galley, ink);
    hit.filter(|h| h.activated).map(|h| {
        (entry, h.response.is_some_and(|r| r.clicked_by(egui::PointerButton::Primary)))
    })
}

fn w08_sort_cancel_id() -> Id {
    Id::unique("bp-w08-sort-cancel")
}

fn sort_cancel_is_settled(rect: Rect, clip: Rect, painted_pos: f32, scroll: &Scroller) -> bool {
    primitives::rect_is_finite(rect)
        && rect.is_positive()
        && clip.contains_rect(rect)
        && painted_pos.is_finite()
        && painted_pos == scroll.pos
        && painted_pos == scroll.target
}

fn sort_cancel_pointer_release(
    armed: &mut Option<Rect>,
    rect: Rect,
    ready: bool,
    events: &[egui::Event],
) -> bool {
    if !ready || armed.is_some_and(|old| old != rect) {
        *armed = None;
    }
    let mut confirm = false;
    for event in events {
        match event {
            egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, .. } => {
                if *pressed {
                    *armed = (ready && rect.contains(*pos)).then_some(rect);
                } else {
                    confirm = armed.take().is_some() && ready && rect.contains(*pos);
                }
            }
            egui::Event::PointerGone => { *armed = None; confirm = false; }
            _ => {}
        }
    }
    confirm
}

fn draw_sort_menu(
    state: &mut LibraryFilterDrawerState,
    ui: &mut Ui,
    screen: Rect,
    scale: f32,
    current: LibrarySortMode,
    steam_layout: bool,
) -> (Option<LibraryAction>, bool) {
    let (picked, close) = draw_sort_picker(
        state, ui, screen, scale, SortMenuEntry::Mode(effective_sort(current)),
        &SORT_MENU_ENTRIES, steam_layout,
    );
    (picked.and_then(SortMenuEntry::selectable).map(LibraryAction::SetSort), close)
}

fn draw_sort_picker(
    state: &mut LibraryFilterDrawerState,
    ui: &mut Ui,
    screen: Rect,
    scale: f32,
    current: SortMenuEntry,
    entries: &[SortMenuEntry],
    steam_layout: bool,
) -> (Option<SortMenuEntry>, bool) {
    if state.sort_choice_finished { return (None, true); }
    let game_sort = matches!(current, SortMenuEntry::Mode(_));
    let mut was_painted = state.sort_cancel_painted.take();
    let mut pointer = state.sort_cancel_pointer.take();
    let mut prior_choices = state.sort_choice_painted.take();
    let mut choice_pointer = state.sort_choice_pointer.take();
    if state.sort_current.replace(current).is_some_and(|old| old != current) {
        // A confirmed preference may change while the picker is covered.
        // Re-anchor on the actual newly checked row and discard old edges.
        state.focus = Focus::default();
        state.scroll = Scroller::default();
        state.dir = None;
        state.press = false;
        state.w08_touch = W08Touch::default();
        prior_choices = None;
        choice_pointer = None;
        was_painted = None;
        pointer = None;
    }
    let frame = ui.ctx().cumulative_frame_nr();
    let fresh_pass = state.sort_choice_frame != Some(frame);
    state.sort_choice_frame = Some(frame);
    let manual_scroll = std::mem::take(&mut state.sort_scroll_input);
    if !primitives::rect_is_finite(screen) {
        return (None, false);
    }
    let s = primitives::sanitize_scale(scale);
    let bounds = Rect::from_min_max(
        pos2(screen.left(), (screen.top() + chrome::header_height(screen, s)).min(screen.bottom())),
        screen.max,
    ).intersect(ui.clip_rect());
    if !bounds.is_positive() {
        return (None, false);
    }

    let high_contrast = steam_layout.then(|| w201_sort_host_contrast(ui.ctx())).flatten()
        .unwrap_or_else(|| is_high_contrast_ctx(ui.ctx()));
    let reference = if game_sort && steam_layout && !high_contrast {
        sort_picker_reference(bounds, screen, s, ui.ctx().pixels_per_point())
    } else {
        None
    };
    let (mut card, row_h) = if let Some(r) = reference { (r.card, r.row_h) }
        else { sort_menu_viewport(bounds, screen, s) };
    let cancel_h = reference.map_or_else(|| paint::row_height(44.0, s), |r| r.row_h);
    let separator = if game_sort {
        reference.map_or((2.0 * s).max(1.0), |r| SORT_PICKER_REFERENCE_SEPARATOR * r.unit)
    } else { 0.0 };
    if !game_sort {
        // The shorter list uses the ordinary shell and scrolling controls,
        // never the ten-row game picker's reference artwork/geometry.
        card.max.y = card.bottom().min(card.top() + row_h * entries.len() as f32 + cancel_h + 24.0 * s);
    }
    if !card.is_positive() {
        return (None, false);
    }
    let steam_dialog = steam_layout && !high_contrast
        && crate::bigpicture::steam_skin_switch::is_steam_skin_ctx(ui.ctx());
    if steam_dialog {
        paint_library_dialog_backdrop(ui, screen, bounds, s);
    } else {
        // Accessible/legacy: the old 75% + 40% layers compose to 85%.
        // Keep the solid contrast and exact input chrome without double shading.
        super::modal_backdrop_paint::paint_power_backdrop(ui.painter(), bounds, 0.0, 1.0, |_| None);
    }
    let (viewport, dismissed) = if reference.is_some() {
        (card, reference_sort_outside_clicked(ui, bounds, card))
    } else {
        let shell = primitives::sp_modal_shell_without_scrim(ui, bounds, card, None, s);
        (shell.content_rect.intersect(bounds), shell.dismissed_outside)
    };
    if !viewport.is_positive() {
        return (None, false);
    }
    let text = SortPickerText::new(s, high_contrast, reference);
    if reference.is_some() && SortMenuEntry::Mode(LibrarySortMode::FriendsPlaying).label() == W52_SORT_FRIENDS_LABEL {
        w52_queue_sort_friends_face(ui.ctx());
    }
    // Cancel is an ordinary trailing scroll row, not an overlay stealing
    // the hit area from the final supported sort. Preserve touch/controller reach.
    let list = viewport;
    let content_rows = row_h * entries.len() as f32;
    let rows_height = if game_sort {
        sort_picker_scroll_height(ui, list, row_h, text).max(content_rows)
    } else {
        content_rows
    };
    let height = reference.map_or(rows_height + separator + cancel_h, SortPickerReference::content_height);
    let old_touch = state.w08_touch.contact.as_ref().map(|c| (c.device, c.id));
    let touch = if state.w08_controls { state.w08_touch.read(ui, list) } else { W08TouchSample::default() };
    touch.apply(&mut state.scroll);
    if dismissed && !touch.blocks_tap { return (None, true); }
    // Flat titleless picker, unlike the other titled modal shells.
    ui.painter().with_clip_rect(viewport).rect_filled(viewport, CornerRadius::ZERO, SpPalette::GREYNEUTRAL_6);
    // Keep the stored selection unchanged on open, cancel, and navigation.
    let active_id = current.id();
    let opening = state.focus.current.is_none();
    if opening {
        // First paint exposes the checked choice even on short screens.
        state.focus.current = Some(active_id);
        let idx = entries.iter().position(|&entry| entry == current).unwrap_or(0);
        let top = idx as f32 * row_h;
        // Match the normal drawer follow margin on the first paint so the
        // checked row is fully settled rather than beginning a second scroll.
        state.scroll.reveal(top, top + row_h, list.height(), 10.0);
        state.scroll.clamp(height, list.height());
        state.scroll.pos = state.scroll.target;
    }
    let input_dir = state.dir.take();
    let dir = input_dir.filter(|dir| !opening && matches!(dir, Dir::Up | Dir::Down));
    let can_activate = std::mem::take(&mut state.press);
    let body = menu::clipped_child(ui, list, list);
    let events = body.input(|input| input.events.clone());
    let wheel_active = body.rect_contains_pointer(viewport)
        && body.input(|input| input.smooth_scroll_delta.y != 0.0)
        || events.iter().any(|event| matches!(event, egui::Event::MouseWheel { delta, .. } if delta.x != 0.0 || delta.y != 0.0));
    let mut touch_id = old_touch;
    let mixed_touch = events.iter().any(|event| {
        if let egui::Event::Touch { device_id, id, .. } = event {
            let token = (*device_id, *id);
            if touch_id.is_some_and(|old| old != token) { return true; }
            touch_id = Some(token);
        }
        false
    });
    let pointer_flow = old_touch.is_some() || events.iter().any(|event| matches!(event, egui::Event::Touch { .. }))
        || body.input(|input| input.pointer.primary_down()
            || input.pointer.primary_pressed() || input.pointer.primary_released());
    let quiet = !wheel_active && !manual_scroll && !touch.blocks_tap && !mixed_touch
        && !(can_activate && pointer_flow);
    if !pointer_flow { choice_pointer = None; }
    let controller_press = fresh_pass && can_activate && !opening && input_dir.is_none() && quiet && !pointer_flow;
    state.focus.begin_drawer(&body, dir, controller_press, |_| false, true);
    let controller_target = controller_press.then_some(state.focus.current).flatten();
    state.scroll.clamp(height, viewport.height());
    let painted_pos = state.scroll.pos;
    let choice_scope = SortChoiceScope {
        owner: state.filter_scope, viewport: ui.ctx().viewport_id(), clip: viewport, current,
        entries: entries.to_vec(),
    };
    let drawn_rows: Vec<_> = entries.iter().enumerate().filter(|(_, e)| e.enabled()).map(|(i, &entry)| {
        SortChoiceRow { entry, rect: SortPickerRow::new(list, i, row_h, painted_pos, reference).rect }
    }).collect();
    let prior = prior_choices.as_ref().filter(|paint| paint.scope == choice_scope
        && frame.checked_sub(paint.frame).is_some_and(|gap| gap <= 1));
    let ready_rows: Vec<_> = if !opening && input_dir.is_none() && quiet {
        drawn_rows.iter().copied().filter(|row| {
            prior.is_some_and(|paint| paint.rows.contains(row))
                && sort_cancel_is_settled(row.rect, viewport, painted_pos, &state.scroll)
        }).collect()
    } else { Vec::new() };
    let previous_frame = prior.is_some_and(|paint| paint.frame != frame);
    let pointer_choice = if fresh_pass && previous_frame {
        sort_choice_pointer_release(&mut choice_pointer, &ready_rows, &events)
    } else {
        if fresh_pass || choice_pointer.is_some_and(|row| !ready_rows.contains(&row)) { choice_pointer = None; }
        None
    };
    let cancel_id = w08_sort_cancel_id();
    // At the end of the scroll use the exact clip edge, avoiding a rounding
    // gap that could make a fully revealed row fail containment indefinitely.
    let cancel_bottom = viewport.bottom() + ((height - viewport.height()) - painted_pos);
    let cancel_bottom = reference.map_or(cancel_bottom, |r| r.snap(cancel_bottom));
    let cancel_top = reference.map_or(cancel_bottom - cancel_h, |r| r.snap(cancel_bottom - cancel_h));
    let cancel_rect = Rect::from_min_max(
        pos2(viewport.left(), cancel_top),
        pos2(viewport.right(), cancel_bottom),
    );
    let controller_confirm = controller_target == Some(cancel_id);
    let ready = fresh_pass && !opening && input_dir.is_none() && quiet
        && was_painted == Some((cancel_rect, viewport))
        && sort_cancel_is_settled(cancel_rect, viewport, painted_pos, &state.scroll);
    // A touch/mouse click starts earlier than its release. It cannot gain
    // authority just because the list settles between the two events.
    let pointer_confirm = body.input(|input| {
        sort_cancel_pointer_release(&mut pointer, cancel_rect, ready, &input.events)
    });

    let mut attempt = None;
    for (i, &entry) in entries.iter().enumerate() {
        let row = SortPickerRow::new(list, i, row_h, painted_pos, reference);
        attempt = attempt.or(draw_sort_picker_row(&body, &mut state.focus, entry, row, list, current, text));
    }
    if game_sort && let Some(i) = entries.len().checked_sub(1) {
        let last = SortPickerRow::new(list, i, row_h, painted_pos, reference).rect;
        let gap = Rect::from_min_max(pos2(viewport.left(), last.bottom()), pos2(viewport.right(), cancel_rect.top()));
        if gap.is_positive() {
            body.painter().with_clip_rect(viewport).rect_filled(gap, CornerRadius::ZERO, Color32::BLACK);
        }
    }
    let cancel = if reference.is_some() {
        let hit = state.focus.item(&body, cancel_id, cancel_rect, viewport, Place::Page);
        let p = body.painter().with_clip_rect(cancel_rect.intersect(viewport));
        let ink = if hit.focused {
            state.focus.hide_ring();
            p.rect_filled(cancel_rect, CornerRadius::ZERO, SpPalette::HIGH_EMPHASIS);
            SpPalette::FOCUS_INK
        } else { SpPalette::GREYNEUTRAL_12 };
        if let Some(response) = &hit.response {
            let _ = response.clone().on_hover_cursor(egui::CursorIcon::PointingHand);
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, body.is_enabled(), t!("Cancel")));
        }
        paint::line(&p, cancel_rect.left_center() + vec2(text.side, text.lift),
            Align2::LEFT_CENTER, t!("Cancel"), w::font(text.size), ink,
            (cancel_rect.width() - 2.0 * text.side).max(1.0));
        hit
    } else {
        primitives::sp_button(
            &body, &mut state.focus, cancel_id, cancel_rect, viewport,
            None, t!("Cancel"), SpButtonKind::Neutral, None, s,
        )
    };
    let cancel_touch = cancel.response.as_ref().is_some_and(|r| r.clicked());
    state.focus.end(&[active_id], active_id);
    // Do not launch a second focus-follow scroll when a pointer just
    // selected a complete row. Manual scroll/drag already owns motion.
    menu::scroll_body_with_follow(&body, &state.focus, &mut state.scroll, list, height, 0.0, true,
        !touch.blocks_tap && !pointer_flow && !manual_scroll);
    let still_settled = quiet
        && sort_cancel_is_settled(cancel_rect, viewport, painted_pos, &state.scroll);
    if still_settled {
        state.sort_cancel_painted = Some((cancel_rect, viewport));
        state.sort_cancel_pointer = pointer;
    }

    let choices_settled = quiet && !ui.ctx().will_discard()
        && painted_pos == state.scroll.pos && painted_pos == state.scroll.target;
    if choices_settled {
        let rows: Vec<_> = drawn_rows.iter().copied().filter(|row| {
            sort_cancel_is_settled(row.rect, viewport, painted_pos, &state.scroll)
        }).collect();
        state.sort_choice_pointer = choice_pointer.filter(|row| rows.contains(row));
        state.sort_choice_painted = Some(SortChoicePaint { scope: choice_scope, frame, rows });
    }

    if touch.blocks_tap || opening { return (None, false); }

    if cancel.activated || controller_confirm {
        state.sort_choice_pointer = None;
        if cancel.activated && ready && still_settled
            && (controller_confirm || (cancel_touch && pointer_confirm))
        {
            // CloseTopOverlay restores the original library card; no sort write.
            return (None, true);
        }
        // An offscreen/newly revealed row consumes this press, never queues it.
        state.scroll.reveal(height - cancel_h, height, viewport.height(), 0.0);
        state.scroll.clamp(height, viewport.height());
        state.sort_cancel_pointer = None;
        if state.scroll.pos != state.scroll.target {
            state.sort_cancel_painted = None;
            ui.ctx().request_repaint();
        }
        // Reveal consumes this press. No deferred activation can survive it.
        return (None, false);
    }
    if let Some((entry, clicked)) = attempt
        && let Some(row) = drawn_rows.iter().copied().find(|row| row.entry == entry)
    {
        let controller_choice = controller_target == Some(entry.id())
            && state.focus.current == Some(entry.id()) && !state.focus.moved;
        if fresh_pass && previous_frame && choices_settled && ready_rows.contains(&row)
            && (controller_choice || (clicked && pointer_choice == Some(row)))
        {
            state.sort_choice_finished = true;
            state.sort_choice_pointer = None;
            state.sort_choice_painted = None;
            return (Some(entry), true);
        }
        // A clipped/moving row can reveal, but the consumed press never
        // becomes a delayed preference write. Manual scroll keeps ownership.
        if fresh_pass && quiet && !ui.ctx().will_discard() {
            let top = row.rect.top() - viewport.top() + painted_pos;
            state.scroll.reveal(top, top + row.rect.height(), viewport.height(), 0.0);
            state.scroll.clamp(height, viewport.height());
            state.sort_choice_pointer = None;
            if state.scroll.pos != state.scroll.target {
                state.sort_choice_painted = None;
                ui.ctx().request_repaint();
            }
        }
    }
    (None, false)
}

/// Start on a tab or the empty shelf never borrows an unrelated game's AppId.
fn draw_library_options(
    state: &mut LibraryFilterDrawerState, ui: &Ui, screen: Rect, scale: f32, steam_facets: bool,
) -> (Option<LibraryAction>, bool) {
    if !primitives::rect_is_finite(screen) { return (None, false); }
    let s = primitives::sanitize_scale(scale);
    let mut entries = vec![(t!("Search").to_owned(), LibraryAction::OpenSearch)];
    if steam_facets {
        entries.extend([
            (i18n::steam_loc_or("#Library_FilteredBy_None", t!("Filters")), LibraryAction::ToggleFilterDrawer),
            (i18n::steam_loc_or("#Library_SortCollectionBy", t!("Sort by")), LibraryAction::OpenSort),
        ]);
    }
    let height = if steam_facets { 227.0 } else { 131.0 };
    let card = Rect::from_center_size(screen.center(), vec2((320.0 * s).min(screen.width()), (height * s).min(screen.height())));
    let title = i18n::steam_loc_or("#ActionButtonLabelContextMenu", t!("Options"));
    let shell = primitives::sp_modal_shell(ui, screen, card, 1.0, Some(&title), s);
    if shell.dismissed_outside { return (None, true); }
    let clip = shell.content_rect.intersect(ui.clip_rect());
    if !clip.is_positive() { return (None, false); }
    let row_h = (clip.height() / entries.len() as f32).min(48.0 * s);
    // This is a single-column list, not a compact chip strip. A horizontal
    // edge must not wrap into an adjacent row or turn a paired A into a tap.
    let input_dir = state.dir.take();
    let dir = input_dir.filter(|dir| matches!(dir, Dir::Up | Dir::Down));
    let activate = std::mem::take(&mut state.press) && input_dir.is_none() && state.focus.current.is_some();
    state.focus.begin_drawer(ui, dir, activate, |_| false, true);
    let key = Id::unique("bp-steam-library-options");
    let mut selected = None;
    for (index, (label, action)) in entries.into_iter().enumerate() {
        let rect = Rect::from_min_size(clip.min + vec2(0.0, index as f32 * row_h), vec2(clip.width(), row_h));
        let hit = primitives::sp_button(ui, &mut state.focus, key.with(index), rect, clip, None, &label,
            SpButtonKind::Neutral, None, s);
        if hit.activated && !state.focus.moved { selected = Some(action); }
    }
    state.focus.end(&[key.with(0usize)], key.with(0usize));
    let close = selected.is_some();
    (selected, close)
}

/// Re-resolve a drawer opener to one current, owner-scoped stable key.
fn shortcut_options_target(items: &[LibraryShortcutItem], view: W08View) -> Option<&LibraryShortcutItem> {
    let opener = view.shortcut_opener?;
    if view.owner == 0 || view.tab != LibraryTab::NonSteam {
        return None;
    }
    let mut matches = items.iter().filter(|item| item.owner == view.owner && item.focus_id == opener);
    let item = matches.next()?;
    if matches.next().is_some() || item.needs_import {
        return None;
    }
    Some(item)
}

#[cfg(test)]
#[test]
fn w11_drawer_cover_target_rejects_stale_foreign_or_duplicate_key() {
    let key = Id::unique(("w11-cover-stable", 7_u64));
    let view = W08View {
        owner: 7, frame: 1, tab: LibraryTab::NonSteam, ready: true,
        shortcut_scope: ShortcutScope::All, shortcut_alphabetical: false,
        shortcut_opener: Some(key),
    };
    let row = LibraryShortcutItem {
        owner: 7, needs_import: false, import_source: None, index: 4, focus_id: key, name: "fixture".into(), sort_name: "fixture".into(),
        cover_path: None, has_custom_cover: false, stop: None, history: None,
    };
    assert_eq!(shortcut_options_target(std::slice::from_ref(&row), view).map(|r| (r.owner, r.focus_id)), Some((7, key)));
    let reordered = LibraryShortcutItem { index: 19, ..row.clone() };
    assert_eq!(shortcut_options_target(std::slice::from_ref(&reordered), view).map(|r| (r.owner, r.focus_id)), Some((7, key)));
    assert!(shortcut_options_target(&[row.clone(), reordered], view).is_none());
    let foreign = LibraryShortcutItem { owner: 8, ..row.clone() };
    assert!(shortcut_options_target(&[foreign], view).is_none());
    let source = super::super::shortcuts::discover_library_imports(vec![(local::shortcuts::Shortcut {
        app_id: 63, name: "fixture".into(), exe: "/synthetic/cover".into(), ..Default::default()
    }, true)]).remove(0).key;
    let import = LibraryShortcutItem { needs_import: true, import_source: Some(source), ..row.clone() };
    assert!(shortcut_options_target(&[import], view).is_none());
    assert!(shortcut_options_target(std::slice::from_ref(&row), W08View { owner: 8, ..view }).is_none());
    assert!(shortcut_options_target(std::slice::from_ref(&row), W08View { shortcut_opener: None, ..view }).is_none());
    assert!(shortcut_options_target(std::slice::from_ref(&row), W08View { tab: LibraryTab::AllGames, ..view }).is_none());
}

#[derive(Clone, Copy, Hash)]
enum ShortcutOptionsRow {
    Search,
    Filters,
    Sort,
    Import,
    SetCover { owner: u64, key: Id, custom: bool },
    ClearCover { owner: u64, key: Id },
    Stop { owner: u64, key: Id, launch_id: u64 },
    Stopping { owner: u64, key: Id },
    Membership { owner: u64, key: Id },
    Cancel,
}

impl ShortcutOptionsRow {
    fn id(self) -> Id { super::super::screens::private_ui_id(("bp-w08-shortcut-modal", self)) }
}

fn draw_w08_nonsteam(
    state: &mut LibraryFilterDrawerState, ui: &mut Ui, screen: Rect, scale: f32,
    model: &LibraryModel, view: W08View,
) -> (Option<LibraryAction>, bool) {
    if state.view != LibraryOverlayView::Options || !primitives::rect_is_finite(screen)
        || !screen.is_positive() { return (None, true); }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mixed = state.mixed_shortcut.clone();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let mixed = false;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let is_mixed = mixed.is_some();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let is_mixed = mixed;
    let import = (!is_mixed).then(|| model.import_scope.filter(|scope| scope.parent.owner == view.owner)
        .and_then(|_| library_import_action(model, super::super::shortcuts::ImportOrigin::Toolbar))).flatten();
    use ShortcutOptionsRow as Row;
    let opening = !state.gap16.started;
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let resolved = if let Some(ticket) = &mixed {
        let Some(target) = ticket.target(model) else { return (None,true); };
        Some(target)
    } else { shortcut_options_target(&model.shortcuts, view) };
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let resolved = shortcut_options_target(&model.shortcuts, view);
    if opening {
        state.shortcut_options_anchor = resolved.map(|item| (item.focus_id, item.stop));
    }
    // Keep original exact stop witness and never follow replacement launch.
    let target = state.shortcut_options_anchor.and_then(|(key, stop)| {
        if is_mixed { resolved.filter(|row| row.focus_id == key && same_shortcut_options_stop(stop,row.stop)) }
        else { shortcut_options_target(&model.shortcuts, W08View { shortcut_opener: Some(key), ..view })
            .filter(|row| same_shortcut_options_stop(stop,row.stop)) }
    });
    let mut entries = Vec::with_capacity(7);
    if let Some(item) = target {
        let (owner, key) = (item.owner, item.focus_id);
        match item.stop {
            Some(ShortcutStop::Ready { owner: running_owner, launch_id }) if running_owner == owner => {
                entries.push((Row::Stop { owner, key, launch_id }, t!("Stop"),
                    Some(LibraryAction::StopShortcut { owner, key, launch_id }), true, SpButtonKind::Danger));
            }
            Some(stop @ (ShortcutStop::Pending { .. } | ShortcutStop::Unconfirmed { .. })) => {
                let label = stop.notice().unwrap_or_else(|| t!("Unavailable"));
                entries.push((Row::Stopping { owner, key }, label, None, false, SpButtonKind::Neutral));
            }
            Some(ShortcutStop::Ready { .. }) => {}
            None => {
                let custom = item.has_custom_cover;
                let label = if custom { t!("Change cover") } else { t!("Custom cover") };
                entries.push((Row::SetCover { owner, key, custom }, label,
                    Some(LibraryAction::SetShortcutCover { owner, key }), true, SpButtonKind::Neutral));
                if custom {
                    entries.push((Row::ClearCover { owner, key }, t!("Clear"),
                        Some(LibraryAction::ClearShortcutCover { owner, key }), true, SpButtonKind::Neutral));
                }
            }
        }
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let (Some(ticket),Some(item))=(&mixed,target) && model.typed_members.manual {
        entries.push((Row::Membership{owner:item.owner,key:item.focus_id},t!("Local collections"),
            Some(LibraryAction::EditMixedMembership(ticket.clone())),true,SpButtonKind::Neutral));
    }
    if is_mixed {
        entries.push((Row::Cancel,t!("Cancel"),None,true,SpButtonKind::Neutral));
    } else {
        let import_available = import.is_some();
        entries.extend([
            (Row::Search, t!("Search"), Some(LibraryAction::OpenSearch), true, SpButtonKind::Neutral),
            (Row::Filters, t!("Filters"), Some(LibraryAction::ToggleFilterDrawer), true, SpButtonKind::Neutral),
            (Row::Sort, t!("Sort by"), Some(LibraryAction::OpenSort), true, SpButtonKind::Neutral),
            (Row::Import, t!("Import from Steam"), import, import_available, SpButtonKind::Neutral),
            (Row::Cancel, t!("Cancel"), None, true, SpButtonKind::Neutral),
        ]);
    }
    let title = t!("Options");
    let s = primitives::sanitize_scale(scale);
    let row_h = paint::row_height(46.0, s);
    let card = Rect::from_center_size(screen.center(), vec2(
        (380.0 * s).min(screen.width() * 0.96),
        (row_h * entries.len() as f32 + 70.0 * s).min(screen.height() * 0.96),
    ));
    let shell = primitives::sp_modal_shell(ui, screen, card, 1.0, Some(title), s);
    let clip = shell.content_rect.intersect(ui.clip_rect());
    if !clip.is_positive() { return (None, false); }
    let touch = state.w08_touch.read(ui, clip);
    if shell.dismissed_outside && !touch.blocks_tap { return (None, true); }
    // Semantic IDs prevent a live row replacement from spending old input:
    // most notably a same-shortcut Lepton relaunch has a different stop ID.
    let initial = entries.iter().find(|(_, _, _, enabled, _)| *enabled)
        .map_or(Row::Cancel.id(), |(row, _, _, _, _)| row.id());
    if opening { state.focus.current = Some(initial); state.gap16.started = true; }
    // Horizontal edges do not navigate this list, but are still part of
    // the input batch and must suppress a simultaneous confirmation.
    let raw_dir = state.dir.take();
    let activate = std::mem::take(&mut state.press) && raw_dir.is_none() && !opening && !touch.blocks_tap;
    let dir = raw_dir.filter(|d| matches!(d, Dir::Up | Dir::Down));
    let body = menu::clipped_child(ui, clip, clip);
    let content = row_h * entries.len() as f32;
    touch.apply(&mut state.scroll);
    state.scroll.clamp(content, clip.height());
    state.focus.begin_drawer(&body, dir, activate, |_| false, true);
    let ids: Vec<_> = entries.iter().filter(|(_, _, _, enabled, _)| *enabled)
        .map(|(row, _, _, _, _)| row.id()).collect();
    let mut chosen = None;
    for (i, (row, label, action, enabled, kind)) in entries.into_iter().enumerate() {
        let r = Rect::from_min_size(clip.min + vec2(0.0, i as f32 * row_h - state.scroll.pos), vec2(clip.width(), row_h));
        let id = row.id();
        if !enabled {
            let visible = r.intersect(clip);
            if visible.is_positive() {
                body.painter().rect_filled(r, primitives::corner_radius(4.0 * s), SpPalette::GREYNEUTRAL_6);
                body.painter().text(r.center(), Align2::CENTER_CENTER, label,
                    w::font_semibold(16.0 * s), SpPalette::GREYNEUTRAL_11);
                let response = body.interact(visible, id, egui::Sense::hover());
                response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, false, label));
                let _ = response.on_hover_text(t!("Unavailable"));
                paint::qa_record_control(body.painter(), visible, label);
            }
            continue;
        }
        let hit = primitives::sp_button(&body, &mut state.focus, id, r, clip,
            None, label, kind, None, s);
        if let Some(response) = &hit.response {
            response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Button, body.is_enabled(), label));
        }
        if hit.activated && clip.contains_rect(r) && !opening && !touch.blocks_tap
            && chosen.is_none() && !state.focus.moved { chosen = Some(action); }
    }
    state.focus.end(&ids, initial);
    menu::scroll_body_with_follow(&body, &state.focus, &mut state.scroll, clip, content, 0.0, true, !touch.blocks_tap);
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if let (Some(ticket), Some(command)) = (mixed, chosen.as_ref().and_then(|a|a.clone())) {
        return (Some(LibraryAction::MixedShortcutCommand {ticket,command:Box::new(command)}),true);
    }
    match chosen { Some(action) => (action, true), None => (None, false) }
}

#[derive(PartialEq)]
struct ShortcutSortScope {
    owner: FilterScope,
    revision: u64,
    viewport: egui::ViewportId,
    clip: Rect,
    live: ShortcutView,
    draft: ShortcutView,
}

struct ShortcutSortPaint {
    scope: ShortcutSortScope,
    frame: u64,
    rows: Vec<SortChoiceRow<usize>>,
}

fn shortcut_sort_input(
    body: &Ui,
    clip: Rect,
    events: &[egui::Event],
    mut contact: Option<(egui::TouchDeviceId, egui::TouchId)>,
) -> (bool, bool) {
    let mut pointer_flow = contact.is_some();
    let mut mixed_touch = false;
    let wheel = events.iter().any(|event| matches!(event,
        egui::Event::MouseWheel { delta, .. } if delta.x != 0.0 || delta.y != 0.0))
        || body.rect_contains_pointer(clip) && body.input(|input| input.smooth_scroll_delta.y != 0.0);
    let active = body.input(|input| {
        pointer_flow |= input.pointer.primary_down() || input.pointer.primary_pressed()
            || input.pointer.primary_released();
        input.viewport().focused.unwrap_or(input.raw.focused)
            && input.viewport().minimized != Some(true)
    });
    for event in events {
        if let egui::Event::Touch { device_id, id, .. } = event {
            pointer_flow = true;
            let token = (*device_id, *id);
            mixed_touch |= contact.is_some_and(|old| old != token);
            contact = Some(token);
        }
    }
    (pointer_flow, !wheel && !mixed_touch && active && body.is_enabled() && body.is_visible())
}

/// One exact host-owned shortcut transaction. Browse only stages an
/// owner/visit/revision-bound draft; no local W08 presentation write.
fn draw_shortcut_options(state: &mut LibraryFilterDrawerState, ui: &mut Ui, screen: Rect, scale: f32,
    model: &LibraryModel) -> (Option<LibraryAction>, bool) {
    let Some(scope) = model.filter_scope else { return state.finish_filter(false); };
    if state.filter_draft.is_some() || model.active_tab != LibraryTab::NonSteam {
        return state.finish_filter(false);
    }
    let live = model.shortcut_view;
    let session = state.shortcut_draft.get_or_insert((scope, model.shortcut_revision, live, live));
    if (session.0, session.1, session.2) != (scope, model.shortcut_revision, live) {
        return state.finish_filter(false);
    }
    let mut draft = session.3;
    let sorting = state.view == LibraryOverlayView::Sort;
    if sorting && state.sort_choice_finished { return (None, true); }
    let old_touch = state.w08_touch.contact.as_ref().map(|c| (c.device, c.id));
    let mut pointer = state.shortcut_sort_pointer.take();
    let prior = state.shortcut_sort_painted.take();
    let manual_scroll = sorting && std::mem::take(&mut state.sort_scroll_input);
    let title = if sorting { t!("Sort by") } else { t!("Filters") };
    let mut rows: Vec<(String, Option<ShortcutView>)> = if sorting {
        [ShortcutSort::Library, ShortcutSort::Alphabetical, ShortcutSort::Recent].into_iter()
            .map(|sort| (sort.label().into(), Some(ShortcutView { sort, ..draft }))).collect()
    } else {
        [ShortcutScope::All, ShortcutScope::Added, ShortcutScope::Importable].into_iter()
            .map(|scope| (scope.label(), Some(ShortcutView { scope, ..draft }))).collect()
    };
    let apply_idx = rows.len();
    rows.push((t!("Apply").into(), None));
    rows.push((t!("Cancel").into(), None));
    if !primitives::rect_is_finite(screen) || !screen.is_positive() { return (None, false); }
    let s = primitives::sanitize_scale(scale);
    let row_h = paint::row_height(46.0, s);
    let card = Rect::from_center_size(screen.center(), vec2((420.0*s).min(screen.width()*0.96),
        (row_h * rows.len() as f32 + 74.0*s).min(screen.height()*0.96)));
    let shell = primitives::sp_modal_shell(ui, screen, card, 1.0, Some(title), s);
    let clip = shell.content_rect.intersect(ui.clip_rect());
    if !clip.is_positive() { return (None, false); }
    let touch = state.w08_touch.read(ui, clip);
    if shell.dismissed_outside && !touch.blocks_tap { return state.finish_filter(false); }
    let key = Id::unique(("bp-shortcut-filter", sorting));
    let ids: Vec<_> = (0..rows.len()).map(|i| key.with(i)).collect();
    let initial = ids[rows.iter().position(|(_, choice)| *choice == Some(draft)).unwrap_or(0)];
    let opening = !state.gap16.started;
    let content = row_h * rows.len() as f32;
    if opening {
        state.focus.current = Some(initial);
        state.gap16.started = true;
        if sorting {
            let i = ids.iter().position(|id| *id == initial).unwrap_or(0);
            let top = i as f32 * row_h;
            state.scroll.reveal(top, top + row_h, clip.height(), 10.0);
            state.scroll.clamp(content, clip.height());
            state.scroll.pos = state.scroll.target;
        }
    }
    let raw_dir = state.dir.take();
    let dir = raw_dir.filter(|d| (!sorting || !opening) && matches!(d, Dir::Up | Dir::Down));
    let can_activate = std::mem::take(&mut state.press);
    let body = menu::clipped_child(ui, clip, clip);
    let frame = ui.ctx().cumulative_frame_nr();
    let fresh_pass = sorting && state.sort_choice_frame.replace(frame) != Some(frame);
    let events = if sorting { body.input(|input| input.events.clone()) } else { Vec::new() };
    let (pointer_flow, uncontested) = if sorting { shortcut_sort_input(&body, clip, &events, old_touch) }
        else { (false, true) };
    let quiet = uncontested && !manual_scroll && !touch.blocks_tap
        && !(can_activate && pointer_flow);
    let activate = can_activate && dir.is_none() && !opening && !touch.blocks_tap
        && (!sorting || (fresh_pass && raw_dir.is_none() && quiet && !pointer_flow));
    let controller_target = activate.then_some(state.focus.current).flatten();
    touch.apply(&mut state.scroll);
    state.scroll.clamp(content, clip.height());
    let painted_pos = state.scroll.pos;
    let row_at = |i: usize| Rect::from_min_size(
        clip.min + vec2(0.0, i as f32 * row_h - painted_pos), vec2(clip.width(), row_h));
    let proof = ShortcutSortScope {
        owner: scope, revision: model.shortcut_revision, viewport: ui.ctx().viewport_id(),
        clip, live, draft,
    };
    let prior = prior.as_ref().filter(|paint| paint.scope == proof
        && frame.checked_sub(paint.frame) == Some(1));
    let drawn_rows: Vec<_> = if sorting {
        (0..rows.len()).map(|i| SortChoiceRow { entry: i, rect: row_at(i) }).collect()
    } else { Vec::new() };
    let ready_rows: Vec<_> = if fresh_pass && !opening && raw_dir.is_none() && quiet {
        drawn_rows.iter().copied().filter(|row| {
            prior.is_some_and(|paint| paint.rows.contains(row))
                && sort_cancel_is_settled(row.rect, clip, painted_pos, &state.scroll)
        }).collect()
    } else { Vec::new() };
    if !pointer_flow { pointer = None; }
    let pointer_choice = if fresh_pass && prior.is_some() {
        sort_choice_pointer_release(&mut pointer, &ready_rows, &events)
    } else {
        if fresh_pass { pointer = None; }
        None
    };
    state.focus.begin_drawer(&body, dir, activate, |_| false, true);
    let mut selected = None;
    let mut reveal = None;
    for (i, (label, choice)) in rows.iter().enumerate() {
        let checked = *choice == Some(draft);
        let rect = row_at(i);
        let hit = primitives::sp_button(&body, &mut state.focus, ids[i], rect, clip,
            checked.then_some(icons::CHECK), label, SpButtonKind::Neutral, None, s);
        let accepted = if sorting {
            let controller = controller_target == Some(ids[i]) && hit.activated;
            let clicked = hit.response.as_ref().is_some_and(|response| {
                response.clicked_by(egui::PointerButton::Primary)
            });
            let row = &drawn_rows[i];
            if controller { reveal = Some(rect); }
            ready_rows.contains(row) && (controller || (clicked && pointer_choice == Some(*row)))
        } else {
            hit.activated && clip.contains_rect(rect) && !opening && !touch.blocks_tap
        };
        if accepted && !state.focus.moved && selected.is_none() { selected = Some(i); }
    }
    state.focus.end(&ids, initial);
    menu::scroll_body_with_follow(&body, &state.focus, &mut state.scroll, clip, content, 0.0, true,
        !touch.blocks_tap && (!sorting || (!pointer_flow && !manual_scroll)));
    if sorting {
        let settled = quiet && !ui.ctx().will_discard()
            && painted_pos == state.scroll.pos && painted_pos == state.scroll.target;
        if !settled { selected = None; }
        if selected.is_none() && quiet && !ui.ctx().will_discard() && let Some(rect) = reveal {
            // Consume the current press as reveal only; never carry it into a later paint.
            let top = rect.top() - clip.top() + painted_pos;
            state.scroll.reveal(top, top + rect.height(), clip.height(), 0.0);
            state.scroll.clamp(content, clip.height());
            if state.scroll.pos != state.scroll.target { ui.ctx().request_repaint(); }
        }
        if settled && state.scroll.pos == state.scroll.target {
            let visible: Vec<_> = drawn_rows.into_iter().filter(|row| {
                sort_cancel_is_settled(row.rect, clip, painted_pos, &state.scroll)
            }).collect();
            state.shortcut_sort_pointer = pointer.filter(|row| visible.contains(row));
            state.shortcut_sort_painted = Some(ShortcutSortPaint { scope: proof, frame, rows: visible });
        }
    }
    if touch.blocks_tap { return (None, false); }
    match selected {
        Some(i) if i == apply_idx => {
            state.shortcut_draft = None;
            if sorting {
                state.reset_sort_choice();
                state.sort_choice_finished = true;
            }
            ((draft != live).then_some(LibraryAction::SetShortcutView {
                expected: live, revision: model.shortcut_revision, next: draft,
            }), true)
        }
        Some(i) if i == apply_idx + 1 => {
            let result = state.finish_filter(false);
            if sorting { state.sort_choice_finished = true; }
            result
        }
        Some(i) => {
            if let Some(next) = rows[i].1 { draft = next; }
            if let Some(session) = state.shortcut_draft.as_mut() { session.3 = draft; }
            (None, false)
        }
        None => (None, false),
    }
}
/// Draw the host's currently active Library overlay and return a pure intent.
pub(crate) fn draw_library_overlay(
    state: &mut LibraryFilterDrawerState,
    ui: &mut Ui,
    screen: Rect,
    scale: f32,
    now: f64,
    model: &LibraryModel,
    _allow_gap16: bool,
) -> (Option<LibraryAction>, bool) {
    let Some(scope) = model.filter_scope else { return state.finish_filter(false); };
    if state.filter_scope.is_some_and(|old| old != scope) {
        return state.finish_filter(false);
    }
    if state.filter_scope.is_none() {
        state.bind_scope(scope);
    }
    let collection = model.drilled_collection.as_ref().map(|(key,_)|key);
    if !state.collection_scope_matches(collection)
        || !library_overlay_query_matches(&mut state.filter_query, model.search_open, &model.search_query)
    {
        // Retire any staged A/release before drawing the next projection.
        // Closing the old overlay doesn't alter the new committed text.
        return state.finish_filter(false);
    }
    if state.is_sort_menu() {
        if state.sort_choice_finished { return (None, true); }
        match state.sort_tab {
            Some(tab) if tab != model.active_tab => {
                // Even two Steam tabs with the same picker entries have
                // different saved preferences. No retained A/pointer/scroll
                // witness may transfer from the old tab to its replacement.
                let result = state.finish_filter(false);
                state.sort_choice_finished = true;
                return result;
            }
            None => state.sort_tab = Some(model.active_tab),
            _ => {}
        }
    }
    state.w08_controls = w08_native_path();
    state.stage_filters = false;
    let steam_facets = uses_steam_facets(model.active_tab);
    if steam_facets && state.shortcut_draft.is_some() { return state.finish_filter(false); }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let mixed_options = state.mixed_shortcut.is_some();
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    let mixed_options = false;
    let (action, close) = if mixed_options {
        let view = W08View { owner:scope.owner, frame:ui.ctx().cumulative_frame_nr(),
            tab:model.active_tab,ready:false,shortcut_scope:model.shortcut_view.scope,
            shortcut_alphabetical:false,shortcut_opener:None };
        draw_w08_nonsteam(state,ui,screen,scale,model,view)
    } else if model.active_tab == LibraryTab::NonSteam {
        if state.view == LibraryOverlayView::Options {
            let view = w08_live_view(ui, model).filter(|view| view.owner == scope.owner)
                .unwrap_or(W08View { owner: scope.owner, frame: ui.ctx().cumulative_frame_nr(),
                    tab: model.active_tab, ready: false, shortcut_scope: model.shortcut_view.scope,
                    shortcut_alphabetical: model.shortcut_view.sort == ShortcutSort::Alphabetical, shortcut_opener: None });
            draw_w08_nonsteam(state, ui, screen, scale, model, view)
        } else {
            draw_shortcut_options(state, ui, screen, scale, model)
        }
    } else if state.view == LibraryOverlayView::Options {
        draw_library_options(state, ui, screen, scale, steam_facets)
    } else if !steam_facets {
        return state.finish_filter(false);
    } else if state.is_sort_menu() {
        if let Some(root_scope) = model.root_collection_sort_scope() {
            let current = SortMenuEntry::Collection(root_collection_sort(ui.ctx(), root_scope.owner));
            let (picked, close) = draw_sort_picker(
                state, ui, screen, scale, current, &COLLECTION_SORT_MENU_ENTRIES, true,
            );
            // Only the host's live ScopedFilter receipt can change the
            // owner-local root shelf preference. Cancel performs no write.
            (picked.and_then(|entry| match entry {
                SortMenuEntry::Collection(sort) => Some(LibraryAction::SetCollectionSort(sort)),
                _ => None,
            }), close)
        } else {
            draw_sort_menu(state, ui, screen, scale, model.current_sort(), true)
        }
    } else {
        // Single centered host-owned editor; touch/cancel/focus stay on the same shared route.
        draw_filter_drawer(state, ui, screen, scale, now, 0.0, model)
    };
    (action.map(|change| LibraryAction::ScopedFilter { scope, collection:collection.cloned(), change: Box::new(change) }), close)
}

/// Compatibility with the old split consumer. The single explicitly applied
/// ScopedFilter/ApplyFilters action is authoritative; the old batch stays
/// empty so the host can never apply the same draft twice.
pub(crate) fn draw_library_overlay_with_filter_batch(
    state:&mut LibraryFilterDrawerState,ui:&mut Ui,screen:Rect,scale:f32,now:f64,
    model:&LibraryModel,allow_gap16:bool,
)->(Option<LibraryAction>,bool,Vec<LibraryAction>){
    use crate::bigpicture::nav_sound;
    let requested = state.dir;
    let before = state.focus.current;
    let (action,close)=draw_library_overlay(state,ui,screen,scale,now,model,allow_gap16);
    // Lists reject horizontal edges, while the filter footer redirects them
    // even when Apply is disabled. Only the final controller destination counts.
    if !close && requested.is_some() && state.focus.last_dir == requested
        && state.focus.moved && !state.focus.by_pointer
        && before.is_some() && state.focus.current.is_some() && before != state.focus.current
        && !ui.ctx().will_discard()
    {
        nav_sound::play_input_cue(ui.ctx(), nav_sound::Cue::FocusMove, true);
    }
    (action,close,Vec::new())
}

// ---------- Centered Library Filter Sheet ----------

/// Authoritative live centered SteamOS library filter sheet renderer
/// (drawn inside `drawer_screen` above Library when `bp.library_filter_drawer.is_some()`).
/// Returns `(Option<LibraryAction>, close_drawer)`.
fn draw_filter_drawer(state:&mut LibraryFilterDrawerState,ui:&mut Ui,screen:Rect,scale:f32,
    _now:f64,_stick_delta:f32,model:&LibraryModel)->(Option<LibraryAction>,bool){
    gap16_filter::draw_centered_live(state,ui,screen,scale,model)
}

#[cfg(test)]
mod tests {
    #[test]
    fn w52_grid_partitions_only_the_final_focus_and_keeps_resting_order() {
        let mut cells: Vec<_> = (1000..1036).collect();
        let original = cells.clone();
        let mut checks = 0;
        paint_focus_last(&mut cells, |&n| { checks += 1; n == 1013 });
        assert_eq!(checks, 14);
        assert_eq!(cells.pop(), Some(1013));
        assert!(cells.into_iter().eq(original.iter().copied().filter(|&n| n != 1013)));
        let mut cells = original.clone();
        paint_focus_last(&mut cells, |&n| n == 2048);
        assert_eq!(cells, original);
    }

    #[test]
    fn w52_grid_cover_receipt_uses_actual_body_not_the_registered_caption() {
        use egui::vec2;
        let body = Rect::from_min_max(egui::pos2(0.0, 10.0), egui::pos2(100.0, 100.0));
        let cover = Rect::from_min_max(egui::pos2(10.0, 0.0), egui::pos2(30.0, 10.0));
        assert!(!cover_was_painted(cover, body));
        assert!(cover_was_painted(cover.translate(vec2(0.0, 0.1)), body));
        assert!(!cover_was_painted(cover.translate(vec2(f32::NAN, 0.0)), body));
    }

    #[test]
    fn w33_library_vertical_wheel_guard_accepts_raw_or_smooth_without_consuming() {
        let wheel = |delta, phase| egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Line, delta, phase,
            source: egui::MouseWheelSource::Unknown, modifiers: egui::Modifiers::NONE,
        };
        let mut input = egui::InputState::default();
        assert!(!library_vertical_wheel_active(&input));
        input.raw.events.extend([
            wheel(vec2(1.0, 0.0), egui::TouchPhase::Move),
            wheel(vec2(0.0, 0.0), egui::TouchPhase::Move),
            wheel(vec2(0.0, -1.0), egui::TouchPhase::Cancel),
        ]);
        assert!(!library_vertical_wheel_active(&input));
        input.raw.events.push(wheel(vec2(0.0, -1.0), egui::TouchPhase::Move));
        assert!(library_vertical_wheel_active(&input));
        assert_eq!(input.smooth_scroll_delta, egui::Vec2::ZERO);
        assert_eq!(input.raw.events.len(), 4);

        input.raw.events.clear();
        input.smooth_scroll_delta = vec2(0.0, 0.5);
        assert!(library_vertical_wheel_active(&input));
        assert_eq!(input.smooth_scroll_delta, vec2(0.0, 0.5));
    }

    #[test]
    fn w38_empty_library_restores_only_the_same_scope_and_exact_card() {
        let scope = super::LibraryGridFocusScope {
            parent: super::FilterScope { owner: 7, visit: 17, epoch: 3 },
            login: 4,
        };
        let key = super::CollectionKey::LocalGroup { owner: 7, id: 9 };
        let card = egui::Id::new("last exact card");
        let old = super::LibraryGridFocusObservation {
            scope: Some(scope),
            tab: super::LibraryTab::Collections,
            collection: Some(key.clone()),
            focused: Some((card, 2.0)),
            geometry: None,
            anchor: None,
            revealing: None,
            opened_detail: false,
            manual_owner: Some(card),
            empty: true,
        };
        assert!(old.matches(Some(scope), super::LibraryTab::Collections, Some(&key)));
        assert!(!old.matches(Some(super::LibraryGridFocusScope { login: 5, ..scope }),
            super::LibraryTab::Collections, Some(&key)));
        assert!(!old.matches(Some(scope), super::LibraryTab::Collections, None));
        let clear = egui::Id::unique("bp-steam-lib-empty-clear-filters");
        assert_eq!(old.after_empty(Some(clear), true), Some(card));
        assert_eq!(old.after_empty(Some(collection_back_id(&key, Some(scope))), false), Some(card));
        assert_eq!(old.after_empty(Some(collection_back_id(&key, Some(LibraryGridFocusScope { login: 5, ..scope }))), false), None);
        assert_eq!(old.after_empty(Some(egui::Id::new("other toolbar")), false), None);
        assert_eq!(old.after_empty(None, false), Some(card));
        let restored = [egui::Id::new("same old index"), card];
        let returned = old.after_empty(Some(clear), false).unwrap();
        assert_eq!(restored.iter().position(|id| *id == returned), Some(1));
        assert!(![egui::Id::new("same old index")].contains(&returned));

        let old = super::LibraryGridFocusObservation { opened_detail: true, empty: false, ..old };
        let target_scope = super::LibraryGridFocusScope {
            parent: super::FilterScope { visit: 23, epoch: scope.parent.epoch + 2, ..scope.parent },
            ..scope
        };
        let tab = super::LibraryTab::Collections;
        assert!(old.is_detail_return(Some(target_scope), tab, Some(&key), Some(card)));
        assert!(!old.is_detail_return(Some(target_scope), tab, Some(&key), Some(clear)));
        assert!(!old.is_detail_return(Some(target_scope), tab, None, Some(card)));
        assert!(!old.is_detail_return(Some(scope), tab, Some(&key), Some(card)));
        assert!(!old.is_detail_return(Some(super::LibraryGridFocusScope { login: 5, ..target_scope }),
            tab, Some(&key), Some(card)));
    }

    /// The real capsule renderer with an in-memory catalog, no cover sources
    /// and only the host's focus registration/reconciliation boundaries.
    #[allow(clippy::too_many_arguments)]
    fn w41_capsule_frame(
        ctx: &egui::Context, bp: &mut BigPicture, view: Rect, scale: f32,
        model: &LibraryModel, state: &client::state::State, next_page: bool, confirm: bool,
    ) -> Option<LibraryAction> {
        let theme = Theme::default();
        let metrics = compute_library_grid_metrics(view, scale);
        let mut action = None;
        let mut raw = egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() };
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
        let mut out = ctx.run_ui(raw, |ui| {
            ui.set_clip_rect(view);
            bp.preferred = None;
            bp.focus.begin(ui, None, confirm);
            let mut input = base_draw_input(view, &theme);
            input.scale = scale;
            input.rt = next_page;
            input.family_state = Some(state);
            let top = view.top() + 12.0 - bp.scroller("page").pos;
            action = draw_capsule_grid(bp, ui, view.left() + metrics.gutter, top,
                view.width() - 2.0 * metrics.gutter, view, &input, &metrics, model, scale).1;
            let preferred: Vec<_> = bp.preferred.into_iter().collect();
            bp.focus.end(&preferred, model.active_tab.id());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        action
    }

    fn w41_fixture_identity() -> client::state::State {
        let mut state = client::state::State::default();
        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 4 });
        assert_eq!(state.launch_epoch, 4);
        state
    }

    #[test]
    fn w51_stationary_short_final_row_reflows_without_stealing_manual_scroll() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let tight = Rect::from_min_max(view.min, view.right_bottom() - vec2(0.0, 96.0));
        let scale = 1.0;
        let metrics = compute_library_grid_metrics(view, scale);
        let stride = metrics.card_h + metrics.row_gap;
        let (mut model, _, _) = multirow_fixture(view);
        model.games.truncate(metrics.cols * 2 + 1);
        model.counts.all_games = model.games.len();
        model.filter_scope = Some(FilterScope { owner: 7, visit: 3, epoch: 2 });
        let selected = model.games.last().unwrap();
        let id = selected.focus_id;
        let app = selected.app_id;
        let state = w41_fixture_identity();
        let theme = Theme::default();
        // Row 2, column 0: exactly the single card in the final short row.
        // Keep layout and row y constant while the painted body loses space.
        let offset = 12.0 + 2.0 * stride + metrics.card_h - (view.bottom() - 16.0);

        for manual in [false, true] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            bp.scroller("page").pos = offset;
            bp.scroller("page").target = offset;
            let frame = |bp: &mut BigPicture, clip: Rect, stick: f32, confirm: bool| {
                let mut action = None;
                let resized = compute_library_grid_metrics(clip, scale);
                assert_eq!(resized.cols, metrics.cols);
                assert_eq!(resized.card_h, metrics.card_h);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), focused: true,
                    ..Default::default() }, |ui| {
                    ui.set_clip_rect(clip);
                    bp.preferred = None;
                    bp.focus.begin(ui, None, confirm);
                    let mut input = base_draw_input(clip, &theme);
                    input.family_state = Some(&state);
                    input.stick_scroll = stick;
                    let top = view.top() + 12.0 - bp.scroller("page").pos;
                    let (bottom, dispatched) = draw_capsule_grid(bp, ui, clip.left() + resized.gutter, top,
                        clip.width() - 2.0 * resized.gutter, clip, &input, &resized, &model, scale);
                    action = dispatched;
                    let tail = capsule_scroll_tail(resized.card_h,
                        recent_date_strip_height(resized.card_w, resized.row_gap), scale);
                    // Same content floor and last-row tail as draw_inner;
                    // the host clamps before its scroll animation advances.
                    bp.scroller("page").clamp((bottom - top + 12.0 + tail).max(clip.height()), clip.height());
                    let preferred: Vec<_> = bp.preferred.into_iter().collect();
                    bp.focus.end(&preferred, model.active_tab.id());
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                action
            };
            assert_eq!(frame(&mut bp, view, 0.0, false), None);
            let old = bp.focus.focused().unwrap().0;
            assert!(view.contains_rect(old) && !tight.contains_rect(old));
            if manual {
                // A live wheel/stick owner retains the offset even through a
                // reflow. Do not count the clip change as controller input.
                assert_eq!(frame(&mut bp, view, 1.0, false), None);
            }
            assert_eq!(frame(&mut bp, tight, 0.0, false), None);
            assert_eq!(bp.focus.current, Some(id));
            assert_eq!(bp.focus.focused().unwrap().0, old,
                "no scroll step yet: exactly the same registered tile, new clip");
            let restored = bp.scroller("page").target;
            if manual {
                assert_eq!(restored, offset);
                continue;
            }
            assert!(restored > offset, "reveal a newly clipped selected card without an extra A");
            bp.scroller("page").pos = restored;
            assert_eq!(frame(&mut bp, tight, 0.0, false), None);
            assert!(tight.contains_rect(bp.focus.focused().unwrap().0));
            assert_eq!(frame(&mut bp, tight, 0.0, true), Some(LibraryAction::OpenGame(app)),
                "only a fresh A on the settled exact card activates");
        }
    }

    #[test]
    fn w41_page_jump_anchors_the_actual_card_in_the_thousand_item_projection() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let state = w41_fixture_identity();
        let mut model = sample_model(LibraryTab::Installed);
        let seed = model.games[0].clone();
        model.games = (0..1000).map(|n| {
            let app_id = 8_700_000 + n;
            LibraryCapsuleItem {
                app_id, focus_id: Id::unique(("w41-fixture", app_id)), installed: true, ..seed.clone()
            }
        }).collect();
        model.counts.installed = model.games.len();
        let scale = 1.5;
        let metrics = compute_library_grid_metrics(view, scale);
        let stride = metrics.card_h + metrics.row_gap;
        let i = metrics.cols * 100 + 1;
        let mut bp = BigPicture::default();
        bp.focus.current = Some(model.games[i].focus_id);
        let offset = (i / metrics.cols) as f32 * stride;
        bp.scroller("page").pos = offset;
        bp.scroller("page").target = offset;
        let frame = |bp: &mut BigPicture, model: &LibraryModel, jump, confirm| {
            w41_capsule_frame(&ctx, bp, view, scale, model, &state, jump, confirm)
        };
        assert_eq!(frame(&mut bp, &model, false, false), None);
        assert_eq!(frame(&mut bp, &model, true, true), None);
        let selected = bp.focus.current.unwrap();
        let picked = model.games.iter().position(|item| item.focus_id == selected).unwrap();
        assert!(picked > i);
        let old = ctx.data(|d| d.get_temp::<LibraryGridFocusObservation>(
            Id::unique(("bp-steam-library-repacked-focus", bp.in_game())))).unwrap();
        assert_eq!(old.focused.map(|(id, _)| id), Some(selected));

        let following = model.games[picked + 1].focus_id;
        model.games.remove(picked); // a synthetic Installed membership change
        model.games.rotate_right(1); // the old ordinal now points at a different item
        assert_ne!(model.games[picked].focus_id, following);
        assert_eq!(frame(&mut bp, &model, false, true), None, "stale A must not activate the fallback");
        assert_eq!(bp.focus.current, Some(following), "ID adjacency, not the old ordinal");
    }

    #[test]
    fn w41_back_through_empty_collection_recovers_only_the_exact_returned_card() {
        use super::super::super::{Page, Tab};
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let state = w41_fixture_identity();
        let mut model = sample_model(LibraryTab::Collections);
        // An ordinary read-only collection: no native data or launch route.
        model.drilled_collection = Some((CollectionKey::AccountStatic { owner: 7, id: "fixture".into() },
            "Fixture".into()));
        model.active_filter_count = 1;
        let seed = &model.games[0];
        let fixture = |app_id, label: &str| LibraryCapsuleItem {
            app_id, title: label.into(), focus_id: Id::unique(("w41-fixture", app_id)), ..seed.clone()
        };
        let picked = fixture(8_740_002, "Original fixture game");
        let other = fixture(8_740_001, "Other fixture game");
        model.games = vec![picked.clone()];
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.page_focus_epoch = 1;
        bp.focus.current = Some(picked.focus_id);
        let frame = |bp: &mut BigPicture, model: &LibraryModel, confirm| {
            w41_capsule_frame(&ctx, bp, view, 1.5, model, &state, false, confirm)
        };
        assert_eq!(frame(&mut bp, &model, false), None);
        assert_eq!(frame(&mut bp, &model, true), Some(LibraryAction::OpenGame(picked.app_id)));
        bp.open(Page::Game(picked.app_id), 2.0);
        assert_eq!(bp.page(), Page::Game(picked.app_id));
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        model.filter_scope = Some(FilterScope {
            owner: 7, visit: bp.page_since.to_bits(), epoch: bp.page_focus_epoch,
        });
        model.games.clear(); // a valid empty result, not loading/offline
        assert_eq!(frame(&mut bp, &model, true), None);
        let clear = Id::unique("bp-steam-lib-empty-clear-filters");
        assert_eq!(bp.focus.current, Some(clear));

        // A filter reopen paints the background without replacing the empty
        // anchor. The selected game can return with a different ordinal.
        bp.library_filter_drawer = Some(LibraryFilterDrawerState::new(3.1));
        assert_eq!(frame(&mut bp, &model, false), None);
        bp.library_filter_drawer = None;
        model.games = vec![other, picked.clone()];
        assert_eq!(frame(&mut bp, &model, true), None, "the return frame cannot open a game");
        assert_eq!(bp.focus.current, Some(picked.focus_id));
        assert_eq!(frame(&mut bp, &model, false), None);
        assert_eq!(frame(&mut bp, &model, true), Some(LibraryAction::OpenGame(picked.app_id)));
    }

    #[test]
    fn w52_dynamic_sections_last_row_clear_back_and_refill_require_fresh_input() {
        use egui::{Event, Modifiers, PointerButton};
        let theme = Theme::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let state = w41_fixture_identity();
        for filtered in [false, true] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut full = sample_model(LibraryTab::Collections);
            let collection = CollectionKey::AccountDynamic {owner: 7, id: "fictional-orchard".into()};
            full.drilled_collection = Some((collection.clone(), "Fictional Orchard".into()));
            full.active_filter_count = usize::from(filtered);
            full.games.truncate(1);
            let game = &mut full.games[0];
            game.app_id = 9_000_123;
            game.title = "Fictional Apricot".into();
            game.focus_id = Id::unique(("w52-orchard", game.app_id));
            let target = game.focus_id;
            let mut empty = full.clone();
            empty.games.clear();
            let mut input = base_draw_input(view, &theme);
            input.family_state = Some(&state);
            let back = collection_back_id(&collection, library_grid_focus_scope(&input, &full));
            let clear = Id::unique("bp-steam-lib-empty-clear-filters");
            let control = if filtered {clear} else {back};
            let frame = |bp: &mut BigPicture, m: &LibraryModel, press: bool, events: Vec<Event>| {
                let mut action = None;
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput {screen_rect: Some(view), focused: true, events,
                    ..Default::default()}, |ui| {
                    ui.set_clip_rect(view);
                    bp.preferred = None;
                    bp.focus.begin(ui, None, press);
                    // Include the real breadcrumb ahead of the body, as in draw().
                    // A body-only harness cannot detect a stale A exiting here.
                    let mut g = LibraryCardActivation::begin(bp, ui, &input, m, "collection-back", false);
                    let (top, crumb) = draw_collection_breadcrumb(bp, ui, 24.0, 20.0,
                        1200.0, view, back, "Fictional Orchard", &mut g, m.games.len(), 1.0);
                    g.finish(ui);
                    let metrics = compute_library_grid_metrics(view, 1.0);
                    let (_, grid) = draw_capsule_grid(bp, ui, 24.0, top, 1200.0, view, &input, &metrics, m, 1.0);
                    action = crumb.or(grid);
                    let preferred: Vec<_> = bp.preferred.into_iter().collect();
                    bp.focus.end(&preferred, LibraryTab::Collections.id());
                }));
                action
            };
            bp.focus.current = Some(target);
            assert_eq!(frame(&mut bp, &full, false, vec![]), None);
            assert_eq!(frame(&mut bp, &empty, true, vec![]), None);
            assert_eq!(bp.focus.current, Some(control));
            assert_eq!(frame(&mut bp, &empty, false, vec![]), None);
            assert_eq!(frame(&mut bp, &empty, true, vec![]),
                Some(if filtered {LibraryAction::ClearFilters} else {LibraryAction::ExitCollection}));
            assert_eq!(frame(&mut bp, &full, true, vec![]), None, "refill must not exit/open");
            assert_eq!(bp.focus.current, Some(target));
            assert_eq!(frame(&mut bp, &full, true, vec![]), Some(LibraryAction::OpenGame(9_000_123)));

            // Last row disappears while Back is held. Its stable logical ID
            // and geometry cannot certify a release from the other section.
            bp.focus.current = Some(back);
            frame(&mut bp, &full, false, vec![]);
            let pos = bp.focus.focused().unwrap().0.center();
            let edge = |pressed| Event::PointerButton {pos, button: PointerButton::Primary,
                pressed, modifiers: Modifiers::NONE};
            frame(&mut bp, &full, false, vec![Event::PointerMoved(pos)]);
            assert_eq!(frame(&mut bp, &full, false, vec![edge(true)]), None);
            assert_eq!(frame(&mut bp, &empty, false, vec![edge(false)]), None);
            assert_eq!(frame(&mut bp, &empty, false, vec![edge(true)]), None);
            assert_eq!(frame(&mut bp, &empty, false, vec![edge(false)]), Some(LibraryAction::ExitCollection));
        }
    }

    #[test]
    fn w52_grid_empty_return_recovers_middle_and_back_rows_before_confirming() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let state = w41_fixture_identity();
        let (mut full, cols, stride) = multirow_fixture(view);
        full.active_filter_count = 1;
        let ordinal = cols * 5 + 1;
        let original = full.games[ordinal].focus_id;
        let successor = full.games[ordinal + 1].focus_id;
        let predecessor = full.games[ordinal - 1].focus_id;
        let mut empty = full.clone();
        empty.games.clear();

        for case in ["same", "reordered", "next", "previous", "ordinal", "clamped", "retained"] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.focus.current = Some(original);
            bp.scroller("page").pos = 5.0 * stride;
            bp.scroller("page").target = 5.0 * stride;
            let frame = |bp: &mut BigPicture, model: &LibraryModel, confirm| {
                w41_capsule_frame(&ctx, bp, view, 1.0, model, &state, false, confirm)
            };
            assert_eq!(frame(&mut bp, &full, false), None, "{case}");
            assert_eq!(frame(&mut bp, &empty, false), None, "{case}");
            // The real host clamps the empty body's content to one viewport.
            // Simulate that boundary, then let the actual grid request reveal.
            bp.scroller("page").pos = 0.0;
            bp.scroller("page").target = 0.0;
            if case == "retained" {
                // A direct logical return can retain the ID, but not its scroll.
                bp.focus.current = Some(original);
            }

            let mut refill = full.clone();
            let expected = match case {
                "same" | "retained" => original,
                "reordered" => {
                    refill.games.rotate_right(cols);
                    original
                }
                "next" | "previous" | "ordinal" | "clamped" => {
                    refill.games.remove(ordinal);
                    if case != "next" { refill.games.remove(ordinal); }
                    if case == "ordinal" || case == "clamped" {
                        refill.games.remove(ordinal - 1);
                    }
                    match case {
                        "next" => {
                            refill.games.rotate_right(cols);
                            assert_ne!(refill.games[ordinal].focus_id, successor);
                            successor
                        }
                        "previous" => {
                            refill.games.rotate_left(cols);
                            predecessor
                        }
                        "ordinal" => refill.games[ordinal].focus_id,
                        "clamped" => {
                            refill.games.truncate(cols * 4 + 1);
                            refill.games.last().unwrap().focus_id
                        }
                        _ => unreachable!(),
                    }
                }
                _ => unreachable!(),
            };
            let game = refill.games.iter().find(|game| game.focus_id == expected).unwrap();
            assert_ne!(refill.games[0].focus_id, expected, "{case}");
            assert_eq!(frame(&mut bp, &refill, true), None, "old A crossed empty view: {case}");
            assert_eq!(bp.focus.current, Some(expected), "{case}");
            let target = bp.scroller("page").target;
            assert!(target > 0.0, "hidden target was not revealed: {case}");
            bp.scroller("page").pos = target;
            assert_eq!(frame(&mut bp, &refill, false), None, "{case}");
            assert!(view.contains_rect(bp.focus.focused().unwrap().0), "{case}");
            assert_eq!(frame(&mut bp, &refill, true), Some(LibraryAction::OpenGame(game.app_id)),
                "only a fresh edge on the settled target may dispatch: {case}");
        }
    }

    #[test]
    fn w52_grid_empty_return_does_not_restore_retired_view_owners() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let (mut full, cols, _) = multirow_fixture(view);
        full.active_filter_count = 1;
        let original = full.games[cols * 4 + 1].focus_id;
        let mut empty = full.clone();
        empty.games.clear();
        for boundary in ["visit", "tab", "login", "loading", "offline"] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let state = w41_fixture_identity();
            bp.focus.current = Some(original);
            let frame = |bp: &mut BigPicture, model: &LibraryModel, state: &client::state::State| {
                w41_capsule_frame(&ctx, bp, view, 1.0, model, state, false, false)
            };
            assert_eq!(frame(&mut bp, &full, &state), None);
            assert_eq!(frame(&mut bp, &empty, &state), None);
            let key = Id::unique(("bp-steam-library-repacked-focus", bp.in_game()));
            assert!(ctx.data(|d| d.get_temp::<LibraryGridFocusObservation>(key)).unwrap().empty);
            let mut changed = empty.clone();
            let mut later = w41_fixture_identity();
            match boundary {
                "visit" => changed.filter_scope.as_mut().unwrap().visit += 1,
                "tab" => changed.active_tab = LibraryTab::Installed,
                "login" => later.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 5 }),
                "loading" => changed.loading_library = true,
                "offline" => changed.offline_library_empty = true,
                _ => unreachable!(),
            }
            assert_eq!(frame(&mut bp, &changed, &later), None, "{boundary}");
            assert!(ctx.data(|d| d.get_temp::<LibraryGridFocusObservation>(key)).is_none(), "{boundary}");
            // Even coming back to the initial scope cannot resurrect an anchor
            // after another view painted a real empty frame.
            assert_eq!(frame(&mut bp, &full, &state), None, "{boundary}");
            assert_ne!(bp.focus.current, Some(original), "{boundary}");
        }
    }

    #[test]
    fn w52_grid_empty_return_respects_pointer_owned_focus_and_toolbar_choices() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let (mut model, cols, stride) = multirow_fixture(view);
        let at = cols * 3 + 1;
        let ids: Vec<_> = model.games.iter().map(|game| game.focus_id).collect();
        let original = ids[at];
        let observation = LibraryGridFocusObservation {
            scope: Some(LibraryGridFocusScope { parent: model.filter_scope.unwrap(), login: 4 }),
            tab: model.active_tab, collection: None, focused: Some((original, 3.0 * stride)),
            geometry: None, anchor: super::super::super::screens::library_search::GridAnchor::at(at, ids.len(), |i| ids[i]),
            revealing: None, opened_detail: false, manual_owner: None, empty: true,
        };
        model.games.remove(at);
        let plan = LibraryGridPlan::build(&model, cols, stride, None, false, None, None);
        assert_eq!(plan.resume_after_empty(&observation, Some(original), true), None);
        assert_eq!(plan.resume_after_empty(&observation, Some(model.active_tab.id()), false), None);
        assert_eq!(plan.resume_after_empty(&observation, Some(ids[at + 1]), false), None);
        assert_eq!(plan.resume_after_empty(&observation, Some(original), false), Some((ids[at + 1], at)));
    }

    #[test]
    fn w32_section_header_elides_long_names_before_the_right_gutter() {
        for (physical, density) in [(vec2(1280.0, 720.0), 1.0), (vec2(1920.0, 1080.0), 1.5)] {
            let screen = Rect::from_min_size(Pos2::ZERO, physical / density);
            let rect = Rect::from_min_size(pos2(32.0, 84.0), vec2(screen.width() / 6.0, 80.0));
            let ctx = egui::Context::default();
            let label = "LongCollectionWithoutSpaces混合标题".repeat(6);
            let mut input = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(density);
            let mut out = ctx.run_ui(input, |ui| {
                paint_library_section_header(ui.painter(), rect, &label, false, 1.25, None);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(flatten_clipped_shapes(&out.shapes).iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.text() == label.as_str() && t.galley.elided && t.galley.rows.len() == 1
                && rect.expand(0.5).contains_rect(t.galley.rect.translate(t.pos.to_vec2())))));
        }
    }

    #[test]
    fn w29_library_five_columns_keep_last_focus_clear_at_both_dpis() {
        for (physical, ppp) in [(vec2(1280.0, 720.0), 1.0), (vec2(1920.0, 1080.0), 1.5)] {
            let view = Rect::from_min_size(Pos2::ZERO, physical / ppp);
            let m = compute_library_grid_metrics(view, 1.0);
            assert_eq!(m.cols, 5);
            let last = Rect::from_min_size(view.min, vec2(m.card_w, m.card_h));
            let shown = primitives::sp_capsule_card_rect(last, 1.0, false);
            for strip in [0.0, recent_date_strip_height(m.card_w, m.row_gap)] {
                let footer = last.bottom() + strip + capsule_scroll_tail(last.height(), strip, 1.0);
                let shown_bottom = shown.bottom() + strip * shown.width() / last.width();
                assert!(footer - shown_bottom >= 39.99);
            }
        }
    }

    #[test]
    fn w185_collection_identity_scopes_card_focus_details_and_permissions() {
        use super::{CollectionIndex, CollectionKey, collection_card_id};
        let static_a = CollectionKey::AccountStatic { owner: 7, id: "uc-a".into() };
        let static_b = CollectionKey::AccountStatic { owner: 7, id: "uc-b".into() };
        let readonly = CollectionKey::DeviceDynamic { owner: 7, id: "uc-a".into() };
        let other_source = CollectionKey::AccountDynamic { owner: 7, id: "uc-a".into() };
        let shelf = CollectionKey::LocalGroup { owner: 7, id: 1 };
        let pending = CollectionKey::LocalStaticSnapshot { owner: 7, id: "uc-a".into() };
        let mut idx = CollectionIndex::default();
        for (key, member, may_edit) in [(static_a.clone(), 3, true), (static_b.clone(), 4, false),
            (readonly.clone(), 5, true), (other_source.clone(), 6, false), (shelf.clone(), 7, true), (pending.clone(), 8, true)] {
            idx.insert(key, "same".into(), [member].into_iter().collect(), may_edit);
        }
        assert_eq!(idx.cards.len(), 6);
        assert_eq!(idx.cards.iter().map(|c| collection_card_id(&c.key)).collect::<std::collections::HashSet<_>>().len(), 6);
        assert_eq!(idx.cards.iter().map(|c| (!c.read_only_steam, c.collage_apps.clone())).collect::<Vec<_>>(),
                   vec![(false, vec![3]), (false, vec![4]), (false, vec![5]), (false, vec![6]), (true, vec![7]), (false, vec![8])]);
        for (key, member) in [(static_a, 3), (static_b, 4), (readonly, 5), (other_source, 6), (shelf, 7), (pending, 8)] {
            let selected = (key.clone(), "old label".into());
            let (detail_key, label) = idx.resolve(Some(&selected), 7).unwrap();
            assert_eq!(label, "same");
            assert_eq!(idx.members[&detail_key], [member].into_iter().collect());
            assert!(idx.resolve(Some(&selected), 8).is_none());
            let switched = CollectionKey::AccountStatic { owner: 8, id: "uc-a".into() };
            assert_ne!(collection_card_id(&key), collection_card_id(&switched));
        }
    }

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



    #[test]
    fn w52_library_filter_hint_mode_preserves_the_controller_family() {
        let live = FilterScope { owner: 7, visit: 11, epoch: 13 };
        let choose = |preference, keyboard_edge, family| {
            library_filter_hint_family(Some(live), Some(live), preference, keyboard_edge, family)
        };
        for family in [GlyphFamily::Xbox, GlyphFamily::Nintendo, GlyphFamily::PlayStation,
            GlyphFamily::SteamDeck]
        {
            for keyboard_edge in [false, true] {
                assert_eq!(choose(ButtonHintMode::Keyboard, keyboard_edge, family),
                    Some(GlyphFamily::Keyboard));
                assert_eq!(choose(ButtonHintMode::Controller, keyboard_edge, family), Some(family));
                assert_eq!(choose(ButtonHintMode::Auto, keyboard_edge, family),
                    Some(if keyboard_edge { GlyphFamily::Keyboard } else { family }));
            }
        }
        assert_eq!(choose(ButtonHintMode::Keyboard, false, GlyphFamily::Keyboard),
            Some(GlyphFamily::Keyboard), "pad-opened forced Keyboard is not a missing hint");
        assert_eq!(choose(ButtonHintMode::Auto, false, GlyphFamily::Keyboard), None,
            "a keyboard-shaped default without a real contextual edge is not proof in Auto");

        for stale in [None, Some(FilterScope { owner: 8, ..live }),
            Some(FilterScope { visit: 12, ..live }), Some(FilterScope { epoch: 14, ..live })]
        {
            for preference in ButtonHintMode::ALL {
                assert_eq!(library_filter_hint_family(
                    stale, Some(live), preference, true, GlyphFamily::SteamDeck,
                ), None);
            }
        }
        let invalid = Some(FilterScope { owner: 0, ..live });
        assert_eq!(library_filter_hint_family(
            invalid, invalid, ButtonHintMode::Keyboard, true, GlyphFamily::Keyboard,
        ), None);
    }

    fn w52_filter_hint_draw_frame(
        ctx: &egui::Context,
        state: &mut LibraryFilterDrawerState,
        model: &LibraryModel,
        publish: impl Fn(&Ui),
    ) -> ((Option<LibraryAction>, bool), bool, bool) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut outcome = (None, false);
        let mut out = ctx.run_ui(egui::RawInput {
            screen_rect: Some(screen), focused: true, ..Default::default()
        }, |ui| {
            // A front Library drawer leaves its window enabled while disabling
            // the underlying Library's hit targets. Use that actual paint split.
            let background = ui.new_child(egui::UiBuilder::new().max_rect(screen).disabled());
            publish(&background);
            outcome = draw_library_overlay(state, ui, screen, 1.0, 0.0, model, true);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let mut inline = false;
        let mut f3 = false;
        for clipped in &out.shapes {
            let mut flat = Vec::new();
            collect_shapes(&clipped.shape, &mut flat);
            for shape in flat {
                if let Shape::Text(text) = shape
                    && clipped.clip_rect.intersects(Rect::from_min_size(text.pos, text.galley.size()))
                {
                    inline |= text.galley.text().contains('\u{fffc}');
                    f3 |= text.galley.text() == "F3";
                }
            }
        }
        (outcome, inline, f3)
    }

    #[test]
    fn w52_library_filter_hint_draws_inline_f3_for_pad_open_and_retains_auto_edges() {
        use ButtonHintMode::{Auto, Controller, Keyboard};
        let ctx = egui::Context::default();
        let model = sample_model(LibraryTab::AllGames);
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        for (preference, keyboard_edge, family, inline, f3) in [
            (Keyboard, false, GlyphFamily::Keyboard, true, true),
            (Keyboard, true, GlyphFamily::Keyboard, true, true),
            (Controller, true, GlyphFamily::SteamDeck, true, false),
            (Auto, false, GlyphFamily::SteamDeck, true, false),
            (Auto, true, GlyphFamily::SteamDeck, true, true),
            (Auto, false, GlyphFamily::SteamDeck, true, false),
            (Auto, false, GlyphFamily::Keyboard, false, false),
        ] {
            assert_eq!(w52_filter_hint_draw_frame(&ctx, &mut drawer, &model, |ui| {
                publish_library_filter_hint(ui, &model, model.filter_scope, preference,
                    keyboard_edge, family);
            }), ((None, false), inline, f3),
                "display must not activate an action: {preference:?}, keyboard_edge={keyboard_edge}, {family:?}");
        }
    }

    #[test]
    fn w52_library_filter_hint_is_revoked_on_obstruction_or_stale_frame_and_tab() {
        let ctx = egui::Context::default();
        let model = sample_model(LibraryTab::AllGames);
        let scope = model.filter_scope;
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        let publish = |ui: &Ui| publish_library_filter_hint(
            ui, &model, scope, ButtonHintMode::Keyboard, false, GlyphFamily::Keyboard,
        );
        assert_eq!(w52_filter_hint_draw_frame(&ctx, &mut drawer, &model, publish),
            ((None, false), true, true));
        assert_eq!(w52_filter_hint_draw_frame(&ctx, &mut drawer, &model, |_| {}),
            ((None, false), false, false), "a missing current paint cannot reuse a receipt");
        assert_eq!(w52_filter_hint_draw_frame(&ctx, &mut drawer, &model, |ui| {
            publish(ui);
            // A later pass without a valid foreground Library must revoke the
            // receipt even though it still sees the exact retained model.
            publish_library_filter_hint(
                ui, &model, None, ButtonHintMode::Keyboard, false, GlyphFamily::Keyboard,
            );
        }), ((None, false), false, false));
        assert_eq!(w52_filter_hint_draw_frame(&ctx, &mut drawer, &model, publish),
            ((None, false), true, true));

        let switched = sample_model(LibraryTab::Installed);
        assert_eq!(switched.filter_scope, scope);
        assert_eq!(w52_filter_hint_draw_frame(&ctx, &mut drawer, &switched, |ui| {
            publish_library_filter_hint(ui, &switched, scope, ButtonHintMode::Keyboard,
                false, GlyphFamily::Keyboard);
        }), ((None, true), false, false), "an old drawer retires even within the same page visit");
    }

    fn backplate_frame(view: Rect, tab_top: f32, scale: f32, high_contrast: bool, clip: Rect) -> Vec<egui::epaint::ClippedShape> {
        let ctx = egui::Context::default();
        let tab = Rect::from_min_size(pos2(view.left(), tab_top), vec2(view.width(),
            (SpMetrics::LIBRARY_TAB_BAR_HEIGHT * scale).max(paint::MIN_HIT_TARGET_PX)));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
            paint_library_backplate(&ui.painter().with_clip_rect(clip), view, tab, high_contrast, scale);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        out.shapes
    }

    fn backplate_rgb_at(shapes: &[egui::epaint::ClippedShape], point: Pos2) -> [i32; 3] {
        let mut value: Option<[f32; 3]> = None;
        let cross = |x: egui::Vec2, y: egui::Vec2| x.x * y.y - x.y * y.x;
        for clipped in shapes {
            if !clipped.clip_rect.contains(point) {
                continue;
            }
            match &clipped.shape {
                Shape::Rect(r) if r.rect.contains(point) => {
                    value = Some([r.fill.r().into(), r.fill.g().into(), r.fill.b().into()]);
                }
                Shape::Mesh(m) => {
                    for i in m.indices.chunks_exact(3) {
                        let vs = [m.vertices[i[0] as usize], m.vertices[i[1] as usize], m.vertices[i[2] as usize]];
                        let (p, q) = (vs[1].pos - vs[0].pos, vs[2].pos - vs[0].pos);
                        let d = cross(p, q);
                        if d.abs() < 0.001 {
                            continue;
                        }
                        let (u, v) = (cross(point - vs[0].pos, q) / d, cross(p, point - vs[0].pos) / d);
                        let coefficients = [1.0 - u - v, u, v];
                        if coefficients.into_iter().all(|weight| weight >= -0.0001) {
                            let rgba: [f32; 4] = std::array::from_fn(|c| (0..3)
                                .map(|k| coefficients[k] * vs[k].color.to_array()[c] as f32)
                                .sum());
                            let dst = value.unwrap_or([0.0; 3]);
                            value = Some(std::array::from_fn(|c| rgba[c] + dst[c] * (1.0 - rgba[3] / 255.0)));
                            break; // Sample each mesh once, including points on a shared edge.
                        }
                    }
                }
                _ => {}
            }
        }
        value.expect("backplate must cover the measured viewport sample").map(|c| c.round() as i32)
    }

    #[test]
    fn w30_library_idle_edge_does_not_inherit_home_rgb_tint() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card = Rect::from_min_size(pos2(69.0, 281.0), vec2(255.0, 382.5));
        let mut model = sample_model(LibraryTab::AllGames);
        let mut game = model.games.remove(0);
        game.app_id = 4_290_130;
        let real_cover = art::capsule(game.app_id);
        let hit = Hit { focused: false, glow: 0.0, activated: false, response: None };
        for home in [false, true] {
            let ctx = egui::Context::default();
            let (texture, _waiting) = install_fixture_covers(
                &ctx, &[(game.app_id, FixtureArt::Ready, FixtureArt::Missing)],
            );
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                let shown = if home {
                    primitives::sp_capsule_card_odin_idle_portrait(
                        ui, card, &[real_cover.as_str()], &hit, SpCapsuleStyle::default(), 1.8, |_, _| {},
                    )
                } else {
                    paint_game_capsule(
                        ui, card, &game, &hit,
                        LibraryPosterPaint { spread: 0.0, quiet_portrait_edge: true },
                        SpCapsuleStyle::default(), 1.8,
                    )
                };
                assert_eq!(shown, card);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let layers = flatten_clipped_shapes(&out.shapes);
            assert!(layers.iter().any(|shape| matches!(shape, Shape::Rect(r)
                if r.stroke.color == Color32::from_rgba_unmultiplied(6, 10, 14, 46))));
            let expected = if home { Color32::from_gray(230) } else { Color32::WHITE };
            let other = if home { Color32::WHITE } else { Color32::from_gray(230) };
            let meshes = ctx.tessellate(out.shapes, out.pixels_per_point);
            let mut found_right = false;
            for part in meshes {
                if let egui::epaint::Primitive::Mesh(mesh) = part.primitive && mesh.texture_id == texture.id() {
                    found_right |= mesh.vertices.iter().any(|vertex| vertex.color == expected);
                    assert!(!mesh.vertices.iter().any(|vertex| vertex.color == other));
                }
            }
            assert!(found_right);
        }
    }

    #[test]
    fn measured_library_real_route_preserves_logical_card_and_snaps_ready_art() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 900.0));
        let card = Rect::from_min_size(pos2(264.0, 148.5), vec2(172.0, 258.0));
        let mut model = sample_model(LibraryTab::AllGames);
        let mut game = model.games.remove(0);
        game.app_id = 4_290_130;
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.42);
        let (texture, _waiting) = install_fixture_covers(
            &ctx, &[(game.app_id, FixtureArt::Ready, FixtureArt::Missing)]);
        let hit = Hit { focused: false, glow: 0.0, activated: false, response: None };
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(screen);
            let shown = paint_game_capsule_scoped(ui, card, &game, &hit,
                LibraryPosterPaint { spread: 0.0, quiet_portrait_edge: true },
                SpCapsuleStyle::default(), 1.0, true, None);
            assert_eq!(shown, card);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let dpr = out.pixels_per_point;
        let mut found = false;
        for part in ctx.tessellate(out.shapes, dpr) {
            if let egui::epaint::Primitive::Mesh(mesh) = part.primitive && mesh.texture_id == texture.id() {
                found = true;
                for v in mesh.vertices {
                    assert_eq!(v.color, Color32::from_gray(230));
                    assert!((v.pos.x * dpr - (v.pos.x * dpr).round()).abs() < 0.001);
                    assert!((v.pos.y * dpr - (v.pos.y * dpr).round()).abs() < 0.001);
                }
            }
        }
        assert!(found);
    }

    #[test]
    fn w35_library_sort_does_not_repeat_disabled_poster_or_change_focus_and_target() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::AllGames);
        model.games.truncate(1);
        model.games[0].app_id = 4_290_131;
        let game = &model.games[0];
        let ctx = egui::Context::default();
        let (texture, _waiting) = install_fixture_covers(
            &ctx, &[(game.app_id, FixtureArt::Ready, FixtureArt::Missing)],
        );
        // This is intentionally kept true, as when bright FPS ink owns it.
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
        let mut bp = BigPicture::default();
        bp.focus.current = Some(game.focus_id);

        let frame = |bp: &mut BigPicture, menu: u8, verified: bool, other: bool, fade: f32, real_high: bool| {
            bp.library_filter_drawer = match menu {
                1 => Some(LibraryFilterDrawerState::sort_menu(0.0)),
                2 => Some(LibraryFilterDrawerState::new(0.0)),
                _ => None,
            };
            let mut result = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut child = paint::faded(ui, view, fade);
                child.set_clip_rect(view);
                // Simulate a queued A; the real host pauses on modal entry.
                bp.focus.begin(&child, None, true);
                if menu != 0 {
                    child.disable();
                    bp.focus.pause_frame();
                    assert!(!child.is_enabled());
                    assert!((child.opacity() - fade * child.visuals().disabled_alpha()).abs() < 0.001);
                }
                let mut input = base_draw_input(view, &theme);
                input.scale = 1.8;
                if verified && menu == 1 && !other {
                    let pass = child.ctx().cumulative_pass_nr();
                    child.data_mut(|d| d.insert_temp(Id::unique("bp-library-dialog-pass"), (pass, real_high)));
                }
                let (_, action) = draw_inner(bp, &mut child, input, &model);
                // Focus::item still records real geometry on a paused parent,
                // but deliberately registers no actionable egui response.
                // Read this pass's logical card, not a previous widget response.
                assert_eq!(bp.focus.current, Some(game.focus_id));
                assert!(bp.focus.exists(game.focus_id));
                let (region, place) = bp.focus.focused().expect("same registered capsule");
                assert_eq!(place, Place::Page);
                assert!(region.is_positive() && child.clip_rect().contains_rect(region));
                if menu == 0 {
                    let actual = child.ctx().read_response(game.focus_id)
                        .expect("same exposed capsule response");
                    assert_eq!(actual.interact_rect, region);
                } else {
                    assert!(!bp.focus.controller_press_on(game.focus_id));
                }
                result = Some((action, region));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let (action, target) = result.expect("same one-card library");
            let visible: Vec<_> = flatten_clipped_shapes(&out.shapes).into_iter()
                .filter(|shape| shape.texture_id() == texture.id()).collect();
            let alpha = visible.iter().rev().fold(1.0_f32, |remaining, shape| {
                let Shape::Rect(rect) = shape else { panic!("poster must stay a rounded textured rect") };
                remaining * (1.0 - f32::from(rect.fill.a()) / 255.0)
            });
            (action, target, visible.len(), 1.0 - alpha)
        };

        let (_, reference, 1, _) = frame(&mut bp, 0, true, false, 1.0, false) else {
            panic!("opening gallery uses one sharp texture");
        };
        for (menu, verified, other, fade, real_high, taps) in [
            (1, true, false, 1.0, false, 1),
            (1, true, false, 1.0, true, 1),
            (1, false, false, 1.0, false, 1),
            (1, true, true, 1.0, false, 1),
            (1, true, false, 0.6, false, 1),
            (2, true, false, 1.0, false, 1),
        ] {
            let (action, target, count, aggregate_alpha) = frame(&mut bp, menu, verified, other, fade, real_high);
            assert_eq!(action, None);
            assert_eq!(bp.focus.current, Some(game.focus_id));
            assert_eq!(target, reference);
            assert_eq!(count, taps);
            assert!((aggregate_alpha - fade * 0.5).abs() < 0.012);
        }
        let (first, _, _, _) = frame(&mut bp, 0, true, false, 1.0, false);
        assert_eq!(first, None, "the first exposed frame cannot use covered input");
        let (action, target, taps, _) = frame(&mut bp, 0, true, false, 1.0, false);
        assert_eq!(action, Some(LibraryAction::OpenGame(game.app_id)));
        assert_eq!((target, taps), (reference, 1));
    }

    #[test]
    fn w29_library_idle_loaded_portrait_uses_one_quiet_physical_pixel() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card = Rect::from_min_size(pos2(69.0, 281.0), vec2(255.0, 382.5));
        let mut model = sample_model(LibraryTab::AllGames);
        let mut game = model.games.remove(0);
        game.app_id = 4_290_129;
        let quiet = Color32::from_rgba_unmultiplied(6, 10, 14, 46);
        let standard = Color32::from_rgba_unmultiplied(6, 10, 14, 115);
        use FixtureArt::{Missing, PendingThenReady, Ready};
        for (gallery, focused, glow, primary, header, expected_ink) in [
            (true, false, 0.0, Ready, Missing, quiet),
            (true, true, 0.7, Ready, Missing, standard),
            (true, false, 0.2, Ready, Missing, standard),
            (true, false, 0.0, PendingThenReady, Ready, standard),
            (true, false, 0.0, Missing, Ready, standard),
            (false, false, 0.0, Ready, Missing, standard),
        ] {
            for requested_ppp in [1.0, 2.0] {
                let ctx = egui::Context::default();
                ctx.set_pixels_per_point(requested_ppp);
                let (_cover, _waiting) = install_fixture_covers(&ctx, &[(game.app_id, primary, header)]);
                let hit = Hit { focused, glow, activated: false, response: None };
                let mut expected_width = 0.0;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    ui.set_clip_rect(screen);
                    let shown = paint_game_capsule(
                        ui, card, &game, &hit, LibraryPosterPaint { spread: 0.0, quiet_portrait_edge: gallery },
                        SpCapsuleStyle::default(), 1.8,
                    );
                    assert_eq!(shown, primitives::sp_capsule_card_rect(
                        card, glow, paint::is_reduced_motion_ctx(ui.ctx()),
                    ));
                    expected_width = if expected_ink == quiet {
                        (1.0_f32 / ui.ctx().pixels_per_point()).min(1.8)
                    } else {
                        1.8
                    };
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let edges: Vec<_> = flatten_clipped_shapes(&out.shapes).into_iter().filter_map(|shape| {
                    match shape {
                        Shape::Rect(r) if r.stroke.color == quiet || r.stroke.color == standard => {
                            Some(r.stroke)
                        }
                        _ => None,
                    }
                }).collect();
                assert_eq!(edges.len(), 1);
                assert_eq!(edges[0].color, expected_ink);
                assert!((edges[0].width - expected_width).abs() < 0.001);
            }
        }
    }

    #[test]
    fn w28_library_gallery_uses_real_interface_contrast_only_when_uncovered() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::AllGames);
        model.games.clear();
        let no_read = || panic!("covered or non-gallery paint must keep inherited contrast");
        assert_eq!(library_interface_contrast(false, false, &model, no_read), None);
        assert_eq!(library_interface_contrast(true, true, &model, no_read), None);
        model.active_filter_count = 1;
        assert_eq!(library_interface_contrast(true, false, &model, no_read), None);
        model.active_filter_count = 0;
        model.active_tab = LibraryTab::NonSteam;
        assert_eq!(library_interface_contrast(true, false, &model, no_read), None);
        model.active_tab = LibraryTab::AllGames;
        for (covered, real_high, want_flat) in [
            (false, false, false), (false, true, true), (true, false, true),
        ] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
            let mut bp = BigPicture::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                child.set_clip_rect(view);
                bp.focus.begin(&child, None, false);
                let mut input = base_draw_input(view, &theme);
                input.scale = 1.8;
                input.gallery_contrast = library_interface_contrast(
                    true, covered, &model, || real_high,
                );
                let (_, action) = draw_inner(&mut bp, &mut child, input, &model);
                assert_eq!(action, None);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let gutter = backplate_rgb_at(&out.shapes, pos2(8.0, 704.0));
            if want_flat {
                assert_eq!(gutter, [6, 10, 14]);
            } else {
                assert!((gutter[0] - 11).abs() <= 2 && (gutter[2] - 22).abs() <= 2, "{gutter:?}");
            }
        }
    }

    #[test]
    fn library_portrait_never_uses_cached_or_remote_header() {
        use egui::load::{LoadError, SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::{Arc, Mutex, atomic::{AtomicU8, Ordering}};
        struct Fixture {
            portrait: String,
            header: String,
            phase: AtomicU8,
            calls: Mutex<Vec<String>>,
        }
        impl TextureLoader for Fixture {
            fn id(&self) -> &str { "library-only-portrait-fixture" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                let request = uri.strip_prefix(crate::image_cache::CACHED_ART_PREFIX).unwrap_or(uri);
                let url = w::parse_sized(request).map_or(request, |(url, ..)| url);
                if url == self.portrait.as_str() {
                    self.calls.lock().unwrap().push(uri.to_owned());
                    match self.phase.load(Ordering::Relaxed) {
                        0 => Ok(TexturePoll::Pending { size: None }),
                        1 => Ok(TexturePoll::Ready { texture: SizedTexture::new(
                            egui::TextureId::User(281), vec2(600.0, 900.0),
                        ) }),
                        _ => Err(LoadError::Loading("HTTP 404 fixture portrait".into())),
                    }
                } else if url == self.header.as_str() {
                    self.calls.lock().unwrap().push(uri.to_owned());
                    Ok(TexturePoll::Ready { texture: SizedTexture::new(
                        egui::TextureId::User(282), vec2(460.0, 215.0),
                    ) })
                } else {
                    Err(LoadError::NotSupported)
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let card = Rect::from_min_size(pos2(69.0, 743.0), vec2(255.0, 382.5));
        let mut model = sample_model(LibraryTab::AllGames);
        let mut item = model.games.remove(0);
        item.app_id = 4_290_128;
        item.title = "Actual fixture title".to_owned();
        art::remember(item.app_id, "portrait-fixture/library_600x900_schinese.jpg");
        let lang = client::ipc::preferred_steam_ui_language()
            .unwrap_or_else(|| i18n::language().steam_name());
        let loader = Arc::new(Fixture {
            portrait: art::capsule_for_locale(item.app_id, lang, false), header: art::header(item.app_id),
            phase: AtomicU8::new(0), calls: Mutex::new(Vec::new()),
        });
        assert!(loader.portrait.starts_with(&art::capsule(item.app_id)));
        assert!(loader.portrait.ends_with("?aurora_art=default"));
        ctx.add_texture_loader(loader.clone());
        let hit = Hit { focused: false, glow: 0.0, activated: false, response: None };
        for quiet_portrait_edge in [true, false] {
            // RE-8 Part B: phase 0 (Pending/Loading) paints clean dark matte ONLY (0 title flash);
            // phase 1 (Ready) paints portrait texture; phase 2 (HTTP 404 Missing) paints title fallback.
            for (phase, title) in [(0, false), (1, false), (2, true)] {
                loader.phase.store(phase, Ordering::Relaxed);
                loader.calls.lock().unwrap().clear();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    ui.set_clip_rect(screen);
                    let shown = paint_game_capsule(
                        ui, card, &item, &hit,
                        LibraryPosterPaint { spread: 0.0, quiet_portrait_edge },
                        SpCapsuleStyle::default(), 1.8,
                    );
                    assert_eq!(shown, card);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let calls = loader.calls.lock().unwrap();
                assert_eq!(calls.len(), 1, "{calls:?}");
                assert!(w::parse_sized(&calls[0]).is_some_and(|(url, cover, ..)|
                    url == loader.portrait.as_str() && cover));
                let shapes = flatten_clipped_shapes(&out.shapes);
                assert_eq!(shapes.iter().any(|shape| matches!(shape, Shape::Text(t)
                    if t.galley.text() == item.title)), title);
            }
        }

        // Check the high-density URL through the actual gallery painter; the
        // misleading wide image above remains unavailable to a portrait.
        let dense_ctx = egui::Context::default();
        dense_ctx.set_pixels_per_point(2.0);
        // Keep this catalog mutation on a private app id: the shared art
        // catalog must not race the w29 idle-portrait test (4_290_129).
        item.app_id = 4_290_132;
        let catalog = ["standard/library_capsule.jpg", "dense/library_capsule_2x.jpg"].map(|path| art::CatalogPath {
            language: String::new(), path: path.into(), double_density: false, store_asset_mtime: None,
        });
        art::replace_catalog(std::iter::once((item.app_id, catalog.as_slice())), || "english");
        let lang = client::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name());
        let dense = art::capsule_for_locale(item.app_id, lang, true);
        assert!(art::candidate_urls(&dense).unwrap()[0].ends_with("/dense/library_capsule_2x.jpg"));
        let loader = Arc::new(Fixture {
            portrait: dense, header: art::header(item.app_id),
            phase: AtomicU8::new(1), calls: Mutex::new(Vec::new()),
        });
        dense_ctx.add_texture_loader(loader.clone());
        let mut out = dense_ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            ui.set_clip_rect(screen);
            let shown = paint_game_capsule(ui, card, &item, &hit,
                LibraryPosterPaint { spread: 0.0, quiet_portrait_edge: false },
                SpCapsuleStyle::default(), 1.8);
            assert_eq!(shown, card);
        });
        crate::test_textures::finish_frame(&dense_ctx, &mut out);
        let calls = loader.calls.lock().unwrap();
        assert_eq!(calls.len(), 1, "{calls:?}");
        assert!(w::parse_sized(&calls[0]).is_some_and(|(url, cover, ..)|
            url == loader.portrait.as_str() && cover));
    }

    #[test]
    fn w115_library_painter_preserves_cdn_then_generated_portrait_chain() {
        use egui::load::{LoadError, SizeHint, TextureLoadResult, TextureLoader, TexturePoll};
        use std::sync::{Arc, Mutex};

        // Record the actual sized request from the production Library painter.
        // No network loader or real user artwork: expand the recorded URI with
        // the same model API used by the production image cache.
        struct Requests(Mutex<Vec<String>>);
        impl TextureLoader for Requests {
            fn id(&self) -> &str { "w115-library-portrait-request-recorder" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint)
                -> TextureLoadResult
            {
                let request = uri.strip_prefix(crate::image_cache::CACHED_ART_PREFIX).unwrap_or(uri);
                let Some((url, ..)) = w::parse_sized(request) else {
                    return Err(LoadError::NotSupported);
                };
                if !url.starts_with("https://") {
                    return Err(LoadError::NotSupported);
                }
                self.0.lock().unwrap().push(request.to_owned());
                Ok(TexturePoll::Pending { size: None })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let mut item = sample_model(LibraryTab::AllGames).games.remove(0);
        let app = 4_290_199; // private synthetic fixture, not a real account's app catalog
        item.app_id = app;
        item.title = "W115 synthetic pending portrait".to_owned();
        let lang = client::ipc::preferred_steam_ui_language()
            .unwrap_or_else(|| i18n::language().steam_name());
        let path = format!("{}/library_capsule_{lang}_2x.jpg", "a".repeat(40));
        let catalog = [art::CatalogPath {
            language: lang.to_owned(), path: path.clone(), double_density: true,
            store_asset_mtime: Some(115),
        }];
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let card = Rect::from_min_size(pos2(30.0, 40.0), vec2(120.0, 180.0));
        let hit = Hit { focused: false, glow: 0.0, activated: false, response: None };

        for localized in [false, true] {
            let paths = if localized { catalog.as_slice() } else { &[] };
            art::replace_catalog(std::iter::once((app, paths)), || "english");
            let ctx = egui::Context::default();
            let recorder = Arc::new(Requests(Mutex::new(Vec::new())));
            ctx.add_texture_loader(recorder.clone());
            let mut output = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), ..Default::default()
            }, |ui| {
                ui.set_clip_rect(screen);
                assert_eq!(paint_game_capsule(
                    ui, card, &item, &hit,
                    LibraryPosterPaint { spread: 0.0, quiet_portrait_edge: false },
                    SpCapsuleStyle::default(), 1.0,
                ), card);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            let calls = recorder.0.lock().unwrap();
            assert!(!calls.is_empty(), "Library must actually request portrait art");
            for request in calls.iter() {
                let (url, cover, ..) = w::parse_sized(request).expect("sized portrait request");
                assert!(cover);
                let (slot, chain) = art::candidate_urls_with_slot(url).expect("model same-slot chain");
                assert_eq!(slot, "library_600x900.jpg");
                assert!(chain.len() >= 4, "{chain:?}");
                assert!(chain.iter().all(|source| source.contains(&format!("/apps/{app}/"))
                    && !source.contains("/header") && !source.contains("library_hero")), "{chain:?}");
                if localized {
                    assert!(chain[0].ends_with(&format!("/{path}?t=115")), "{chain:?}");
                } else {
                    assert!(chain[0].ends_with("/library_600x900.jpg"), "{chain:?}");
                }
                let tail = &chain[chain.len() - 3..];
                assert_eq!(tail[0], format!("https://cdn.akamai.steamstatic.com/steam/apps/{app}/library_600x900.jpg"));
                assert_eq!(tail[1], art::portrait_fallback(app));
                assert_eq!(tail[2], format!("https://cdn.akamai.steamstatic.com/steam/apps/{app}/portrait.png?v=2"));
            }
            assert!(!flatten_clipped_shapes(&output.shapes).iter().any(|shape|
                matches!(shape, Shape::Text(t) if t.galley.text() == item.title)));
        }
        art::replace_catalog(std::iter::once((app, &[][..])), || "english");
    }

    #[test]
    fn tb0_library_paints_real_owner_and_localized_dense_portrait_textures() {
        use std::time::{Duration, Instant};

        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let app = 4_292_398;
        let grid = root.join("userdata/7/config/grid");
        let dir = root.join("appcache/librarycache").join(app.to_string()).join("7".repeat(40));
        std::fs::create_dir_all(&grid).unwrap();
        std::fs::create_dir_all(&dir).unwrap();
        let owner = grid.join(format!("{app}p.png"));
        let lang = client::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name());
        let standard = dir.join(format!("game_capsule_{lang}.png"));
        let dense = dir.join(format!("game_capsule_{lang}_2x.png"));
        for (path, w, h) in [(&owner, 60, 90), (&standard, 61, 91), (&dense, 120, 180)] {
            image::RgbImage::new(w, h).save(path).unwrap();
        }
        image::RgbImage::new(200, 100).save(dir.join("header.png")).unwrap();
        let uri = |path: &std::path::Path| reqwest::Url::from_file_path(path).unwrap().to_string();
        let sources = [(7, uri(&owner), vec2(60.0, 90.0)), (8, uri(&dense), vec2(120.0, 180.0))];
        let mut item = sample_model(LibraryTab::AllGames).games.remove(0);
        item.app_id = app;
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(2.0);
        egui_extras::install_image_loaders(&ctx); // production decoder, with no network loader
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(960.0, 540.0));
        let card = Rect::from_min_size(pos2(70.0, 120.0), vec2(120.0, 180.0));
        let hit = Hit { focused: false, glow: 0.0, activated: false, response: None };
        let mut painted_ids = Vec::new();
        for (account, local, expected_size) in &sources {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    ui.set_clip_rect(screen);
                    let shown = paint_game_capsule_scoped(ui, card, &item, &hit,
                        LibraryPosterPaint { spread: 0.0, quiet_portrait_edge: false },
                        SpCapsuleStyle::default(), 1.0, false, Some((root, rt.handle(), *account)));
                    assert_eq!(shown, card);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let shapes = flatten_clipped_shapes(&out.shapes);
                let texture_painted = |id| shapes.iter().any(|shape| match shape {
                    Shape::Mesh(mesh) => mesh.texture_id == id,
                    Shape::Rect(rect) => rect.brush.as_ref().is_some_and(|brush| brush.fill_texture_id == id),
                    _ => false,
                });
                if let Some(id) = painted_ids.first() {
                    assert!(!texture_painted(*id), "old account's portrait must not be painted");
                }
                if let Ok(egui::load::TexturePoll::Ready { texture }) =
                    ctx.try_load_texture(local, egui::TextureOptions::LINEAR, egui::load::SizeHint::default())
                {
                    assert_eq!(texture.size, *expected_size);
                    if texture_painted(texture.id) {
                        painted_ids.push(texture.id);
                        break;
                    }
                }
                assert!(Instant::now() < deadline, "selected portrait did not reach the Library painter");
                std::thread::sleep(Duration::from_millis(5));
            }
        }
        assert_ne!(painted_ids[0], painted_ids[1]);
        assert!(ctx.try_load_bytes(&uri(&dir.join("header.png"))).is_err());
    }

    #[test]
    fn w28_library_appearance_does_not_move_recent_tiles_or_change_launch_target() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::AllGames);
        model.sort_mode = LibrarySortMode::Recent;
        let now = 1_797_739_200;
        model.games[0].last_played_unix = Some(now - 86_400);
        let item = &model.games[0];
        let frame = |actual| {
            let ctx = egui::Context::default();
            let covers: Vec<_> = model.games.iter().map(|game| {
                (game.app_id, FixtureArt::Missing, FixtureArt::Ready)
            }).collect();
            let (_art, _) = install_fixture_covers(&ctx, &covers);
            let mut bp = BigPicture::default();
            let mut result = None;
            for press in [false, true] {
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                    child.set_clip_rect(view);
                    bp.focus.current = Some(item.focus_id);
                    bp.focus.begin(&child, None, press);
                    let mut input = base_draw_input(view, &theme);
                    input.scale = 1.8;
                    input.wall_unix = Some(now);
                    input.gallery_contrast = actual;
                    let (height, action) = draw_inner(&mut bp, &mut child, input, &model);
                    let tile = ctx.read_response(item.focus_id).expect("same registered tile").interact_rect;
                    result = Some((height, action, tile));
                }));
            }
            result.unwrap()
        };
        let old = frame(None);
        let new = frame(Some(false));
        assert_eq!(new, old);
        assert_eq!(new.1, Some(LibraryAction::OpenGame(item.app_id)));
        assert_eq!(model.sort_mode, LibrarySortMode::Recent);
    }

    #[test]
    fn w19_library_backplate_matches_official_neutral_gutters() {
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1920.0, 1008.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), screen.max);
        let shapes = backplate_frame(view, view.top(), 1.8, false, screen);
        // Account- and focus-independent background sampled from o-33/34/36,
        // never a gallery overlay acceptance or a claim about real poster colors.
        let sample = [
            (8.0, 184.0, [3, 5, 7]), (1900.0, 184.0, [5, 8, 11]),
            (8.0, 196.0, [6, 9, 14]), (1900.0, 196.0, [9, 13, 18]),
            (8.0, 208.0, [7, 11, 16]), (1900.0, 208.0, [11, 16, 22]),
            (8.0, 705.0, [11, 16, 22]), (1900.0, 705.0, [13, 19, 26]),
        ];
        let mut abs_error = 0;
        let mut peak = 0;
        for (x, y, expected) in sample {
            let actual = backplate_rgb_at(&shapes, pos2(x, y));
            for (actual, expected) in actual.into_iter().zip(expected) {
                let diff = (actual - expected).abs();
                peak = peak.max(diff);
                abs_error += diff;
            }
        }
        eprintln!("official neutral gutters: 8 positions / 24 RGB deltas; absolute sum {abs_error}, peak {peak}");
        assert!(peak <= 2 && abs_error <= 24);
    }

    #[test]
    fn w19_library_backplate_scrolls_only_the_seam_and_keeps_accessible_fallback() {
        let clip = Rect::from_min_max(pos2(12.0, 0.0), pos2(629.0, 310.0));
        let view = Rect::from_min_max(pos2(0.0, 52.0), pos2(640.0, 305.0));
        let pinned = backplate_frame(view, view.top(), 1.3, false, clip);
        let hidden = backplate_frame(view, view.top() - 500.0, 1.3, false, clip);
        let p = pos2(617.0, view.top() + 18.0);
        assert!(backplate_rgb_at(&pinned, p)[1] < backplate_rgb_at(&hidden, p)[1]);
        let p = pos2(617.0, view.bottom() - 30.0);
        assert_eq!(backplate_rgb_at(&pinned, p), backplate_rgb_at(&hidden, p));
        let accessible = backplate_frame(view, view.top(), 1.3, true, clip);
        for p in [pos2(24.0, 60.0), pos2(615.0, 300.0)] {
            assert_eq!(backplate_rgb_at(&accessible, p), [6, 10, 14]);
        }
        assert!(accessible.iter().all(|s| clip.contains_rect(s.clip_rect)));
    }

    #[test]
    fn w89_all_seven_library_states_flow_through_shared_painter_without_clipping() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1353.5, 761.5));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1353.5, 720.0));
        let theme = Theme::default();
        let now = 1_797_739_200;

        // 1-4 & 7: Grid/AllGames, Installed (recent dates), Favorites/Collections, Non-Steam, Empty/Search.
        for (tab, search_open, clear_games) in [
            (LibraryTab::AllGames, false, false),
            (LibraryTab::Installed, false, false),
            (LibraryTab::Favorites, false, false),
            (LibraryTab::Collections, false, false),
            (LibraryTab::NonSteam, false, false),
            (LibraryTab::AllGames, true, true),
        ] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut model = sample_model(tab);
            model.sort_mode = LibrarySortMode::Recent;
            model.search_open = search_open;
            if clear_games {
                model.games.clear();
            } else if let Some(first) = model.games.first_mut() {
                first.last_played_unix = Some(now - 3_600);
            }
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                child.set_clip_rect(view);
                bp.focus.begin(&child, None, false);
                let mut input = base_draw_input(view, &theme);
                input.wall_unix = Some(now);
                let (total_h, _) = draw_inner(&mut bp, &mut child, input, &model);
                assert!(total_h >= view.height());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(!out.shapes.is_empty(), "tab {tab:?} (search={search_open}) must emit shared shapes");
        }

        // 5-6: Sort modal expanded & Filter modal/drawer overlays.
        for sort_overlay in [true, false] {
            let ctx = egui::Context::default();
            let model = sample_model(LibraryTab::Installed);
            let mut overlay = if sort_overlay {
                LibraryFilterDrawerState::sort_menu(0.0)
            } else {
                LibraryFilterDrawerState::new(0.0)
            };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let _ = draw_library_overlay(&mut overlay, ui, screen, 1.0, 1.0, &model, true);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(!out.shapes.is_empty(), "overlay sort={sort_overlay} must emit shared shapes");
        }
    }

    #[test]
    fn w19_recent_group_rule_fades_without_losing_label_or_high_contrast_rule() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let title = Rect::from_min_size(pos2(18.0, 110.0), vec2(604.0, 28.0));
        let frame = |high_contrast| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| paint_recent_section_header(ui.painter(), title, high_contrast, 1.3, None));
            crate::test_textures::finish_frame(&ctx, &mut out);
            out
        };
        let (normal, accessible) = (frame(false), frame(true));
        let label = |out: &egui::FullOutput| flatten_clipped_shapes(&out.shapes).iter().find_map(|s|
            if let Shape::Text(t) = s { (t.galley.text() == t!("Recent")).then_some(t.pos) } else { None }
        ).expect("Recent label");
        assert_eq!(label(&normal), label(&accessible));
        let normal = flatten_clipped_shapes(&normal.shapes);
        let gradient = normal.iter().find_map(|s| if let Shape::Mesh(m) = s { Some(m) } else { None })
            .expect("normal rule has fading quad");
        assert!(gradient.vertices[0].color.a() > 0);
        assert_eq!(gradient.vertices[1].color.a(), 0);
        assert!(flatten_clipped_shapes(&accessible.shapes).iter().any(|s| matches!(s, Shape::LineSegment { .. })));
    }

    #[test]
    fn w19_library_backplate_does_not_steal_recent_card_click_in_either_contrast() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::AllGames);
        let now = 1_797_739_200;
        model.sort_mode = LibrarySortMode::Recent;
        model.games[0].last_played_unix = Some(now - 86_400);
        let item = &model.games[0];
        let mut first_geometry = None;
        for high_contrast in [false, true] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
            let mut bp = BigPicture::default();
            let frame = |bp: &mut BigPicture, events| {
                let mut result = None;
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                    child.set_clip_rect(view);
                    bp.focus.begin(&child, None, false);
                    let mut input = base_draw_input(view, &theme);
                    input.scale = 1.8;
                    input.wall_unix = Some(now);
                    let (height, action) = draw_inner(bp, &mut child, input, &model);
                    let target = ctx.read_response(item.focus_id).expect("card focus response").interact_rect;
                    result = Some((height, action, target));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                result.expect("one Library frame")
            };
            let (height, action, target) = frame(&mut bp, vec![]);
            assert_eq!(action, None);
            let expected_top = view.top()
                + recent_rail_flow_height(view.width() / gallery_paint::RECENT_REFERENCE_WIDTH)
                + (4.0 + 12.0 + FILTER_HEADER_HEIGHT_PX + 8.0 + 6.0) * 1.8;
            assert!((target.top() - expected_top).abs() < 1.0);
            if let Some(geometry) = first_geometry {
                assert_eq!((target, height), geometry);
            }
            first_geometry = Some((target, height));
            let point = pos2(target.center().x, target.bottom() - 15.0);
            let click = |pressed| egui::Event::PointerButton {
                pos: point, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            frame(&mut bp, vec![egui::Event::PointerMoved(point)]);
            assert_eq!(frame(&mut bp, vec![click(true)]).1, None);
            assert_eq!(frame(&mut bp, vec![click(false)]).1, Some(LibraryAction::OpenGame(item.app_id)));
        }
    }

    #[derive(Clone, Copy)]
    enum FixtureArt { Ready, Missing, PendingThenReady }

    struct LibraryFixtureCovers {
        textures: std::collections::HashMap<String, (FixtureArt, egui::load::SizedTexture)>,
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
            match self.textures.get(url) {
                Some((FixtureArt::PendingThenReady, _)) if !self.waiting_ready.load(Ordering::Relaxed) => {
                    Ok(TexturePoll::Pending { size: None })
                }
                Some((FixtureArt::Ready | FixtureArt::PendingThenReady, texture)) => {
                    Ok(TexturePoll::Ready { texture: texture.clone() })
                }
                Some((FixtureArt::Missing, _)) => Err(LoadError::Loading("HTTP 404 fixture".into())),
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
        let sized = egui::load::SizedTexture::from_handle(&texture);
        let textures = cards.iter().flat_map(|&(app, cover, alternate)| [
            (art::capsule(app), (cover, sized.clone())),
            (art::header(app), (alternate, sized.clone())),
        ]).collect();
        ctx.add_texture_loader(std::sync::Arc::new(LibraryFixtureCovers {
            textures, waiting_ready: waiting_ready.clone(),
        }));
        (texture, waiting_ready)
    }


    #[test]
    fn w35_default_sort_and_filter_fallback_has_one_body_veil_and_sharp_chrome() {
        for (w, h, scale) in [(1920., 1080., 1.8), (700., 480., 1.5)] {
            for sort in [true, false] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let full = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
                let drawer = Rect::from_min_max(full.min, pos2(w, h - chrome::footer_height(full, scale)));
                let body = Rect::from_min_max(pos2(0., chrome::header_height(drawer, scale)), drawer.max);
                let model = sample_model(LibraryTab::AllGames);
                let mut state = if sort { LibraryFilterDrawerState::sort_menu(0.) }
                    else { LibraryFilterDrawerState::new(0.) };
                let (_, close, shapes) = w07_sort_frame(&ctx, &mut textures, &mut state, full, scale, &model, vec![]);
                assert!(!close);
                // Real entry point, no Glow context: no invented callback. Only
                // the body rect is shaded, never the header or the footer.
                assert!(!shapes.iter().any(|shape| matches!(shape, Shape::Callback(_))));
                let veils = shapes.iter().enumerate().filter_map(|(i, shape)| match shape {
                    Shape::Rect(r) if r.rect == body && r.fill != Color32::TRANSPARENT => Some((i, r.fill)),
                    _ => None,
                }).collect::<Vec<_>>();
                assert_eq!(veils.len(), 1, "sort={sort} body={body:?}: {veils:?}");
                assert_eq!(veils[0].1, Color32::from_black_alpha(217));
                assert!(shapes[veils[0].0 + 1..].iter().any(|s| matches!(s, Shape::Text(_))));
            }
        }
    }

    #[test]
    fn w35_current_root_marker_precedes_one_veil_and_sharp_foreground() {
        use super::super::modal_backdrop_paint::{BackdropBlur, paint_power_backdrop};
        use std::sync::Arc;
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
        let body = screen.shrink2(vec2(10., 45.));
        let card = body.shrink2(vec2(200., 80.));
        let foreground = Color32::from_rgb(255, 13, 119);
        for (stamp, reduced, want_marker) in [(true, false, true), (false, false, false),
            (true, true, true)] {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                paint::set_reduced_motion_ctx(ui.ctx(), reduced);
                if stamp {
                    let pass = ui.ctx().cumulative_pass_nr();
                    ui.data_mut(|d| d.insert_temp(Id::unique("bp-library-dialog-pass"), (pass, false)));
                }
                ui.painter().rect_filled(body, 0., Color32::BLUE);
                paint_library_dialog_backdrop_with(ui, screen, body, 1.2, |p, rect, css, extent| {
                    assert_eq!(extent, 1.0, "first visible pass is stable even in reduced motion");
                    paint_power_backdrop(p, rect, css, extent, |blur| Some(Arc::new(blur)));
                });
                ui.painter().rect_filled(card, 0., foreground);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            let mut order = Vec::new();
            for shape in &shapes {
                match shape {
                    Shape::Rect(r) if r.rect == body && r.fill == Color32::BLUE => order.push(0),
                    Shape::Callback(c) => {
                        assert_eq!(c.rect, body);
                        let blur = c.callback.downcast_ref::<BackdropBlur>().expect("typed same-frame marker");
                        assert!((blur.sigma_points() - 2.84).abs() < 0.001);
                        order.push(1);
                    }
                    Shape::Rect(r) if r.rect == body && r.fill == Color32::from_black_alpha(217) => order.push(2),
                    Shape::Rect(r) if r.rect == card && r.fill == foreground => order.push(3),
                    _ => (),
                }
            }
            assert_eq!(order, if want_marker { vec![0, 1, 2, 3] } else { vec![0, 2, 3] });
        }
    }

    #[test]
    fn w35_synthetic_cross_seam_gaussian_is_symmetric_and_never_reuses_previous_pixels() {
        use super::super::modal_backdrop_paint::{BlurKernel, blur_rgba8};
        for (width, height, ppp, expect_radius) in [(1280usize, 720usize, 1.0, 9), (1920, 1080, 1.42, 13)] {
            let scale = width as f32 / WIDE_GALLERY_REFERENCE_WIDTH * 1.8 / ppp;
            let logical = Rect::from_min_size(Pos2::ZERO, vec2(width as f32 / ppp, height as f32 / ppp));
            let kernel = BlurKernel::new(3. * library_dialog_css_unit(logical, scale), ppp).unwrap();
            assert_eq!(kernel.radius, expect_radius);
            let (cx, cy) = (width / 2, height / 2);
            let roi = Rect::from_center_size(pos2(cx as f32, cy as f32), vec2(48., 48.));
            let offset = |x: usize, y: usize| 4 * (y * width + x);
            let mut rgba = vec![255u8; width * height * 4];
            for y in cy-44..=cy+44 {
                for x in cx-44..=cx+44 {
                    let at = offset(x,y);
                    let checker = ((x + y) % 2) as u8 * 16;
                    // Horizontal/vertical 1px lines, two adjoining high-contrast covers and fine print.
                    rgba[at..at+4].copy_from_slice(&[if x==cx {255} else {0}, if y==cy {255} else {0},
                        if x<cx {checker} else {224+checker}, 255]);
                }
            }
            let outside = rgba[offset(cx-25,cy)..offset(cx-25,cy)+4].to_vec();
            assert!(blur_rgba8(&mut rgba,width,height,roi,&kernel));
            for c in 0..2 {
                let line = |d: isize| if c == 0 { rgba[offset((cx as isize + d) as usize,cy)] }
                    else { rgba[offset(cx,(cy as isize + d) as usize)+1] };
                assert!(line(0) > 0 && line(0) < 255);
                for i in 1..=kernel.radius as isize {
                    assert_eq!(line(-i),line(i));
                    assert!(line(i-1) >= line(i), "no displaced secondary image");
                }
            }
            assert!(rgba[offset(cx-1,cy)+2] > 16 && rgba[offset(cx,cy)+2] < 224);
            assert_eq!(&rgba[offset(cx-25,cy)..offset(cx-25,cy)+4], outside.as_slice());
            assert_eq!(rgba[offset(cx,cy)+3], 255);
            // Second frame, same modal and same dimensions: constant/DC input
            // stays constant, with neither line nor any old cover leaking in.
            for px in rgba.chunks_exact_mut(4) { px.copy_from_slice(&[3, 147, 89, 255]); }
            assert!(blur_rgba8(&mut rgba,width,height,roi,&kernel));
            assert_eq!(&rgba[offset(cx,cy)..offset(cx,cy)+4], &[3,147,89,255]);
        }
    }

    #[test]
    fn w35_default_sort_and_filter_keep_one_sharp_poster_texture_and_original_target() {
        use std::sync::{Arc, Mutex};
        use egui::load::{TextureLoadResult, TextureLoader, TexturePoll, SizeHint, LoadError, SizedTexture};
        struct SortedCoverFixture {
            cover: String,
            texture: SizedTexture,
            calls: Arc<Mutex<Vec<String>>>,
        }
        impl TextureLoader for SortedCoverFixture {
            fn id(&self) -> &str { "w18-sort-backdrop-cover" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                if w::parse_sized(uri).is_some_and(|(url, _, _, _)| url == self.cover) {
                    Ok(TexturePoll::Ready { texture: self.texture.clone() })
                } else {
                    Err(LoadError::NotSupported)
                }
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1280.0, 741.0));
        let theme = Theme::default();
        let (mut model, _, _) = multirow_fixture(view);
        model.games.truncate(1);
        let game = &model.games[0];
        let texture = ctx.load_texture("w18 anonymous poster", egui::ColorImage::filled([4, 6], Color32::WHITE), egui::TextureOptions::LINEAR);
        let calls: Arc<Mutex<Vec<String>>> = Default::default();
        ctx.add_texture_loader(Arc::new(SortedCoverFixture {
            cover: art::capsule(game.app_id),
            texture: SizedTexture::from_handle(&texture),
            calls: calls.clone(),
        }));

        let m = compute_library_grid_metrics(view, 1.0);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(game.focus_id);
        let frame = |bp: &mut BigPicture, overlay: Option<LibraryFilterDrawerState>| {
            bp.library_filter_drawer = overlay;
            let mut clicked = None;
            let mut region = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                child.set_clip_rect(view);
                bp.focus.begin(&child, None, false);
                let (_, action) = draw_capsule_grid(bp, &child, m.gutter, 180.0, view.width() - 2.0 * m.gutter,
                    view, &base_draw_input(view, &theme), &m, &model, 1.0);
                clicked = action;
                region = child.ctx().read_response(game.focus_id).map(|r| r.interact_rect);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert!(clicked.is_none());
            assert_eq!(bp.focus.current, Some(game.focus_id));
            let painted = flatten_clipped_shapes(&out.shapes).iter()
                .filter(|shape| shape.texture_id() == texture.id()).count();
            (painted, region.expect("one unchanged registered tile"))
        };

        let (normal, rect) = frame(&mut bp, None);
        let (sorted, under_sort) = frame(&mut bp, Some(LibraryFilterDrawerState::sort_menu(0.0)));
        let (filtered, under_filter) = frame(&mut bp, Some(LibraryFilterDrawerState::new(0.0)));
        let (restored, after) = frame(&mut bp, None);
        assert_eq!((normal, sorted, filtered, restored), (1, 1, 1, 1));
        assert_eq!((under_sort, under_filter, after), (rect, rect, rect));
        let calls = calls.lock().unwrap();
        assert_eq!(calls.len(), 4, "never request a separate decode or one texture per tap");
        assert!(calls.iter().all(|u| u == &calls[0] && !u.ends_with(w::BLUR_SUFFIX)));
    }

    #[test]
    fn legacy_sort_art_budget_ignores_offscreen_and_high_contrast_art() {
        let clip = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let card = Rect::from_min_size(pos2(30.0, 120.0), vec2(120.0, 180.0));
        let mut bg = LegacySortArt::new(true, true, 1.8);
        assert_eq!(bg.for_card(card.translate(vec2(640.0, 0.0)), clip), 0.0);
        for _ in 0..MAX_LEGACY_SORT_POSTERS {
            assert!((bg.for_card(card, clip) - 9.0).abs() < 0.01);
        }
        assert_eq!(bg.for_card(card, clip), 0.0);
        assert_eq!(LegacySortArt::new(true, false, 1.8).for_card(card, clip), 0.0);
        assert_eq!(LegacySortArt::new(false, true, 1.8).for_card(card, clip), 0.0);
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
                never_played: false,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None,
                deck_badge: CapsuleDeckBadge::None,
                full_controller: false,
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
                top + (idx / metrics.cols) as f32 * (metrics.card_h + metrics.row_gap)),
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
            crate::test_textures::finish_frame(&ctx, &mut output);
            (flatten_clipped_shapes(&output.shapes), action)
        };
        // `inside_pixel_cover_input` snaps focused cover edges to physical pixels,
        // shifting the painted center by strictly less than `0.5 / ppp` (0.5 at ppp=1.0).
        let named = |shapes: &[Shape], title: &str, idx| {
            shapes.iter().any(|shape| matches!(shape, Shape::Text(t)
                if t.galley.text() == title && card(idx).contains(t.pos)
                    && (t.pos.x - card(idx).center().x).abs() <= 0.5))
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
        // RE-8 Part B: alpha (Missing) shows title fallback; beta (PendingThenReady -> Loading)
        // paints clean dark matte ONLY (0 title flash) and never fetches header early!
        assert!(named(&initial, titles[0], 0) && !named(&initial, titles[1], 1));
        assert!(!covered(&initial, 0) && !covered(&initial, 1), "pending must not fetch the header early");
        // TB-0: library capsules paint portrait art only. The fourth game has
        // a ready header but no portrait, so it keeps its named placeholder.
        assert!(covered(&initial, 2) && !covered(&initial, 3));
        assert!(!named(&initial, titles[2], 2) && named(&initial, titles[3], 3));
        assert!(initial.iter().any(|shape| matches!(shape, Shape::Text(t)
            if card(4).contains(t.pos) && t.galley.elided && t.galley.rows.len() <= 2
                && card(4).contains(t.galley.rect.translate(t.pos.to_vec2()).min)
                && card(4).contains(t.galley.rect.translate(t.pos.to_vec2()).max))));

        let (second_frame, _) = frame(&mut bp, Some(Dir::Right), false);
        assert_eq!(bp.focus.current, Some(model.games[1].focus_id));
        assert!(!named(&second_frame, titles[1], 1), "Pending card must not flash title on focus");
        let (_, action) = frame(&mut bp, None, true);
        assert!(matches!(action, Some(LibraryAction::OpenGame(id)) if id == beta));
        // The existing host maps that typed action to this navigation entry.
        bp.open(Page::Game(beta), 2.0);
        assert_eq!(bp.page(), Page::Game(beta));
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        assert_eq!(bp.focus.current, Some(model.games[1].focus_id));
        let (returned, _) = frame(&mut bp, None, false);
        assert!(!named(&returned, titles[1], 1), "Pending card must remain matte-only on return");

        waiting.store(true, Ordering::Relaxed);
        let (loaded, _) = frame(&mut bp, None, false);
        assert!(covered(&loaded, 1));
        assert!(!named(&loaded, titles[1], 1) && named(&loaded, titles[0], 0));
        assert_eq!(bp.focus.current, Some(model.games[1].focus_id));
    }

    #[test]
    fn w52_library_late_portrait_keeps_focus_raster_across_scroll_and_filtered_repack() {
        use std::sync::atomic::Ordering;
        use crate::bigpicture::steam_skin_switch::ActiveSkin;

        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1360.0, 760.0));
        let view = Rect::from_min_size(pos2(1.25, 88.25), vec2(1353.5, 620.0));
        let m = LibraryGridMetrics {
            gutter: 46.0, cols: 6, gap: 46.0, row_gap: 42.0, card_w: 172.0, card_h: 258.0,
        };
        let left = view.left() + m.gutter;
        let mut original = sample_model(LibraryTab::AllGames);
        original.sort_mode = LibrarySortMode::Recent;
        original.games.truncate(1);
        let first = &mut original.games[0];
        first.app_id = 4_290_154;
        first.focus_id = Id::new(first.app_id);
        first.title = "W52 late portrait".into();
        let mut filtered = original.clone();
        filtered.active_filter_count = 1;
        let second = &mut filtered.games[0];
        second.app_id = 4_290_155;
        second.focus_id = Id::new(second.app_id);
        second.title = "W52 offline fallback".into();
        let mut grid = gap15::shelf_grid(&m, 1.0, false);
        grid.installed_recent_css = Some(1.0);
        let runtime = tokio::runtime::Builder::new_current_thread().build().unwrap();

        for dpr in [1.42_f32, 2.25] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(dpr);
            let (texture, ready) = install_fixture_covers(&ctx, &[
                (original.games[0].app_id, FixtureArt::PendingThenReady, FixtureArt::Missing),
                (filtered.games[0].app_id, FixtureArt::Missing, FixtureArt::Missing),
            ]);
            let mut bp = BigPicture::default();
            bp.skin.set_skin(ActiveSkin::SteamGameMode);
            let frame = |bp: &mut BigPicture, model: &LibraryModel, measured, time, y| {
                let item = &model.games[0];
                bp.focus.current = Some(item.focus_id);
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), ..Default::default()
                }, |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                    child.set_clip_rect(view);
                    assert!((child.pixels_per_point() - dpr).abs() < 0.001);
                    bp.focus.begin(&child, None, false);
                    bp.focus.changed_at = time - 1.0;
                    let mut input = base_draw_input(view, &theme);
                    input.now = time;
                    input.reduced_motion = false;
                    if measured {
                        input.gallery_contrast = Some(false);
                        input.shelf = Some(gap15::Reference {
                            grid, steam_root: std::path::Path::new("."), installed: &[],
                            runtime: runtime.handle(),
                        });
                    }
                    let (_, action) = draw_capsule_grid(bp, &child, left, y, view.width() - 2.0*m.gutter,
                        view, &input, &m, model, 1.8);
                    assert!(action.is_none());
                    assert_eq!(bp.focus.current, Some(item.focus_id));
                });
                crate::test_textures::finish_frame(&ctx, &mut output);
                flatten_clipped_shapes(&output.shapes)
            };
            let title_count = |shapes: &[Shape]| shapes.iter()
                .filter(|shape| matches!(shape, Shape::Text(t) if t.galley.text().starts_with("W52 ")))
                .count();
            let rim = |shapes: &[Shape]| shapes.iter().find_map(|shape| match shape {
                Shape::Rect(r) if r.stroke.color == SpPalette::FOCUS_BG => Some(r.rect),
                _ => None,
            }).expect("cover focus rim");

            // A newly exposed row starts as an opaque matte without a title.
            let y = 88.0;
            let cold = frame(&mut bp, &original, true, 2.0, y);
            let resting = Rect::from_min_size(pos2(left, y), vec2(m.card_w, m.card_h));
            let projected = recent_focus_projection(resting, 1.0, false, dpr);
            let raster = crate::bigpicture::steam_ui::library_material_paint::focused_compositor_rect(projected, dpr);
            let expected = egui::emath::GuiRounding::round_to_pixels(raster, dpr);
            assert_eq!(rim(&cold), expected, "settled pending card already uses the material raster");
            assert_eq!(title_count(&cold), 0);
            assert!(cold.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.fill == SpPalette::GREYNEUTRAL_6 && r.rect.contains(resting.center()))));
            assert!(cold.iter().all(|s| s.texture_id() != texture.id()));

            ready.store(true, Ordering::Relaxed);
            let warm = frame(&mut bp, &original, true, 3.0, y);
            assert_eq!(rim(&warm), expected);
            assert_eq!(title_count(&warm), 0);
            assert!(warm.iter().any(|s| s.texture_id() == texture.id()));
            let scrolled = frame(&mut bp, &original, true, 4.0, y - 24.5);
            assert_eq!(title_count(&scrolled), 0);
            assert!(scrolled.iter().any(|s| s.texture_id() == texture.id()));

            // Filtering puts a different AppId in the old cell. Only this
            // checked missing portrait can show a title; the warm art is not its fallback.
            let repacked = frame(&mut bp, &filtered, false, 5.0, y);
            assert!(repacked.iter().all(|s| s.texture_id() != texture.id()));
            assert_eq!(title_count(&repacked), 1);
            assert!(repacked.iter().any(|s| matches!(s, Shape::Text(t)
                if t.galley.text() == filtered.games[0].title)));
        }
    }

    #[test]
    fn library_post_registration_focus_keeps_both_portraits_and_moves_the_rim() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 350.0));
        let m = LibraryGridMetrics {
            gutter: 20.0, cols: 2, gap: 24.0, row_gap: 20.0, card_w: 100.0, card_h: 150.0,
        };
        let left = m.gutter;
        let top = 6.0;
        let card = |i: usize| Rect::from_min_size(
            pos2(left + (i % m.cols) as f32 * (m.card_w + m.gap),
                top + (i / m.cols) as f32 * (m.card_h + m.row_gap)),
            vec2(m.card_w, m.card_h),
        );
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::AllGames);
        let prototype = model.games[0].clone();
        model.games = (0..4).map(|i| LibraryCapsuleItem {
            app_id: 4_170_170 + i, focus_id: Id::new(("library-paint-focus", i)),
            ..prototype.clone()
        }).collect();

        for (jump, target) in [(false, 1), (true, 2)] {
            let ctx = egui::Context::default();
            paint::set_reduced_motion_ctx(&ctx, true);
            // A single shared fixture texture cannot catch an AppId-to-card swap.
            let covers: Vec<_> = model.games.iter().enumerate().map(|(i, game)| {
                ctx.load_texture(
                    format!("Library anonymous portrait {}", game.app_id),
                    egui::ColorImage::filled([2, 3], Color32::from_rgb(115 + i as u8, 82, 42)),
                    egui::TextureOptions::LINEAR,
                )
            }).collect();
            let textures = model.games.iter().zip(&covers).flat_map(|(game, cover)| {
                let texture = egui::load::SizedTexture::from_handle(cover);
                [
                    (art::capsule(game.app_id), (FixtureArt::Ready, texture.clone())),
                    (art::header(game.app_id), (FixtureArt::Missing, texture)),
                ]
            }).collect();
            ctx.add_texture_loader(std::sync::Arc::new(LibraryFixtureCovers {
                textures, waiting_ready: Default::default(),
            }));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(model.games[0].focus_id);
            let frame = |bp: &mut BigPicture, time, pointer, rt, press| {
                let raw = egui::RawInput {
                    screen_rect: Some(view), time: Some(time),
                    events: vec![egui::Event::PointerMoved(pointer)],
                    ..Default::default()
                };
                let mut action = None;
                let mut out = ctx.run_ui(raw, |ui| {
                    bp.focus.begin(ui, None, press);
                    let mut input = base_draw_input(view, &theme);
                    input.now = time;
                    input.rt = rt;
                    (_, action) = draw_capsule_grid(bp, ui, left, top, view.width() - left * 2.0,
                        view, &input, &m, &model, 1.0);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                (flatten_clipped_shapes(&out.shapes), action)
            };
            frame(&mut bp, 1.0, card(0).center(), false, false);
            let point = if jump { card(0).center() } else { card(target).center() };
            let (shapes, action) = frame(&mut bp, 2.0, point, jump, false);
            assert!(action.is_none(), "focus motion must not open the old or new card");
            assert_eq!(bp.focus.current, Some(model.games[target].focus_id));
            for i in [0, target] {
                let at_center = shapes.iter()
                    .filter(|shape| shape.visual_bounding_rect().contains(card(i).center()))
                    .map(Shape::texture_id);
                let mut owners = at_center.filter(|id| covers.iter().any(|t| t.id() == *id));
                let expected = covers[i].id();
                assert_eq!(owners.next(), Some(expected),
                    "the old and final focus cards must retain their own AppId portrait");
                assert!(owners.all(|id| id == expected), "another AppId's portrait covers this card");
            }
            let rims: Vec<_> = shapes.iter().filter_map(|s| match s {
                Shape::Rect(r) if r.stroke.color == SpPalette::FOCUS_BG
                    && r.stroke_kind == StrokeKind::Inside => Some(r.rect),
                _ => None,
            }).collect();
            assert_eq!(rims, vec![card(target)], "the only live rim belongs to the final owner");
            assert_eq!(bp.bg_want, Some(model.games[target].app_id));
            if jump {
                // W26 deliberately retires activation receipts on the paging
                // frame. A on the first settled frame cannot spend that old
                // receipt; use an actual idle paint and then a fresh A.
                let (_, premature) = frame(&mut bp, 2.1, point, false, true);
                assert_eq!(premature, None);
                let (_, settled) = frame(&mut bp, 2.2, point, false, false);
                assert_eq!(settled, None);
                assert_eq!(bp.focus.current, Some(model.games[target].focus_id));
            }
            let (_, action) = frame(&mut bp, 3.0, point, false, true);
            assert_eq!(action, Some(LibraryAction::OpenGame(model.games[target].app_id)));
        }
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
                never_played: false,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None,
                deck_badge: CapsuleDeckBadge::None,
                full_controller: false,
            }
        }).collect();
        model.counts.all_games = model.games.len();
        (model, m.cols, m.card_h + m.row_gap)
    }

    fn multirow_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, bp: &mut BigPicture, screen: Rect, view: Rect,
        model: &LibraryModel, activate: bool,
    ) -> (f32, f32, Option<LibraryAction>) {
        let (pos, height, action, _) = multirow_frame_with_scroll(ctx, textures, bp, screen, view, model, activate, 0.0, None);
        (pos, height, action)
    }

    #[allow(clippy::too_many_arguments)]
    fn multirow_frame_with_scroll(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, bp: &mut BigPicture, screen: Rect, view: Rect,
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
            let (height, action) = draw_inner(bp, &mut child, input, model);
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
        textures.finish(&mut output);
        result
    }

    #[test]
    fn w05_library_manual_offscreen_confirm_reveals_before_opening_in_high_contrast() {
        for size in [vec2(1280.0, 720.0), vec2(1920.0, 1080.0)] {
            for count in [999, 1000, 1001] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
                let screen = Rect::from_min_size(Pos2::ZERO, size);
                let view = screen.shrink2(vec2(0.0, 40.0));
                let (mut model, _, stride) = multirow_fixture(view);
                let seed = model.games[0].clone();
                model.games = (0..count).map(|i| {
                    let app_id = seed.app_id + i;
                    LibraryCapsuleItem { app_id, focus_id: Id::unique(("bp-lib", app_id)), ..seed.clone() }
                }).collect();
                model.counts.all_games = model.games.len();
                let selected = &model.games[0];
                let mut bp = BigPicture::default();
                bp.focus.current = Some(selected.focus_id);
                multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
                multirow_frame_with_scroll(&ctx, &mut textures, &mut bp, screen, view, &model, false, stride * 1000.0, None);
                let bottom = bp.scroller("page").target;
                bp.scroller("page").pos = bottom; // wheel/stick has stopped at the final row
                let (_, _, idle) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
                assert!(idle.is_none());
                assert!(!bp.focus.focused().unwrap().0.intersect(view).is_positive());
                assert_eq!(bp.scroller("page").target, bottom, "manual scrolling must not fight focus");
                let (_, _, first) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true);
                assert!(first.is_none(), "do not open the virtual-only selected card");
                assert_eq!(bp.focus.current, Some(selected.focus_id));
                let restored = bp.scroller("page").target;
                assert!(restored < bottom);
                bp.scroller("page").pos = restored;
                assert!(multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false).2.is_none());
                assert!(bp.focus.focused().unwrap().0.intersect(view).is_positive());
                assert_eq!(multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true).2,
                    Some(LibraryAction::OpenGame(selected.app_id)));
            }
        }
    }

    #[test]
    fn w05_library_manual_scroll_keeps_directional_confirm_and_visible_touch_target() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = screen.shrink2(vec2(0.0, 40.0));
        let (model, cols, stride) = multirow_fixture(view);
        for touch in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
            let mut bp = BigPicture::default();
            let old = &model.games[0];
            bp.focus.current = Some(old.focus_id);
            multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
            multirow_frame_with_scroll(&ctx, &mut textures, &mut bp, screen, view, &model, false, stride * 100.0, None);
            let bottom = bp.scroller("page").target;
            bp.scroller("page").pos = bottom;
            multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
            assert!(!bp.focus.focused().unwrap().0.intersect(view).is_positive());
            let mut frame = |bp: &mut BigPicture, now, dir, press, events| {
                let mut action = None;
                let theme = Theme::default();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), events, ..Default::default() }, |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                    child.set_clip_rect(view);
                    bp.focus.begin(&child, dir, press);
                    let mut input = base_draw_input(view, &theme);
                    input.top -= bp.scroller("page").pos;
                    input.now = now;
                    action = draw_inner(bp, &mut child, input, &model).1;
                });
                textures.finish(&mut out);
                action
            };
            if touch {
                let item = model.games.last().unwrap();
                let target = ctx.read_response(item.focus_id).unwrap().interact_rect.intersect(view);
                assert!(target.is_positive());
                let point = target.center();
                // The egui touch backend supplies a primary-pointer press/release for a tap.
                let tap = |pressed| egui::Event::PointerButton { pos: point, pressed,
                    button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE };
                assert_eq!(frame(&mut bp, 2.0, None, false, vec![egui::Event::PointerMoved(point)]), None);
                assert_eq!(frame(&mut bp, 2.1, None, false, vec![tap(true)]), None);
                assert_eq!(frame(&mut bp, 2.2, None, false, vec![tap(false)]), Some(LibraryAction::OpenGame(item.app_id)));
                assert_eq!(bp.focus.current, Some(item.focus_id));
                assert_eq!(frame(&mut bp, 2.3, None, false, vec![]), None, "tap is one-shot");
            } else {
                // A direction changes the logical owner even while the view is still at the bottom.
                let next = &model.games[cols];
                assert_eq!(frame(&mut bp, 2.0, Some(Dir::Down), true, vec![]), None);
                assert_eq!(bp.focus.current, Some(next.focus_id));
                assert!(bp.scroller("page").target < bottom, "a hidden confirm reveals the new focus");
            }
        }
    }

    #[test]
    fn steam_library_multirow_settled_return_starts_at_saved_offset_and_app_focus() {
        use super::super::super::{Page, Tab};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        let (before_pos, _, _) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        let before_rect = bp.focus.focused().unwrap().0;
        assert!(before_rect.intersect(view).is_positive());
        let (_, _, action) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true);
        assert!(matches!(action, Some(LibraryAction::OpenGame(id)) if id == picked.app_id));
        // This is the live OpenGame dispatch's page transition.
        bp.open(Page::Game(picked.app_id), 2.0);
        assert_eq!(bp.page(), Page::Game(picked.app_id));
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        let (first_return_pos, _, _) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert_eq!(first_return_pos, before_pos);
        assert_eq!(bp.focus.current, Some(picked.focus_id));
        assert_eq!(bp.focus.focused().unwrap().0, before_rect);
    }

    #[test]
    fn steam_library_multirow_confirm_during_page_jump_cannot_open_and_fresh_a_can() {
        use super::super::super::{Page, Tab};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let (model, cols, stride) = multirow_fixture(view);
        let picked = &model.games[cols * 6 + 1];
        let offset = stride * 6.0 + 18.0;
        let mut bp = BigPicture::default();
        bp.tab = Tab::Library;
        bp.stack.clear();
        bp.focus.current = Some(picked.focus_id);
        bp.scroller("page").pos = offset;
        bp.scroller("page").target = offset;
        multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        let theme = Theme::default();
        let mut jumps = Vec::new();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
            child.set_clip_rect(view);
            bp.focus.begin(&child, None, true);
            let mut input = base_draw_input(view, &theme);
            input.top -= offset;
            input.rt = true;
            let ids: Vec<_> = model.games.iter().map(|game| game.focus_id).collect();
            let jump = trigger_page_target(&bp, &input, false, cols, stride, &ids,
                |id| ids.iter().position(|&known| known == id));
            let (_, action) = draw_inner(&mut bp, &mut child, input, &model);
            jumps.push((jump, action, bp.focus.current));
        });
        textures.finish(&mut out);
        let mut page_target = None;
        for (jump, action, focus) in jumps {
            let jump = jump.unwrap();
            assert_ne!(jump, picked.focus_id);
            assert_eq!(action, None, "RT navigation cannot open either row");
            assert_eq!(focus, Some(jump));
            page_target = Some(jump);
        }
        let page_target = page_target.unwrap();
        let app = model.games.iter().find(|game| game.focus_id == page_target).unwrap().app_id;
        assert!(multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true).2.is_none());
        let target = bp.scroller("page").target;
        bp.scroller("page").pos = target;
        assert!(multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false).2.is_none());
        let (_, _, action) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true);
        assert_eq!(action, Some(LibraryAction::OpenGame(app)));
        bp.open(Page::Game(app), 2.0);
        bp.back(3.0);
        assert_eq!(bp.page(), Page::Tab(Tab::Library));
        let (returned, _, _) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert_eq!(returned, target);
        assert_eq!(bp.focus.current, Some(page_target));
    }

    #[test]
    fn w35_dynamic_save_snapshot_keeps_draft_and_rejects_stale_scope_or_view() {
        let mut model = sample_model(LibraryTab::Installed);
        let scope = FilterScope { owner: 7, visit: 3, epoch: 2 };
        model.filter_scope = Some(scope);
        model.can_manage_local_collections = true;
        model.install_scope = InstallScope::All;
        let view = W08View { owner: 7, frame: 9, tab: LibraryTab::Installed, ready: model.ready_only,
            shortcut_scope: ShortcutScope::All, shortcut_alphabetical: false, shortcut_opener: None };
        let mut drawer = LibraryFilterDrawerState::new(1.0);
        drawer.bind_scope(scope);
        let before = drawer.draft_for_live(&model, Some(view)).unwrap();
        drawer.stage_filter(LibraryAction::ToggleCategory(2));
        drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("french".into())));
        drawer.stage_filter(LibraryAction::SetPlayed(Some(false)));
        let pending = drawer.draft_for_live(&model, Some(view)).unwrap();
        let save = drawer.dynamic_save_draft(&model, Some(view), 9).unwrap();
        assert_eq!(save.install_scope, InstallScope::InstalledLocal);
        assert_eq!(save.gap16_facets, pending.gap16_facets, "unsupported choices go to host intact");
        assert_eq!(drawer.draft_for_live(&model, Some(view)), Some(pending));
        assert_eq!(FilterDraft::from_model(&model), before);
        assert!(drawer.dynamic_save_draft(&model, Some(view), 10).is_none());
        assert!(drawer.dynamic_save_draft(&model, Some(W08View { owner: 8, ..view }), 9).is_none());
        let saved = drawer.dynamic_filter_return(scope).unwrap();
        model.filter_scope = Some(FilterScope { visit: 4, epoch: 4, ..scope });
        let mut restored = LibraryFilterDrawerState::restore_dynamic_filter(2.0, &model, &saved).unwrap();
        assert_eq!(restored.draft_for_live(&model, Some(view)).unwrap().install_scope, InstallScope::All);
        assert!(drawer.dynamic_filter_return(FilterScope { owner: 9, ..scope }).is_none());
        model.filter_scope = Some(FilterScope { visit: 5, epoch: 6, ..scope });
        assert!(LibraryFilterDrawerState::restore_dynamic_filter(2.0, &model, &saved).is_none());
        assert!(drawer.dynamic_save_draft(&model, Some(view), 9).is_none());
        model.filter_scope = Some(scope);
        model.search_query = "filter title".into();
        assert!(drawer.dynamic_save_draft(&model, Some(view), 9).is_none());
        model.search_query.clear();
        drawer.finish_filter(false);
        assert!(drawer.dynamic_save_draft(&model, Some(view), 9).is_none());
    }

    #[test]
    fn w35_nonsteam_history_distinguishes_same_owner_unrecorded_unknown_and_import() {
        use crate::bigpicture::shortcuts::NonSteamLaunchHistory as H;
        let mut row = sample_model(LibraryTab::NonSteam).shortcuts.remove(0);
        row.history = Some(H::LastLaunch(100));
        assert_eq!(ShortcutHistoryFact::for_card(&row, Some(7), Some(100)), ShortcutHistoryFact::Last(100));
        assert_eq!(ShortcutHistoryFact::for_card(&row, Some(7), Some(99)), ShortcutHistoryFact::Unknown);
        assert_eq!(ShortcutHistoryFact::for_card(&row, Some(9), Some(100)), ShortcutHistoryFact::Unknown);
        assert_eq!(ShortcutHistoryFact::for_card(&row, Some(7), None), ShortcutHistoryFact::Unknown);
        row.history = Some(H::LastLaunch(0));
        assert_eq!(ShortcutHistoryFact::for_card(&row, Some(7), Some(100)), ShortcutHistoryFact::Unknown);
        row.history = Some(H::Unrecorded);
        assert_eq!(ShortcutHistoryFact::for_card(&row, Some(7), Some(100)), ShortcutHistoryFact::Unrecorded);
        row.history = None;
        assert_eq!(ShortcutHistoryFact::for_card(&row, Some(7), Some(100)), ShortcutHistoryFact::Unknown);
        row.needs_import = true;
        row.history = Some(H::LastLaunch(100));
        assert_eq!(ShortcutHistoryFact::for_card(&row, Some(7), Some(100)), ShortcutHistoryFact::Importable);
        assert!(ShortcutHistoryFact::Importable.caption(None).is_none());
    }

    #[test]
    fn w35_nonsteam_history_recent_packs_stable_keys_and_keeps_other_orders() {
        use crate::bigpicture::shortcuts::NonSteamLaunchHistory as H;
        let template = sample_model(LibraryTab::NonSteam).shortcuts.remove(0);
        let now = 1_790_000_000;
        let items: Vec<_> = [None, Some(H::LastLaunch(now - 20)), Some(H::Unrecorded),
            Some(H::LastLaunch(now - 10)), Some(H::LastLaunch(now - 10)), Some(H::LastLaunch(now))]
            .into_iter().enumerate().map(|(index, history)| LibraryShortcutItem {
                index, focus_id: Id::new(index), history, needs_import: index == 5, ..template.clone()
            }).collect();
        let make = |sort| shortcut_grid_plan(&items, sort, Some(7), Some(now), 2, 100.0, 40.0, false);
        let recent = make(ShortcutSort::Recent);
        let order = |grid: &ShortcutGridPlan| grid.tiles.iter().map(|tile| items[tile.source].focus_id).collect::<Vec<_>>();
        assert_eq!(order(&recent), [3_usize, 4, 1, 2, 0, 5].map(Id::new));
        assert_eq!(recent.headings.iter().map(|&(kind, _)| kind).collect::<Vec<_>>(),
            [ShortcutHistoryGroup::Played(gap15::Section::Recent), ShortcutHistoryGroup::Unrecorded,
             ShortcutHistoryGroup::Unknown, ShortcutHistoryGroup::Importable]);
        assert_eq!(recent.tiles[3].col, 0);
        assert_eq!(recent.height, 660.0);
        assert_eq!(order(&make(ShortcutSort::Library)), [0_usize, 1, 2, 3, 4, 5].map(Id::new));
        assert!(make(ShortcutSort::Alphabetical).headings.is_empty());
    }

    #[test]
    fn w19_nonsteam_projection_preserves_owner_key_and_source_index() {
        let item=|index,key,name:&str,needs_import:bool|LibraryShortcutItem{
            owner:7,index,focus_id:Id::new(key),name:name.into(),sort_name:name.into(),needs_import,
            import_source: needs_import.then(|| import_fixture_key(index, name)),
            cover_path:None,has_custom_cover:false,stop:None,history:None
        };
        let base=vec![item(9,19,"Zulu",false),item(2,12,"Alpha",false),item(7,17,"Alpha",true)];
        let mut all=base.clone();
        ShortcutView{scope:ShortcutScope::All,sort:ShortcutSort::Alphabetical}.project(&mut all);
        assert_eq!(all.iter().map(|r|(r.owner,r.focus_id,r.index)).collect::<Vec<_>>(),
            [(7,Id::new(12),2),(7,Id::new(17),7),(7,Id::new(19),9)]);
        let mut added=base.clone();
        ShortcutView{scope:ShortcutScope::Added,sort:ShortcutSort::Library}.project(&mut added);
        assert_eq!(added.iter().map(|r|r.focus_id).collect::<Vec<_>>(),[Id::new(19),Id::new(12)]);
        let mut available=base;
        ShortcutView{scope:ShortcutScope::Importable,sort:ShortcutSort::Alphabetical}.project(&mut available);
        assert_eq!(available.len(),1);assert_eq!(available[0].focus_id,Id::new(17));
        assert!(available[0].needs_import);
        assert_eq!(available[0].import_source, Some(import_fixture_key(7, "Alpha")));
    }

    #[test]
    fn w19_nonsteam_shortcut_draft_applies_one_scoped_revision_and_retires_stale() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut model = sample_model(LibraryTab::NonSteam);
        let scope = model.filter_scope.unwrap();
        let key = Id::unique(("bp-shortcut-filter", false));
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut frame = |drawer: &mut LibraryFilterDrawerState, model: &LibraryModel| {
            let mut result = (None, false);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                result = draw_library_overlay(drawer, ui, screen, 1.0, 0.0, model, true);
            });
            textures.finish(&mut out);
            result
        };
        let stage_added = |frame: &mut dyn FnMut(&mut LibraryFilterDrawerState, &LibraryModel)
            -> (Option<LibraryAction>, bool), drawer: &mut LibraryFilterDrawerState, model: &LibraryModel| {
            assert_eq!(frame(drawer, model), (None, false));
            drawer.focus.current = Some(key.with(1usize));
            assert!(!drawer.handle_press(Press::A, 1.0));
            assert_eq!(frame(drawer, model), (None, false));
            assert_eq!(drawer.shortcut_draft.as_ref().unwrap().3.scope, ShortcutScope::Added);
        };
        let mut cancelled = LibraryFilterDrawerState::new(0.0);
        stage_added(&mut frame, &mut cancelled, &model);
        assert!(cancelled.handle_press(Press::B, 2.0));
        assert!(cancelled.shortcut_draft.is_none());
        assert_eq!(model.shortcut_view.scope, ShortcutScope::All);

        let mut apply = LibraryFilterDrawerState::new(0.0);
        stage_added(&mut frame, &mut apply, &model);
        apply.focus.current = Some(key.with(3usize));
        assert!(!apply.handle_press(Press::A, 2.0));
        assert_eq!(frame(&mut apply, &model), (Some(LibraryAction::ScopedFilter {
            scope, collection:None, change: Box::new(LibraryAction::SetShortcutView {
                expected: model.shortcut_view, revision: model.shortcut_revision,
                next: ShortcutView { scope: ShortcutScope::Added, ..model.shortcut_view },
            }),
        }), true));
        assert_eq!(model.shortcut_view.scope, ShortcutScope::All, "the host must apply the intent");

        let mut stale = LibraryFilterDrawerState::new(0.0);
        stage_added(&mut frame, &mut stale, &model);
        model.shortcut_revision += 1;
        stale.focus.current = Some(key.with(3usize));
        assert!(!stale.handle_press(Press::A, 2.0));
        assert_eq!(frame(&mut stale, &model), (None, true));
        assert!(stale.shortcut_draft.is_none());

        let mut old_sort = LibraryFilterDrawerState::sort_menu(0.0);
        let sort_key = Id::unique(("bp-shortcut-filter", true));
        assert_eq!(frame(&mut old_sort, &model), (None, false));
        old_sort.focus.current = Some(sort_key.with(1usize));
        assert!(!old_sort.handle_press(Press::A, 3.0));
        assert_eq!(frame(&mut old_sort, &model), (None, false));
        assert_eq!(old_sort.shortcut_draft.as_ref().unwrap().3.sort, ShortcutSort::Alphabetical);
        let mut replacement = model.clone();
        let mut replacement_scope = scope;
        replacement_scope.owner = scope.owner + 1;
        replacement.filter_scope = Some(replacement_scope);
        old_sort.focus.current = Some(sort_key.with(3usize));
        assert!(!old_sort.handle_press(Press::A, 4.0));
        assert_eq!(frame(&mut old_sort, &replacement), (None, true));
        assert!(old_sort.shortcut_draft.is_none());
    }

    #[test]
    fn m29v_nonsteam_sort_options_apply_require_settled_same_row() {
        use egui::{Event, Modifiers, PointerButton, TouchPhase};
        let model = sample_model(LibraryTab::NonSteam);
        let expected = (Some(LibraryAction::ScopedFilter {
            scope: model.filter_scope.unwrap(),
            collection: None,
            change: Box::new(LibraryAction::SetShortcutView {
                expected: model.shortcut_view, revision: model.shortcut_revision,
                next: ShortcutView { sort: ShortcutSort::Alphabetical, ..model.shortcut_view },
            }),
        }), true);
        let key = Id::unique(("bp-shortcut-filter", true));
        for (pointer, language) in [(false, i18n::Lang::English), (true, i18n::Lang::SimplifiedChinese)] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(540.0, 245.0));
            let mut time = 0.0;
            let mut frame = |state: &mut LibraryFilterDrawerState, events: Vec<Event>| {
                time += 1.0 / 60.0;
                let mut action = (None, false);
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), time: Some(time), events, ..Default::default()
                }, |ui| {
                    crate::bigpicture::steam_ui::settings_paint::publish_native_text_scale(ui.ctx(), 150);
                    // The host wrapper exercises draw_shortcut_options and preserves the scope.
                    action = crate::builtin::with_language(language, || {
                        draw_library_overlay(state, ui, screen, 1.25, time, &model, true)
                    });
                });
                textures.finish(&mut out);
                action
            };
            let mut state = LibraryFilterDrawerState::sort_menu(0.0);
            assert_eq!(frame(&mut state, vec![]), (None, false));
            state.focus.current = Some(key.with(1usize));
            assert!(!state.handle_press(Press::A, 0.2));
            assert_eq!(frame(&mut state, vec![]), (None, false));
            assert_eq!(state.shortcut_draft.as_ref().unwrap().3.sort, ShortcutSort::Alphabetical);
            state.focus.current = Some(key.with(3usize));
            let apply = state.focus.focused().expect("real Apply row").0;
            let clip = state.shortcut_sort_painted.as_ref().expect("stable paint").scope.clip;
            let clipped = state.scroll.pos + apply.top() - clip.bottom() + apply.height() * 0.5;
            let revealed = state.scroll.pos + apply.bottom() - clip.bottom() + 12.0;
            assert!(revealed > clipped && clipped > 0.0);
            let settle = |s: &mut LibraryFilterDrawerState, y| {
                s.scroll.pos = y;
                s.scroll.target = y;
            };
            settle(&mut state, clipped);
            assert!(!state.handle_press(Press::A, 0.3));
            assert_eq!(frame(&mut state, vec![]), (None, false));
            assert!(state.scroll.target > clipped, "the clipped press only reveals Apply");

            settle(&mut state, revealed);
            assert!(!state.handle_press(Press::A, 0.35));
            assert_eq!(frame(&mut state, vec![]), (None, false), "first fully visible paint has no prior proof");
            assert_eq!(frame(&mut state, vec![]), (None, false), "no deferred A");
            let row = state.shortcut_sort_painted.as_ref().unwrap().rows.iter()
                .find(|r| r.entry == 3).expect("fully painted Apply").rect;
            let at = pos2(row.center().x, clip.bottom() - 17.0);
            assert!(row.contains(at));
            let edge = |pressed| Event::PointerButton {
                pos: at, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE,
            };
            let touch = |id, phase| Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(id), phase, pos: at, force: None,
            };
            let down = || vec![Event::PointerMoved(at), touch(1, TouchPhase::Start), edge(true)];
            let up = || vec![touch(1, TouchPhase::End), edge(false)];

            state.scroll.target += 0.5;
            assert!(!state.handle_press(Press::A, 0.4));
            assert_eq!(frame(&mut state, vec![]), (None, false), "visible but moving Apply");
            settle(&mut state, revealed);
            assert_eq!(frame(&mut state, vec![]), (None, false));
            assert!(!state.handle_press(Press::Scroll(1), 0.5));
            assert!(!state.handle_press(Press::A, 0.5));
            assert_eq!(frame(&mut state, vec![]), (None, false), "stick scroll competes with A");
            settle(&mut state, revealed);
            assert_eq!(frame(&mut state, vec![]), (None, false));
            assert!(!state.handle_press(Press::A, 0.6));
            let wheel = Event::MouseWheel {
                unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -8.0),
                phase: TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
                modifiers: Modifiers::NONE,
            };
            assert_eq!(frame(&mut state, vec![Event::PointerMoved(at), wheel]), (None, false),
                "wheel with A cannot persist a staged draft");
            assert_eq!(state.shortcut_draft.as_ref().unwrap().3.sort, ShortcutSort::Alphabetical);
            assert_ne!(model.shortcut_view.sort, ShortcutSort::Alphabetical);
            for _ in 0..96 {
                settle(&mut state, revealed);
                assert_eq!(frame(&mut state, vec![]), (None, false));
                if state.shortcut_sort_painted.as_ref().is_some_and(|p| p.rows.iter().any(|r| r.entry == 3)) {
                    break;
                }
            }
            assert!(state.shortcut_sort_painted.as_ref().unwrap().rows.iter().any(|r| r.entry == 3));
            if pointer {
                settle(&mut state, clipped);
                assert_eq!(frame(&mut state, vec![]), (None, false));
                assert_eq!(frame(&mut state, down()), (None, false));
                assert!(state.shortcut_sort_pointer.is_none(), "a partially painted row cannot arm");
                settle(&mut state, revealed);
                assert_eq!(frame(&mut state, vec![]), (None, false));
                assert_eq!(frame(&mut state, up()), (None, false), "old touch cannot gain authority");
                assert_eq!(frame(&mut state, down()), (None, false));
                assert!(state.shortcut_sort_pointer.is_some(), "settled Apply arms a fresh single contact");
                assert_eq!(frame(&mut state, vec![touch(1, TouchPhase::Cancel), edge(false)]), (None, false));
                assert!(state.shortcut_sort_pointer.is_none());
                assert_eq!(frame(&mut state, vec![]), (None, false));
                assert_eq!(frame(&mut state, down()), (None, false));
                assert!(state.shortcut_sort_pointer.is_some());
                assert_eq!(frame(&mut state, vec![touch(2, TouchPhase::Start)]), (None, false));
                assert!(state.shortcut_sort_pointer.is_none(), "a second contact retires the primary proof");
                let mut release = up();
                release.push(touch(2, TouchPhase::End));
                assert_eq!(frame(&mut state, release), (None, false));
                assert_eq!(frame(&mut state, vec![]), (None, false));
                assert_eq!(frame(&mut state, down()), (None, false));
                assert_eq!(frame(&mut state, up()), expected);
            } else {
                state.focus.current = Some(key.with(3usize));
                assert!(!state.handle_press(Press::A, 0.7));
                assert_eq!(frame(&mut state, vec![]), expected);
            }
            assert!(!state.handle_press(Press::A, 0.8));
            assert_eq!(frame(&mut state, vec![]), (None, true), "intent can be emitted only once");
        }
    }

    #[test]
    fn w19_ready_group_uses_pending_selection_without_resetting_other_facets() {
        let model = sample_model(LibraryTab::AllGames);
        let mut selection = FilterValues::from_model(&model, None);
        assert_eq!(gap16_filter::ready_group_state(&model, &selection), None);
        assert!(!selection.stage(LibraryAction::ToggleReady));
        selection.ready = Some(false);
        assert!(selection.stage(LibraryAction::ToggleCategory(2)));
        let (checked, action) = gap16_filter::ready_group_state(&model, &selection).unwrap();
        assert!(!checked);
        assert!(selection.stage(action));
        assert_eq!(gap16_filter::ready_group_state(&model, &selection), Some((true, LibraryAction::ToggleReady)));
        assert!(selection.categories.contains(&2));
        assert!(!model.ready_only);
    }

    #[test]
    fn w19_ready_draft_cancel_and_apply_are_independent() {
        let mut model=sample_model(LibraryTab::AllGames);
        model.install_scope=InstallScope::InstalledLocal;
        let mut drawer=LibraryFilterDrawerState::new(0.0);
        drawer.bind_scope(model.filter_scope.unwrap());
        let _=drawer.draft_for(&model).unwrap();
        drawer.stage_filter(LibraryAction::ToggleReady);
        assert!(drawer.draft_for(&model).unwrap().ready_only);
        assert!(!model.ready_only);
        assert_eq!(drawer.finish_filter(false),(None,true));
        let mut drawer=LibraryFilterDrawerState::new(0.0);
        drawer.bind_scope(model.filter_scope.unwrap());
        let _=drawer.draft_for(&model).unwrap();
        drawer.stage_filter(LibraryAction::ToggleReady);
        let (action,closed)=drawer.finish_filter(true);
        assert!(closed);
        let Some(LibraryAction::ApplyFilters(draft))=action else{panic!("one exact apply")};
        assert!(draft.ready_only);
        assert_eq!(draft.install_scope,InstallScope::InstalledLocal);
        assert_eq!(drawer.finish_filter(true),(None,true));
    }

    #[test]
    fn ui_w14_nonsteam_hides_steam_filter_without_discarding_it() {
        let mut model = sample_model(LibraryTab::AllGames);
        model.active_filter_count = 2;
        let label = applied_filter_label(&model).expect("active Steam filter");
        model.active_tab = LibraryTab::NonSteam;
        assert_eq!(applied_filter_label(&model), None);
        assert!(!uses_steam_facets(model.active_tab));
        assert_eq!(model.active_filter_count, 2);
        model.active_tab = LibraryTab::AllGames;
        assert_eq!(applied_filter_label(&model).as_deref(), Some(label.as_str()));
    }

    #[test]
    fn wave21_favorite_removed_during_reorder_preserves_neighbor_without_replaying_a() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let (mut model, cols, _) = multirow_fixture(view);
        model.active_tab = LibraryTab::Favorites;
        let cards = model.games.iter().map(|g| (g.app_id, FixtureArt::Missing, FixtureArt::Missing))
            .collect::<Vec<_>>();
        let (_cover, _) = install_fixture_covers(&ctx, &cards);
        let index = cols + 1;
        let selected = model.games[index].focus_id;
        let neighbor = model.games[index + 1].focus_id;
        let mut bp = BigPicture::default();
        bp.tab = super::super::super::Tab::Library;
        bp.stack.clear();
        bp.focus.current = Some(selected);
        multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        model.games.remove(index);
        model.games.reverse();
        let (_, _, action) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true);
        assert!(action.is_none());
        assert_eq!(bp.focus.current, Some(neighbor));
        assert!(bp.focus.exists(neighbor));
    }

    #[test]
    fn steam_library_multirow_empty_filter_drops_old_card_after_scroll_clamps() {
        use super::super::super::Tab;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        let (_, _, action) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert!(action.is_none());
        assert_eq!(bp.scroller("page").pos, 0.0);
        assert!(!bp.focus.exists(old));
        let (after, _, action) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert_eq!(after, 0.0);
        assert!(action.is_none());
        assert_ne!(bp.focus.current, Some(old));
        assert!(bp.focus.focused().is_some_and(|(rect, _)| rect.intersect(view).is_positive()));
    }

    #[test]
    fn steam_library_multirow_filter_never_leaves_retained_app_active_while_hidden() {
        use super::super::super::Tab;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        let _ = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert!(bp.focus.focused().unwrap().0.intersect(view).is_positive());

        // A real facet result can keep the same AppId while removing all of
        // the earlier entries. Four-plus rows remain; clamp needn't reach 0.
        model.games.drain(..old_index);
        model.active_filter_count = 1;
        assert_eq!(model.games[0].focus_id, retained_id);
        let (_, _, stale_activation) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true);
        assert!(!matches!(stale_activation, Some(LibraryAction::OpenGame(_))),
            "first update must not replay A on the hidden game");
        // Run the real Scroller until it settles without replaying the A
        // captured by the structural update. Only a new A may activate.
        let mut settled = false;
        for _ in 0..90 {
            let (_, _, idle_action) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
            assert!(idle_action.is_none());
            let sc = bp.scroller("page");
            if (sc.target - sc.pos).abs() < 0.01 { settled = true; break; }
        }
        assert!(settled, "the retained card must not wait forever for a repaint");
        let (stable_offset, _, _) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert_eq!(bp.focus.current, Some(retained_id));
        assert!(bp.focus.focused().unwrap().0.intersect(view).is_positive(),
            "retained game must scroll into view, offset={stable_offset}");
        let (_, _, visible_activation) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true);
        assert!(matches!(visible_activation, Some(LibraryAction::OpenGame(id)) if id == retained_app));

        // Intentionally scroll away from the selected item in the unchanged
        // model. A relocation repair cannot fight normal manual scrolling.
        let manual_offset = stride * 2.0;
        {
            let sc = bp.scroller("page");
            sc.pos = manual_offset;
            sc.target = manual_offset;
        }
        let _ = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert_eq!(bp.focus.current, Some(retained_id));
        assert!(!bp.focus.focused().unwrap().0.intersect(view).is_positive());
        assert!((bp.scroller("page").target - manual_offset).abs() < 0.01);
    }

    #[test]
    fn steam_library_multirow_filter_yields_to_real_wheel_and_right_stick_then_recovers() {
        use super::super::super::Tab;
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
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
        let _ = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert!(bp.focus.focused().unwrap().0.intersect(view).is_positive());
        model.games.drain(..old_index);
        model.active_filter_count = 1;

        // Genuine egui pointer+scroll-wheel while the new grid repacks.
        // An A from that same frame must not open the invisible old target.
        let prior = bp.scroller("page").target;
        let (_, height, old_a, wheel) = multirow_frame_with_scroll(
            &ctx, &mut textures, &mut bp, screen, view, &model, true, 0.0, Some(110.0),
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
                &ctx, &mut textures, &mut bp, screen, view, &model, true, -30.0, None,
            );
            assert!(blocked.is_none());
            assert!((bp.scroller("page").target - (prior - wheel - 30.0).clamp(0.0, max_scroll)).abs() < 0.01);
            assert_eq!(bp.focus.current, Some(retained));
        }

        // Once manual input drains, the pending structural recovery can run.
        let mut visible = false;
        for _ in 0..120 {
            let (_, _, idle_action) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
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
                never_played: false,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None,
                deck_badge: CapsuleDeckBadge::Verified,
                full_controller: false,
            },
            LibraryCapsuleItem {
                app_id: 1145360,
                focus_id: Id::unique(("bp-lib", 1145360_u32)),
                title: "Hades".into(),
                installed: true,
                update_pending: true,
                running: false,
                soundtrack: false,
                never_played: false,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None,
                deck_badge: CapsuleDeckBadge::Playable,
                full_controller: false,
            },
            LibraryCapsuleItem {
                app_id: 367520,
                focus_id: Id::unique(("bp-lib", 367520_u32)),
                title: "Hollow Knight".into(),
                installed: false,
                update_pending: false,
                running: false,
                soundtrack: false,
                never_played: false,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None,
                deck_badge: CapsuleDeckBadge::Unsupported,
                full_controller: false,
            },
            LibraryCapsuleItem {
                app_id: 1245620,
                focus_id: Id::unique(("bp-lib", 1245620_u32)),
                title: "Elden Ring".into(),
                installed: true,
                update_pending: false,
                running: false,
                soundtrack: false,
                never_played: false,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None,
                deck_badge: CapsuleDeckBadge::None,
                full_controller: false,
            },
        ]
    }

    #[test]
    fn w195_gap6_footer_never_uses_an_unpainted_or_previous_owner() {
        let ctx = egui::Context::default();
        let owner = Some(Id::unique("gap6-test-game"));
        let other = Some(Id::unique("gap6-test-tab"));
        for step in 0..2 {
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let tab = LibraryTab::Installed;
                if step == 0 {
                    let frame = ui.ctx().cumulative_frame_nr();
                    let key = gap6_library_footer_key(ui);
                    let mut model = sample_model(tab);
                    model.games[0].focus_id = owner.unwrap();
                    let app = model.games[0].app_id;
                    let card = Gap6PaintedCard { frame, focus: owner.unwrap(), app, index: 0, rect: ui.clip_rect() };
                    let footer = Gap6LibraryFooter::from_library(frame, &model, owner, Some(card), true).unwrap();
                    ui.data_mut(|d| d.insert_temp(key, footer));
                    assert_eq!(gap6_library_footer(ui, tab, owner).and_then(Gap6LibraryFooter::options),Some(app));
                    assert_eq!(gap6_library_footer(ui, tab, other),None);
                    assert_eq!(gap6_library_footer(ui, LibraryTab::Favorites, owner),None);
                } else {
                    assert_eq!(gap6_library_footer(ui, tab, owner),None);
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn w28_library_keyboard_footer_ordinary_tabs_use_real_filter_scope_and_card() {
        for tab in LibraryTab::ALL {
            let mut model = sample_model(tab);
            let frame = 3;
            let focus = Some(model.games[0].focus_id);
            let scoped = Gap6LibraryFooter::from_library(frame, &model, focus, None, true);
            let expected = matches!(tab, LibraryTab::AllGames | LibraryTab::Installed
                | LibraryTab::Favorites | LibraryTab::GreatOnDeck);
            assert_eq!(scoped.is_some(), expected);
            if let Some(footer) = scoped {
                assert!(footer.filter_sort, "F3/F4 survive empty or unfocused visible results");
                assert_eq!(footer.options(), None);
                // A read-only guest surface cannot advertise scoped X/Y writes.
                model.filter_scope = None;
                let unscoped = Gap6LibraryFooter::from_library(frame, &model, focus, None, true).unwrap();
                assert!(!unscoped.filter_sort);
                assert_eq!(unscoped.options(), None);
            }
        }
    }

    #[test]
    fn w28_library_keyboard_footer_withdraws_offscreen_or_covered_capsule() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let model = sample_model(LibraryTab::GreatOnDeck);
        let item = &model.games[0];
        let theme = Theme::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        for (clip_y, painter_y, focused, covered, expected) in [
            (100.0, 100.0, true, false, true),
            (158.0, 100.0, true, false, false), // pinned content cuts into the tile
            (100.0, 158.0, true, false, false), // parent painter clips an otherwise complete tile
            (400.0, 100.0, true, false, false), // lower edge or virtual registration alone is insufficient
            (640.0, 100.0, true, false, false), // registered for navigation, but offscreen
            (100.0, 100.0, false, false, false), // native window lost focus
            (100.0, 100.0, true, true, false), // Sort drawer owns this frame
            (100.0, 100.0, true, false, true), // the unobscured card can advertise again
        ] {
            bp.library_filter_drawer = covered.then(|| LibraryFilterDrawerState::sort_menu(1.0));
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { focused, screen_rect: Some(view), ..Default::default() }, |ui| {
                let clip = Rect::from_min_max(pos2(40.0, clip_y), pos2(1240.0, 660.0));
                ui.set_clip_rect(clip.intersect(Rect::from_min_max(pos2(0.0, painter_y), view.max)));
                bp.focus.current = Some(item.focus_id);
                bp.focus.begin(ui, None, false);
                let key = gap6_library_paint_key(ui);
                ui.data_mut(|d| d.remove::<CurrentGridMenuCard>(key));
                let metrics = compute_library_grid_metrics(view, 1.0);
                draw_capsule_grid(&mut bp, ui, 80.0, 140.0, 1120.0, clip,
                    &base_draw_input(view, &theme), &metrics, &model, 1.0);
                let proof = current_grid_menu_card(ui, &model, bp.focus.current);
                let footer = Gap6LibraryFooter::from_library(
                    ui.ctx().cumulative_frame_nr(), &model, bp.focus.current,
                    proof.filter(|p| p.complete).map(|p| p.card), true,
                );
                assert_eq!(footer.and_then(Gap6LibraryFooter::options), expected.then_some(item.app_id));
                assert!(current_grid_menu_card(ui, &model, Some(model.games[1].focus_id)).is_none());
            }));
        }
    }

    #[test]
    fn w28_library_keyboard_footer_cannot_follow_stale_focus_or_rebound_app() {
        let mut model = sample_model(LibraryTab::Favorites);
        let frame = 31;
        let focus = model.games[0].focus_id;
        let before = Some(focus);
        let other = Some(model.games[1].focus_id);
        let app = model.games[0].app_id;
        let card = Gap6PaintedCard { frame, focus, app, index: 0,
            rect: Rect::from_min_size(pos2(100.0, 120.0), vec2(160.0, 240.0)) };
        let project = |m: &LibraryModel, f, c, allow| Gap6LibraryFooter::from_library(frame, m, f, c, allow);
        let footer = project(&model, before, Some(card), true);
        assert_eq!(gap6_keyboard_game_options(footer, true, before, before), Some(LibraryAction::GameOptions(app)));
        assert_eq!(gap6_keyboard_game_options(footer, true, before, other), None);
        assert_eq!(gap6_keyboard_game_options(footer, false, before, before), None);
        assert_eq!(project(&model, before, Some(card), false), None);
        let moved = Gap6PaintedCard { rect: card.rect.translate(vec2(0.0, 1.0)), ..card };
        assert_ne!(footer.unwrap().interaction_id(true), project(&model, before, Some(moved), true).unwrap().interaction_id(true));
        assert_eq!(project(&model, before, Some(Gap6PaintedCard { frame: frame - 1, ..card }), true)
            .and_then(Gap6LibraryFooter::options), None);
        model.search_query = "committed query".into();
        model.games.remove(0); // old card was filtered out, although its logical focus is retained
        assert_eq!(project(&model, before, Some(card), true).and_then(Gap6LibraryFooter::options), None);
        model.games[0].focus_id = focus; // stable-looking identity is not authority for a changed app
        assert_ne!(model.games[0].app_id, app);
        assert_eq!(project(&model, before, Some(card), true).and_then(Gap6LibraryFooter::options), None);
        model.search_open = true;
        assert_eq!(project(&model, before, Some(card), true), None);
    }

    #[test]
    fn w28_library_keyboard_footer_switch_to_controller_cannot_leave_keycaps() {
        use super::super::super::ButtonHintMode;
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let model = sample_model(LibraryTab::Installed);
        let focus = Some(model.games[0].focus_id);
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let frame = ui.ctx().cumulative_frame_nr();
            let footer = Gap6LibraryFooter::from_library(frame, &model, focus, None, true);
            assert!(footer.is_some());
            bp.gap6_keyboard_edge();
            publish_gap6_library_footer(ui, bp.gap6_keyboard_hints(ButtonHintMode::Auto), footer);
            assert_eq!(gap6_library_footer(ui, model.active_tab, focus), footer);
            // Losing the live projection also retires a same-frame stamp even
            // while keyboard mode is still active.
            publish_gap6_library_footer(ui, bp.gap6_keyboard_hints(ButtonHintMode::Auto), None);
            assert_eq!(gap6_library_footer(ui, model.active_tab, focus), None);
            publish_gap6_library_footer(ui, bp.gap6_keyboard_hints(ButtonHintMode::Auto), footer);
            assert_eq!(gap6_library_footer(ui, model.active_tab, focus), footer);
            publish_gap6_library_footer(ui, bp.gap6_keyboard_hints(ButtonHintMode::Controller), footer);
            assert_eq!(gap6_library_footer(ui, model.active_tab, focus), None);
        }));
    }

    #[test]
    fn w198_library_f9_requires_current_visible_focus_after_grid_paint() {
        let model = sample_model(LibraryTab::AllGames);
        let card = &model.games[1];
        let ctx = egui::Context::default();
        let mut focus = Focus::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(80.0, 80.0));
            let clip = Rect::from_min_size(Pos2::ZERO, vec2(200.0, 200.0));
            focus.begin(ui, None, false);
            focus.current = Some(card.focus_id);
            assert_eq!(painted_options_card(&model, &focus, clip), None);
            focus.item(ui, card.focus_id, rect, clip, Place::Page);
            focus.current = Some(card.focus_id);
            assert_eq!(painted_options_card(&model, &focus, clip), Some(card.app_id));
            assert_eq!(painted_options_card(&model, &focus, clip.translate(vec2(300.0, 0.0))), None);
            focus.current = Some(LibraryTab::AllGames.id());
            assert_eq!(painted_options_card(&model, &focus, clip), None);
        });
        crate::test_textures::finish_frame(&ctx, &mut output);
    }

    #[test]
    fn w181_library_options_uses_only_the_focused_game_card() {
        let model = sample_model(LibraryTab::AllGames);
        let item = &model.games[1];
        assert_eq!(options_card(&model, Some(item.focus_id)), Some(item.app_id));
        assert_eq!(options_card(&model, None), None);
        assert_eq!(options_card(&model, Some(LibraryTab::AllGames.id())), None);
    }

    #[test]
    fn w08_library_real_play_only_and_owner_scoped_ready_draft() {
        use crate::builtin::library::MainAction;
        assert!(w08_ready_action(true, MainAction::Play));
        assert!(!w08_ready_action(false, MainAction::Play));
        for non_play in [MainAction::Preparing, MainAction::Queued, MainAction::Running,
                         MainAction::Update, MainAction::StorePage] {
            assert!(!w08_ready_action(true, non_play));
        }
        let view = W08View {
            owner: 42,
            frame: 0,
            tab: LibraryTab::AllGames,
            ready: false,
            shortcut_scope: ShortcutScope::All,
            shortcut_alphabetical: false,
            shortcut_opener: None,
        };
        let model = sample_model(LibraryTab::AllGames);
        let fresh = BatchFilterDraft::fresh(&model, Some(view));
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        drawer.stage_batch_filter(fresh.clone(), None, Some(true), false);
        assert_eq!(drawer.filter_selection(&fresh).ready, Some(true));

        // A different owner discards the transaction, not just its displayed
        // draft value. Restage before checking an independent tab change.
        let other_owner = BatchFilterDraft::fresh(&model, Some(W08View { owner: 43, ..view }));
        assert_eq!(drawer.filter_selection(&other_owner).ready, Some(false));
        assert!(drawer.batch_filter_draft.is_none());
        drawer.stage_batch_filter(fresh.clone(), None, Some(true), false);
        let installed = sample_model(LibraryTab::Installed);
        let other_tab = BatchFilterDraft::fresh(&installed, Some(W08View {
            tab: LibraryTab::Installed, ..view
        }));
        assert_eq!(drawer.filter_selection(&other_tab).ready, Some(false));
        assert!(drawer.batch_filter_draft.is_none());
        drawer.stage_batch_filter(fresh.clone(), None, Some(true), false);
        assert_eq!(drawer.filter_selection(&fresh).ready, Some(true));
        assert!(!view.ready);
        assert!(drawer.handle_press(Press::B, 1.0));
        assert!(drawer.batch_filter_draft.is_none());
        assert_eq!(drawer.filter_selection(&fresh).ready, Some(false));
    }

    #[test]
    fn w08_library_production_overlay_centers_f3_and_cancels_sort_without_write() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let drawer = Rect::from_min_max(screen.min, pos2(1920.0, 1008.0));
        let model = sample_model(LibraryTab::AllGames);
        let frame = |state: &mut LibraryFilterDrawerState| {
            let mut result = (None, false);
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                result = draw_library_overlay(state, ui, drawer, 1.8, 1.0, &model, true);
            }));
            result
        };
        let mut filters = LibraryFilterDrawerState::new(0.0);
        assert_eq!(frame(&mut filters), (None, false));
        assert!(filters.gap16.started, "production F3 must use the centered sheet");
        assert_eq!(filters.focus.current, Some(steamos_filter_id(model.steamos_filter)));

        let mut sort = LibraryFilterDrawerState::sort_menu(0.0);
        assert_eq!(frame(&mut sort), (None, false));
        sort.focus.current = Some(SORT_MENU_ENTRIES.last().unwrap().id());
        assert!(!sort.handle_press(Press::Move(Dir::Down), 1.1));
        assert!(!sort.handle_press(Press::A, 1.1));
        assert_eq!(frame(&mut sort), (None, false), "navigation cannot cancel");
        assert_eq!(sort.focus.current, Some(w08_sort_cancel_id()));
        sort.scroll.pos = sort.scroll.target;
        assert_eq!(frame(&mut sort), (None, false));
        assert_eq!(frame(&mut sort), (None, false), "a settled neutral frame cannot replay A");
        assert!(!sort.handle_press(Press::A, 1.2));
        assert_eq!(frame(&mut sort), (None, true));
        assert_eq!(model.sort_mode, LibrarySortMode::Title);
    }

    #[test]
    fn w08_library_nonsteam_scope_and_sort_preserve_host_card_keys() {
        let item = |index, id, name: &str, needs_import: bool| LibraryShortcutItem {
            owner: 7,
            index,
            focus_id: Id::new(id),
            name: name.into(), sort_name: name.into(),
            needs_import,
            import_source: needs_import.then(|| import_fixture_key(index, name)),
            has_custom_cover: false,
            cover_path: None,
            stop: None,
            history: None,
        };
        let baseline = vec![item(2, 12, "Zulu", false), item(9, 19, "alpha", true),
                            item(7, 17, "Beta", false)];
        let mut all = baseline.clone();
        w08_project_shortcuts(&mut all, ShortcutScope::All, true);
        assert_eq!(all.iter().map(|s| s.index).collect::<Vec<_>>(), [9, 7, 2]);
        assert!(all.iter().all(|s| s.owner == 7));
        let mut added = baseline.clone();
        w08_project_shortcuts(&mut added, ShortcutScope::Added, true);
        assert_eq!(added.iter().map(|s| s.focus_id).collect::<Vec<_>>(), [Id::new(17), Id::new(12)]);
        let mut discovered = baseline;
        w08_project_shortcuts(&mut discovered, ShortcutScope::Importable, false);
        assert_eq!(discovered.iter().map(|s| s.index).collect::<Vec<_>>(), [9]);
        assert_eq!(discovered[0].import_source, Some(import_fixture_key(9, "alpha")));
    }

    fn import_fixture_key(index: usize, name: &str) -> crate::bigpicture::shortcuts::ImportSourceKey {
        crate::bigpicture::shortcuts::discover_library_imports(vec![(local::shortcuts::Shortcut {
            app_id: 100 + index as u32, name: name.into(), exe: format!("/synthetic/{index}"),
            ..Default::default()
        }, true)]).remove(0).key
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w30_local_collection_member_action_never_falls_back_to_stale_numeric_route() {
        use client::collections::local::{Member,ShortcutSource};
        let mut model=sample_model(LibraryTab::Collections);
        let collection=CollectionKey::LocalGroup { owner:7,id:42 };
        model.drilled_collection=Some((collection.clone(),"fixture".into()));
        let route=Id::unique("fixture-shortcut");
        let fallback=LibraryAction::OpenShortcut {owner:7,key:route};
        assert!(collection_member_action(&model,route,fallback.clone()).is_none());
        let member=Member::Shortcut {owner:7,app_id:0x80000001,source:ShortcutSource::UserImport,entity:"fixture-one".into()};
        model.typed_members.insert(route,member.clone());
        assert_eq!(collection_member_action(&model,route,fallback.clone()),
            Some(LibraryAction::OpenCollectionMember {collection:collection.clone(),member:member.clone()}));
        model.typed_members.insert(route,Member::Shortcut {owner:7,app_id:0x80000001,source:ShortcutSource::UserImport,entity:"fixture-two".into()});
        assert_ne!(collection_member_action(&model,route,fallback),Some(LibraryAction::OpenCollectionMember {collection,member}));
    }

    #[test]
    fn w52_loading_local_collection_retains_only_exact_identity_order() {
        let mut model=sample_model(LibraryTab::Collections);
        let key=CollectionKey::LocalGroup {owner:7,id:42};
        let scope=LibraryGridFocusScope{parent:model.filter_scope.unwrap(),login:9};
        let id=Id::unique("old member");
        model.drilled_collection=Some((key.clone(),"old name".into()));
        model.loading_library=true;
        model.active_filter_count=1;
        let old=LibraryGridFocusObservation {scope:Some(scope),tab:LibraryTab::Collections,
            collection:Some(key.clone()),focused:Some((id,0.0)),geometry:None,anchor:None,
            revealing:None,opened_detail:false,manual_owner:None,empty:false};
        assert!(retain_loading_local_identity(&model,Some(scope),&old,Some(id)));
        assert!(EmptyClearSelection::from_model(&model).is_none(),"loading cannot dispatch stale clear");
        model.drilled_collection=Some((key.clone(),"renamed".into()));
        assert!(retain_loading_local_identity(&model,Some(scope),&old,Some(id)));
        assert!(!retain_loading_local_identity(&model,Some(LibraryGridFocusScope{login:10,..scope}),&old,Some(id)));
        assert!(!retain_loading_local_identity(&model,None,&old,Some(id)));
        model.offline_library_empty=true;
        assert!(!retain_loading_local_identity(&model,Some(scope),&old,Some(id)));
        model.offline_library_empty=false;
        model.drilled_collection=Some((CollectionKey::LocalGroup {owner:7,id:43},"renamed".into()));
        assert!(!retain_loading_local_identity(&model,Some(scope),&old,Some(id)));
    }

    #[test]
    fn w52_collection_filter_drawer_retires_on_exact_key_change_not_rename() {
        let mut model=sample_model(LibraryTab::Collections);
        let source=CollectionKey::LocalGroup {owner:7,id:42};
        let renamed=CollectionKey::LocalGroup {owner:7,id:42};
        let different=CollectionKey::LocalGroup {owner:7,id:43};
        let other_owner=CollectionKey::LocalGroup {owner:8,id:42};
        let ctx=egui::Context::default();
        model.drilled_collection=Some((source.clone(),"same name".into()));
        for target in [None,Some(different),Some(other_owner)] {
            let mut drawer=LibraryFilterDrawerState::new(0.0);
            drawer.bind_scope(model.filter_scope.unwrap());
            drawer.bind_collection_scope(Some(&source));
            assert!(drawer.collection_scope_matches(Some(&renamed)));
            let mut changed=model.clone();
            changed.drilled_collection=target.map(|key|(key,"same name".into()));
            let mut result=None;
            let screen=Rect::from_min_size(pos2(0.0,0.0),vec2(1000.0,600.0));
            let mut out=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                result=Some(draw_library_overlay(&mut drawer,ui,screen,1.0,1.0,&changed,true));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(result,Some((None,true)));
        }
        let mut root=LibraryFilterDrawerState::new(0.0);
        root.bind_collection_scope(None);
        assert!(!root.collection_scope_matches(Some(&source)));
    }

    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    #[test]
    fn w52_current_mixed_plan_only_accepts_visible_exact_identity_and_route() {
        use client::collections::local::{Member,ShortcutSource};
        use crate::bigpicture::collections::CollectionMemberRoute as Route;
        let mut model=sample_model(LibraryTab::Collections);
        let steam=Member::Steam(model.games[0].app_id);
        // The collection catalog publishes an opaque, lowercase 64-hex entity,
        // not a display name. Use a synthetic saved identity, never private storage.
        let member = |source, entity: &str| Member::Shortcut {
            owner: 7, app_id: 0x8000_0001, source, entity: entity.to_owned(),
        };
        let entity = "ab".repeat(32);
        let shortcut = member(ShortcutSource::UserImport, &entity);
        let sf=Id::unique("steam focus"); let nf=Id::unique("shortcut focus");
        let raw=model.shortcuts[0].focus_id;
        let steam_route=Route::Steam(model.games[0].app_id);
        let s=MixedCollectionCandidate {key:steam.clone(),source:MixedCollectionSource::Steam(0),focus:sf,
            return_route:None,sort_name:"same name".into(),rank:MixedCollectionRank::Title};
        let n=MixedCollectionCandidate {key:shortcut.clone(),source:MixedCollectionSource::Shortcut(0),focus:nf,
            return_route:Some(raw),sort_name:"same name".into(),rank:MixedCollectionRank::Title};
        model.typed_members.set_plan(vec![s.clone(),n.clone()]);
        let visible=|model:&LibraryModel,focus,member:&Member,owner,route|model.typed_members
            .contains_visible_member(focus,member,owner,route,&model.games,&model.shortcuts);
        assert!(visible(&model,sf,&steam,7,steam_route));
        assert!(visible(&model,nf,&shortcut,7,Route::Shortcut(raw)));
        assert!(!visible(&model,nf,&shortcut,8,Route::Shortcut(raw)));
        assert!(!visible(&model,nf,&member(ShortcutSource::Plugin, &entity),7,Route::Shortcut(raw)));
        assert!(!visible(&model,nf,&member(ShortcutSource::UserImport, &"cd".repeat(32)),7,Route::Shortcut(raw)));
        assert!(!visible(&model,nf,&shortcut,7,Route::Shortcut(sf)));
        model.shortcuts[0].needs_import = true;
        assert!(!visible(&model,nf,&shortcut,7,Route::Shortcut(raw)));
        model.shortcuts[0].needs_import = false;
        assert!(!visible(&model,sf,&steam,7,Route::Steam(0)));
        model.typed_members.set_plan(vec![n.clone()]); // hidden/filtered Steam game
        assert!(!visible(&model,sf,&steam,7,steam_route));
        assert!(visible(&model,nf,&shortcut,7,Route::Shortcut(raw)));
        let malformed = member(ShortcutSource::UserImport, "fixture-one");
        model.typed_members.set_plan(vec![MixedCollectionCandidate {key:malformed.clone(),..n.clone()}]);
        assert!(!visible(&model,nf,&malformed,7,Route::Shortcut(raw)));
        model.typed_members.set_plan(vec![MixedCollectionCandidate {focus:sf,..n}]);
        assert!(!visible(&model,sf,&steam,7,steam_route)); // same position, other identity
        model.typed_members.set_plan(vec![]);
        assert!(!visible(&model,nf,&shortcut,7,Route::Shortcut(raw)));
    }

    fn sample_model(active_tab: LibraryTab) -> LibraryModel {
        LibraryModel {
            filter_scope:Some(FilterScope{owner:7,visit:1,epoch:1}),
            ready_only:false, shortcut_view:ShortcutView::default(), shortcut_revision:1,
            import_scope: None,
            active_tab,
            counts: LibraryTabCounts {
                great_on_deck: 2,
                steamos_coverage:client::StoreOsCoverage::Complete,
                steamos_resume:None,
                all_games: 4,
                installed: 3,
                favorites: 1,
                remote_play: 1,
                collections: 2,
                non_steam: 1,
                soundtracks: 1,
            },
            sort_mode: LibrarySortMode::Title,
            explicit_search_sort: None,
            active_filter_count: 0,
            search_open: false,
            search_query: String::new(),
            deck_filter: DeckFilter::Any,
            steamos_filter: SteamOsFilter::All,
            controller_full_only: false,
            install_scope: InstallScope::All,
            selected_tag: None,
            gap16_facets: Default::default(), gap16_languages: vec![],
            available_tags: vec!["Action".into(), "RPG".into(), "Indie".into()],
            drilled_collection: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))] typed_members: Default::default(),
            games: sample_games(),
            collections: vec![
                LibraryCollectionCard {
                    key: CollectionKey::AccountStatic { owner: 7, id: "uc-rpg".into() },
                    name: "Steam RPGs".into(),
                    count: 12,
                    eligible_total: None,
                    read_only_steam: true,
                    collage_apps: vec![1091500, 1145360, 367520, 1245620],
                    typed_collage: Vec::new(),
                    typed_missing:0,
                },
                LibraryCollectionCard {
                    key: CollectionKey::LocalGroup { owner: 7, id: 42 },
                    name: "Handheld Picks".into(),
                    count: 5,
                    eligible_total: None,
                    read_only_steam: false,
                    collage_apps: vec![1145360, 367520],
                    typed_collage: Vec::new(),
                    typed_missing:0,
                },
            ],
            shortcuts: vec![LibraryShortcutItem {
                owner: 7,
                needs_import: false,
                import_source: None,
                index: 0,
                focus_id: Id::unique(("bp-shortcut", 0_usize)),
                name: "RetroArch".into(), sort_name: "RetroArch".into(),
                cover_path: Some("file:///tmp/retroarch.png".into()),
                has_custom_cover: true,
                stop: None,
                history: None,
            }],
            can_manage_local_collections: true,
            remote_play_notice: None,
            loading_library: false,
            offline_library_empty: false,
        }
    }

    #[test]
    fn w52_store_os_resume_view_does_not_manufacture_an_offer_from_incomplete_coverage(){
        let mut model=sample_model(LibraryTab::GreatOnDeck);
        model.counts.steamos_coverage=client::StoreOsCoverage::Incomplete;
        assert!(compatibility_view(&model));
        assert!(store_os_resume_action(&model).is_none());
        model.games.clear();
        assert!(store_os_resume_action(&model).is_none());
        model.active_tab=LibraryTab::AllGames;
        assert!(!compatibility_view(&model));
        model.steamos_filter=SteamOsFilter::Compatible;
        assert!(compatibility_view(&model));
        assert!(store_os_resume_action(&model).is_none());
        for tab in [LibraryTab::Collections,LibraryTab::NonSteam,LibraryTab::Soundtracks]{
            model.active_tab=tab;
            assert!(!compatibility_view(&model));
            assert!(store_os_resume_action(&model).is_none());
        }
    }

    #[test]
    fn w32_library_grid_plan_reuses_one_live_model_across_hot_frames() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let theme = Theme::default();
        let metrics = compute_library_grid_metrics(view, 1.0);
        let stride = metrics.card_h + metrics.row_gap;
        let mut model = sample_model(LibraryTab::AllGames);
        let sample = model.games[0].clone();
        model.games = (1..=12_000).map(|i| LibraryCapsuleItem {
            app_id: i, focus_id: Id::new(("w32-synthetic", i)), ..sample.clone()
        }).collect();
        let mut changed = model.clone();
        changed.games.swap(0, 11_999);
        changed.filter_scope = Some(FilterScope { owner: 8, visit: 2, epoch: 1 });
        let model = std::sync::Arc::new(model);
        let changed = std::sync::Arc::new(changed);
        let ctx = egui::Context::default();
        let mut anchor = None;
        for turn in 0..122 {
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
                let mut input = base_draw_input(view, &theme);
                let source = if turn < 120 { &model } else { &changed };
                input.model_source = Some(source);
                let s = if turn == 121 { 1.5 } else { 1.0 };
                let plan = library_grid_plan(ui, false, &input, &metrics, source, None, false, None, None, stride, s);
                if let Some(old) = anchor.as_ref() {
                    assert_eq!(std::sync::Arc::ptr_eq(old, &plan), turn < 120);
                }
                assert_eq!(plan.ids[0], source.games[0].focus_id);
                assert_eq!(plan.index_of(source.games[11_999].focus_id), Some(11_999));
                anchor = Some(plan);
            }));
        }
    }

    #[test]
    fn w32_library_grid_sparse_ranges_match_dense_navigation() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let metrics = compute_library_grid_metrics(view, 1.0);
        let cols = metrics.cols;
        let stride = metrics.card_h + metrics.row_gap;
        let date_h = recent_date_strip_height(metrics.card_w, metrics.row_gap);
        let mut model = sample_model(LibraryTab::Installed);
        let sample = model.games[0].clone();
        for n in [0_usize, 8, 9, 12_000] {
            model.games = (0..n).map(|i| LibraryCapsuleItem {
                app_id: i as AppId + 1, focus_id: Id::new(("w32-range", i)), ..sample.clone()
            }).collect();
            for shelf in [None, Some(gap15::shelf_grid(&metrics, 1.0, false))] {
                let plan = LibraryGridPlan::build(&model, cols, stride, shelf, false, None, None);
                let last = n.checked_sub(1);
                let focus_row = last.map(|i| i / cols);
                let jump = n.checked_sub(2);
                for top in [0.0, -2.25 * stride, -1000.0 * stride] {
                    let rows = plan.registration_ranges(top, view, metrics.card_h, date_h, stride, focus_row, jump);
                    let visit: Vec<_> = sparse_library_indices(rows).collect();
                    let qualifies = |i: usize| {
                        let row = i / cols;
                        let y = top + plan.rows[row].1;
                        let strip = if i % 2 == 0 { date_h } else { 0.0 };
                        let near = (y + metrics.card_h) + strip + stride > view.top()
                            && y - stride < view.bottom();
                        near || row == 0 || Some(i) == jump
                            || focus_row.is_some_and(|f| row.abs_diff(f) <= 1)
                    };
                    assert_eq!(visit.iter().copied().filter(|&i| qualifies(i)).collect::<Vec<_>>(),
                        (0..n).filter(|&i| qualifies(i)).collect::<Vec<_>>());
                    if n == 12_000 { assert!(visit.len() < 120, "visited {}", visit.len()); }
                }
            }
        }
    }

    #[test]
    fn w52_library_cover_work_is_viewport_bounded_when_paging_a_thousand_games() {
        let mut model=sample_model(LibraryTab::AllGames);
        let fixture=model.games[0].clone();
        model.games=(0..1000).map(|i| LibraryCapsuleItem {
            app_id:i as AppId+100_001, focus_id:Id::new(("synthetic-cover",i)),..fixture.clone()
        }).collect();
        let cols=6;
        let width=100.0;
        let height=160.0;
        let stride=190.0;
        let strip=20.0;
        let clip=Rect::from_min_size(Pos2::ZERO,vec2(660.0,550.0));
        let plan=LibraryGridPlan::build(&model,cols,stride,None,false,None,None);
        let mut warm=LibraryCoverWarm::default();
        let mut old_draws=0;
        let mut new_draws=0;
        let mut warm_work=0;
        // A long forward visit, then return to the same current source in
        // reverse; frame clock advances, all ids/geometry are synthetic.
        for (frame,page) in (0..20).chain((0..20).rev()).enumerate() {
            let top=-(page as f32*3.0)*stride-30.0;
            let rect=|i:usize|Rect::from_min_size(pos2((i%cols)as f32*110.0,top+(i/cols)as f32*stride),vec2(width,height));
            let near=sparse_library_indices(plan.registration_ranges(top,clip,height,strip,stride,None,None))
                .filter(|&i| {
                    let r=rect(i); r.bottom()+strip+stride>clip.top() && r.top()-stride<clip.bottom()
                }).collect::<Vec<_>>();
            old_draws+=near.len();
            let keep=near.iter().copied().filter(|&i|
                library_cover_paint_intersects(rect(i),clip,0.0,false,false,1.0,strip)).collect::<Vec<_>>();
            // No actually clipped cover or date-band image has been removed.
            assert!(near.iter().all(|&i| !recent_tile_target(rect(i),strip,true).intersect(clip).is_positive()
                || keep.contains(&i)));
            new_draws+=keep.len();
            let focus=Some((page as usize*3+1)*cols);
            let shift=if frame<20 {-3.0*stride}else{3.0*stride};
            let indices=library_warm_indices(&plan,top,clip,height,strip,stride,shift,focus);
            assert_eq!(indices.first().copied(),focus);
            assert!(indices.len()<=LIBRARY_WARM_CANDIDATES);
            assert_eq!(indices.iter().copied().collect::<std::collections::HashSet<_>>().len(),indices.len());
            warm.bind(Id::new("same-fixture-owner"),frame as u64,frame as f64*0.016);
            let mut count=0;
            for i in indices {
                if keep.contains(&i) || rect(i).intersect(clip).is_positive(){continue;}
                if warm.reserve(Id::new(model.games[i].app_id),frame as f64*0.016) {
                    count+=1;
                    warm.finish(Id::new(model.games[i].app_id),frame as f64*0.016,false);
                }
            }
            assert!(count<=LIBRARY_WARM_PER_FRAME);
            assert!(warm.recent.len()<=LIBRARY_WARM_RECENT);
            warm_work+=count;
        }
        assert!(new_draws<old_draws, "virtual draw work {old_draws} -> {new_draws}");
        assert!(new_draws+warm_work<old_draws, "total actual paint + speculative scheduling {old_draws} -> {}",
            new_draws+warm_work);
    }

    #[test]
    fn w52_library_cover_warm_dedup_reuses_group_app_but_ordinary_paint_is_independent() {
        let mut warm=LibraryCoverWarm::default();
        let scope=Id::new(("owner",7,9,"english"));
        let next_scope=Id::new(("owner",7,10,"english"));
        let app=123_001;
        let a=library_warm_bucket(app,vec2(280.0,420.0));
        let same=library_warm_bucket(app,vec2(281.0,421.0));
        assert_eq!(a,same,"same actual sized URI bucket");
        assert_ne!(a,library_warm_bucket(app+1,vec2(281.0,421.0)));
        assert_ne!(a,library_warm_bucket(app,vec2(900.0,1350.0)));
        warm.bind(scope,1,0.0);
        assert!(warm.reserve(a,0.0));
        warm.finish(a,0.0,false);
        // Another group or second UI pass cannot consume this work budget
        // again for the same game; visual lookup does not consult this book.
        warm.bind(scope,1,0.0);
        assert!(!warm.reserve(same,0.0));
        for i in 0..3 {assert!(warm.reserve(Id::new(("other",i)),0.0));}
        assert!(!warm.reserve(Id::new("fifth"),0.0));
        warm.bind(scope,2,0.02);
        assert!(!warm.reserve(same,0.02));
        warm.bind(next_scope,3,0.04);
        assert!(warm.reserve(a,0.04),"new login cannot borrow old scheduling proof");
        warm.finish(a,0.04,true);
        warm.bind(next_scope,4,0.10);
        assert!(!warm.reserve(a,0.10));
        warm.bind(next_scope,5,0.20);
        assert!(warm.reserve(a,0.20),"pending may retry only after cooldown");
        warm.bind(next_scope,7,0.23);
        assert!(warm.reserve(a,0.23),"skipped Library visit retires the old schedule");
        let clip=Rect::from_min_size(Pos2::ZERO,vec2(100.0,100.0));
        let visible=Rect::from_min_size(pos2(0.0,0.0),vec2(100.0,150.0));
        assert!(library_cover_paint_intersects(visible,clip,1.0,true,false,1.0,20.0));
        assert!(!library_cover_paint_intersects(visible.translate(vec2(0.0,-400.0)),clip,0.0,false,false,1.0,20.0));
        assert!(library_cover_paint_intersects(visible.translate(vec2(0.0,-160.0)),clip,0.0,false,false,1.0,20.0),
            "date-only edge remains visible");
    }

    #[test]
    fn w32_library_grid_shelf_clock_expiry_and_weak_identity_are_conservative() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let metrics = compute_library_grid_metrics(view, 1.0);
        let shelf = gap15::shelf_grid(&metrics, 1.0, false);
        let mut model = sample_model(LibraryTab::Installed);
        for item in &mut model.games { item.last_played_unix = None; }
        model.games[0].last_played_unix = Some(150);
        let model = std::sync::Arc::new(model);
        let stamp = LibraryGridStamp {
            metrics, view, scale: 1.0_f32.to_bits(), pixels: 1.0_f32.to_bits(), shelf: Some(shelf_geometry(shelf)),
            contrast: None, language: "en", calendar: Some((RecentCalendarDay { year: 2026, month: 12, day: 31 }, 0)),
            tz: None, host_zone: None,
        };
        let plan = LibraryGridPlan::build(&model, metrics.cols, metrics.card_h + metrics.row_gap, Some(shelf), true,
            stamp.calendar.map(|(day, _)| day), Some(100));
        assert_eq!(plan.future_at, Some(150));
        let cache = LibraryGridCache {
            source: std::sync::Arc::downgrade(&model), stamp, scope: None,
            tab: model.active_tab, collection: None, built_at: Some(100), plan: std::sync::Arc::new(plan),
        };
        assert!(cache.matches(&model, &cache.stamp, Some(149)));
        assert!(!cache.matches(&model, &cache.stamp, Some(150)));
        assert!(!cache.matches(&model, &cache.stamp, Some(99)));
        assert!(!cache.matches(&model, &cache.stamp, None));
        let replacement = std::sync::Arc::new(model.as_ref().clone());
        drop(model);
        assert!(cache.source.upgrade().is_none());
        assert!(!cache.matches(&replacement, &cache.stamp, Some(149)));
    }

    #[test]
    fn m25f_grid_reuses_exact_layout_across_async_metadata_not_other_sources() {
        use std::sync::Arc;

        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let metrics = compute_library_grid_metrics(view, 1.0);
        let theme = Theme::default();
        let state = w41_fixture_identity();
        let mut rows = sample_model(LibraryTab::AllGames);
        let seed = rows.games[0].clone();
        rows.games = (1..=1536).map(|app_id| LibraryCapsuleItem {
            app_id, focus_id: Id::new(("m25f-layout", app_id)),
            title: "Same title".into(), last_played_unix: None, ..seed.clone()
        }).collect();
        let original = Arc::new(rows);
        let draw = |source: &Arc<LibraryModel>, state: &client::state::State,
                    recent: bool, now: u64| {
            let mut result = None;
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(view),
                focused: true, ..Default::default() }, |ui| {
                let mut input = base_draw_input(view, &theme);
                input.model_source = Some(source);
                input.family_state = Some(state);
                let shelf = recent.then(|| gap15::shelf_grid(&metrics, 1.0, false));
                result = Some(library_grid_plan(ui, false, &input, &metrics, source, shelf,
                    recent, None, Some(now), metrics.card_h + metrics.row_gap, 1.0));
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
            result.unwrap()
        };

        let first = draw(&original, &state, false, 100);
        let mut refreshed = original.as_ref().clone();
        refreshed.games[512].full_controller = !refreshed.games[512].full_controller;
        refreshed.games[960].last_played_unix = Some(150); // irrelevant in a flat plan
        let refreshed = Arc::new(refreshed);
        let initial_id = refreshed.games[512].focus_id;
        drop(original); // production can already have dropped the old model Arc
        assert!(Arc::ptr_eq(&first, &draw(&refreshed, &state, false, 101)));
        let bound = ctx.data(|d| d.get_temp::<Arc<LibraryGridCache>>(
            Id::unique(("bp-library-grid-plan", egui::ViewportId::ROOT, false)))).unwrap();
        assert!(Arc::ptr_eq(&bound.source.upgrade().unwrap(), &refreshed));

        let mut changed = refreshed.as_ref().clone();
        changed.games.swap(512, 960);
        let ordered = Arc::new(changed);
        let reordered = draw(&ordered, &state, false, 102);
        assert!(!Arc::ptr_eq(&first, &reordered));
        assert_eq!(reordered.index_of(initial_id), Some(960));
        let mut later_login = w41_fixture_identity();
        later_login.apply(&client::Event::LaunchEpoch { owner: 7, epoch: 5 });
        let next_session = Arc::new(ordered.as_ref().clone());
        assert!(!Arc::ptr_eq(&reordered, &draw(&next_session, &later_login, false, 102)));

        let dated = draw(&ordered, &state, true, 100);
        let same_dates = Arc::new(ordered.as_ref().clone());
        assert!(Arc::ptr_eq(&dated, &draw(&same_dates, &state, true, 149)));
        assert!(!Arc::ptr_eq(&dated, &draw(&same_dates, &state, true, 150)));
        let mut amended = same_dates.as_ref().clone();
        amended.games[0].last_played_unix = Some(120);
        let amended = Arc::new(amended);
        let before = draw(&same_dates, &state, true, 149);
        assert!(!Arc::ptr_eq(&before, &draw(&amended, &state, true, 149)));
    }

    #[test]
    fn m25f_library_thousand_game_reorder_and_one_zero_keep_current_real_target() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let metrics = compute_library_grid_metrics(view, 1.0);
        let stride = metrics.card_h + metrics.row_gap;
        let state = w41_fixture_identity();
        let mut model = sample_model(LibraryTab::AllGames);
        let seed = model.games[0].clone();
        model.games = (1..=1500).map(|app_id| LibraryCapsuleItem {
            app_id, focus_id: Id::new(("m25f-deep", app_id)), title: "Duplicate title".into(),
            last_played_unix: None, acquired_unix: None, size_fact: Default::default(), ..seed.clone()
        }).collect();
        model.active_filter_count = 1;
        let mut bp = BigPicture::default();
        let at = model.games.len() - metrics.cols - 1;
        let card = model.games[at].clone();
        let surviving = model.games[at + 1].clone();
        let start = (at / metrics.cols) as f32 * stride;
        bp.focus.current = Some(card.focus_id);
        bp.scroller("page").pos = start;
        bp.scroller("page").target = start;
        let frame = |bp: &mut BigPicture, model: &LibraryModel, confirm| {
            w41_capsule_frame(&ctx, bp, view, 1.0, model, &state, false, confirm)
        };
        assert_eq!(frame(&mut bp, &model, false), None);

        // A new sort result changes the selected AppID's ordinal; equal names
        // and missing sort values cannot substitute the card at the old row.
        model.games.rotate_right(metrics.cols * 35);
        assert_eq!(frame(&mut bp, &model, true), None);
        assert_eq!(bp.focus.current, Some(card.focus_id));
        assert!(bp.scroller("page").target < start);

        // Filter width collapses while the scroll pose is still deep. Only
        // the one current row may own the fallback, never the old ordinal.
        model.games = vec![surviving.clone()];
        assert_eq!(frame(&mut bp, &model, true), None);
        assert_eq!(bp.focus.current, Some(surviving.focus_id));
        model.games.clear();
        assert_eq!(frame(&mut bp, &model, true), None);
        assert_eq!(bp.focus.current, Some(Id::unique("bp-steam-lib-empty-clear-filters")));
        bp.scroller("page").pos = 0.0;
        bp.scroller("page").target = 0.0;
        model.games.push(surviving.clone());
        assert_eq!(frame(&mut bp, &model, true), None);
        assert_eq!(bp.focus.current, Some(surviving.focus_id));
        assert_eq!(frame(&mut bp, &model, true), Some(LibraryAction::OpenGame(surviving.app_id)));
    }

    fn base_draw_input(view: Rect, theme: &Theme) -> LibraryDrawInput<'_> {
        LibraryDrawInput {
            view,
            top: view.top(),
            scale: 1.0,
            now: 2.0,
            wall_unix: None,
            model_source: None,
            root_collections: None,
            theme,
            create_program: None,
            hidden_root: None,
            shortcut_recent_options: false,
            x: false,
            y: false,
            lb: false,
            rb: false,
            lt: false,
            rt: false,
            stick_scroll: 0.0,
            glyph_family: GlyphFamily::Xbox,
            reduced_motion: true,
            gallery_contrast: None,
            standard_auto_grid: None,
            strip_unit: None,
            shelf: None,
            game_art: None,
            family_state: None,
            remote_active_count: None,
            caret_scope: None,
            motion: None,
        }
    }

    #[test]
    fn w33_library_inline_caret_remains_separate_from_clear_close_and_background() {
        let ctx = egui::Context::default();
        crate::bigpicture::steam_skin_switch::publish_active_skin(
            &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
        );
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let scope = osk::LauncherCaretScope {
            field: osk::LauncherCaretField::Library,
            owner: 7,
            login_epoch: 2,
            visit: 3,
        };
        let mut bp = BigPicture::default();
        let mut model = sample_model(LibraryTab::AllGames);
        model.search_open = true;
        model.search_query = "abcd".to_owned();
        bp.library_search_open = true;
        bp.library_query.clone_from(&model.search_query);
        bp.osk.sync_target(Id::unique("bp-osk-lib"), &model.search_query);
        assert_eq!(bp.osk.caret, 4);
        let raw = |now, events| egui::RawInput {
            screen_rect: Some(screen),
            time: Some(now),
            focused: true,
            events,
            ..Default::default()
        };
        // As in the launcher, the search body stays disabled while the live
        // overlay is a separate enabled owner. A single opening paint cannot
        // clear sync_target's retired-pointer fence: the real overlay must
        // also run once the opening animation finishes, with no old contact.
        let mut tick = |now, permit, events| {
            let mut action = None;
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(raw(now, events), |ui| {
                osk::set_launcher_caret_scope(ui.ctx(), if permit { Some(scope) } else { None }, screen, 1.0);
                ui.scope(|ui| {
                    ui.disable();
                    let mut input = base_draw_input(screen, &theme);
                    input.now = now;
                    input.caret_scope = Some(scope);
                    (_, action) = draw_inline_search_bar(&mut bp, ui, 30.0, 80.0, 480.0, screen,
                        &input, &model, 1.0);
                    assert!(!ui.is_enabled());
                });
                assert!(ui.is_enabled());
                assert!(osk::draw_overlay(&mut bp.osk, ui, &theme, 1.0, screen, now, "Done",
                    osk::OskInput::default()).is_empty());
            }));
            assert_eq!(action, None);
            assert_eq!(bp.library_query, "abcd");
            assert!(bp.library_search_open);
            bp.osk.caret
        };
        let y = 80.0 + paint::row_height(INLINE_SEARCH_HEIGHT_PX, 1.0) * 0.5;
        let click = |x, pressed| egui::Event::PointerButton {
            pos: pos2(x, y),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(tick(1.0, true, vec![]), 4); // real opening paint
        assert_eq!(tick(1.4, true, vec![]), 4); // full dock, retire old pointer fence
        assert_eq!(tick(1.42, true, vec![]), 4); // fresh presented text clip
        assert_eq!(tick(1.44, true, vec![click(74.5, true)]), 4);
        assert_eq!(tick(1.46, false, vec![click(74.5, false)]), 4);
        assert_eq!(tick(1.48, true, vec![]), 4);
        // Clear/close controls and the area beyond the bar are not the
        // permitted text clip, even while the genuine overlay is active.
        assert_eq!(tick(1.50, true, vec![click(380.0, true)]), 4);
        assert_eq!(tick(1.52, true, vec![click(380.0, false)]), 4);
        assert_eq!(tick(1.54, true, vec![click(470.0, true)]), 4);
        assert_eq!(tick(1.56, true, vec![click(470.0, false)]), 4);
        assert_eq!(tick(1.58, true, vec![click(600.0, true)]), 4);
        assert_eq!(tick(1.60, true, vec![click(600.0, false)]), 4);
        assert_eq!(tick(1.62, true, vec![click(74.5, true)]), 4);
        assert_eq!(tick(1.64, true, vec![click(74.5, false)]), 0);
    }

    fn shortcut_frame(ctx: &egui::Context, bp: &mut BigPicture, model: &LibraryModel,
        press: bool, events: Vec<egui::Event>) -> Option<LibraryAction> {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::default();
        let mut action = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), events, ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, press);
            let metrics = shortcut_grid_metrics(view, 1.0);
            action = draw_non_steam_grid(bp, ui, metrics.gutter, 0.0, view.width() - 2.0 * metrics.gutter,
                view, &base_draw_input(view, &theme), &metrics, model, 1.0).1;
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        action
    }

    #[test]
    fn w26_card_activation_150_percent_keeps_a_and_touch_scoped_one_shot() {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.5);
        ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
        let view = Rect::from_min_max(pos2(24.0, 108.0), pos2(900.0, 650.0));
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(960.0, 720.0));
        let painted = Rect::from_min_size(pos2(140.0, 180.0), vec2(120.0, 180.0) * 1.5);
        let clipped = painted.translate(vec2(0.0, -80.0));
        let id = Id::new("w26-synthetic-logical-capsule");
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::Installed);
        let mut bp = BigPicture::default();
        let frame = |bp: &mut BigPicture, model: &LibraryModel, source, rect, press, paging, events| {
            let mut accepted = false;
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, events, ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.current = Some(id);
                bp.focus.begin(ui, None, press);
                let mut input = base_draw_input(view, &theme);
                input.scale = 1.5;
                let mut gate = LibraryCardActivation::begin(bp, ui, &input, model, source, paging);
                let hit = bp.focus.item(ui, id, rect, view, Place::Page);
                accepted = gate.allow(bp, ui, id, rect, view, &hit);
                if accepted {
                    assert!(!gate.allow(bp, ui, id, rect, view, &hit), "one event cannot dispatch twice");
                }
                gate.finish(ui);
            }));
            accepted
        };
        let tap = |pressed| egui::Event::PointerButton {
            pos: painted.center(), button: egui::PointerButton::Primary,
            pressed, modifiers: egui::Modifiers::NONE,
        };
        {
            let sc = bp.scroller("page");
            sc.pos = 80.0;
            sc.target = 80.0;
        }
        assert!(!frame(&mut bp, &model, "library", clipped, true, false, vec![]));
        let revealed = bp.scroller("page").target;
        assert!(revealed < 80.0, "even a partially visible card must first reveal");
        bp.scroller("page").pos = revealed;
        assert!(!frame(&mut bp, &model, "library", painted, false, false, vec![]));
        assert!(frame(&mut bp, &model, "library", painted, true, false, vec![]));
        assert!(!frame(&mut bp, &model, "library", painted, true, true, vec![]));
        assert!(!frame(&mut bp, &model, "library", painted, false, false, vec![]));
        assert!(!frame(&mut bp, &model, "library", painted, false, false, vec![tap(true)]));
        model.filter_scope = Some(FilterScope { owner: 8, visit: 2, epoch: 2 });
        assert!(!frame(&mut bp, &model, "library", painted, false, false, vec![tap(false)]),
            "a release from the prior owner/visit cannot dispatch even the same ID and geometry");
        assert!(!frame(&mut bp, &model, "collections", painted, true, false, vec![]),
            "a different surface cannot spend the previous surface's paint stamp");
        assert!(!frame(&mut bp, &model, "collections", painted, false, false, vec![tap(true)]));
        assert!(frame(&mut bp, &model, "collections", painted, false, false, vec![tap(false)]));
        assert!(!frame(&mut bp, &model, "collections", painted, false, false, vec![]));
    }

    #[test]
    fn w52_empty_clear_requires_visible_same_filter_and_fresh_input() {
        use egui::{Event, Modifiers, PointerButton};
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let view = Rect::from_min_max(pos2(20.0, 40.0), pos2(1260.0, 860.0));
        let id = Id::unique("bp-steam-lib-empty-clear-filters");
        for s in [1.0, 1.25, 1.5] {
            for tab in [LibraryTab::AllGames, LibraryTab::Collections, LibraryTab::NonSteam] {
                let ctx = egui::Context::default();
                let mut bp = BigPicture::default();
                let mut model = sample_model(tab);
                model.games.clear(); model.collections.clear(); model.shortcuts.clear();
                model.can_manage_local_collections = false;
                model.active_filter_count = if tab == LibraryTab::NonSteam { 1 } else { 2 };
                model.ready_only = true;
                model.selected_tag = Some("Synthetic A".into());
                model.shortcut_view = ShortcutView { scope: ShortcutScope::Added, sort: ShortcutSort::Recent };
                if tab == LibraryTab::Collections {
                    model.drilled_collection = Some((CollectionKey::AccountStatic {
                        owner: 7, id: "synthetic".into(),
                    }, "Synthetic collection".into()));
                }
                let frame = |bp: &mut BigPicture, model: &LibraryModel, top: f32,
                             press: bool, events: Vec<Event>| {
                    let mut action = None;
                    crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, events,
                        ..Default::default() }, |ui| {
                        ui.set_clip_rect(view);
                        bp.focus.current = Some(id);
                        bp.focus.begin(ui, None, press);
                        let mut input = base_draw_input(view, &theme);
                        input.scale = s;
                        let mut gate = LibraryCardActivation::begin(bp, ui, &input, model, "fixture-empty", false);
                        action = draw_empty_state(bp, ui, view.left(), top, view.width(), view,
                            model, s, &mut gate).1;
                        gate.finish(ui);
                    }));
                    action
                };
                // Hidden and first visible A only reveal/settle, no dispatch.
                assert_eq!(frame(&mut bp, &model, -600.0, true, vec![]), None);
                bp.scroller("page").pos = 0.0;
                bp.scroller("page").target = 0.0;
                assert_eq!(frame(&mut bp, &model, view.top(), true, vec![]), None);
                assert_eq!(frame(&mut bp, &model, view.top(), true, vec![]), Some(LibraryAction::ClearFilters));
                let pos = bp.focus.focused().expect("actual clear button").0.center();
                let button = |pressed| Event::PointerButton { pos, button: PointerButton::Primary,
                    pressed, modifiers: Modifiers::NONE };
                assert_eq!(frame(&mut bp, &model, view.top(), false,
                    vec![Event::PointerMoved(pos), button(true)]), None);
                // Same physical row and same count, different actual filter.
                if tab == LibraryTab::NonSteam {
                    model.shortcut_view.scope = ShortcutScope::Importable;
                    model.shortcut_revision += 1;
                } else {
                    model.selected_tag = Some("Synthetic B".into());
                }
                assert_eq!(frame(&mut bp, &model, view.top(), false, vec![button(false)]), None);
                assert_eq!(frame(&mut bp, &model, view.top(), false, vec![button(true)]), None);
                assert_eq!(frame(&mut bp, &model, view.top(), false, vec![button(false)]),
                    Some(LibraryAction::ClearFilters));

                model.filter_scope = None;
                assert_eq!(frame(&mut bp, &model, view.top(), true, vec![]), None);
                assert!(!bp.focus.exists(id), "no unscoped Clear action");
            }
        }
    }

    #[test]
    fn w52_nonsteam_empty_button_owns_input_over_fallback_shortcuts() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 860.0));
        let mut bp = BigPicture::default();
        let mut model = sample_model(LibraryTab::NonSteam);
        model.shortcuts.clear();
        model.active_filter_count = 1;
        model.shortcut_view = ShortcutView { scope: ShortcutScope::Added, sort: ShortcutSort::Recent };
        let clear = Id::unique("bp-steam-lib-empty-clear-filters");
        let frame = |bp: &mut BigPicture, x, y, press| {
            let mut action = None;
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.focus.current = Some(clear);
                bp.focus.begin(ui, None, press);
                let mut input = base_draw_input(view, &theme);
                input.x = x; input.y = y;
                action = draw_inner(bp, ui, input, &model).1;
            }));
            action
        };
        assert_eq!(frame(&mut bp, false, false, false), None);
        assert_eq!(frame(&mut bp, true, false, true), Some(LibraryAction::ClearFilters));
        assert_eq!(frame(&mut bp, false, true, true), Some(LibraryAction::ClearFilters));
        assert_eq!(frame(&mut bp, true, false, false), Some(LibraryAction::ToggleFilterDrawer));
        assert_eq!(frame(&mut bp, false, true, false), Some(LibraryAction::OpenSort));
        assert_eq!(choose_library_options(LibraryTab::NonSteam, Some(LibraryAction::ClearFilters),
            Some(LibraryAction::LibraryOptions)), Some(LibraryAction::ClearFilters));
        assert_eq!(choose_library_options(LibraryTab::NonSteam, None, Some(LibraryAction::LibraryOptions)),
            Some(LibraryAction::LibraryOptions));
    }

    #[test]
    fn w53_nonsteam_final_focus_paints_each_cover_and_keeps_footer_owner() {
        use egui::{Event, Modifiers, PointerButton};
        for (scale, lang, reduced, clipped) in [
            (1.0, i18n::Lang::English, true, false),
            (1.25, i18n::Lang::SimplifiedChinese, false, false),
            (1.5, i18n::Lang::SimplifiedChinese, true, true),
        ] {
            crate::builtin::with_language(lang, || {
                let ctx = egui::Context::default();
                crate::bigpicture::steam_skin_switch::publish_active_skin(
                    &ctx, crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                paint::set_reduced_motion_ctx(&ctx, reduced);
                ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(1100.0, 740.0));
                let body = Rect::from_min_max(pos2(0.0, 65.0), pos2(1100.0, 694.0));
                let m = LibraryGridMetrics { gutter: 20.0 * scale, cols: 3, gap: 32.0 * scale,
                    row_gap: 20.0 * scale, card_w: 145.0 * scale, card_h: 217.5 * scale };
                let left = m.gutter;
                let card_y = body.top() + if clipped { -20.0 * scale } else { 72.0 * scale };
                let top = card_y - paint::row_height(44.0, scale) - 16.0 * scale;
                let theme = Theme::default();
                let mut model = dense_shortcut_fixture(3, ShortcutSort::Library);
                let urls = ["file:///aurora-local-art/m33i-a.png", "file:///aurora-local-art/m33i-b.png",
                    "file:///aurora-local-art/m33i-c.png"];
                for (i, row) in model.shortcuts.iter_mut().enumerate() {
                    row.name = format!("Synthetic long shortcut title 非 Steam fixture #{}", i);
                    row.cover_path = Some(urls[i].into());
                    row.has_custom_cover = true;
                }
                model.shortcuts[2].stop = Some(ShortcutStop::Ready { owner: 7, launch_id: 42 });
                let card = |i: usize| Rect::from_min_size(pos2(left + i as f32 * (m.card_w + m.gap), card_y),
                    vec2(m.card_w, m.card_h));
                let sources = [Color32::from_rgb(180, 21, 45), Color32::from_rgb(31, 155, 67),
                    Color32::from_rgb(38, 75, 190)];
                let handles: Vec<_> = sources.iter().enumerate().map(|(i, &color)| ctx.load_texture(
                    format!("synthetic m33i cover {i}"), egui::ColorImage::filled([2, 3], color),
                    egui::TextureOptions::NEAREST)).collect();
                let ids: Vec<_> = handles.iter().map(|h| h.id()).collect();
                let textures = urls.iter().zip(&handles).map(|(&uri, handle)|
                    (uri.to_owned(), (FixtureArt::Ready, egui::load::SizedTexture::from_handle(handle)))).collect();
                ctx.add_texture_loader(std::sync::Arc::new(LibraryFixtureCovers {
                    textures, waiting_ready: Default::default(),
                }));
                let mut textures = crate::test_textures::FrameTextures::default();
                let mut bp = BigPicture::default();
                bp.focus.current = Some(model.shortcuts[0].focus_id);
                let mut time = 1.0;
                let mut frame = |bp: &mut BigPicture, events: Vec<Event>, expected_focus: Id,
                    order: [usize; 3]| {
                    time += 0.25;
                    let mut action = None;
                    let mut bounds = None;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true,
                        time: Some(time), events, ..Default::default() }, |ui| {
                        ui.set_clip_rect(body);
                        bp.focus.begin(ui, None, false);
                        let mut input = base_draw_input(body, &theme);
                        input.scale = scale;
                        input.now = time;
                        input.reduced_motion = reduced;
                        action = draw_non_steam_grid(bp, ui, left, top, body.width() - 2.0 * left,
                            body, &input, &m, &model, scale).1;
                        bounds = bp.focus.focused().map(|(rect, _)| rect);
                        // Passing the screen rather than the body here checks
                        // that the cover itself owns the scroll-clip witness.
                        bp.focus.paint_ring(ui, &theme, scale, SpMetrics::RADIUS_SM * scale, screen);
                    });
                    textures.with_frame(&mut out, |frame, output| {
                        let shapes = flatten_clipped_shapes(&output.shapes);
                        let painted: Vec<_> = shapes.iter().filter_map(|shape| {
                            let id = shape.texture_id();
                            ids.iter().position(|&cover| cover == id)
                                .map(|i| (i, shape.visual_bounding_rect()))
                        }).collect();
                        assert_eq!(painted.iter().map(|(i, _)| *i).collect::<Vec<_>>(), order,
                            "every old/new/resting cover is painted exactly once, in final Z order");
                        for (i, rect) in painted {
                            assert!(rect.contains(card(i).center()), "cover crossed into another card");
                            let seen = frame.image(ids[i]).expect("painted cover must be resident");
                            assert_eq!(seen.size, [2, 3]);
                            assert!(seen.pixels.iter().all(|&pixel| pixel == sources[i]));
                        }
                        let mesh_output = ctx.tessellate(output.shapes.clone(), output.pixels_per_point);
                        for (i, &id) in ids.iter().enumerate() {
                            assert!(mesh_output.iter()
                                .any(|primitive| matches!(&primitive.primitive, egui::epaint::Primitive::Mesh(mesh)
                                    if mesh.texture_id == id && !mesh.indices.is_empty()
                                        && mesh.vertices.iter().all(|v| card(i).expand(12.0 * scale).contains(v.pos)))),
                                "real tessellation must retain each cover");
                        }
                        let rings: Vec<_> = output.shapes.iter().filter_map(|shape| match &shape.shape {
                            Shape::Rect(r) if r.stroke_kind == egui::StrokeKind::Outside
                                && (r.stroke.color == SpPalette::FOCUS_BG || r.stroke.color == SpPalette::BLUE_8)
                                => Some((shape.clip_rect, r.rect)),
                            _ => None,
                        }).collect();
                        let focused_cover = model.shortcuts.iter().position(|row| row.focus_id == expected_focus);
                        if let Some(i) = focused_cover {
                            // A Stop click can still paint the button's own border
                            // on its dispatch frame; there must be exactly one
                            // global cover ring, with the body's actual clip.
                            let cover_rings: Vec<_> = rings.iter().filter(|(_, rect)|
                                (rect.height() - m.card_h).abs() < 20.0 * scale).collect();
                            assert_eq!(cover_rings.len(), 1, "only one presented cover focus ring");
                            assert_eq!(cover_rings[0].0, body);
                            if reduced {
                                assert!(cover_rings[0].1.center().distance(card(i).center()) < 0.1);
                            }
                        } else {
                            let bounds = bounds.expect("registered final footer focus");
                            assert!(rings.iter().any(|(_, r)| r.center().distance(bounds.center()) < 0.1),
                                "footer must retain its own native button highlight");
                            assert!(rings.iter().all(|(_, r)| (0..3).all(|i|
                                r.center().distance(card(i).center()) > 4.0)),
                                "footer must not borrow a stale cover ring");
                        }
                    });
                    assert_eq!(bp.focus.current, Some(expected_focus));
                    action
                };
                let keys = model.shortcuts.iter().map(|row| row.focus_id).collect::<Vec<_>>();
                assert_eq!(frame(&mut bp, vec![Event::PointerMoved(card(0).center())], keys[0], [1, 2, 0]), None);
                assert_eq!(frame(&mut bp, vec![Event::PointerMoved(card(1).center())], keys[1], [0, 2, 1]), None);
                // Later footer registration displaces that same card's focused
                // bit. It must leave BOTH covers drawn with their own pixels.
                let label_y = card(1).bottom() + 8.0 * scale;
                let btn_y = label_y + 42.0 * scale; // 22 label offset + 20 owner history band
                let btn_h = paint::row_height(44.0, scale).min(44.0 * scale);
                let clear_w = (m.card_w * 0.36).max(52.0 * scale);
                let cover_w = (m.card_w - clear_w - 6.0 * scale).max(48.0 * scale);
                let footer_cases = [
                    (shortcut_cover_id(&model.shortcuts[1]),
                        pos2(card(1).left() + cover_w * 0.5, btn_y + btn_h * 0.5),
                        LibraryAction::SetShortcutCover { owner: 7, key: keys[1] }),
                    (shortcut_clear_cover_id(&model.shortcuts[1]),
                        pos2(card(1).left() + cover_w + 6.0 * scale + clear_w * 0.5, btn_y + btn_h * 0.5),
                        LibraryAction::ClearShortcutCover { owner: 7, key: keys[1] }),
                    (shortcut_stop_id(&model.shortcuts[2], 7, 42),
                        pos2(card(2).center().x, btn_y + btn_h * 0.5),
                        LibraryAction::StopShortcut { owner: 7, key: keys[2], launch_id: 42 }),
                ];
                for (id, point, expected) in footer_cases {
                    assert_eq!(frame(&mut bp, vec![Event::PointerMoved(point)], id, [0, 1, 2]), None);
                    let pointer = |pressed| Event::PointerButton { pos: point, button: PointerButton::Primary,
                        pressed, modifiers: Modifiers::NONE };
                    let touch = |phase| Event::Touch {
                        device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos: point, force: None,
                    };
                    let (down, up) = if clipped {
                        (vec![Event::PointerMoved(point), touch(egui::TouchPhase::Start), pointer(true)],
                            vec![touch(egui::TouchPhase::End), pointer(false)])
                    } else { (vec![pointer(true)], vec![pointer(false)]) };
                    assert_eq!(frame(&mut bp, down, id, [0, 1, 2]), None);
                    let final_id = if matches!(&expected, LibraryAction::StopShortcut { .. }) { keys[2] } else { id };
                    let action = frame(&mut bp, up, final_id, [0, 1, 2]);
                    assert_eq!(action, Some(expected));
                }
            });
        }
    }

    #[test]
    fn w26_nonsteam_offscreen_open_and_cover_actions_require_a_fresh_a() {
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1920.0, 1080.0));
        let screen = Rect::from_min_max(Pos2::ZERO, view.max);
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::NonSteam);
        let key = model.shortcuts[0].focus_id;
        model.shortcuts[0].cover_path = None;
        let scale = 1.5;
        for (id, expected) in [
            (key, LibraryAction::OpenShortcut { owner: 7, key }),
            (Id::unique(("bp-steam-lib-shortcut-cover", 7_u64, key)),
                LibraryAction::SetShortcutCover { owner: 7, key }),
            (Id::unique(("bp-steam-lib-shortcut-clear", 7_u64, key)),
                LibraryAction::ClearShortcutCover { owner: 7, key }),
        ] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(scale);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(id);
            let frame = |bp: &mut BigPicture, offset, press| {
                let mut action = None;
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, press);
                    let metrics = shortcut_grid_metrics(view, scale);
                    let input = base_draw_input(view, &theme);
                    action = draw_non_steam_grid(bp, ui, metrics.gutter, view.top() - offset,
                        view.width() - 2.0 * metrics.gutter, view, &input, &metrics, &model, scale).1;
                }));
                action
            };
            let offset = 2500.0;
            bp.scroller("page").pos = offset;
            bp.scroller("page").target = offset;
            assert_eq!(frame(&mut bp, offset, false), None);
            assert_eq!(frame(&mut bp, offset, true), None);
            assert_eq!(bp.focus.current, Some(id));
            let reveal = bp.scroller("page").target;
            assert!(reveal < offset, "the virtual footer action keeps a reveal target");
            bp.scroller("page").pos = reveal;
            assert_eq!(frame(&mut bp, reveal, false), None);
            assert!(view.contains_rect(bp.focus.focused().unwrap().0));
            assert_eq!(frame(&mut bp, reveal, true), Some(expected));
            assert_eq!(frame(&mut bp, reveal, false), None);
        }
    }

    #[test]
    fn w26_both_collection_painters_reveal_before_fresh_confirm() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = screen.shrink2(vec2(0.0, 32.0));
        let theme = Theme::default();
        let model = sample_model(LibraryTab::Collections);
        let key = model.collections[0].key.clone();
        for strip in [None, Some(1.0)] {
            let ctx = egui::Context::default();
            ctx.set_pixels_per_point(1.5);
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
            let mut bp = BigPicture::default();
            bp.focus.current = Some(collection_card_id(&key));
            let frame = |bp: &mut BigPicture, offset, press| {
                let mut action = None;
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                    ui.set_clip_rect(view);
                    bp.focus.begin(ui, None, press);
                    let mut input = base_draw_input(view, &theme);
                    input.top = view.top() - offset;
                    input.scale = 1.5;
                    input.strip_unit = strip;
                    action = draw_inner(bp, ui, input, &model).1;
                }));
                action
            };
            let offset = 1600.0;
            bp.scroller("page").pos = offset;
            bp.scroller("page").target = offset;
            assert_eq!(frame(&mut bp, offset, false), None);
            assert_eq!(frame(&mut bp, offset, true), None);
            assert_eq!(bp.focus.current, Some(collection_card_id(&key)));
            assert!(bp.scroller("page").target < offset);
            bp.scroller("page").pos = 0.0;
            bp.scroller("page").target = 0.0;
            assert_eq!(frame(&mut bp, 0.0, false), None);
            assert_eq!(frame(&mut bp, 0.0, true), Some(LibraryAction::OpenCollection(key.clone(), model.collections[0].name.clone())));
            assert_eq!(frame(&mut bp, 0.0, false), None);
        }
    }

    #[test]
    fn w20_shortcut_import_painted_toolbar_and_card_carry_distinct_origins() {
        use crate::bigpicture::shortcuts::{ImportOrigin, LibraryImportScope, LibraryImportTicket,
            discover_library_imports, steam_import_id};
        use local::shortcuts::Shortcut;
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut model = sample_model(LibraryTab::NonSteam);
        let scope = LibraryImportScope {
            parent: FilterScope { owner: 7, visit: 21, epoch: 3 },
            login: 4,
            viewport: egui::ViewportId::ROOT,
        };
        model.filter_scope = Some(scope.parent);
        model.import_scope = Some(scope);
        model.shortcut_revision = 28;
        let row = discover_library_imports(vec![(Shortcut {
            app_id: 63, name: "Synthetic".into(), exe: "/synthetic/scope".into(), ..Default::default()
        }, true)]).remove(0);
        let expected_card = ImportOrigin::Card(row.key);
        let opener = expected_card.opener(scope.parent.owner);
        model.shortcuts[0].needs_import = true;
        model.shortcuts[0].import_source = Some(row.key);
        model.shortcuts[0].focus_id = opener;
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, false, vec![]), None);
        for (focus, source) in [(opener, expected_card), (steam_import_id(), ImportOrigin::Toolbar)] {
            bp.focus.current = Some(focus);
            assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]),
                Some(LibraryAction::OpenImportShortcuts(LibraryImportTicket {
                    scope, revision: model.shortcut_revision, source,
                })));
        }
        model.filter_scope.as_mut().unwrap().visit += 1;
        bp.focus.current = Some(steam_import_id());
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, false, vec![]), None);
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), None,
            "a settled toolbar cannot issue a ticket for the stale parent");

        let next_scope = LibraryImportScope { parent: model.filter_scope.unwrap(), ..scope };
        model.import_scope = Some(next_scope);
        bp.focus.current = Some(steam_import_id());
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), None,
            "the first frame of a new scope cannot spend the old visibility stamp");
        bp.focus.current = Some(steam_import_id());
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]),
            Some(LibraryAction::OpenImportShortcuts(LibraryImportTicket {
                scope: next_scope, revision: model.shortcut_revision, source: ImportOrigin::Toolbar,
            })));

        model.import_scope = None;
        bp.focus.current = Some(opener);
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, false, vec![]), None);
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), None,
            "a settled discovery card without import authority cannot launch or open an import");
    }

    #[test]
    fn w53_nonsteam_toolbar_ticket_controls_focus_and_pointer() {
        use crate::bigpicture::shortcuts::{ImportOrigin, LibraryImportScope, LibraryImportTicket,
            add_program_id, steam_import_id};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut model = sample_model(LibraryTab::NonSteam);
        let parent = model.filter_scope.unwrap();
        let scope = LibraryImportScope { parent, login: 4, viewport: egui::ViewportId::ROOT };
        let id = steam_import_id();
        let add = add_program_id();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::default();
        let frame = |bp: &mut BigPicture, model: &LibraryModel, press, events| {
            let mut result = None;
            let mut hit = None;
            let create = std::cell::Cell::new(false);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, events, ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, press);
                let metrics = shortcut_grid_metrics(view, 1.0);
                let mut input = base_draw_input(view, &theme);
                input.create_program = Some(&create);
                result = draw_non_steam_grid(bp, ui, metrics.gutter, 0.0, view.width() - 2.0 * metrics.gutter,
                    view, &input, &metrics, model, 1.0).1;
                hit = ui.ctx().read_response(id).map(|r| (r.interact_rect.center(), r.clicked(), r.sense.senses_click()));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (result, hit.expect("visible toolbar control"), create.get())
        };

        bp.focus.current = Some(id);
        let (action, (point, clicked, actionable), _) = frame(&mut bp, &model, true, vec![]);
        assert!(action.is_none() && !clicked && !actionable && !bp.focus.exists(id));
        assert!(bp.focus.exists(add));
        let button = |pressed| egui::Event::PointerButton {
            pos: point, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        frame(&mut bp, &model, false, vec![egui::Event::PointerMoved(point), button(true)]);
        let (action, (_, clicked, actionable), _) = frame(&mut bp, &model, false, vec![button(false)]);
        assert!(action.is_none() && !clicked && !actionable && !bp.focus.exists(id));

        model.import_scope = Some(scope);
        bp.focus.current = Some(id);
        let (action, (_, _, actionable), _) = frame(&mut bp, &model, true, vec![]);
        assert!(action.is_none() && actionable, "new ticket first paints");
        assert!(bp.focus.exists(id));
        let expected = Some(LibraryAction::OpenImportShortcuts(LibraryImportTicket {
            scope, revision: model.shortcut_revision, source: ImportOrigin::Toolbar,
        }));
        assert_eq!(frame(&mut bp, &model, true, vec![]).0, expected);
        frame(&mut bp, &model, false, vec![egui::Event::PointerMoved(point), button(true)]);
        assert_eq!(frame(&mut bp, &model, false, vec![button(false)]).0, expected);

        frame(&mut bp, &model, false, vec![button(true)]);
        model.filter_scope.as_mut().unwrap().visit += 1;
        assert!(frame(&mut bp, &model, false, vec![button(false)]).0.is_none(),
            "retiring a parent cancels the held mouse gesture");
        assert!(!bp.focus.exists(id));
        assert!(frame(&mut bp, &model, true, vec![]).0.is_none());

        model.import_scope = None;
        bp.focus.current = Some(add);
        assert!(!frame(&mut bp, &model, false, vec![]).2);
        assert!(frame(&mut bp, &model, true, vec![]).2, "Add is independently available");
    }

    #[test]
    fn w53_nonsteam_options_direction_chords_never_confirm() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(480.0, 365.0));
        for row_kind in 0..3 {
            let mut model = sample_model(LibraryTab::NonSteam);
            let key = model.shortcuts[0].focus_id;
            let scope = model.filter_scope.unwrap();
            let (opener, row, expected) = match row_kind {
                0 => {
                    model.shortcuts[0].stop = Some(ShortcutStop::Ready { owner: scope.owner, launch_id: 42 });
                    (Some(key), ShortcutOptionsRow::Stop { owner: scope.owner, key, launch_id: 42 },
                        LibraryAction::StopShortcut { owner: scope.owner, key, launch_id: 42 })
                }
                1 => {
                    model.shortcuts[0].has_custom_cover = true;
                    (Some(key), ShortcutOptionsRow::ClearCover { owner: scope.owner, key },
                        LibraryAction::ClearShortcutCover { owner: scope.owner, key })
                }
                _ => (None, ShortcutOptionsRow::Search, LibraryAction::OpenSearch),
            };
            let frame = |drawer: &mut LibraryFilterDrawerState, dir, confirm| {
                if let Some(dir) = dir { assert!(!drawer.handle_press(Press::Move(dir), 1.0)); }
                if confirm { assert!(!drawer.handle_press(Press::A, 1.0)); }
                let mut result = (None, false);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                    w08_store_view(ui, W08View {
                        owner: scope.owner, frame: ui.ctx().cumulative_frame_nr(), tab: LibraryTab::NonSteam,
                        ready: false, shortcut_scope: model.shortcut_view.scope,
                        shortcut_alphabetical: false, shortcut_opener: opener,
                    });
                    result = draw_library_overlay(drawer, ui, screen, 1.5, 0.0, &model, true);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                result
            };
            let mut drawer = LibraryFilterDrawerState::options_menu(0.0);
            assert_eq!(frame(&mut drawer, None, false), (None, false));
            if row_kind == 1 {
                assert_eq!(frame(&mut drawer, Some(Dir::Down), true), (None, false));
                assert_eq!(drawer.focus.current, Some(row.id()), "vertical chord only navigates");
            }
            assert_eq!(drawer.focus.current, Some(row.id()));
            for dir in [Dir::Left, Dir::Right] {
                assert_eq!(frame(&mut drawer, Some(dir), true), (None, false));
                assert_eq!(drawer.focus.current, Some(row.id()));
            }
            assert_eq!(frame(&mut drawer, None, false), (None, false), "no deferred confirmation");
            assert!(drawer.handle_press(Press::B, 1.0), "back closes without an action");

            let mut reopened = LibraryFilterDrawerState::options_menu(0.0);
            assert_eq!(frame(&mut reopened, None, false), (None, false));
            if row_kind == 1 {
                assert_eq!(frame(&mut reopened, Some(Dir::Down), false), (None, false));
            }
            assert_eq!(frame(&mut reopened, None, true), (Some(LibraryAction::ScopedFilter {
                scope, collection: None, change: Box::new(expected),
            }), true), "confirm emits only the synthetic scoped action, never executes it");
        }
    }

    #[test]
    fn w20_options_import_uses_observed_toolbar_ticket_or_stays_open() {
        use crate::bigpicture::shortcuts::{ImportOrigin, LibraryImportScope, LibraryImportTicket};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let mut model = sample_model(LibraryTab::NonSteam);
        let parent = model.filter_scope.unwrap();
        let scope = LibraryImportScope { parent, login: 4, viewport: egui::ViewportId::ROOT };
        model.import_scope = Some(scope);
        let import_row = ShortcutOptionsRow::Import.id();
        let render = |drawer: &mut LibraryFilterDrawerState, model: &LibraryModel| {
            let mut out = (None, false);
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                out = draw_library_overlay(drawer, ui, screen, 1.0, 0.0, model, true);
            }));
            out
        };
        let mut drawer = LibraryFilterDrawerState::options_menu(0.0);
        assert_eq!(render(&mut drawer, &model), (None, false));
        drawer.focus.current = Some(import_row);
        assert!(!drawer.handle_press(Press::A, 1.0));
        assert_eq!(render(&mut drawer, &model), (Some(LibraryAction::ScopedFilter {
            scope: parent, collection:None, change: Box::new(LibraryAction::OpenImportShortcuts(LibraryImportTicket {
                scope, revision: model.shortcut_revision, source: ImportOrigin::Toolbar,
            })),
        }), true));

        let mut stale = LibraryFilterDrawerState::options_menu(0.0);
        assert_eq!(render(&mut stale, &model), (None, false));
        stale.focus.current = Some(import_row);
        model.import_scope = None;
        assert!(!stale.handle_press(Press::A, 1.0));
        assert_eq!(render(&mut stale, &model), (None, false));
    }

    fn compact_shortcut_fixture() -> LibraryModel {
        let mut model = sample_model(LibraryTab::NonSteam);
        model.shortcut_view.sort = ShortcutSort::Recent;
        model.shortcuts[0].cover_path = None;
        model.import_scope = Some(crate::bigpicture::shortcuts::LibraryImportScope {
            parent: model.filter_scope.unwrap(), login: 4, viewport: egui::ViewportId::ROOT,
        });
        model
    }

    fn compact_shortcut_frame(
        ctx: &egui::Context, bp: &mut BigPicture, model: &std::sync::Arc<LibraryModel>,
        offset: f32, press: bool,
    ) -> (Option<LibraryAction>, bool, Vec<String>) {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::default();
        let add = std::cell::Cell::new(false);
        let mut action = None;
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
            bp.scroller("page").pos = offset;
            bp.scroller("page").target = offset;
            bp.focus.begin(ui, None, press);
            let metrics = shortcut_grid_metrics(view, 1.0);
            let mut input = base_draw_input(view, &theme);
            input.model_source = Some(model);
            input.shortcut_recent_options = true;
            input.create_program = Some(&add);
            action = draw_non_steam_grid(bp, ui, metrics.gutter, view.top() - offset,
                view.width() - 2.0 * metrics.gutter, view, &input, &metrics, model, 1.0).1;
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        let text = flatten_clipped_shapes(&out.shapes).iter().filter_map(|shape| match shape {
            Shape::Text(t) => Some(t.galley.text().to_owned()),
            _ => None,
        }).collect();
        (action, add.get(), text)
    }

    #[test]
    fn w52_nonsteam_recent_keeps_real_acquisition_routes_and_returns() {
        use crate::bigpicture::shortcuts::{ImportOrigin, LibraryImportTicket, add_program_id, steam_import_id};
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let model = std::sync::Arc::new(compact_shortcut_fixture());
        let (_, _, labels) = compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, false);
        assert!(labels.iter().any(|t| t == t!("Options")));
        assert!(labels.iter().any(|t| t == t!("Add")));
        for hidden in [t!("Import from Steam"), t!("Custom cover"), t!("Change cover"), t!("Clear")] {
            assert!(labels.iter().all(|t| t != hidden));
        }
        assert!(bp.focus.exists(steam_import_id()) && bp.focus.exists(add_program_id()));
        bp.focus.current = Some(steam_import_id());
        assert_eq!(compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, true).0,
            Some(LibraryAction::LibraryOptions));
        bp.focus.current = Some(add_program_id());
        assert!(compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, true).1);

        let mut empty = (*model).clone();
        empty.shortcuts.clear();
        let empty = std::sync::Arc::new(empty);
        bp.focus.current = Some(steam_import_id());
        let (_, _, labels) = compact_shortcut_frame(&ctx, &mut bp, &empty, 0.0, false);
        assert!(labels.iter().any(|t| t == t!("Import from Steam")));
        assert!(labels.iter().any(|t| t == t!("Add a non-Steam game")));
        assert_eq!(compact_shortcut_frame(&ctx, &mut bp, &empty, 0.0, true).0,
            Some(LibraryAction::OpenImportShortcuts(LibraryImportTicket {
                scope: empty.import_scope.unwrap(), revision: empty.shortcut_revision,
                source: ImportOrigin::Toolbar,
            })));
    }

    fn dense_shortcut_fixture(count: usize, sort: ShortcutSort) -> LibraryModel {
        use crate::bigpicture::shortcuts::NonSteamLaunchHistory as H;
        let mut model = sample_model(LibraryTab::NonSteam);
        let prototype = model.shortcuts.remove(0);
        model.shortcut_view.sort = sort;
        model.shortcuts = (0..count).map(|index| LibraryShortcutItem {
            index, focus_id: Id::new(("w52-nonsteam-dense", index)),
            name: format!("Fixture {index:05}"), sort_name: format!("Fixture {index:05}"), cover_path: None,
            history: match index % 4 {
                0 => Some(H::LastLaunch(1_790_000_000 - index as u64 * 60)),
                1 => Some(H::LastLaunch(1_780_000_000 - index as u64 * 60)),
                2 => Some(H::Unrecorded),
                _ => None,
            },
            ..prototype.clone()
        }).collect();
        model
    }

    #[test]
    fn w52_nonsteam_dense_ranges_cover_only_view_and_real_navigation_rows() {
        for sort in [ShortcutSort::Library, ShortcutSort::Alphabetical, ShortcutSort::Recent] {
            let model = dense_shortcut_fixture(1200, sort);
            let footer = shortcut_clear_cover_id(&model.shortcuts[1199]);
            for scale in [1.0, 1.15, 1.25, 1.42, 1.5] {
                for width in [864.0, 1280.0, 1920.0] {
                    let clip = Rect::from_min_size(pos2(0.0, 40.0), vec2(width, 800.0));
                    let metrics = shortcut_grid_metrics(clip, scale);
                    let row_h = metrics.card_h + 94.0 * scale + metrics.gap;
                    let plan = shortcut_grid_plan(&model.shortcuts, sort, Some(7), Some(1_790_000_000),
                        metrics.cols, row_h, 42.0 * scale, false);
                    assert_eq!(plan.tiles.len(), 1200);
                    let focus_row = plan.tiles[plan.index_for_focus(footer, false).unwrap()].row;
                    assert_eq!(plan.index_for_focus(footer, true), None);
                    for offset in [0.0, row_h, plan.height * 0.8, plan.height, row_h * 2.5, 0.0] {
                        let top = clip.top() - offset;
                        let actual = sparse_library_indices(plan.registration_ranges(
                            top, clip, row_h, Some(footer), false,
                        )).collect::<Vec<_>>();
                        let expected = plan.tiles.iter().enumerate().filter_map(|(i, tile)| {
                            let y = top + tile.top;
                            (tile.row == 0 || tile.row.abs_diff(focus_row) <= 1
                                || (y + row_h > clip.top() && y - row_h < clip.bottom()))
                                .then_some(i)
                        }).collect::<Vec<_>>();
                        assert_eq!(actual, expected, "{sort:?} {scale} {width} {offset}");
                        let budget = ((clip.height() / row_h).ceil() as usize + 7) * metrics.cols;
                        assert!(actual.len() <= budget && actual.len() < 1200);
                    }
                }
            }
        }
    }

    #[test]
    fn w52_nonsteam_dense_cache_requires_same_source_surface_and_view_geometry() {
        use std::sync::Arc;
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let source = Arc::new(dense_shortcut_fixture(1200, ShortcutSort::Alphabetical));
        let mut next = (*source).clone();
        next.shortcut_view.scope = ShortcutScope::Added;
        next.filter_scope.as_mut().unwrap().visit += 1;
        next.shortcut_revision += 1;
        next.shortcuts.swap(0, 1199);
        let next = Arc::new(next);
        let frame = |model: &Arc<LibraryModel>, backing: &Arc<LibraryModel>,
                     view: Rect, scale, now, in_game| {
            let mut observed = None;
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() }, |ui| {
                let metrics = shortcut_grid_metrics(view, scale);
                let mut input = base_draw_input(view, &theme);
                input.model_source = Some(backing);
                input.wall_unix = Some(now);
                observed = Some(live_shortcut_grid_plan(ui, in_game, &input, model, Some(7),
                    metrics.cols, metrics.card_h + 100.0 * scale, 42.0 * scale, scale, false));
            }));
            observed.unwrap()
        };
        let first = frame(&source, &source, view, 1.0, 1_790_000_000, false);
        let hot = frame(&source, &source, view, 1.0, 1_790_000_051, false);
        assert!(Arc::ptr_eq(&first, &hot), "non-Recent geometry is independent of the wall clock");
        assert!(first.tiles.iter().all(|tile| tile.dated_fact.is_none()));
        assert!(!Arc::ptr_eq(&first, &frame(&source, &source, view, 1.0, 1_790_000_051, true)));
        let swapped = frame(&next, &next, view, 1.0, 1_790_000_051, false);
        assert!(!Arc::ptr_eq(&first, &swapped));
        assert_eq!(swapped.index_for_focus(source.shortcuts[1199].focus_id, false), Some(0));
        assert!(!Arc::ptr_eq(&swapped, &frame(&next, &next, view, 1.25, 1_790_000_051, false)));
        let narrower = view.shrink2(vec2(25.0, 5.0));
        let wide = frame(&next, &next, view, 1.25, 1_790_000_051, false);
        let narrow = frame(&next, &next, narrower, 1.25, 1_790_000_051, false);
        assert!(!Arc::ptr_eq(&wide, &narrow));
        let unborrowed = frame(&next, &source, narrower, 1.25, 1_790_000_051, false);
        assert!(!Arc::ptr_eq(&narrow, &unborrowed));
        let replay = frame(&next, &next, narrower, 1.25, 1_790_000_051, false);
        assert!(!Arc::ptr_eq(&narrow, &replay), "a rejected model source retires that surface's entry");
    }

    #[test]
    fn w52_nonsteam_dense_far_footer_keeps_navigation_and_needs_fresh_a() {
        use std::sync::Arc;
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let view = screen.shrink2(vec2(0.0, 40.0));
        let scale = 1.42;
        let mut bp = BigPicture::default();
        let mut model = dense_shortcut_fixture(1200, ShortcutSort::Alphabetical);
        model.shortcuts[1199].stop = Some(ShortcutStop::Ready { owner: 7, launch_id: 42 });
        let first = model.shortcuts[0].focus_id;
        let far = model.shortcuts[1199].focus_id;
        let unrelated = model.shortcuts[600].focus_id;
        let stop = shortcut_stop_id(&model.shortcuts[1199], 7, 42);
        let model = Arc::new(model);
        let frame = |bp: &mut BigPicture, model: &Arc<LibraryModel>, offset, dir, press| {
            let mut action = None;
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), focused: true, ..Default::default() }, |ui| {
                ui.set_clip_rect(view);
                bp.scroller("page").pos = offset;
                bp.scroller("page").target = offset;
                bp.focus.begin(ui, dir, press);
                let metrics = shortcut_grid_metrics(view, scale);
                let mut input = base_draw_input(view, &theme);
                input.model_source = Some(model);
                input.shortcut_recent_options = true;
                input.scale = scale;
                action = draw_non_steam_grid(bp, ui, metrics.gutter, view.top() - offset,
                    view.width() - 2.0 * metrics.gutter, view, &input, &metrics, model, scale).1;
            }));
            action
        };

        bp.focus.current = Some(far);
        assert_eq!(frame(&mut bp, &model, 0.0, None, false), None);
        assert!(bp.focus.exists(first) && bp.focus.exists(far) && bp.focus.exists(stop));
        assert!(!bp.focus.exists(unrelated));
        assert_eq!(frame(&mut bp, &model, 0.0, Some(Dir::Down), false), None);
        assert_eq!(bp.focus.current, Some(stop));
        assert_eq!(frame(&mut bp, &model, 0.0, None, true), None, "far footer A only reveals");
        let revealed = bp.scroller("page").target;
        assert!(revealed > 1000.0);
        assert_eq!(frame(&mut bp, &model, revealed, None, false), None);
        assert!(view.contains_rect(bp.focus.focused().unwrap().0));
        assert_eq!(frame(&mut bp, &model, revealed, None, true),
            Some(LibraryAction::StopShortcut { owner: 7, key: far, launch_id: 42 }));

        let mut replacement = (*model).clone();
        replacement.shortcut_revision += 1;
        replacement.shortcuts[1199].stop = Some(ShortcutStop::Pending { launch_id: 42 });
        let replacement = Arc::new(replacement);
        bp.focus.current = Some(stop);
        assert_eq!(frame(&mut bp, &replacement, revealed, None, true), None);
        assert!(!bp.focus.exists(stop), "a retired launch's footer is not a virtual target");
        bp.focus.current = Some(first);
        assert_eq!(frame(&mut bp, &replacement, 0.0, None, false), None);
        assert!(bp.focus.exists(first) && !bp.focus.exists(far), "immediate rewind retires far geometry");
        assert_eq!(frame(&mut bp, &replacement, 0.0, None, true),
            Some(LibraryAction::OpenShortcut { owner: 7, key: first }));

        let mut rescoped = (*replacement).clone();
        rescoped.shortcut_view.scope = ShortcutScope::Added;
        let rescoped = Arc::new(rescoped);
        bp.focus.current = Some(first);
        assert_eq!(frame(&mut bp, &rescoped, 0.0, None, true), None,
            "same focus ID and geometry do not spend the previous range's receipt");
        assert_eq!(frame(&mut bp, &rescoped, 0.0, None, false), None);
        assert_eq!(frame(&mut bp, &rescoped, 0.0, None, true),
            Some(LibraryAction::OpenShortcut { owner: 7, key: first }));
    }

    #[test]
    fn w52_nonsteam_recent_sparse_live_grid_rewinds_and_keeps_hidden_focus_only() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut big = compact_shortcut_fixture();
        let prototype = big.shortcuts.remove(0);
        big.shortcuts = (0..1200).map(|index| LibraryShortcutItem {
            index, focus_id: Id::new(("w52-shortcut-live", index)), name: format!("Fixture {index}"), sort_name: format!("Fixture {index}"),
            ..prototype.clone()
        }).collect();
        let model = std::sync::Arc::new(big);
        let (first, middle, far) = (model.shortcuts[0].focus_id, model.shortcuts[600].focus_id,
            model.shortcuts[1199].focus_id);
        bp.focus.current = Some(far);
        compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, false);
        assert!(bp.focus.exists(first) && bp.focus.exists(far));
        assert!(!bp.focus.exists(middle), "the live paint must not register an unrelated distant row");
        assert_eq!(compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, true).0, None,
            "pressing retained off-screen focus may reveal it, not launch it");

        let far_offset = bp.scroller("page").target;
        assert!(far_offset > 1000.0);
        compact_shortcut_frame(&ctx, &mut bp, &model, far_offset, false);
        assert!(bp.focus.exists(far));
        bp.focus.current = Some(first);
        compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, false);
        assert!(bp.focus.exists(first) && !bp.focus.exists(far));
        assert_eq!(compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, true).0,
            Some(LibraryAction::OpenShortcut { owner: 7, key: first }));
    }

    #[test]
    fn w52_nonsteam_recent_stop_uses_scoped_options_and_rejects_relaunch() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut fixture = compact_shortcut_fixture();
        let key = fixture.shortcuts[0].focus_id;
        fixture.shortcuts[0].stop = Some(ShortcutStop::Ready { owner: 7, launch_id: 42 });
        let model = std::sync::Arc::new(fixture);
        bp.focus.current = Some(key);
        compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, false);
        assert_eq!(compact_shortcut_frame(&ctx, &mut bp, &model, 0.0, true).0,
            Some(LibraryAction::LibraryOptions));
        assert_eq!(bp.focus.current, Some(key));

        let scope = model.filter_scope.unwrap();
        let panel = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let draw = |drawer: &mut LibraryFilterDrawerState, model: &LibraryModel, opener: Option<Id>| {
            let mut result = (None, false);
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(panel), focused: true, ..Default::default() }, |ui| {
                w08_store_view(ui, W08View {
                    owner: scope.owner, frame: ui.ctx().cumulative_frame_nr(), tab: LibraryTab::NonSteam,
                    ready: false, shortcut_scope: model.shortcut_view.scope,
                    shortcut_alphabetical: false, shortcut_opener: opener,
                });
                result = draw_library_overlay(drawer, ui, panel, 1.0, 0.0, model, true);
            }));
            result
        };
        let mut drawer = LibraryFilterDrawerState::options_menu(0.0);
        assert_eq!(draw(&mut drawer, &model, Some(key)), (None, false));
        assert!(!drawer.handle_press(Press::A, 1.0));
        assert_eq!(draw(&mut drawer, &model, None), (Some(LibraryAction::ScopedFilter {
            scope, collection:None, change: Box::new(LibraryAction::StopShortcut { key, owner: 7, launch_id: 42 }),
        }), true));

        let mut stale = LibraryFilterDrawerState::options_menu(0.0);
        assert_eq!(draw(&mut stale, &model, Some(key)), (None, false));
        let mut changed = (*model).clone();
        changed.shortcuts[0].stop = Some(ShortcutStop::Ready { owner: 7, launch_id: 43 });
        assert!(!stale.handle_press(Press::A, 1.0));
        assert_eq!(draw(&mut stale, &changed, Some(key)), (None, false));
        assert!(!stale.focus.exists(ShortcutOptionsRow::Stop { owner: 7, key, launch_id: 43 }.id()));
    }

    #[test]
    fn w130_lepton_stop_cover_selects_button_pad_and_click_target_exact_launch() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut model = sample_model(LibraryTab::NonSteam);
        let key = model.shortcuts[0].focus_id;
        model.shortcuts[0].stop = Some(ShortcutStop::Ready { owner: 7, launch_id: 42 });
        bp.focus.current = Some(key);
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, false, vec![]), None);
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), None);
        assert_eq!(bp.focus.current, Some(Id::unique(("bp-steam-lib-shortcut-stop", key, 7_u64, 42_u64))));
        let point = bp.focus.focused().expect("focused stop button").0.center();
        let expected = Some(LibraryAction::StopShortcut { key, owner: 7, launch_id: 42 });
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), expected);
        assert_eq!(bp.focus.current, Some(key));
        let click = |pressed| egui::Event::PointerButton {
            pos: point, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, false, vec![egui::Event::PointerMoved(point), click(true)]), None);
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, false, vec![click(false)]), expected);
    }

    #[test]
    fn w130_lepton_stop_stale_focus_and_pending_never_restart_or_retarget() {
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        let mut model = sample_model(LibraryTab::NonSteam);
        let key = model.shortcuts[0].focus_id;
        bp.focus.current = Some(key);
        model.shortcuts[0].stop = Some(ShortcutStop::Ready { owner: 7, launch_id: 42 });
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, false, vec![]), None);
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), None);
        for (owner, launch_id) in [(7, 43), (8, 42)] {
            model.shortcuts[0].stop = Some(ShortcutStop::Ready { owner, launch_id });
            assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), None);
            assert!(bp.focus.focused().is_none());
        }
        model.shortcuts[0].stop = Some(ShortcutStop::Pending { launch_id: 42 });
        bp.focus.current = Some(key);
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), None);
        model.shortcuts[0].stop = None;
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), None,
            "the new action role has not been stable across a paint");
        assert_eq!(shortcut_frame(&ctx, &mut bp, &model, true, vec![]), Some(LibraryAction::OpenShortcut { owner: 7, key: model.shortcuts[0].focus_id }));
    }

    #[test]
    fn w120_re9_library_ready_glow_fades_actual_texture_then_idles_without_reusing_old_ink() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let card = Rect::from_min_size(pos2(288.0, 152.0), vec2(130.0, 195.0));
        let texture = egui::TextureId::User(37);
        let frame = |now: f64, owner: Option<u64>, animate: bool| {
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), time: Some(now), ..Default::default() }, |ui| {
                paint_ready_library_glow(ui.painter(), owner.map(|o| (Id::unique(o), texture, card, 1.0)), now, animate);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let alpha = flatten_clipped_shapes(&out.shapes).into_iter().find_map(|shape| {
                if let Shape::Mesh(m) = shape && m.texture_id == texture {
                    assert_eq!(m.calc_bounds(), gallery_paint::focus_glow_rect(card, 1.0));
                    return Some(m.vertices[0].color.a());
                }
                None
            }).unwrap_or(0);
            let ticking = ctx.data(|d| d.get_temp::<LibraryGlowEntrance>(Id::unique("steam-library-ready-glow-entrance")))
                .is_some_and(|g| g.since.is_some());
            (alpha, ticking)
        };
        assert_eq!(frame(0.0, None, true), (0, false)); // pending art never starts a timer
        assert_eq!(frame(2.0, Some(1), true), (0, true)); // late arrival starts now
        let (quarter, ticking) = frame(2.1, Some(1), true);
        assert!(ticking && (31..=35).contains(&quarter), "quarter alpha {quarter}");
        assert!((126..=129).contains(&frame(2.2, Some(1), true).0));
        assert!((220..=224).contains(&frame(2.3, Some(1), true).0));
        assert_eq!(frame(2.401, Some(1), true), (255, false));
        assert_eq!(frame(3.0, Some(1), true), (255, false));
        assert_eq!(frame(3.1, Some(2), true), (0, true)); // replaced app/tab/account or texture
        assert_eq!(frame(3.2, None, true), (0, false));
        assert_eq!(frame(3.3, Some(2), true), (0, true)); // lost focus, then reacquired
        assert_eq!(frame(3.4, Some(2), false), (255, false)); // reduced motion snaps
        assert_eq!(frame(3.5, Some(2), true), (255, false));
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(Default::default(), |_| {})); // no Library paint on another page
        assert_eq!(frame(3.7, Some(2), true), (0, true));
    }

    #[test]
    fn w52_library_return_restores_only_the_unchanged_tab_projection_once() {
        use LibraryTab::{AllGames, Installed, NonSteam, Soundtracks};
        for tab in [Installed, NonSteam, Soundtracks] {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                let model = sample_model(tab);
                let other = sample_model(AllGames);
                let scope = LibraryGridFocusScope { parent: model.filter_scope.unwrap(), login: 6 };
                let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
                let mut memory = LibraryTabScrollMemory::new(scope);
                memory.record(&model, view, scale, 331.0, AllGames, 21);
                memory.record(&other, view, scale, 73.0, tab, 22);
                assert_eq!(memory.take(&other, view, scale, 22, true), None);
                let returned = memory;
                let check = |current: &LibraryModel, scale, frame, focused| {
                    let mut attempt = returned;
                    attempt.take(current, view, scale, frame, focused)
                };
                assert_eq!(memory.take(&model, view, scale, 23, true), Some(331.0));
                assert_eq!(memory.take(&model, view, scale, 23, true), None);
                assert_eq!(check(&model, scale, 24, true), None);
                assert_eq!(check(&model, scale, 23, false), None);
                assert_eq!(check(&model, scale + 0.1, 23, true), None);

                let mut changed = model.clone();
                if tab == NonSteam {
                    changed.shortcuts[0].focus_id = Id::new("replacement");
                } else {
                    changed.games.rotate_left(1);
                }
                assert_eq!(check(&changed, scale, 23, true), None);
                changed = model.clone();
                changed.active_filter_count = 1;
                assert_eq!(check(&changed, scale, 23, true), None);
                changed.active_filter_count = 0;
                changed.games.clear();
                changed.shortcuts.clear();
                assert_eq!(check(&changed, scale, 23, true), None);
                for other_scope in [
                    LibraryGridFocusScope { login: 7, ..scope },
                    LibraryGridFocusScope { parent: FilterScope { owner: 8, ..scope.parent }, ..scope },
                    LibraryGridFocusScope { parent: FilterScope { visit: 9, ..scope.parent }, ..scope },
                ] {
                    assert_eq!(returned.for_scope(other_scope).take(&model, view, scale, 23, true), None);
                }
            }
        }
    }

    #[test]
    fn w120_re9_library_live_tab_switches_and_shortcuts_survive_exit_and_enter() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::default();
        let mut bp = BigPicture::default();
        let mut frame = |now, tab, rb, x| {
            let model = sample_model(tab);
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(view), time: Some(now), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let mut i = base_draw_input(view, &theme);
                i.now = now;
                i.motion = Some((Id::unique("real-library-host"), x));
                i.reduced_motion = false;
                i.rb = rb;
                i.x = x;
                action = draw_inner(&mut bp, ui, i, &model).1;
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            action
        };
        use LibraryTab::{AllGames, Favorites, Installed};
        assert_eq!(frame(1.0, AllGames, true, false), Some(LibraryAction::SelectTab(Installed)));
        assert_eq!(frame(1.02, Installed, false, false), None); // outgoing ink only; active model is new
        assert_eq!(frame(1.04, Installed, true, false), Some(LibraryAction::SelectTab(Favorites)));
        assert_eq!(frame(1.15, Favorites, false, false), None); // incoming phase
        assert_eq!(frame(1.18, Favorites, false, true), Some(LibraryAction::ToggleFilterDrawer));
        assert_eq!(frame(1.65, Favorites, false, false), None); // action never replays
    }

    #[test]
    fn w196_gap15_gate_leaves_loading_search_filtered_and_other_tabs_alone() {
        let mut m = sample_model(LibraryTab::Installed);
        assert!(gap15::candidate(&m));
        m.active_tab = LibraryTab::Collections;
        assert!(!gap15::candidate(&m));
        m.active_tab = LibraryTab::Soundtracks;
        assert!(gap15::candidate(&m));
        m.loading_library = true;
        assert!(!gap15::candidate(&m));
        m.loading_library = false;
        m.search_query = String::from("live");
        assert!(!gap15::candidate(&m));
        m.search_query.clear();
        m.active_filter_count = 1;
        assert!(gap15::candidate(&m));
        m.active_filter_count = 0;
        m.games.clear();
        assert!(!gap15::candidate(&m));
    }

    #[test]
    fn soundtrack_badge_and_rule_have_disjoint_regions_including_narrow_rows() {
        // A debug badge no longer exists; the actual heading remains
        // clipped to its own full band at every prior narrow test width.
        for width in [22.0,85.0,480.0,1920.0] {
            let band=Rect::from_min_size(pos2(7.0,11.0),vec2(width,40.0));
            let ctx=egui::Context::default();
            let mut output=ctx.run_ui(egui::RawInput{screen_rect:Some(band.expand(10.0)),..Default::default()},|ui|{
                paint_soundtrack_heading(ui.painter(),band,Some(t!("Never")),false,1.0);
            });
            crate::test_textures::finish_frame(&ctx, &mut output);
            assert!(output.shapes.iter().any(|shape|band.contains_rect(shape.clip_rect)),
                "a real heading must use its own clip at width {width}");
            for shape in flatten_clipped_shapes(&output.shapes) {
                if let Shape::Text(text)=shape {
                    assert_ne!(text.galley.text(),t!("Read-only"));
                }
            }
        }
    }

    #[test]
    fn m25h_search_bar_keeps_editor_and_both_actions_inside_short_scaled_views() {
        for scale in [1.0, 1.42, 1.5] {
            for width in [165.0, 255.0, 980.0] {
                let band = Rect::from_min_size(pos2(10.0, 20.0), vec2(width, 48.0*scale));
                let (field, [clear, close], bottom) = inline_search_rects(
                    band, 160.0*scale, 880.0, 8.0*scale, [Some(118.0*scale), Some(104.0*scale)]);
                let clear = clear.unwrap();
                let close = close.unwrap();
                let result = Rect::from_min_max(band.min, pos2(band.right(), bottom));
                for control in [field, clear, close] {
                    assert!(result.expand(0.01).contains_rect(control), "{scale}/{width}: {control:?}");
                    assert!(control.width() >= 44.0 && control.height() >= 44.0);
                }
                assert!(!field.intersect(clear).is_positive() && !field.intersect(close).is_positive());
                assert!(!clear.intersect(close).is_positive());
                assert_eq!(field.height() == bottom-field.top(), width >= 980.0);
            }
        }
    }

    #[test]
    fn m25h_library_overlay_retires_before_sort_accepts_changed_or_cleared_query() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        for next_query in ["中", ""] {
            let ctx = egui::Context::default();
            let mut state = LibraryFilterDrawerState::sort_menu(0.0);
            let mut model = sample_model(LibraryTab::AllGames);
            model.search_query = "中🧑‍🚀".into();
            let mut frame = |state: &mut LibraryFilterDrawerState, model: &LibraryModel, now| {
                let mut action = (None, false);
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), time: Some(now), ..Default::default() }, |ui| {
                    action = draw_library_overlay(state, ui, screen, 1.42, now, model, true);
                }));
                action
            };
            assert_eq!(frame(&mut state, &model, 1.0), (None, false));
            assert_eq!(frame(&mut state, &model, 1.1), (None, false));
            assert!(!state.handle_press(Press::A, 1.2));
            model.search_query = next_query.to_owned();
            assert_eq!(frame(&mut state, &model, 1.2), (None, true));
            assert!(!state.press && state.sort_choice_painted.is_none());
        }
    }

    #[test]
    fn recent_soundtrack_search_paints_controls_clear_of_headings_and_card_text() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let theme = Theme::default();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let title = "Wave Seven Album";
        for open in [true, false] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut model = sample_model(LibraryTab::Soundtracks);
            model.sort_mode = LibrarySortMode::Recent;
            model.games.truncate(1);
            model.games[0].soundtrack = true;
            model.games[0].title = title.to_owned();
            model.games[0].last_played_unix = None;
            model.games[0].never_played = true;
            model.search_open = open;
            if !open { model.search_query = "Wave".to_owned(); }
            let _art = install_fixture_covers(&ctx, &[
                (model.games[0].app_id, FixtureArt::Missing, FixtureArt::Missing),
            ]);
            let grid = gap15::Gallery::fit(view.width(), 1.0, true).unwrap();
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                let mut page = ui.new_child(egui::UiBuilder::new().max_rect(view));
                page.set_clip_rect(view);
                bp.focus.begin(&page, None, false);
                let mut input = base_draw_input(view, &theme);
                input.shelf = Some(gap15::Reference {
                    grid, steam_root: std::path::Path::new(""), runtime: rt.handle(), installed: &[],
                });
                let _ = draw_inner(&mut bp, &mut page, input, &model);
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
            let field = ctx.read_response(Id::unique("bp-steam-lib-search-field")).unwrap().interact_rect;
            let button = if open { "bp-steam-lib-search-close" } else { "bp-steam-lib-search-clear" };
            let tail = ctx.read_response(Id::unique(button)).unwrap().interact_rect;
            let band = field.union(tail);
            let mut badge = false;
            let mut card = false;
            let mut backdrop = false;
            let never = gap15::heading(gap15::Section::Never).unwrap();
            for shape in flatten_clipped_shapes(&frame.shapes) {
                match shape {
                    Shape::Text(text) => {
                        let string = text.galley.text();
                        assert_ne!(string, &*never, "dated shelf heading leaked into inline search");
                        if string == t!("Read-only") || string == title {
                            let bounds = text.visual_bounding_rect();
                            assert!(!bounds.intersect(band).is_positive(), "{string} painted into search controls");
                            if string == title {
                                card = true;
                                assert!(bounds.top() >= band.bottom());
                            } else {
                                badge = true;
                                assert!(bounds.bottom() <= band.top());
                            }
                        }
                    }
                    Shape::Rect(rect) if rect.fill == SpPalette::GREYNEUTRAL_3
                        && rect.rect.expand(0.01).contains_rect(band) && (rect.rect.height() - band.height()).abs() < 0.01 => {
                        backdrop = true;
                    }
                    _ => {}
                }
            }
            assert!(!badge && card && backdrop, "expected NO debug badge, card={card}, backdrop={backdrop} (open={open}, band={band:?})");
        }
    }

    #[test]
    fn soundtrack_fallbacks_are_cache_only_and_match_card_app_id() {
        let px = vec2(144.0,144.0);
        let urls = soundtrack_fallback_urls(44, px);
        for (actual, source) in urls.iter().zip([art::capsule(44), art::header(44)]) {
            assert_eq!(actual.strip_prefix(crate::image_cache::CACHED_ART_PREFIX),
                Some(w::sized_url(&source, px, true).as_str()));
        }
        assert_ne!(urls, soundtrack_fallback_urls(45, px));
    }

    #[test]
    fn missing_soundtrack_titles_wrap_at_words_for_english_cards() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let p = ui.painter();
            for (a,b) in [("Original","Free"), ("moon","Humans"), ("Humans","Rain")] {
                let width = [a,b].into_iter().map(|word| {
                    p.layout_no_wrap(word.to_owned(), w::font_bold(18.0), Color32::WHITE).size().x
                }).fold(0.0_f32, f32::max).ceil()+1.0;
                let title = format!("{a} {b}");
                let job = missing_title_job(p, &title, 1.0, width, Color32::WHITE, true);
                assert!(!job.wrap.break_anywhere);
                assert_eq!((job.wrap.max_rows, job.wrap.overflow_character), (3, Some('\u{2026}')));
                let layout = p.layout_job(job);
                let lines: Vec<_> = layout.rows.iter().map(|r| r.text().trim().to_owned()).collect();
                assert_eq!(lines, vec![a.to_owned(),b.to_owned()]);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w52_album_install_index_only_current_visible_soundtracks_not_ordinary_grid(){
        let rt=tokio::runtime::Builder::new_current_thread().build().unwrap();
        let model=sample_model(LibraryTab::Soundtracks);
        let proto=model.games[0].clone();
        let games=vec![
            LibraryCapsuleItem{app_id:44,soundtrack:true,..proto.clone()},
            LibraryCapsuleItem{app_id:55,soundtrack:true,..proto.clone()},
            LibraryCapsuleItem{app_id:77,soundtrack:false,..proto.clone()},
            LibraryCapsuleItem{app_id:88,soundtrack:true,..proto},
        ];
        let grid=gap15::Gallery::fit(1920.,1.,true).unwrap();
        let scene=gap15::Reference{grid,steam_root:std::path::Path::new("synthetic"),runtime:rt.handle(),installed:&[]};
        let index=album_index_for_visible(Some(scene),&games,[0,1,2,0]).unwrap();
        assert_eq!(index.indexed_ids(),vec![44,55],"exclude ordinary, duplicate, and offscreen rows");
        let ordinary=gap15::Reference{grid:gap15::Gallery::fit(1920.,1.,false).unwrap(),..scene};
        let inspected=std::cell::Cell::new(0);
        assert!(album_index_for_visible(Some(ordinary),&games,[0,1].into_iter().inspect(|_|inspected.set(inspected.get()+1))).is_none());
        assert!(album_index_for_visible(None,&games,[0,1].into_iter().inspect(|_|inspected.set(inspected.get()+1))).is_none());
        assert_eq!(inspected.get(),0,"ordinary gallery must not build or enumerate needed album IDs");
    }

    #[test]
    fn mixed_album_title_keeps_normal_word_boundaries_with_one_overwide_word() {
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let p = ui.painter();
            let width = p.layout_no_wrap("WWWWWW".to_owned(), w::font_bold(18.0), Color32::WHITE).size().x.ceil() + 1.0;
            let title = "One WWWWWWWW Go";
            let job = missing_title_job(p, title, 1.0, width, Color32::WHITE, true);
            assert!(!job.wrap.break_anywhere);
            let layout = p.layout_job(job);
            let lines: Vec<_> = layout.rows.iter().map(|r| r.text().trim().to_owned()).collect();
            assert_eq!(lines.first().map(String::as_str), Some("One"));
            assert!(lines.get(1).is_some_and(|r| !r.is_empty() && r.chars().all(|c| c == 'W')));
            assert!(lines.last().is_some_and(|r| r.ends_with("Go")));
            assert!(lines.len() <= 3);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w196_gap15_renderer_row_eight_preserves_real_focus_and_activation() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let view = Rect::from_min_max(pos2(0.,76.),pos2(1920.,1002.));
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let theme = Theme::default();
        for album in [false,true] {
            let ctx = egui::Context::default();
            let tab = if album { LibraryTab::Soundtracks } else { LibraryTab::Installed };
            let mut model = sample_model(tab);
            let proto = model.games[0].clone();
            model.games = (0..59u32).map(|i| LibraryCapsuleItem {
                app_id: 9000+i, focus_id: Id::new(("w196-fixture",i)),
                title: format!("item {i}"), soundtrack: album, installed: !album,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None, never_played: true, ..proto.clone()
            }).collect();
            model.sort_mode = LibrarySortMode::Recent;
            let grid = gap15::Gallery::fit(view.width(),1.,album).unwrap();
            let mut bp = BigPicture::default();
            let chosen = &model.games[49];
            bp.focus.current = Some(chosen.focus_id);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect:Some(screen),..Default::default() },|ui| {
                let mut child=ui.new_child(egui::UiBuilder::new().max_rect(view));
                child.set_clip_rect(view);
                bp.focus.begin(&child,None,false);
                let mut input=base_draw_input(view,&theme);
                input.top=view.top()-8.0*grid.pitch();
                input.scale=1.8;
                input.shelf=Some(gap15::Reference { grid, steam_root:std::path::Path::new(""), runtime:rt.handle(), installed:&[] });
                let (_,action)=draw_inner(&mut bp,&mut child,input,&model);
                assert_eq!(action,None);
                assert_eq!(bp.focus.current,Some(chosen.focus_id));
                let (bounds,_)=bp.focus.focused().unwrap();
                let expected_top = grid.top(
                    view.top() + recent_rail_flow_height(view.width() / gallery_paint::RECENT_REFERENCE_WIDTH),
                );
                assert!((bounds.top() - expected_top).abs() < 0.01);
                assert!((bounds.left()-(grid.edge+grid.width+grid.gap)).abs()<0.01);
                assert!((bounds.height()-grid.height).abs()<0.01);
                assert!(bp.focus.exists(tab.id()));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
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

        // Even a formerly selected Remote Play tab disappears on host disconnect.
        assert_eq!(empty.visible_tabs(LibraryTab::RemotePlay), empty.visible_tabs(LibraryTab::AllGames));

        // When all counts are non-zero, all 8 tabs appear in exact official order.
        let full = LibraryTabCounts {
            great_on_deck: 1,
            steamos_coverage:client::StoreOsCoverage::Complete,
            steamos_resume:None,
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
        assert_eq!(m_720.cols, 5);
        assert!((m_720.gap - 47.0).abs() <= 1.0);
        assert!((m_720.row_gap - 63.0).abs() <= 1.0);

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
                let _ = draw_inner(&mut bp, &mut child, base_draw_input(vp_720, &theme), &model);
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut out);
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

        // The ordinary gallery keeps its spacing, not a permanent sort label.
        let expected_status = format_filter_header_status(LibrarySortMode::Title, 0);
        assert!(!text_shapes.iter().any(|(_, txt)| txt == &expected_status));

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
                    grid_top + row as f32 * (m_720.card_h + m_720.row_gap),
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
    fn w09_library_official_gallery_positions_match_real_widgets_and_preserve_status() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1280.0, 741.0));
        let theme = Theme::default();
        let (mut model, _, _) = multirow_fixture(view);
        model.games.truncate(10);
        model.counts.all_games = model.games.len();
        let cards = model.games.iter().map(|g| (g.app_id, FixtureArt::Ready, FixtureArt::Missing))
            .collect::<Vec<_>>();
        let (_textures, _) = install_fixture_covers(&ctx, &cards);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(model.games[0].focus_id);
        let mut reference_top: Option<f32> = None;
        for (sort, filters, show_status) in [(LibrarySortMode::Title, 0, false),
            (LibrarySortMode::Recent, 0, true), (LibrarySortMode::Title, 2, true)] {
            model.sort_mode = sort;
            model.active_filter_count = filters;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                child.set_clip_rect(view);
                bp.focus.begin(&child, None, false);
                draw_inner(&mut bp, &mut child, base_draw_input(view, &theme), &model);
                // Read THIS frame, not after egui exchanges previous/current passes.
                let at = |i: usize| child.ctx().read_response(model.games[i].focus_id).unwrap().interact_rect;
                let first = at(0);
                for (i, x) in [48.0, 294.0, 541.0, 787.0, 1034.0].into_iter().enumerate() {
                    let r = at(i);
                    assert!((r.left() - x).abs() <= 2.0 && (r.width() - 200.0).abs() <= 2.0,
                        "official (unzoomed hit box) column {i}: {r:?}");
                    assert!((r.height() - 300.0).abs() <= 2.0);
                }
                assert!((at(5).left() - first.left()).abs() < 0.5);
                assert!((at(5).top() - first.top() - 362.0).abs() <= 2.0);
                if let Some(y) = reference_top {
                    let (before, after) = recent_gallery_padding(view, 1.0, show_recent_gallery(&model));
                    assert!((first.top() - y - before - after).abs() < 0.5);
                } else {
                    reference_top = Some(first.top());
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let status = if sort == LibrarySortMode::Recent && filters == 0 {
                t!("Recent").to_owned()
            } else if let Some(label) = applied_filter_label(&model) { label } else { format_filter_header_status(sort, filters) };
            let labels = flatten_clipped_shapes(&out.shapes);
            assert_eq!(labels.iter().any(|sh| matches!(sh, Shape::Text(t) if t.galley.text() == status.as_str())),
                show_status, "status visibility for {sort:?}/{filters}");
        }
    }

    #[test]
    fn wave25_sort_shortcut_respects_skin_ownership_and_returns_to_opener() {
        use super::super::super::{Page, Tab, steam_skin_switch::ActiveSkin};
        let page = Page::Tab(Tab::Library);
        let model = sample_model(LibraryTab::AllGames);
        for skin in ActiveSkin::ALL {
            for (w, h, zoom) in [(1280.0, 720.0, 1.0), (1280.0, 720.0, 1.5), (1640.0, 900.0, 1.25)] {
                let ctx = egui::Context::default();
                let mut textures = crate::test_textures::FrameTextures::default();
                let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
                let mut bp = BigPicture::default();
                bp.skin.set_skin(skin);
                bp.tab = Tab::Library;
                bp.stack.clear();
                let opener = model.games[0].focus_id;
                bp.focus.current = Some(opener);
                let opened = bp.consume_library_sort_open(&page, &[(Press::Y, false)], 1.0);
                assert_eq!(opened, skin.is_steam_game_mode());
                if let Some(state) = bp.library_filter_drawer.as_mut() {
                    let (action, close, _) = w07_sort_frame(&ctx, &mut textures, state, screen, zoom, &model, vec![]);
                    assert_eq!((action, close), (None, false));
                    assert_eq!(state.focus.current, Some(sort_menu_id(model.sort_mode)));
                    assert!(state.handle_press(Press::B, 2.0));
                    bp.close_library_filter_drawer();
                }
                assert_eq!(bp.focus.current, Some(opener));
            }
        }
    }

    #[test]
    fn wave25_library_scales_by_logical_space_and_keeps_active_tag_focus() {
        for (physical, ppp) in [(egui::vec2(1280.0, 720.0), 1.0), (egui::vec2(1920.0, 1080.0), 1.5)] {
            let v = Rect::from_min_size(pos2(11.0, 17.0), physical / ppp);
            for s in [1.0, 1.25, 1.5] {
                let m = compute_library_grid_metrics(v, s);
                assert_eq!(m.cols, 5);
                assert!((2.0*m.gutter + m.card_w*5.0 + m.gap*4.0 - v.width()).abs() < 0.01);
            }
        }
        let all: Vec<_> = (0..20).map(|n| format!("tag-{n}")).collect();
        let visible = drawer_tags(&all, Some("Tag-19"));
        assert_eq!(visible.len(), MAX_VISIBLE_DRAWER_TAGS);
        assert_eq!(visible.last(), Some(&"Tag-19"));
        assert_eq!(drawer_tag_id("Tag-19"), drawer_tag_id("tag-19"));
        let duplicates = vec!["RPG".into(), "rpg".into()];
        assert_eq!(drawer_tags(&duplicates, Some("Rpg")), vec!["RPG"]);
    }

    #[test]
    fn w09_library_capsule_density_resizes_without_repacking_shortcut_actions() {
        let rect = |w| Rect::from_min_size(Pos2::ZERO, vec2(w, 800.0));
        let base = compute_library_grid_metrics(rect(1280.0), 1.0);
        for w in [1279.0, 1280.0, 1281.0] {
            assert_eq!(compute_library_grid_metrics(rect(w), 1.0).cols, 5);
        }
        let hidpi = compute_library_grid_metrics(rect(1920.0), 1.5);
        assert_eq!(base.cols, 5);
        assert_eq!(hidpi.cols, 6);
        let positions = [69.0, 375.0, 680.0, 986.0, 1292.0, 1597.0];
        for (i, x) in positions.into_iter().enumerate() {
            assert!((hidpi.gutter + i as f32 * (hidpi.card_w + hidpi.gap) - x).abs() < 2.0);
        }
        assert!((hidpi.card_w - 255.0).abs() < 1.0);
        assert!(compute_library_grid_metrics(rect(1920.0), 2.2).cols < hidpi.cols);
        let dock = rect(3840.0);
        let low = compute_library_grid_metrics(dock, 1.0);
        let enlarged = compute_library_grid_metrics(dock, 2.0);
        assert!(low.cols > enlarged.cols && low.card_w < enlarged.card_w);
        let small = compute_library_grid_metrics(rect(640.0), 1.3);
        assert!((1..5).contains(&small.cols));
        assert!((2.0 * small.gutter + small.cols as f32 * small.card_w
            + (small.cols - 1) as f32 * small.gap - 640.0).abs() < 0.05);
        let shortcut = shortcut_grid_metrics(rect(1280.0), 1.0);
        assert_eq!((shortcut.cols, shortcut.gap, shortcut.row_gap), (6, 14.0, 14.0));
    }

    type SortFrame = (Option<LibraryAction>, bool, Vec<Shape>);

    fn w07_sort_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, state: &mut LibraryFilterDrawerState, screen: Rect,
        scale: f32, model: &LibraryModel, events: Vec<egui::Event>,
    ) -> SortFrame {
        sort_frame_observe(ctx, textures, state, screen, scale, model, events, |_, _| {})
    }

    #[allow(clippy::too_many_arguments)]
    fn sort_frame_observe(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures, state: &mut LibraryFilterDrawerState, screen: Rect,
        scale: f32, model: &LibraryModel, events: Vec<egui::Event>,
        mut observe: impl FnMut(&Ui, &LibraryFilterDrawerState),
    ) -> SortFrame {
        let drawer_screen = Rect::from_min_max(
            screen.min, pos2(screen.right(), screen.bottom() - chrome::footer_height(screen, scale)),
        );
        let mut result = (None, false);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
            let now = ui.input(|input| input.time);
            result = draw_library_overlay(state, ui, drawer_screen, scale, now, model, false);
            observe(ui, state);
        });
        textures.finish(&mut out);
        let action=result.0.map(|action|match action{
            LibraryAction::ScopedFilter{scope,collection,change}=>{assert_eq!(Some(scope),model.filter_scope);assert_eq!(collection.as_ref(),model.drilled_collection.as_ref().map(|(key,_)|key));*change}
            _=>panic!("unscoped overlay action"),
        });
        (action,result.1,flatten_clipped_shapes(&out.shapes))
    }

    #[test]
    fn w108_library_context_without_card_offers_real_library_actions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let model = sample_model(LibraryTab::AllGames);
        let mut menu = LibraryFilterDrawerState::options_menu(1.0);
        assert!(menu.cancels(Press::Start) && menu.cancels(Press::B));
        assert!(!menu.handle_press(Press::A, 1.0));
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut menu, screen, 1.0, &model, vec![]);
        assert_eq!((action, close), (None, false), "no activation on the opening frame");
        assert!(!menu.handle_press(Press::Move(Dir::Right), 1.1));
        assert!(!menu.handle_press(Press::A, 1.1));
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut menu, screen, 1.0, &model, vec![]);
        assert_eq!((action, close), (None, false), "ignored horizontal edge cannot unmask paired A");
        assert_eq!(menu.focus.current, Some(Id::unique("bp-steam-library-options").with(0usize)));
        assert!(!menu.handle_press(Press::A, 1.2));
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut menu, screen, 1.0, &model, vec![]);
        assert_eq!((action, close), (Some(LibraryAction::OpenSearch), true));
    }

    #[test]
    fn w12_recent_day_markers_cross_leap_day_and_year_without_implying_unknown_data() {
        let day = |year, month, day| RecentCalendarDay { year, month, day };
        assert_eq!(relative_recent_day(day(2024, 2, 28), day(2024, 2, 29)), Some(i18n::steam_loc_or("#Time_Yesterday", recent_date_locale().yesterday)));
        assert_eq!(relative_recent_day(day(2100, 2, 28), day(2100, 3, 1)), Some(i18n::steam_loc_or("#Time_Yesterday", recent_date_locale().yesterday)));
        assert_eq!(relative_recent_day(day(2025, 12, 31), day(2026, 1, 1)), Some(i18n::steam_loc_or("#Time_Yesterday", recent_date_locale().yesterday)));
        assert_eq!(relative_recent_day(day(2026, 7, 2), day(2026, 7, 2)), Some(i18n::steam_loc_or("#Time_Today", recent_date_locale().today)));
        assert_eq!(relative_recent_day(day(2026, 7, 1), day(2026, 7, 3)), None);
        assert_eq!(recent_card_timestamp(Some(5), Some(9)), Some(5));
        for missing in [None, Some(0), Some(10)] {
            assert_eq!(recent_card_timestamp(missing, Some(9)), None);
        }
        assert_eq!(recent_card_timestamp(Some(5), None), None);
    }

    #[test]
    fn w52_steamos_count_and_empty_status_do_not_certify_unknown_or_hidden_rows(){
        use client::StoreOsCoverage as C;
        let mut m=sample_model(LibraryTab::GreatOnDeck);
        m.games.clear();m.counts.great_on_deck=0;
        for coverage in [C::Unknown,C::Loading,C::Incomplete,C::Stale]{
            m.counts.steamos_coverage=coverage;
            assert_eq!(m.counts.display_count(LibraryTab::GreatOnDeck),None);
            assert!(compatibility_empty(coverage).is_some());
            assert_eq!(m.counts.display_count(LibraryTab::Installed),Some(3));
            m.counts.great_on_deck=2; // known visible rows, not total coverage
            assert_eq!(m.counts.display_count(LibraryTab::GreatOnDeck),None);
        }
        m.counts.steamos_coverage=C::Complete;m.counts.great_on_deck=0;
        assert_eq!(m.counts.display_count(LibraryTab::GreatOnDeck),Some(0));
        assert!(compatibility_empty(C::Complete).is_none());
        m.counts.great_on_deck=2;
        assert_eq!(m.counts.display_count(LibraryTab::GreatOnDeck),Some(2));
    }

    #[test]
    fn w52_soundtrack_six_square_flow_metrics_and_scaling(){
        let m=sample_model(LibraryTab::Soundtracks);
        for scale in [1.38,1.42] {
            let view=Rect::from_min_size(pos2(0.0,0.0),vec2(1920.0,936.0));
            let auto=standard_auto_library_grid(view,scale,true,&m).unwrap();
            let shelf=shelf_grid_for_model(view,scale,1.0,&m,Some(auto));
            let css=view.width()/super::super::library_material_paint::INSTALLED_RECENT_CONTENT_WIDTH;
            assert_eq!(auto.cols,6);
            assert!((shelf.width-shelf.height).abs()<0.01);
            assert!((shelf.width-172.0*css).abs()<0.1);
            assert!((shelf.width+shelf.gap-218.0*css).abs()<1.0);
            assert!((shelf.edge-46.0*css).abs()<1.0);
            assert!((shelf.top(98.0*css)-148.5*css).abs()<0.1);
            assert!((shelf.row_gap-42.0*css).abs()<0.01);
            assert!(shelf.installed_recent_css.is_none()); // square source, never portrait path
        }
    }

    #[test]
    fn w49_auto_cover_fit_is_scoped_to_an_ordinary_wide_gallery() {
        let view = Rect::from_min_size(pos2(11.0, 72.0), vec2(1920.0, 936.0));
        let near = |actual: f32, expected: f32| {
            assert!((actual - expected).abs() < 1.0, "{actual} vs {expected}");
        };
        for tab in [LibraryTab::Installed,LibraryTab::AllGames,LibraryTab::GreatOnDeck,LibraryTab::Soundtracks] {
            let model = sample_model(tab);
            for scale in [1.38, 1.42] {
                assert_eq!(compute_library_grid_metrics(view, scale).cols, 7);
                let grid = standard_auto_library_grid(view, scale, true, &model).unwrap();
                assert_eq!(grid.cols, 6);
                near(grid.gutter, 65.0);
                near(grid.card_w, 244.0);
                near(grid.card_h,if tab==LibraryTab::Soundtracks{244.0}else{366.0});
                near(grid.gap, 65.5);
                near(2.0 * grid.gutter + 6.0 * grid.card_w + 5.0 * grid.gap, view.width());
                let fractional = Rect::from_min_size(view.min, view.size() / scale);
                let logical = standard_auto_library_grid(fractional, 1.0, true, &model).unwrap();
                assert_eq!(logical.cols, 6);
                near(logical.card_w * scale, grid.card_w);
            }
        }
        let mut model = sample_model(LibraryTab::Installed);
        for scale in [1.0, 1.15, 1.30, 1.38, 1.42, 1.50] {
            assert!(standard_auto_library_grid(view, scale, false, &model).is_none());
        }
        for (w, h, scale) in [(1280.0, 600.0, 1.0), (1920.0, 360.0, 1.38), (2800.0, 936.0, 1.42)] {
            let outside_fit = Rect::from_min_size(view.min, vec2(w, h));
            assert!(standard_auto_library_grid(outside_fit, scale, true, &model).is_none());
        }
        model.active_filter_count = 1;
        assert!(standard_auto_library_grid(view, 1.38, true, &model).is_none());
        model.active_filter_count = 0;
        model.ready_only = true;
        assert!(standard_auto_library_grid(view, 1.38, true, &model).is_none());
        model.ready_only = false;
        model.search_open = true;
        assert!(standard_auto_library_grid(view, 1.38, true, &model).is_none());
        model.search_open = false;
        model.loading_library = true;
        assert!(standard_auto_library_grid(view, 1.38, true, &model).is_none());
        model.loading_library = false;
        for tab in [LibraryTab::Favorites, LibraryTab::Collections] {
            model.active_tab = tab;
            assert!(standard_auto_library_grid(view, 1.38, true, &model).is_none());
        }
    }

    #[test]
    fn w49_auto_and_manual_library_paint_hits_and_prefetch_share_grid_stride() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 56.0), pos2(1920.0, 1020.0));
        let theme = Theme::default();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for (tab, scale, auto, recent, cols) in [
            (LibraryTab::Installed, 1.38, true, true, 6),
            (LibraryTab::AllGames, 1.42, true, true, 6),
            (LibraryTab::AllGames, 1.38, true, false, 6),
            (LibraryTab::AllGames, 1.15, false, false, 8),
            (LibraryTab::AllGames, 1.50, false, false, 6),
        ] {
            let (mut model, _, _) = multirow_fixture(view);
            model.active_tab = tab;
            model.games.truncate(cols * 3);
            if recent {
                model.sort_mode = LibrarySortMode::Recent;
            }
            let auto_grid = standard_auto_library_grid(view, scale, auto, &model);
            let metrics = auto_grid.unwrap_or_else(|| compute_library_grid_metrics(view, scale));
            let u = super::super::gap14::reference(view, 1.0, scale, true).unwrap();
            let shelf = (gap15::candidate(&model)
                || (metrics.cols == 6 && r48_ordinary_recent_candidate(&model)))
                .then(|| shelf_grid_for_model(view, scale, u, &model, auto_grid));
            assert_eq!(metrics.cols, cols);
            let stride = metrics.card_h + metrics.row_gap;
            let plan = LibraryGridPlan::build(&model, metrics.cols, stride, shelf, recent, None, None);
            assert_eq!(plan.row_range(0, 1), 0..cols);
            assert_eq!(plan.row_range(1, 2), cols..2 * cols);
            if let Some(rows) = &plan.shelves {
                assert_eq!(rows.cells()[cols].col, 0);
                assert_eq!(rows.page(Some(cols - 1), true, 1), Some(2 * cols - 1));
            }

            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut page = ui.new_child(egui::UiBuilder::new().max_rect(view));
                page.set_clip_rect(view);
                bp.focus.begin(&page, None, false);
                let mut input = base_draw_input(view, &theme);
                input.scale = scale;
                input.gallery_contrast = Some(false);
                input.standard_auto_grid = auto_grid;
                input.strip_unit = Some(u);
                input.shelf = shelf.map(|grid| gap15::Reference {
                    grid, steam_root: std::path::Path::new(""), runtime: rt.handle(), installed: &[],
                });
                assert_eq!(draw_inner(&mut bp, &mut page, input, &model).1, None);
                let rect = |index: usize| ctx.read_response(model.games[index].focus_id).unwrap().interact_rect;
                let first = rect(0);
                let last = rect(cols - 1);
                let next = rect(cols);
                let close = |actual: f32, expected: f32| {
                    assert!((actual - expected).abs() < 1.0, "{actual} vs {expected}");
                };
                close(first.left(), view.left() + metrics.gutter);
                close(first.width(), metrics.card_w);
                close(last.left() - first.left(), (cols - 1) as f32 * (metrics.card_w + metrics.gap));
                close(last.top(), first.top());
                close(next.left(), first.left());
                close(next.top() - first.top(), stride);
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
        }
    }

    #[test]
    fn w52w_installed_recent_six_column_shelf_matches_dsh44_boxes() {
        let mut model = sample_model(LibraryTab::Installed);
        model.sort_mode = LibrarySortMode::Recent;
        for (width, height, scale) in [(1920., 936., 1.8), (2560., 1248., 2.4)] {
            let view = Rect::from_min_size(pos2(13., 72.), vec2(width, height));
            let m = shelf_metrics_for_model(view, scale, &model);
            let css = width / 1353.5;
            let near = |value: f32, expected: f32| {
                assert!((value / css - expected).abs() <= 0.5, "{value} / {css} vs {expected}");
            };
            assert_eq!(m.cols, 6);
            near(m.card_w, 172.);
            near(m.card_h, 258.);
            near(m.gap, 45.9);
            near(m.gutter, 46.);
            for (col, x) in [46., 264., 482., 699.5, 917.5, 1135.5].into_iter().enumerate() {
                near(m.gutter + col as f32 * (m.card_w + m.gap), x);
            }
            let gallery = shelf_grid_for_model(view, scale, width / 1920., &model, None);
            let tabs_bottom = view.top() + 98. * css;
            let first = gallery.top(tabs_bottom);
            let rows = gap15::ShelfRows::pack(gallery, m.cols, [gap15::Section::Recent; 7]);
            near(first - view.top(), 148.5);
            near(first + rows.headings()[0].1 - view.top(), 121.25);
            near(rows.cells()[6].y - rows.cells()[0].y, 300.);
            assert!((2.0 * m.gutter + 6.0 * m.card_w + 5.0 * m.gap - width).abs() < 0.01);
        }
    }

    #[test]
    fn re5_library_tab_labels_carry_all_official_tokens_and_uppercase() {
        let expected = [
            "#LibraryTab_SteamOSCompatibleGames", "#LibraryTab_AllGames",
            "#LibraryTab_Installed", "#LibraryTab_Favorites", "#LibraryTab_RemotePlay",
            "#LibraryTab_Collections", "#LibraryTab_NonSteam", "#LibraryTab_Soundtracks",
        ];
        for (tab, token) in LibraryTab::ALL.into_iter().zip(expected) {
            assert_eq!(tab.official_token(), token);
            assert_eq!(i18n::steam_loc_upper("#Aurora_Unknown_Fallback_Check", "Non-Steam"), "NON-STEAM");
            let label = tab.label().to_uppercase();
            assert!(!label.is_empty());
            assert_eq!(label, i18n::steam_loc_upper(token, &tab.label()));
            assert_eq!(label, label.to_uppercase());
        }
    }

    #[test]
    fn re6_library_tabs_and_recent_dates_match_five_locale_rules() {
        use i18n::Lang::*;
        for (lang, names, short, long, today, yesterday) in [
            (English, ["SteamOS Compatible","All Games","Installed","Favorites","Great For Remote Play","Collections","Non-Steam","Soundtracks"], "16 Dec", "16 Dec 2025", "Today", "Yesterday"),
            (SimplifiedChinese, ["兼容 SteamOS","所有游戏","已安装","收藏","超适合远程畅玩","合集","非 Steam","原声音轨"], "12月16日", "2025年12月16日", "今天", "昨天"),
            (Russian, ["Поддерживаются на SteamOS","Все игры","Установлено","Избранное","Отлично с Remote Play","Коллекции","Сторонние","Cаундтреки"], "16 дек.", "16 дек. 2025", "Сегодня", "Вчера"),
            (French, ["Compatible avec SteamOS","Tous vos jeux","Installés","Favoris","Parfaits pour Steam Remote Play","Collections","Non Steam","Bandes-son"], "16 déc.", "16 déc. 2025", "aujourd'hui", "hier"),
            (Spanish, ["Compatibles con SteamOS","Todos los juegos","Instalados","Favoritos","Perfectos para Remote Play","Colecciones","Fuera de Steam","Bandas sonoras"], "16 dic", "16 dic 2025", "Hoy", "Ayer"),
        ] {
            crate::builtin::with_language(lang, || {
                let labels = LibraryTab::ALL.map(LibraryTab::label);
                assert_eq!(labels.each_ref().map(String::as_str), names);
                assert_eq!(format_recent_calendar_date(2026, 12, 16, false), short);
                assert_eq!(format_recent_calendar_date(2025, 12, 16, true), long);
                let day = RecentCalendarDay { year: 2026, month: 12, day: 16 };
                assert_eq!(relative_recent_day(day, day).as_deref(), Some(today));
                assert_eq!(relative_recent_day(day, day.next_day()).as_deref(), Some(yesterday));
            });
        }
    }

    #[test]
    fn w52_library_demo_badge_needs_current_typed_game_and_never_title_or_shortcut() {
        use client::{Event, Link};
        let mut game = sample_games().remove(0);
        let app = game.app_id;
        let shortcut = 0x8000_2101;
        let mut state = client::state::State::default();
        let login = |owner| Event::LoggedIn { steam_id: owner, account: "synthetic".into() };
        let receipt = |owner, epoch, turn, apps: Option<&[AppId]>| Event::CurrentCatalogLicense(
            client::CurrentCatalogLicense { owner, epoch, turn,
                apps: apps.map(|ids| std::sync::Arc::new(ids.iter().copied().collect())) });
        let row = |id, kind: &str, parent| model::OwnedApp {
            app_id: id, kind: kind.into(), parent, name: "Synthetic title".into(), ..Default::default()
        };
        let ids = [app, shortcut];
        state.apply(&login(7));
        state.apply(&Event::Link(Link::Online));
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 1 });
        state.apply(&Event::Apps(vec![row(app, "demo", Some(app + 1)), row(shortcut, "demo", Some(app))]));
        assert!(!live_card_badges(None, &game).demo);
        assert!(!live_card_badges(Some(&state), &game).demo, "metadata alone is not current receipt");
        state.apply(&receipt(7, 1, 1, None));
        state.apply(&receipt(8, 1, 1, Some(&ids)));
        assert!(!live_card_badges(Some(&state), &game).demo);
        state.apply(&receipt(7, 1, 1, Some(&ids)));
        assert!(live_card_badges(Some(&state), &game).demo);
        let mut other = game.clone();
        other.app_id = shortcut;
        assert!(!live_card_badges(Some(&state), &other).demo);
        other.app_id = app + 2;
        assert!(!live_card_badges(Some(&state), &other).demo);
        game.soundtrack = true;
        assert!(!live_card_badges(Some(&state), &game).demo);
        game.soundtrack = false;
        game.title = "Synthetic DEMO title without evidence".into();
        for kind in ["game", "music", "tool", "", "demo_something"] {
            let value = state.apps.as_mut().unwrap().get_mut(&app).unwrap();
            value.kind = kind.into();
            assert!(!live_card_badges(Some(&state), &game).demo);
        }
        for parent in [None, Some(0), Some(app)] {
            let value = state.apps.as_mut().unwrap().get_mut(&app).unwrap();
            value.kind = "demo".into();
            value.parent = parent;
            assert!(!live_card_badges(Some(&state), &game).demo);
        }
        state.apps.as_mut().unwrap().get_mut(&app).unwrap().parent = Some(app + 1);
        assert!(live_card_badges(Some(&state), &game).demo);
        state.apps.as_mut().unwrap().get_mut(&app).unwrap().app_id = app + 3;
        assert!(!live_card_badges(Some(&state), &game).demo, "miskeyed metadata is not same app");
        state.apps.as_mut().unwrap().get_mut(&app).unwrap().app_id = app;
        state.apply(&receipt(7, 1, 2, None));
        assert!(!live_card_badges(Some(&state), &game).demo, "refresh retires old proof");
        state.apply(&receipt(7, 1, 1, Some(&ids)));
        assert!(!live_card_badges(Some(&state), &game).demo);
        state.apply(&receipt(7, 1, 2, Some(&ids)));
        assert!(live_card_badges(Some(&state), &game).demo);
        state.apply(&Event::Link(Link::Offline));
        assert!(!live_card_badges(Some(&state), &game).demo);
        state.apply(&Event::Link(Link::Online));
        state.apply(&login(9));
        state.apply(&Event::LaunchEpoch { owner: 9, epoch: 2 });
        state.apply(&Event::Apps(vec![row(app, "demo", Some(app + 1))]));
        state.apply(&receipt(7, 1, 2, Some(&ids)));
        assert!(!live_card_badges(Some(&state), &game).demo, "new account has no old receipt");
        state.apply(&receipt(9, 2, 1, None));
        state.apply(&receipt(9, 2, 1, Some(&[app])));
        assert!(live_card_badges(Some(&state), &game).demo);
    }

    #[test]
    fn re6_library_family_copy_badges_require_verified_owner_pool_and_paint_both_focus_states() {
        let mut game = sample_games().remove(0);
        let app = game.app_id;
        let fixture = |owners: Vec<u64>, excluded: bool| {
            let mut state = client::state::State::default();
            state.apply(&client::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            state.apply(&client::Event::Link(client::Link::Online));
            let family = model::FamilyStatus {
                role: model::FamilyRole::Adult,
                family: Some(model::Family {
                    id: 42,
                    shared_available: true,
                    members: [7, 8, 9].into_iter().map(|steam_id| model::FamilyMember {
                        steam_id, role: model::FamilyRole::Adult, ..Default::default()
                    }).collect(),
                    shared: vec![model::SharedApp { app_id: app, owners, excluded, ..Default::default() }],
                    ..Default::default()
                }),
                ..Default::default()
            };
            state.apply(&client::Event::Family { steam_id: 7, result: Ok(family) });
            state
        };
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(400.0, 600.0));
        let card = Rect::from_min_size(pos2(40.0, 70.0), vec2(180.0, 270.0));
        assert_eq!(game.family_copy_count(None), 0);
        for (owners, excluded, expected) in [
            (vec![8], false, None), (vec![8, 9], false, Some(2)),
            (vec![7, 8, 9], false, Some(3)), (vec![8, 99], false, None),
            (vec![8, 9], true, None),
        ] {
            let mut state = fixture(owners, excluded);
            // Membership/ownership alone, missing connection identity, and an
            // omitted app cannot prove availability. An authenticated idle row can.
            assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None);
            state.apply(&client::Event::FamilyRunningApps {
                steam_id: 7, family_id: 42, apps: vec![model::FamilyRunningApp { app_id: app, playing_members: vec![] }],
            });
            assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None,
                "an unbound occupancy report cannot authorize a copy badge");
            // Same synthetic public connection event as the client family fixtures.
            state.apply(&client::Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
            assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None,
                "issuing a connection key cannot retroactively trust the old report");
            state.apply(&client::Event::FamilyRunningApps {
                steam_id: 7, family_id: 43, apps: vec![model::FamilyRunningApp { app_id: app, playing_members: vec![] }],
            });
            assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None,
                "a different family cannot authorize a copy badge");
            state.apply(&client::Event::FamilyRunningApps {
                steam_id: 7, family_id: 42, apps: vec![],
            });
            assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None,
                "an omitted app cannot authorize a copy badge");
            state.apply(&client::Event::FamilyRunningApps {
                steam_id: 7, family_id: 42, apps: vec![model::FamilyRunningApp { app_id: app, playing_members: vec![] }],
            });
            let badges = live_card_badges(Some(&state), &game);
            assert_eq!(badges.standard.group_count, expected);
            for focused in [false, true] {
                let ctx = egui::Context::default();
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    gallery_paint::paint_live_card_decorations(ui.painter(), card, 1.0,
                        gallery_paint::RecentCardDecor { focused, rim: None, badges: badges.standard, date: None, reserve_date_strip: false }, None);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                let shapes = flatten_clipped_shapes(&out.shapes);
                let drawn_card = if focused {
                    crate::bigpicture::steam_ui::library_material_paint::focused_compositor_rect(card, 1.0)
                } else {
                    card
                };
                let center = drawn_card.left_bottom() + vec2(15.75, -15.75);
                assert_eq!(shapes.iter().filter(|shape| matches!(shape, egui::Shape::Circle(c)
                    if c.center.distance(center) < 0.1 && (c.radius - 11.75).abs() < 0.1)).count(), usize::from(expected.is_some()));
                if let Some(count) = expected {
                    assert!(shapes.iter().any(|shape| matches!(shape, egui::Shape::Text(text)
                        if text.galley.text() == count.to_string())));
                }
            }
            state.apply(&client::Event::Link(client::Link::Offline));
            assert_eq!(game.family_copy_count(Some(&state)), 0);
        }
        let mut state = fixture(vec![8, 9], false);
        state.apply(&client::Event::InventoryAccess { owner: 8, key: std::sync::Arc::new(()) });
        state.apply(&client::Event::FamilyRunningApps {
            steam_id: 7, family_id: 42, apps: vec![model::FamilyRunningApp { app_id: app, playing_members: vec![] }],
        });
        assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None,
            "a different owner's connection cannot authorize a copy badge");
        state.apply(&client::Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        state.apply(&client::Event::FamilyRunningApps {
            steam_id: 7, family_id: 42, apps: vec![],
        });
        assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None);
        state.apply(&client::Event::FamilyRunningApps {
            steam_id: 7, family_id: 42, apps: vec![model::FamilyRunningApp { app_id: app, playing_members: vec![] }],
        });
        assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, Some(2));
        game.soundtrack = true;
        assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None);
        game.soundtrack = false;
        state.apply(&client::Event::InventoryAccess { owner: 7, key: std::sync::Arc::new(()) });
        assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, None,
            "a replaced live connection retires the previous occupancy badge");
        state.apply(&client::Event::FamilyRunningApps {
            steam_id: 7, family_id: 42, apps: vec![model::FamilyRunningApp { app_id: app, playing_members: vec![] }],
        });
        assert_eq!(live_card_badges(Some(&state), &game).standard.group_count, Some(2));
        state.apply(&client::Event::LoggedIn { steam_id: 9, account: "other".into() });
        assert_eq!(game.family_copy_count(Some(&state)), 0);
    }

    #[test]
    fn re5_remote_inventory_override_hides_legacy_store_tag_count() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.,1080.));
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::AllGames);
        model.counts.remote_play = 400; // legacy model's local Store tags
        let mut bp=BigPicture::default();
        let mut out = ctx.run_ui(egui::RawInput {screen_rect:Some(screen), ..Default::default()}, |ui| {
            bp.focus.begin(ui,None,false);
            let mut input = base_draw_input(screen, &theme);
            input.remote_active_count = Some(0);
            draw_inner(&mut bp,ui,input,&model);
            assert!(!bp.focus.exists(LibraryTab::RemotePlay.id()));
            assert!(bp.focus.exists(LibraryTab::AllGames.id()));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w99_recent_rail_aligns_seven_and_eight_live_categories() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let css = screen.width() / gallery_paint::RECENT_REFERENCE_WIDTH;
        let view = Rect::from_min_max(pos2(0.0, 40.0 * css), pos2(1920.0, 1020.0));
        let theme = Theme::default();
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let recent = t!("Recent");
        let close = |actual: f32, target: f32, tolerance: f32| {
            assert!((actual - target).abs() <= tolerance, "{actual} vs {target}");
        };
        let mut previous_heading = None;
        for remote_play in [0, 19] {
            let ctx = egui::Context::default();
            let mut model = sample_model(LibraryTab::AllGames);
            model.counts.remote_play = remote_play;
            model.sort_mode = LibrarySortMode::Recent;
            model.games[0].last_played_unix = Some(1_730_000_000);
            model.games.truncate(1);
            let tabs = model.counts.visible_tabs(model.active_tab);
            assert_eq!(tabs.len(), if remote_play == 0 { 7 } else { 8 });
            assert_eq!(shelf_metrics_for_model(view, 1.8, &model).cols, 6);
            let grid = shelf_grid_for_model(view, 1.8, 1.0, &model, None);
            assert_eq!(grid.installed_recent_css, Some(css));

            let mut bp = BigPicture::default();
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut page = ui.new_child(egui::UiBuilder::new().max_rect(view));
                page.set_clip_rect(view);
                bp.focus.begin(&page, None, false);
                let mut input = base_draw_input(view, &theme);
                input.scale = 1.8;
                input.wall_unix = model.games[0].last_played_unix;
                input.gallery_contrast = Some(false);
                input.strip_unit = Some(grid.u);
                input.shelf = Some(gap15::Reference {
                    grid, steam_root: std::path::Path::new(""), runtime: rt.handle(), installed: &[],
                });
                let (_, action) = draw_inner(&mut bp, &mut page, input, &model);
                assert_eq!(action, None);
                assert!(tabs.iter().all(|tab| bp.focus.exists(tab.id())));
                assert_eq!(bp.focus.exists(LibraryTab::RemotePlay.id()), remote_play != 0);
                let first = ctx.read_response(model.games[0].focus_id).unwrap().interact_rect;
                close(first.top(), 148.5 * css, 1.0);
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);

            let shapes = flatten_clipped_shapes(&frame.shapes);
            let pill = shapes.iter().find_map(|shape| match shape {
                Shape::Rect(r) if r.fill == SpPalette::SURFACE_TRANSLUCENT_15
                    && r.rect.top() < 98.0 * css => Some(r.rect),
                _ => None,
            }).expect("active Library tab pill");
            close(pill.top(), 52.0 * css, 1.0);
            close(pill.bottom(), 86.0 * css, 1.0);
            let mut heading_glyphs: Vec<(f32, &str, f32)> = shapes.iter().filter_map(|shape| match shape {
                Shape::Text(text) if text.pos.y >= 98.0 * css && text.pos.y < 148.5 * css => {
                    Some((text.pos.x, text.galley.text(), text.pos.y + text.galley.size().y * 0.5))
                }
                _ => None,
            }).collect();
            heading_glyphs.sort_by(|a, b| a.0.total_cmp(&b.0));
            let heading_text: String = heading_glyphs.iter().map(|(_, s, _)| *s).collect();
            let expected_heading = if cfg!(unix) { recent } else { t!("Unknown") };
            assert!(
                heading_text.eq_ignore_ascii_case(expected_heading),
                "first Recent section heading expected {:?}, got {:?}",
                expected_heading,
                heading_text
            );
            let heading = heading_glyphs[0].2;
            close(heading, 121.25 * css, 3.0);
            if let Some(previous) = previous_heading {
                close(heading, previous, 0.01);
                assert!(shapes.iter().any(|shape|
                    matches!(shape, Shape::Text(t) if t.galley.text() == "19" && t.pos.y < 98.0 * css)),
                    "the eighth category's real count must remain visible");
            }
            previous_heading = Some(heading);
        }
    }

    #[test]
    fn w52w_installed_recent_shelf_keeps_zoom_search_and_other_views() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920., 936.));
        let baseline = shelf_metrics(view, 1.8);
        let mut model = sample_model(LibraryTab::Installed);
        let check_legacy = |model: &LibraryModel| {
            assert_eq!(shelf_metrics_for_model(view, 1.8, model), baseline);
            assert_eq!(shelf_grid_for_model(view, 1.8, 1.0, model, None).top(186.), 281.);
        };
        check_legacy(&model); // Name sort.
        model.sort_mode = LibrarySortMode::Recent;
        model.active_filter_count = 1;
        check_legacy(&model);
        model.active_filter_count = 0;
        model.search_open = true;
        check_legacy(&model);
        model.search_open = false;
        let narrow = Rect::from_min_size(Pos2::ZERO, vec2(1280., 640.));
        let reflow = shelf_metrics(narrow, 1.0);
        assert_eq!(reflow.cols, 5);
        assert_eq!(shelf_metrics_for_model(narrow, 1.0, &model), reflow);
        assert_eq!(shelf_grid_for_model(narrow, 1.0, 1.0, &model, None).top(186.), 281.);
        for tab in [LibraryTab::Collections, LibraryTab::RemotePlay, LibraryTab::Soundtracks, LibraryTab::NonSteam] {
            model.active_tab = tab;
            check_legacy(&model);
        }
    }

    #[test]
    fn w52cl_r48_ordinary_recent_tabs_share_measured_six_column_shelf() {
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1920., 936.));
        let mut model = sample_model(LibraryTab::Installed);
        model.sort_mode = LibrarySortMode::Recent;
        let installed = shelf_metrics_for_model(view, 1.8, &model);
        assert_eq!(installed.cols, 6);
        for tab in [LibraryTab::GreatOnDeck, LibraryTab::AllGames,
                    LibraryTab::Favorites, LibraryTab::Installed] {
            model.active_tab = tab;
            assert!(r48_ordinary_recent_candidate(&model));
            assert_eq!(shelf_metrics_for_model(view, 1.8, &model), installed);
            let gallery = shelf_grid_for_model(view, 1.8, 1.0, &model, None);
            assert!(gallery.installed_recent_css.is_some());
            model.loading_library = true;
            assert!(!r48_ordinary_recent_candidate(&model));
            assert!(measured_recent_css(view, 6, &model).is_none());
            model.loading_library = false;
            model.active_filter_count = 1;
            assert!(!r48_ordinary_recent_candidate(&model));
            model.active_filter_count = 0;
            model.search_query = "search".into();
            assert!(!r48_ordinary_recent_candidate(&model));
            model.search_query.clear();
            assert!(measured_recent_css(view, 5, &model).is_none());
        }
        model.games.clear();
        assert!(!r48_ordinary_recent_candidate(&model));
    }

    #[test]
    fn shelf_focus_border_uses_cover_origin_and_excludes_date_at_any_size() {
        for (width, height, scale) in [(1280., 720., 1.), (1920., 1080., 1.8), (2560., 1440., 2.)] {
            let view = Rect::from_min_size(pos2(13.,27.), vec2(width,height));
            let m = shelf_metrics(view, scale);
            let left = view.left() + library_page_gutter(width, scale);
            assert!((view.left() + m.gutter - left).abs() < 0.001);
            assert!((2.*m.gutter + m.cols as f32*m.card_w + (m.cols-1) as f32*m.gap - width).abs() < 0.01);
            for col in 0..m.cols {
                let cover = Rect::from_min_size(pos2(left + col as f32*(m.card_w+m.gap), 120.), vec2(m.card_w,m.card_h));
                let date = recent_date_strip_rect(cover, 22.);
                let ctx = egui::Context::default();
                let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                    paint_cover_focus(ui.painter(), cover, view, scale, false);
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
                assert!(frame.shapes.iter().any(|s| matches!(&s.shape, egui::Shape::Rect(r)
                    if r.rect == cover && r.stroke_kind == StrokeKind::Inside && s.clip_rect.bottom() <= date.top())));
            }
        }
    }

    // Bridge the existing offline Library card fixture into the production
    // snapshot handoff. The same egui Context and renderer own every frame.
    #[test]
    fn m33i_library_loaded_cover_survives_tab_exit_until_retired() {
        for (lang, title) in [
            (i18n::Lang::English, "Offline synthetic Library title"),
            (i18n::Lang::SimplifiedChinese, "离线合成库卡片标题"),
        ] {
            crate::builtin::with_language(lang, || {
                for dpr in [1.0, 1.42, 1.5] {
                    for hz in [60.0, 120.0] {
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let theme = Theme::default();
                        let mut model = sample_model(LibraryTab::Installed);
                        model.games.truncate(1);
                        model.games[0].title = title.into();
                        let (handle, _) = install_fixture_covers(&ctx, &[
                            (model.games[0].app_id, FixtureArt::Ready, FixtureArt::Missing),
                        ]);
                        let cover = handle.id();
                        let mut bp = BigPicture::default();
                        bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                        let screen = Rect::from_min_size(pos2(13.25, 27.5), vec2(1280.0, 720.0));
                        let scale = bp.compute_scale(&ctx, screen, 1.0);
                        let view = screen.shrink2(vec2(0.0, chrome::header_height(screen, scale)));
                        let body = Rect::from_min_max(
                            pos2(view.left(), view.bottom() - gallery_body_height(view, scale)), view.max,
                        );
                        let metrics = shelf_metrics(view, scale);
                        let scope = Some(Id::new("synthetic-native-library"));
                        let key = Id::new("m33i-native-card-tab-motion");
                        let mut source_rect = None;
                        let mut source_uv = None;
                        let mut handle = Some(handle);
                        for (tick, draw_cover, retire) in [(-2, true, false), (-1, true, false), (0, true, false), (1, false, false), (2, false, true)] {
                            if retire { drop(handle.take()); }
                            let time = 1.0 + f64::from(tick) / hz;
                            let mut input = egui::RawInput {
                                screen_rect: Some(screen), time: Some(time), ..Default::default()
                            };
                            input.viewports.entry(egui::ViewportId::ROOT).or_default()
                                .native_pixels_per_point = Some(dpr);
                            let mut first = true;
                            let mut output = ctx.run_ui(input, |ui| {
                                if !std::mem::take(&mut first) { return; }
                                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                                child.set_clip_rect(body);
                                let tab = u32::from(!draw_cover);
                                let (motion, _) = BodyPaint::begin(
                                    &child, key, scope, None, view, body, time, tab,
                                    (tick == 0).then_some((1, 1.0)), false,
                                );
                                if draw_cover {
                                    bp.focus.current = Some(model.games[0].focus_id);
                                    bp.focus.begin(&child, None, false);
                                    let input = base_draw_input(view, &theme);
                                    draw_capsule_grid(
                                        &mut bp, &child, view.left() + metrics.gutter,
                                        body.top() + 0.02 * metrics.card_h, view.width() - 2.0 * metrics.gutter,
                                        body, &input, &metrics, &model, scale,
                                    );
                                } else {
                                    child.painter().rect_filled(body.shrink(10.0), 0.0, Color32::YELLOW);
                                }
                                if let Some(motion) = motion { motion.finish(&child, false); }
                            });
                            textures.with_frame(&mut output, |frame, out| {
                                let art = out.shapes.iter().find_map(|c| match &c.shape {
                                    Shape::Rect(r) => r.brush.as_ref()
                                        .filter(|b| b.fill_texture_id == cover)
                                        .map(|b| (r, b.uv, c.clip_rect)),
                                    _ => None,
                                });
                                let meshes = ctx.tessellate(out.shapes.clone(), out.pixels_per_point);
                                let cover_meshes = meshes.iter().filter(|p| matches!(&p.primitive,
                                    egui::epaint::Primitive::Mesh(m) if m.texture_id == cover));
                                if tick <= 0 {
                                    let (r, uv, _) = art.expect("actual capsule grid emitted a loaded Rect brush");
                                    source_rect = Some(r.rect);
                                    source_uv = Some(uv);
                                    assert!(cover_meshes.count() > 0);
                                } else if !retire {
                                    let (r, uv, clip) = art.expect("loaded native capsule was retained");
                                    assert!(r.rect.left() < source_rect.unwrap().left());
                                    assert_eq!(uv, source_uv.unwrap());
                                    // Recorded destination clip never grows into the tab chrome.
                                    assert!(body.contains_rect(clip));
                                    assert!(r.fill.a() > 0 && r.fill.a() < 255);
                                    assert!(cover_meshes.count() > 0);
                                    assert!(frame.image(cover).is_some());
                                } else {
                                    assert!(art.is_none());
                                    assert_eq!(cover_meshes.count(), 0);
                                    assert!(out.shapes.iter().any(|c| matches!(&c.shape, Shape::Rect(r)
                                        if r.fill == Color32::YELLOW && r.rect == body.shrink(10.0))));
                                }
                            });
                        }
                        assert!(textures.image(cover).is_none());
                    }
                }
            });
        }
    }

    #[test]
    fn dock_first_focus_rim_matches_the_actual_textured_cover_not_its_date_hit_box() {
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::AllGames);
        model.games.truncate(1);
        model.sort_mode = LibrarySortMode::Recent;
        model.games[0].last_played_unix = Some(1_797_650_000);
        for (w,h) in [(1280.,720.),(1920.,1080.),(2560.,1440.),(3840.,2160.)] {
            for zoom in [1.,1.25,1.5,1.75,2.] {
                let ctx = egui::Context::default();
                let screen = Rect::from_min_size(pos2(13.25,27.5),vec2(w,h));
                let mut bp = BigPicture::default();
                bp.skin.set_skin(crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode);
                let s = bp.compute_scale(&ctx,screen,zoom);
                let view = screen.shrink2(vec2(0.,chrome::header_height(screen,s)));
                let body = Rect::from_min_max(pos2(view.left(),view.bottom()-gallery_body_height(view,s)),view.max);
                let m = shelf_metrics(view,s);
                let (texture,_) = install_fixture_covers(&ctx,&[(model.games[0].app_id,FixtureArt::Ready,FixtureArt::Missing)]);
                bp.focus.current = Some(model.games[0].focus_id);
                let mut frame = ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()}, |ui| {
                    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                    child.set_clip_rect(body);
                    bp.focus.begin(&child,None,false);
                    let mut input = base_draw_input(view,&theme);
                    input.wall_unix = Some(1_797_739_200);
                    draw_capsule_grid(&mut bp,&child,view.left()+m.gutter,body.top()+0.02*m.card_h,
                        view.width()-2.*m.gutter,body,&input,&m,&model,s);
                });
                crate::test_textures::finish_frame(&ctx, &mut frame);
                let art = frame.shapes.iter().find_map(|s| match &s.shape {
                    Shape::Rect(r) if s.shape.texture_id() == texture.id() => Some(r.rect),
                    _ => None,
                }).expect("first painted portrait");
                let rim = frame.shapes.iter().find(|s| matches!(&s.shape, Shape::Rect(r)
                    if r.stroke.color == SpPalette::FOCUS_BG && r.stroke_kind == StrokeKind::Inside
                        && r.rect == art)).expect("rim on all four artwork edges");
                assert_eq!(rim.clip_rect,art);
                assert!(body.contains_rect(art));
            }
        }
    }

    #[test]
    fn w12_recent_library_date_strip_shares_click_target_without_repacking_cells() {
        let ctx = egui::Context::default();
        let theme = Theme::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1002.0));
        let s = 1.8;
        let top = 281.0; // Fixture isolates card/strip geometry, not live chrome offset.
        let m = compute_library_grid_metrics(view, s);
        let cover = Rect::from_min_size(pos2(m.gutter, top), vec2(m.card_w, m.card_h));
        let mut model = sample_model(LibraryTab::AllGames);
        let now = 1_797_739_200;
        model.sort_mode = LibrarySortMode::Recent;
        model.games[0].last_played_unix = Some(now - 86_400);
        model.games[1].last_played_unix = None;
        model.games[2].last_played_unix = Some(now + 1);
        let covers = model.games.iter().map(|game| (game.app_id, FixtureArt::Ready, FixtureArt::Missing)).collect::<Vec<_>>();
        let (_handle, _) = install_fixture_covers(&ctx, &covers);
        let mut bp = BigPicture::default();
        let expected_app = model.games[0].app_id;
        let frame = |bp: &mut BigPicture, model: &LibraryModel, events| {
            let mut observation = None;
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                child.set_clip_rect(view);
                bp.focus.begin(&child, None, false);
                let mut input = base_draw_input(view, &theme);
                input.wall_unix = Some(now);
                let (bottom, action) = draw_capsule_grid(bp, &child, m.gutter, top,
                    view.width() - 2.0 * m.gutter, view, &input, &m, model, s);
                let hit = |i: usize| child.ctx().read_response(model.games[i].focus_id).expect("live tile").interact_rect;
                observation = Some((bottom, action, hit(0), hit(1), hit(2)));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (observation.unwrap(), flatten_clipped_shapes(&out.shapes))
        };
        let ((bottom, act, known, missing, future), shapes) = frame(&mut bp, &model, vec![]);
        assert_eq!(act, None);
        assert!((known.height() - cover.height() - 45.0).abs() <= 1.0);
        assert!((missing.height() - cover.height()).abs() < 0.1);
        assert_eq!(future.height(), missing.height());
        assert!((bottom - known.bottom()).abs() < 0.1);
        let date = format_recent_card_date(now - 86_400, local_recent_day(now));
        let strip = recent_date_strip_rect(cover, known.height() - cover.height());
        assert!(shapes.iter().any(|s| matches!(s, Shape::Text(t)
            if t.galley.text() == date.as_ref() && strip.contains(t.pos) && t.pos.y > cover.bottom())));
        let point = strip.center();
        let button = |pressed| egui::Event::PointerButton {
            pos: point, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        for events in [vec![egui::Event::PointerMoved(point)], vec![button(true)]] {
            let ((_, action, _, _, _), _) = frame(&mut bp, &model, events);
            assert!(action.is_none());
        }
        let ((_, action, _, _, _), _) = frame(&mut bp, &model, vec![button(false)]);
        assert_eq!(action, Some(LibraryAction::OpenGame(expected_app)));
        model.sort_mode = LibrarySortMode::Title;
        let ((plain_bottom, _, plain, _, _), shapes) = frame(&mut bp, &model, vec![]);
        assert!((plain.height() - cover.height()).abs() < 0.1);
        assert!((plain_bottom - cover.bottom()).abs() < 0.1);
        assert!(!shapes.iter().any(|s| matches!(s, Shape::Text(t) if t.galley.text() == date.as_ref())));
        model.sort_mode = LibrarySortMode::Recent;
        model.active_filter_count = 1;
        let ((_, _, filtered, _, _), _) = frame(&mut bp, &model, vec![]);
        assert_eq!(filtered, plain);
    }

    #[test]
    fn w17_recent_gallery_padding_targets_big_view_without_shifting_name_or_filter() {
        let view = Rect::from_min_max(pos2(0.0, 72.0), pos2(1920.0, 1008.0));
        let s = 1.8;
        let (lead, tail) = recent_gallery_padding(view, s, true);
        let plain = view.top() + (SpMetrics::LIBRARY_TAB_BAR_HEIGHT + 4.0) * s;
        let title = plain + lead + FILTER_HEADER_HEIGHT_PX * s * 0.5;
        let cover = plain + lead + FILTER_HEADER_HEIGHT_PX * s + 8.0 * s + tail;
        assert!((title - 230.0).abs() < 1.0);
        assert!((cover - 281.0).abs() < 1.0);
        assert_eq!(recent_gallery_padding(view, s, false), (0.0, 0.0));
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 240.0));
        let (a, b) = recent_gallery_padding(compact, s, true);
        assert!(a + b > 0.0 && a + b < lead + tail);
    }

    #[test]
    fn w17_sort_picker_fits_ten_full_rows_at_reference_and_scrolls_when_short() {
        let layout = |w, height, s| {
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, height));
            let screen = Rect::from_min_max(screen.min, pos2(w, height - chrome::footer_height(screen, s)));
            let bounds = Rect::from_min_max(pos2(0.0, chrome::header_height(screen, s)), screen.max);
            sort_menu_viewport(bounds, screen, s)
        };
        let (wide, row) = layout(1920.0, 1080.0, 1.8);
        assert!((wide.left() - 695.0).abs() < 2.0);
        assert!((wide.top() - 105.0).abs() < 2.0);
        assert!((wide.height() - row * 10.0).abs() < 0.01,
            "at the reference all row pads fit, not just their labels");
        assert!(row >= paint::MIN_HIT_TARGET_PX && (row - 91.0).abs() < 2.0);
        let (small, row) = layout(640.0, 360.0, 1.3);
        assert_eq!(row, paint::row_height(50.5, 1.3));
        assert!(small.height() > row * 2.0 && small.height() < row * 10.0);
    }

    // Actual chrome subtraction at a constant 1920 x 1080 framebuffer;
    // egui takes logical points here, not physical pixels.
    fn w34_sort_density_scene(ppp: f32) -> (Rect, Rect, Rect, f32) {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0) / ppp);
        let scale = 1.8 / ppp;
        let drawer = Rect::from_min_max(
            full.min, pos2(full.right(), full.bottom() - chrome::footer_height(full, scale)),
        );
        let bounds = Rect::from_min_max(
            pos2(drawer.left(), drawer.top() + chrome::header_height(drawer, scale)), drawer.max,
        );
        (full, drawer, bounds, scale)
    }

    fn w34_sort_density_frame(
        ctx: &egui::Context, state: &mut LibraryFilterDrawerState, ppp: f32,
        events: Vec<egui::Event>, mut observe: impl FnMut(&Ui, &LibraryFilterDrawerState),
    ) -> (Option<LibraryAction>, bool) {
        let (full, drawer, _, scale) = w34_sort_density_scene(ppp);
        let mut raw = egui::RawInput { screen_rect: Some(full), events, ..Default::default() };
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(ppp);
        let mut result = (None, false);
        let mut out = ctx.run_ui(raw, |ui| {
            assert_eq!(ui.ctx().pixels_per_point(), ppp);
            let frame = ui.ctx().cumulative_frame_nr();
            ui.data_mut(|d| d.insert_temp(Id::unique("bp-f4-host-ui-contrast"), (frame, false)));
            result = draw_sort_menu(state, ui, drawer, scale, LibrarySortMode::Title, true);
            observe(ui, state);
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
        result
    }

    fn assert_w34_sort_physical(actual: f32, expected: f32) {
        // Subpixel float conversion only; a one-pixel drift must still fail.
        assert!((actual - expected).abs() < 0.001, "physical edge: {actual} != {expected}");
    }

    #[test]
    fn w201_f4_seven_touch_edges_follow_measured_frames_at_two_dpis() {
        for (ppp, use_reference) in [(1.0, true), (1.5, true), (2.0, false)] {
            let (_, drawer, bounds, scale) = w34_sort_density_scene(ppp);
            let measured = sort_picker_reference_geometry(bounds, drawer, scale, ppp)
                .expect("valid measured geometry, independent of hit-target policy");
            let reference = sort_picker_reference(bounds, drawer, scale, ppp);
            assert_eq!(reference.is_some(), use_reference);
            let edges = [145., 213., 281., 349., 417., 485., 553., 622.];
            for i in 0..7 {
                let row = SortPickerRow::new(measured.card, i, measured.row_h, 0., Some(measured));
                assert_w34_sort_physical(row.rect.top() * ppp, edges[i]);
                assert_w34_sort_physical(row.rect.bottom() * ppp, edges[i + 1]);
                assert_eq!(row.rect.height() >= paint::MIN_HIT_TARGET_PX, use_reference);
            }

            let ctx = egui::Context::default();
            let mut state = LibraryFilterDrawerState::sort_menu(0.0);
            state.w08_controls = true;
            let mut point = None;
            assert_eq!(w34_sort_density_frame(&ctx, &mut state, ppp, vec![], |ui, state| {
                let receipt = state.sort_choice_painted.as_ref().expect("settled production paint");
                for (i, entry) in SORT_MENU_ENTRIES[..7].iter().copied().enumerate() {
                    let target = ui.ctx().read_response(entry.id()).expect("registered real sort row").interact_rect;
                    let painted = receipt.rows.iter().find(|row| row.entry == entry).expect("full painted row");
                    assert_eq!(target, painted.rect);
                    assert!(receipt.scope.clip.contains_rect(target));
                    assert!(target.height() >= paint::MIN_HIT_TARGET_PX);
                    if let Some(r) = reference {
                        assert_eq!(target, SortPickerRow::new(r.card, i, r.row_h, 0., Some(r)).rect);
                    } else {
                        assert!(target.height() > measured.row_h, "2x uses the larger fallback target");
                    }
                    if i == 6 {
                        point = Some(pos2(target.center().x, target.bottom() - ppp.recip()));
                    }
                }
            }), (None, false));
            let at = point.expect("seven full live touch rows");
            let edge = |pressed| egui::Event::PointerButton {
                pos: at, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
            };
            let touch = |phase| egui::Event::Touch {
                device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos: at, force: None,
            };
            assert_eq!(w34_sort_density_frame(&ctx, &mut state, ppp, vec![
                egui::Event::PointerMoved(at), touch(egui::TouchPhase::Start), edge(true),
            ], |_, _| {}), (None, false));
            assert_eq!(w34_sort_density_frame(&ctx, &mut state, ppp, vec![
                touch(egui::TouchPhase::End), edge(false),
            ], |_, _| {}), (Some(LibraryAction::SetSort(LibrarySortMode::AddedDate)), true));
            assert_eq!(w34_sort_density_frame(&ctx, &mut state, ppp, vec![edge(false)], |_, _| {}), (None, true));
        }
    }

    #[test]
    fn w201_f4_fps_ink_does_not_choose_the_generic_modal_or_leak_into_next_frame() {
        let ctx = egui::Context::default();
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let drawer = Rect::from_min_max(full.min, pos2(1920., 1008.));
        for actual in [Some(false), None, Some(true)] {
            let mut state = LibraryFilterDrawerState::sort_menu(0.);
            let mut out = ctx.run_ui(egui::RawInput {screen_rect: Some(full), ..Default::default()}, |ui| {
                ui.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), true));
                if let Some(high) = actual {
                    let frame = ui.ctx().cumulative_frame_nr();
                    ui.data_mut(|d| d.insert_temp(Id::unique("bp-f4-host-ui-contrast"), (frame, high)));
                }
                assert_eq!(w201_sort_chrome_unit(ui, full, 1.8).is_some(), actual == Some(false));
                assert_eq!(draw_sort_menu(&mut state,ui,drawer,1.8,LibrarySortMode::Title,true), (None,false));
                let r = state.focus.focused().unwrap().0;
                assert_eq!(r.left()==762. && r.top()==145., actual==Some(false));
            }); crate::test_textures::finish_frame(&ctx, &mut out);
        }
    }

    #[test]
    fn w196_gap16_f4_seven_focus_steps_preserve_saved_choice() {
        let ctx = egui::Context::default();
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        // W34 now uses the official 48 CSS pitch and a distinct Cancel row
        // in this standard, non-high-contrast production path.
        let edges = [145., 213., 281., 349., 417., 485., 553., 622.];
        for (i, entry) in SORT_MENU_ENTRIES[..7].iter().copied().enumerate() {
            if i != 0 { assert!(!state.handle_press(Press::Move(Dir::Down), i as f64)); }
            assert_eq!(w34_sort_density_frame(&ctx, &mut state, 1.0, vec![], |ui, drawn| {
                assert_eq!(drawn.focus.current, Some(entry.id()));
                let actual = drawn.focus.focused().unwrap().0;
                assert_eq!(actual, Rect::from_min_max(pos2(762., edges[i]), pos2(1160., edges[i + 1])));
                assert_eq!(ui.ctx().read_response(entry.id()).unwrap().interact_rect, actual);
                assert_eq!((drawn.scroll.pos, drawn.scroll.target), (0.0, 0.0));
            }), (None, false), "walking focus does not change the saved sort");
        }
        assert!(state.handle_press(Press::B, 8.));
    }

    #[test]
    fn w196_gap16_f3_group_walk_edit_cancel_and_actual_category() {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.,1080.));
        let drawer=Rect::from_min_max(screen.min,pos2(1920.,1008.));
        let model=sample_model(LibraryTab::Installed);
        let mut state=LibraryFilterDrawerState::new(0.);
        let step=|state:&mut LibraryFilterDrawerState,key:Option<Press>|{
            if let Some(k)=key{assert!(!state.handle_press(k,1.));}
            let mut a=None;
            let mut rendered=ctx.run_ui(egui::RawInput{screen_rect:Some(screen),..Default::default()},|ui|{
                let r=gap16_filter::reference(ui,drawer,1.8,true,&model).unwrap();
                let (out,close)=gap16_filter::draw(state,ui,drawer,r,&model);assert!(!close);a=out;
            }); crate::test_textures::finish_frame(&ctx, &mut rendered);
            a
        };
        assert_eq!(step(&mut state,None),None);
        assert_eq!(state.focus.current,Some(steamos_filter_id(SteamOsFilter::All)));
        assert_eq!(step(&mut state,Some(Press::Move(Dir::Down))),None);
        assert_eq!(state.focus.current,Some(Id::unique("gap16-more-filters")));
        for group in [gap16_filter::Group::Mode,gap16_filter::Group::Status,gap16_filter::Group::Hardware,
                      gap16_filter::Group::Features,gap16_filter::Group::Language] {
            assert_eq!(step(&mut state,Some(Press::Move(Dir::Down))),None);
            assert_eq!(state.focus.current,Some(group.id()));
            state.scroll.pos=state.scroll.target;
        }
        for _ in 0..4 {assert_eq!(step(&mut state,Some(Press::Move(Dir::Up))),None);state.scroll.pos=state.scroll.target;}
        assert_eq!(step(&mut state,Some(Press::A)),None);
        assert_eq!(step(&mut state,None),None);
        assert_eq!(step(&mut state,Some(Press::A)),Some(LibraryAction::ToggleCategory(2)));
        assert_eq!(step(&mut state,Some(Press::B)),None);
        assert_eq!(state.focus.current,Some(gap16_filter::Group::Mode.id()));
        assert!(state.handle_press(Press::B,3.));
    }

    #[test]
    fn w201_f3_default_grid_is_centered_without_inventing_an_installed_filter() {
        let mut m = sample_model(LibraryTab::AllGames);
        assert_eq!(gap16_filter::scope_hint(&m), None);
        assert_eq!(gap16_filter::scope_row_state(&m, InstallScope::InstalledLocal), (false, true));
        m.install_scope = InstallScope::NotInstalled;
        assert_eq!(gap16_filter::scope_hint(&m), Some(InstallScope::NotInstalled));
        m.install_scope = InstallScope::All;
        m.active_tab = LibraryTab::Installed;
        assert_eq!(gap16_filter::scope_hint(&m), Some(InstallScope::InstalledLocal));
        assert_eq!(gap16_filter::scope_row_state(&m, InstallScope::InstalledLocal), (true, false));
        assert_eq!(gap16_filter::scope_row_state(&m, InstallScope::All), (false, true));

        let ctx = egui::Context::default();
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let screen = Rect::from_min_max(full.min, pos2(1920., 1008.));
        let strip = Rect::from_min_max(pos2(69., 201.), pos2(1851., 251.));
        let mut state = LibraryFilterDrawerState::new(0.);
        m.active_tab = LibraryTab::AllGames;
        for (step, target) in [
            steamos_filter_id(SteamOsFilter::All), Id::unique("gap16-more-filters"),
            gap16_filter::Group::Mode.id(), gap16_filter::Group::Status.id(),
            gap16_filter::Group::Hardware.id(), gap16_filter::Group::Features.id(),
            gap16_filter::Group::Language.id(),
        ].into_iter().enumerate() {
            if step != 0 { assert!(!state.handle_press(Press::Move(Dir::Down), step as f64)); }
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                let r = gap16_filter::reference(ui, screen, 1.8, true, &m).unwrap();
                assert_eq!(gap16_filter::draw(&mut state, ui, screen, r, &m), (None, false));
                assert_eq!(state.focus.current, Some(target));
                // Opening All Games must not leave the Installed chip marker,
                // even on a subsequent switch to the Installed tab.
                let mut installed = sample_model(LibraryTab::Installed);
                installed.install_scope = InstallScope::All;
                assert!(!gap16_filter::paint_return_chip(ui, &installed, 69., strip, Some(1.)));
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            state.scroll.pos = state.scroll.target;
        }
    }

    #[test]
    fn w201_f3_installed_seven_settled_focus_rects_follow_official_geometry() {
        let ctx = egui::Context::default();
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920., 1080.));
        let screen = Rect::from_min_max(full.min, pos2(1920., 1008.));
        let m = sample_model(LibraryTab::Installed);
        let mut state = LibraryFilterDrawerState::new(0.);
        // Public flat fills, measured at x=400 in g16-09..15, end exclusive.
        for (step, (top, bottom)) in [(559., 675.), (679., 794.), (608., 949.),
                (492., 888.), (463., 889.), (492., 888.), (680., 888.)].into_iter().enumerate() {
            if step != 0 { assert!(!state.handle_press(Press::Move(Dir::Down), step as f64)); }
            for _ in 0..2 {
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                    let r = gap16_filter::reference(ui, screen, 1.8, true, &m).unwrap();
                    assert_eq!(gap16_filter::draw(&mut state, ui, screen, r, &m), (None, false));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                state.scroll.pos = state.scroll.target;
            }
            let (actual, _) = state.focus.focused().unwrap();
            assert_eq!((actual.left(), actual.right()), (390., 1531.));
            assert!((actual.top() - top).abs() <= 1. && (actual.bottom() - bottom).abs() <= 1.,
                    "g16-{:02}: expected [{top}, {bottom}), got {actual:?}", step + 9);
        }
    }

    #[test]
    fn w201_f3_real_density_preserves_touch_floor_and_fallbacks() {
        // Same physical 1920x1080 at 1.5 px/pt. Top-level buttons are 50 pt;
        // the idle group rows are not clickable until that group is edited.
        let ctx = egui::Context::default();
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1280., 720.));
        let screen = Rect::from_min_max(full.min, pos2(1280., 672.));
        let mut raw = egui::RawInput { screen_rect: Some(full), ..Default::default() };
        raw.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(1.5);
        let mut out = ctx.run_ui(raw, |ui| {
            assert_eq!(ui.ctx().pixels_per_point(), 1.5);
            let mut m = sample_model(LibraryTab::AllGames);
            let r = gap16_filter::reference(ui, screen, 1.2, true, &m).unwrap();
            assert!(r.choice_pitch(true) * (1280. / 1920.) >= paint::MIN_HIT_TARGET_PX);
            assert_eq!(r.choice_pitch(false), 55.);
            assert!((r.panel_rect(0.).left() * 1.5 - 337.).abs() < 0.001);
            assert!((r.panel_rect(0.).width() * 1.5 - 1248.).abs() < 0.001);
            assert!(gap16_filter::reference(ui, screen, 1.2, false, &m).is_none());
            m.search_open = true;
            assert!(gap16_filter::reference(ui, screen, 1.2, true, &m).is_none());
            m.search_open = false;
            m.search_query = "x".into();
            assert!(gap16_filter::reference(ui, screen, 1.2, true, &m).is_none());
            m.search_query.clear();
            for tab in [LibraryTab::Collections, LibraryTab::Favorites, LibraryTab::RemotePlay,
                        LibraryTab::GreatOnDeck, LibraryTab::Soundtracks, LibraryTab::NonSteam] {
                m.active_tab = tab;
                assert!(gap16_filter::reference(ui, screen, 1.2, true, &m).is_none());
            }
            m.active_tab = LibraryTab::Installed;
            assert!(gap16_filter::reference(ui, screen, 1.2, true, &m).is_some());
            ui.set_clip_rect(screen.shrink(170.));
            assert!(gap16_filter::reference(ui, screen, 1.2, true, &m).is_none());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w196_gap16_gate_and_return_chip_follow_real_install_tab() {
        let ctx=egui::Context::default();
        let full=Rect::from_min_size(Pos2::ZERO,vec2(1920.,1080.));
        let screen=Rect::from_min_max(full.min,pos2(1920.,1008.));
        let mut model=sample_model(LibraryTab::Installed);
        let strip=Rect::from_min_max(pos2(69.,201.),pos2(1851.,251.));
        let mut rendered=ctx.run_ui(egui::RawInput{screen_rect:Some(full),..Default::default()},|ui|{
            assert!(gap16_filter::reference(ui,screen,1.8,false,&model).is_none());
            assert!(gap16_filter::reference(ui,screen,2.4,true,&model).is_none());
            assert!(!gap16_filter::paint_return_chip(ui,&model,69.,strip,Some(1.)));
            let r=gap16_filter::reference(ui,screen,1.8,true,&model).unwrap();
            let mut state=LibraryFilterDrawerState::new(0.);
            assert_eq!(gap16_filter::draw(&mut state,ui,screen,r,&model),(None,false));
        }); crate::test_textures::finish_frame(&ctx, &mut rendered);
        let mut rendered=ctx.run_ui(egui::RawInput{screen_rect:Some(full),..Default::default()},|ui|{
            assert!(gap16_filter::paint_return_chip(ui,&model,69.,strip,Some(1.)));
            model.active_tab=LibraryTab::Favorites;
            assert!(!gap16_filter::paint_return_chip(ui,&model,69.,strip,Some(1.)));
            assert!(gap16_filter::reference(ui,screen,1.8,true,&model).is_none());
        }); crate::test_textures::finish_frame(&ctx, &mut rendered);
    }

    #[test]
    fn w33_sort_picker_reference_scales_physical_geometry_and_preserves_other_layouts() {
        let candidate = |full: Rect, scale, ppp, clipped| {
            let screen = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - chrome::footer_height(full, scale)));
            let bounds = Rect::from_min_max(pos2(screen.left(), screen.top() + chrome::header_height(screen, scale)), screen.max)
                .intersect(clipped);
            sort_picker_reference(bounds, screen, scale, ppp)
        };
        let wide = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let r = candidate(wide, 1.8, 1.0, wide).unwrap();
        assert_eq!(r.card, Rect::from_min_max(pos2(762.0, 145.0), pos2(1160.0, 897.0)));
        assert!((r.row_h - 68.16).abs() < 0.001);
        assert_eq!(r.card.height(), r.content_height());
        let scaled = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let r2 = candidate(scaled, 1.2, 1.5, scaled).unwrap();
        assert!((r2.card.left() * 1.5 - r.card.left()).abs() < 0.01);
        assert!((r2.card.bottom() * 1.5 - r.card.bottom()).abs() < 0.01);
        assert!((r2.row_h * 1.5 - r.row_h).abs() < 0.001);
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        assert!(candidate(compact, 1.3, 1.0, compact).is_some());
        let near_hit_floor = Rect::from_min_size(Pos2::ZERO, vec2(930.0, 523.125));
        assert!(candidate(near_hit_floor, 0.871875, 1.39, near_hit_floor).is_none(),
            "a snapped 61px row at 1.39ppp would fall below 44 logical points");
        assert!(candidate(wide, 2.1, 1.0, wide).unwrap().row_h > r.row_h);
        assert!(candidate(wide, 1.8, f32::NAN, wide).is_none());
        assert!(wide.shrink(140.0).contains_rect(candidate(wide, 1.8, 1.0, wide.shrink(140.0)).unwrap().card));
    }

    #[test]
    fn w33_sort_picker_reference_draws_flat_card_and_applies_normal_ink_only() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let drawer = Rect::from_min_max(screen.min, pos2(1920.0, 1008.0));
        let card = Rect::from_min_max(pos2(762.0, 145.0), pos2(1160.0, 897.0));
        for high in [false, true] {
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high));
            let mut state = LibraryFilterDrawerState::sort_menu(0.0);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                assert_eq!(draw_sort_menu(&mut state, ui, drawer, 1.8, LibrarySortMode::Title, true), (None, false));
                let title = sort_menu_id(LibrarySortMode::Title);
                assert_eq!(state.focus.current, Some(title));
                for entry in SORT_MENU_ENTRIES {
                    assert_eq!(state.focus.exists(entry.id()), entry.selectable().is_some());
                    assert_eq!(ui.ctx().read_response(entry.id()).is_some(), entry.selectable().is_some());
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert_eq!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                if r.rect == card && r.fill == SpPalette::GREYNEUTRAL_6)), !high);
            if !high {
                assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                    if r.rect == Rect::from_min_max(pos2(762.0, 145.0), pos2(1160.0, 213.0))
                        && r.fill == SpPalette::HIGH_EMPHASIS)));
                assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                    if r.fill == Color32::from_black_alpha(217))));
                // Current standard reference fits every choice plus Cancel
                // and its disjoint separator without a hidden eleventh row.
                assert_eq!((state.scroll.pos, state.scroll.target), (0.0, 0.0));
                assert!(card.contains_rect(state.sort_cancel_painted.expect("visible Cancel").0));
                assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
                    if r.fill == Color32::BLACK && r.rect.top() == 826.0 && r.rect.bottom() == 829.0)));
            }
            let sizes = |shape: &Shape, label| match shape {
                Shape::Text(t) if t.galley.text() == label => Some(t.galley.job.sections[0].format.font_id.size),
                _ => None,
            };
            let labels: Vec<_> = shapes.iter().filter_map(|s| sizes(s, SortMenuEntry::Mode(LibrarySortMode::Title).label())).collect();
            let title_label = SortMenuEntry::Mode(LibrarySortMode::Title).label();
            let reference_size = (if title_label.chars().all(sort_picker_han) { 30.4 } else { 30.5 })
                * SORT_PICKER_REFERENCE_TEXT_FACTOR;
            assert_eq!(labels, [if high { 18.0 * 1.8 } else { reference_size }]);
            assert_eq!(shapes.iter().filter_map(|s| sizes(s, t!("Unavailable"))).count(), 0);
        }
    }

    #[test]
    fn w34_current_sort_reference_registers_all_ten_and_cancel_without_scroll_at_standard() {
        let full = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let drawer = Rect::from_min_max(full.min, pos2(1920.0, 1008.0));
        for scale in [1.8, 2.25, 2.7] {
            let ctx = egui::Context::default();
            let mut state = LibraryFilterDrawerState::sort_menu(0.0);
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                assert_eq!(draw_sort_menu(&mut state, ui, drawer, scale, LibrarySortMode::Title, true), (None, false));
                let title = ui.ctx().read_response(sort_menu_id(LibrarySortMode::Title)).unwrap().interact_rect;
                assert!(title.height() >= paint::MIN_HIT_TARGET_PX);
                assert!(state.focus.exists(w08_sort_cancel_id()));
                if scale == 1.8 {
                    let paint = state.sort_choice_painted.as_ref().expect("same complete standard frame");
                    assert_eq!(paint.rows.len(), 10);
                    let cancel = state.sort_cancel_painted.expect("Cancel is part of the first visible page").0;
                    let last = paint.rows.last().unwrap().rect;
                    assert_eq!(ui.ctx().read_response(w08_sort_cancel_id()).unwrap().interact_rect, cancel);
                    assert!(paint.scope.clip.contains_rect(cancel) && !last.intersects(cancel));
                    assert!((cancel.top() - last.bottom() - 2.84).abs() < 1.0);
                    assert_eq!((state.scroll.pos, state.scroll.target), (0.0, 0.0));
                } else {
                    let last = SORT_MENU_ENTRIES.last().unwrap().id();
                    assert!(state.focus.exists(last), "large layout keeps every keyboard row");
                    // A wide enlarged card remains scrollable instead of reducing the row or text size.
                    let expected = SORT_PICKER_REFERENCE_PITCH * scale / 1.8;
                    assert!(title.height() >= expected - 1.0);
                }
            }));
            if scale == 1.8 {
                state.focus.current = Some(w08_sort_cancel_id());
                assert!(!state.handle_press(Press::A, 0.2));
                crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                    assert_eq!(draw_sort_menu(&mut state, ui, drawer, scale, LibrarySortMode::Title, true), (None, true));
                }));
            }
            // Independent B always closes without returning a sort update.
            let mut back = LibraryFilterDrawerState::sort_menu(0.0);
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(full), ..Default::default() }, |ui| {
                assert_eq!(draw_sort_menu(&mut back, ui, drawer, scale, LibrarySortMode::Title, true), (None, false));
            }));
            assert!(back.handle_press(Press::B, 0.3));
        }
    }

    #[test]
    fn w33_sort_picker_reference_respects_true_navigation_and_outside_release() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let drawer = Rect::from_min_max(screen.min, pos2(1920.0, 1008.0));
        let frame = |state: &mut LibraryFilterDrawerState, events| {
            let mut result = (None, false);
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                result = draw_sort_menu(state, ui, drawer, 1.8, LibrarySortMode::Title, true);
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            result
        };
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        assert_eq!(frame(&mut state, vec![]), (None, false));
        assert!(!state.handle_press(Press::Move(Dir::Down), 0.1));
        assert!(!state.handle_press(Press::A, 0.1));
        assert_eq!(frame(&mut state, vec![]), (None, false));
        assert_eq!(state.focus.current, Some(sort_menu_id(LibrarySortMode::FriendsPlaying)));
        assert!(!state.handle_press(Press::A, 0.2));
        assert_eq!(frame(&mut state, vec![]), (Some(LibraryAction::SetSort(LibrarySortMode::FriendsPlaying)), true));

        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let scrim = pos2(50.0, 110.0);
        let button = |pressed| egui::Event::PointerButton {
            pos: scrim, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        assert_eq!(frame(&mut state, vec![egui::Event::PointerMoved(scrim)]), (None, false));
        assert_eq!(frame(&mut state, vec![button(true)]), (None, false));
        assert_eq!(frame(&mut state, vec![button(false)]), (None, true));
    }

    #[test]
    fn w42_sort_picker_keeps_physical_pitch_and_baseline_at_two_dpis() {
        for (ppp, use_reference) in [(1.0, true), (1.5, true), (2.0, false)] {
            let (_, drawer, bounds, scale) = w34_sort_density_scene(ppp);
            let r = sort_picker_reference_geometry(bounds, drawer, scale, ppp)
                .expect("measure pitch and baseline even when that pitch cannot be used for input");
            assert_eq!(sort_picker_reference(bounds, drawer, scale, ppp).is_some(), use_reference);
            let viewport = r.card;
            let first = SortPickerRow::new(viewport, 0, r.row_h, 0.0, Some(r));
            let last = SortPickerRow::new(viewport, 9, r.row_h, 0.0, Some(r));
            for (actual, expected) in [
                (viewport.left(), 762.0), (viewport.top(), 145.0),
                (viewport.right(), 1160.0), (viewport.bottom(), 897.0),
                (first.rect.bottom(), 213.0), (last.rect.top(), 758.0), (last.rect.bottom(), 826.0),
                (SortPickerReferenceLabel::Han.baseline(r, first), 187.0),
                (SortPickerReferenceLabel::Han.baseline(r, last), 800.0),
            ] {
                assert_w34_sort_physical(actual * ppp, expected);
            }
            for i in 0..SORT_MENU_ENTRIES.len() {
                let row = SortPickerRow::new(viewport, i, r.row_h, 0.0, Some(r));
                if i > 0 {
                    let previous = SortPickerRow::new(viewport, i - 1, r.row_h, 0.0, Some(r));
                    assert_eq!(previous.rect.bottom(), row.rect.top());
                }
                assert_eq!(row.rect.height() >= paint::MIN_HIT_TARGET_PX, use_reference);
            }

            if use_reference {
                let ctx = egui::Context::default();
                let mut state = LibraryFilterDrawerState::sort_menu(0.0);
                assert_eq!(w34_sort_density_frame(&ctx, &mut state, ppp, vec![], |ui, drawn| {
                    let rows = &drawn.sort_choice_painted.as_ref().expect("settled first screen").rows;
                    assert_eq!(rows.len(), SORT_MENU_ENTRIES.len());
                    assert_eq!(rows.last().unwrap().rect, last.rect);
                    let (cancel, clip) = drawn.sort_cancel_painted.expect("true first-screen Cancel");
                    assert_eq!(clip, viewport);
                    assert!(clip.contains_rect(cancel) && !last.rect.intersects(cancel));
                    assert_eq!(ui.ctx().read_response(w08_sort_cancel_id()).unwrap().interact_rect, cancel);
                    assert_w34_sort_physical(cancel.top() * ppp, 829.0);
                    assert_w34_sort_physical(cancel.bottom() * ppp, 897.0);
                    assert_eq!((drawn.scroll.pos, drawn.scroll.target), (0.0, 0.0));
                }), (None, false));
                state.focus.current = Some(w08_sort_cancel_id());
                assert!(!state.handle_press(Press::A, 0.2));
                assert_eq!(w34_sort_density_frame(&ctx, &mut state, ppp, vec![], |_, _| {}), (None, true));
            }
        }
    }

    #[test]
    fn w42_sort_picker_shapes_localized_runs_without_replacing_or_resizing_fallbacks() {
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1920.0, 1008.0));
        let r = sort_picker_reference(screen, screen, 1.8, 1.0).unwrap();
        let row = SortPickerRow::new(r.card, 9, r.row_h, 0.0, Some(r));
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let title = SortMenuEntry::Mode(LibrarySortMode::Title);
            let review = SortMenuEntry::Mode(LibrarySortMode::ReviewScore);
            let ink = SpPalette::GREYNEUTRAL_12;
            let cases = [
                (title, "按字母顺序", 30.4, 1),
                (SortMenuEntry::Mode(LibrarySortMode::FriendsPlaying), "好友正在玩", 29.4, 1),
                (review, "Steam 评测", 29.4, 2),
                (SortMenuEntry::Mode(LibrarySortMode::Metacritic), "Metacritic 分数", 29.4, 2),
                (title, "アルファベット順", 30.5, 1),
                (review, "Steam Reviews", 30.5, 1),
            ];
            let text = SortPickerText::new(1.8, false, Some(r));
            for (entry, label, size, sections) in cases {
                let (pos, galley) = text.layout_label(ui.painter(), entry, label, row, 440.0, ink);
                assert!((pos.x - 781.88).abs() < 0.001);
                assert_eq!(galley.job.text, label);
                assert!(!galley.elided);
                assert_eq!(galley.job.sections.len(), sections);
                let fmt = &galley.job.sections[0].format;
                let expected_size = size * SORT_PICKER_REFERENCE_TEXT_FACTOR;
                assert!((fmt.font_id.size - expected_size).abs() < 0.001);
                assert_eq!(fmt.font_id, w::font(expected_size));
                assert_eq!(fmt.color, ink);
                if sections == 2 {
                    assert!((fmt.extra_letter_spacing - 0.53 * SORT_PICKER_REFERENCE_TEXT_FACTOR).abs() < 0.001);
                    assert_eq!(galley.job.sections[1].format.font_id, w::font(30.4 * SORT_PICKER_REFERENCE_TEXT_FACTOR));
                }
            }
            let fallback = SortPickerText::new(1.8, true, None);
            let (_, galley) = fallback.layout_label(ui.painter(), review, "Steam 评测", row, 440.0, ink);
            assert_eq!(galley.job.sections.len(), 1);
            assert_eq!(galley.job.sections[0].format.font_id, w::font(18.0 * 1.8));
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }


    #[test]
    fn w52_sort_friends_loads_a_private_light_gray_face_and_keeps_original_families() {
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1920.0, 1008.0));
        let r = sort_picker_reference(screen, screen, 1.8, 1.0).unwrap();
        let row = SortPickerRow::new(r.card, 1, r.row_h, 0.0, Some(r));
        let text = SortPickerText::new(1.8, false, Some(r));
        let ink = SpPalette::GREYNEUTRAL_12;
        let ctx = egui::Context::default();
        let mut original_families = None;
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut first = ctx.run_ui(input(), |ui| {
            // Force an ordinary layout before queuing the private face.
            let (_, fallback) = text.layout_label(
                ui.painter(), SortMenuEntry::Mode(LibrarySortMode::FriendsPlaying), W52_SORT_FRIENDS_LABEL, row, 420.0, ink,
            );
            assert_eq!(fallback.job.sections[0].format.font_id, w::font(29.4 * SORT_PICKER_REFERENCE_TEXT_FACTOR));
            original_families = Some(ui.ctx().fonts(|fonts| fonts.definitions().families.clone()));
            w52_queue_sort_friends_face(ui.ctx());
        });
        crate::test_textures::finish_frame(&ctx, &mut first);
        let mut second = ctx.run_ui(input(), |ui| {
            let family = w52_sort_friends_family();
            let mut families = ui.ctx().fonts(|fonts| {
                let defs = fonts.definitions();
                let face = &defs.font_data[W52_SORT_FRIENDS_FACE];
                assert!(!face.lcd);
                assert_eq!(face.tweak.hinting, Some(true));
                assert!(matches!(face.tweak.hinting_target,
                    egui::epaint::text::HintingTarget::Smooth(hint) if hint.light && hint.preserve_linear_metrics));
                defs.families.clone()
            });
            assert_eq!(families.remove(&family), Some(vec![W52_SORT_FRIENDS_FACE.to_owned()]));
            assert_eq!(Some(families), original_families);
            let (_, glyphs) = text.layout_label(
                ui.painter(), SortMenuEntry::Mode(LibrarySortMode::FriendsPlaying), W52_SORT_FRIENDS_LABEL, row, 420.0, ink,
            );
            assert_eq!(glyphs.job.text, W52_SORT_FRIENDS_LABEL);
            assert_eq!(glyphs.job.sections.len(), 1);
            assert!(!glyphs.elided);
            let style = &glyphs.job.sections[0].format;
            assert_eq!(style.font_id, egui::FontId::new(30.4 * SORT_PICKER_REFERENCE_TEXT_FACTOR, family));
            assert_eq!(style.color, ink);
        });
        crate::test_textures::finish_frame(&ctx, &mut second);
    }

    #[test]
    fn w52_sort_friends_exact_label_gate_preserves_other_faces_and_contrast() {
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1920.0, 1008.0));
        let r = sort_picker_reference(screen, screen, 1.8, 1.0).unwrap();
        let row = SortPickerRow::new(r.card, 1, r.row_h, 0.0, Some(r));
        let ink = SpPalette::GREYNEUTRAL_12;
        let ctx = egui::Context::default();
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut install = ctx.run_ui(input(), |ui| w52_queue_sort_friends_face(ui.ctx()));
        crate::test_textures::finish_frame(&ctx, &mut install);
        let mut out = ctx.run_ui(input(), |ui| {
            let normal = SortPickerText::new(1.8, false, Some(r));
            let accessible = SortPickerText::new(1.8, true, None);
            let regular_non_reference = SortPickerText::new(1.8, false, None);
            let friends = SortMenuEntry::Mode(LibrarySortMode::FriendsPlaying);
            let title = SortMenuEntry::Mode(LibrarySortMode::Title);
            for (text, entry, label, size) in [
                (normal, friends, "朋友正在玩", 29.4 * SORT_PICKER_REFERENCE_TEXT_FACTOR),
                (normal, friends, "Friends playing", 30.5 * SORT_PICKER_REFERENCE_TEXT_FACTOR),
                (normal, title, W52_SORT_FRIENDS_LABEL, 30.4 * SORT_PICKER_REFERENCE_TEXT_FACTOR),
                (accessible, friends, W52_SORT_FRIENDS_LABEL, 18.0 * 1.8),
                (regular_non_reference, friends, W52_SORT_FRIENDS_LABEL, 17.0 * 1.8),
            ] {
                let (_, galley) = text.layout_label(ui.painter(), entry, label, row, 420.0, ink);
                assert_eq!(galley.job.text, label);
                assert_eq!(galley.job.sections[0].format.font_id, w::font(size));
                assert_eq!(galley.job.sections[0].format.color, ink);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w52_sort_font_cannot_make_friends_or_other_unavailable_rows_interactive() {
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1920.0, 1008.0));
        let ctx = egui::Context::default();
        let input = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut install = ctx.run_ui(input(), |ui| w52_queue_sort_friends_face(ui.ctx()));
        crate::test_textures::finish_frame(&ctx, &mut install);
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let mut out = ctx.run_ui(input(), |ui| {
            assert_eq!(draw_sort_menu(&mut state, ui, screen, 1.8, LibrarySortMode::Title, true), (None, false));
            assert_eq!(state.focus.current, Some(sort_menu_id(LibrarySortMode::Title)));
            assert_eq!(SORT_MENU_ENTRIES.iter().filter(|entry| entry.selectable().is_some()).count(), 10);
            for entry in SORT_MENU_ENTRIES {
                let actionable = entry.selectable().is_some();
                assert_eq!(state.focus.exists(entry.id()), actionable);
                assert_eq!(ui.ctx().read_response(entry.id()).is_some(), actionable);
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }
    #[test]
    fn w42_sort_picker_clips_only_blank_tail_and_keeps_visible_status() {
        let screen = Rect::from_min_max(Pos2::ZERO, pos2(1920.0, 1008.0));
        let r = sort_picker_reference(screen, screen, 1.8, 1.0).unwrap();
        let ctx = egui::Context::default();
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            let text = SortPickerText::new(1.8, false, Some(r));
            assert_eq!(sort_picker_scroll_height(ui, r.card, r.row_h, text), r.row_h * 10.0);
            let shorter = Rect::from_min_max(r.card.min, pos2(r.card.right(), r.card.top() + r.row_h * 9.5));
            assert_eq!(sort_picker_scroll_height(ui, shorter, r.row_h, text), r.row_h * 10.0);
            assert_eq!(SORT_MENU_ENTRIES.iter().filter(|e| e.selectable().is_some()).count(), 10);
            assert!(SORT_MENU_ENTRIES.last().unwrap().selectable().is_some());
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }

    #[test]
    fn w10_library_sort_picker_matches_skin_and_exposes_only_four_interactions() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let model = sample_model(LibraryTab::AllGames);
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let (act, close, shapes) = sort_frame_observe(&ctx, &mut textures, &mut state, screen, 1.8, &model, vec![], |ui, state| {
            let title = sort_menu_id(LibrarySortMode::Title);
            let hit = ui.ctx().read_response(title).expect("real focused row").interact_rect;
            assert!((hit.left() - 762.0).abs() < 2.0 && (hit.width() - 397.6).abs() < 2.0);
            assert!((hit.top() - 145.0).abs() < 2.0 && (hit.height() - 68.16).abs() < 2.0);
            assert_eq!(state.focus.current, Some(title));
            for entry in SORT_MENU_ENTRIES {
                assert_eq!(state.focus.exists(entry.id()), entry.selectable().is_some());
                assert_eq!(ui.ctx().read_response(entry.id()).is_some(), entry.selectable().is_some());
            }
        });
        assert_eq!((act, close), (None, false));
        assert!(shapes.iter().any(|s| matches!(s, Shape::Rect(r)
            if r.fill == SpPalette::HIGH_EMPHASIS && (r.rect.width() - 397.6).abs() < 2.0
                && (r.rect.height() - 68.16).abs() < 2.0)));
        let painted: Vec<_> = shapes.iter().filter_map(|shape| match shape {
            Shape::Text(t) if SORT_MENU_ENTRIES.map(SortMenuEntry::label).contains(&t.galley.text()) => {
                Some(t.galley.text())
            }
            _ => None,
        }).collect();
        assert_eq!(painted, SORT_MENU_ENTRIES.map(SortMenuEntry::label));
    }

    #[test]
    fn w20_sort_picker_uses_reference_text_without_losing_accessible_status() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let model = sample_model(LibraryTab::AllGames);
        let s = 1.8;
        let entries = SORT_MENU_ENTRIES.map(SortMenuEntry::label);
        for high_contrast in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            ctx.data_mut(|d| d.insert_temp(Id::unique("aurora_decky_live_high_contrast"), high_contrast));
            let mut state = LibraryFilterDrawerState::sort_menu(0.0);
            let (action, close, shapes) = sort_frame_observe(
                &ctx, &mut textures, &mut state, screen, s, &model, vec![], |ui, state| {
                    let targets = SORT_MENU_ENTRIES.into_iter().filter(|entry| state.focus.exists(entry.id())).count();
                    assert_eq!(targets, 10);
                    for entry in SORT_MENU_ENTRIES {
                        assert_eq!(ui.ctx().read_response(entry.id()).is_some(), entry.selectable().is_some());
                    }
                },
            );
            assert_eq!((action, close), (None, false));
            let label_size = if high_contrast { 18.0 * s } else { 30.5 * SORT_PICKER_REFERENCE_TEXT_FACTOR };
            let caption_ink = if high_contrast { SpPalette::GREYNEUTRAL_12 } else { SpPalette::GREYNEUTRAL_11 };
            let mut captions = 0;
            let mut labels = Vec::new();
            for shape in &shapes {
                let Shape::Text(t) = shape else { continue; };
                let text = t.galley.text();
                let format = &t.galley.job.sections[0].format;
                if let Some(i) = entries.iter().position(|label| *label == text) {
                    assert!((format.font_id.size - label_size).abs() < 0.001);
                    assert_eq!(format.color, if i == 0 { SpPalette::FOCUS_INK } else { SpPalette::GREYNEUTRAL_12 });
                    labels.push(text);
                } else if text == t!("Unavailable") {
                    assert!((format.font_id.size - 13.0 * s).abs() < 0.001);
                    assert_eq!(format.color, caption_ink);
                    captions += 1;
                }
            }
            assert_eq!(labels, entries);
            assert_eq!(captions, 0, "all ten real sort keys are supported");
        }
    }

    #[test]
    fn w07_sort_draws_six_options_moves_focus_without_mutation_and_confirms() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut model = sample_model(LibraryTab::AllGames);
        model.sort_mode = LibrarySortMode::Recent;
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let (action, close, shapes) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, vec![]);
        assert_eq!((action, close), (None, false));
        let labels: Vec<_> = shapes.iter().filter_map(|shape| match shape {
            Shape::Text(text) => Some(text.galley.text()),
            _ => None,
        }).collect();
        // Keep this existing test name for the targeted regression selector.
        assert!(!labels.contains(&t!("Sort by")));
        assert_eq!(labels.iter().filter(|&&s| s == t!("Unavailable")).count(), 0);
        let expected = SORT_MENU_ENTRIES.map(SortMenuEntry::label);
        let actual: Vec<_> = labels.iter().copied().filter(|label| expected.contains(label)).collect();
        assert_eq!(actual.len(), 10);
        assert_eq!(actual, expected);
        assert_eq!(state.focus.current, Some(sort_menu_id(LibrarySortMode::Recent)));
        // Even with confirm present, movement alone must not silently commit a new sort.
        assert!(!state.handle_press(Press::Move(Dir::Down), 0.1));
        assert!(!state.handle_press(Press::A, 0.1));
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, vec![]);
        assert_eq!((action, close), (None, false));
        assert_eq!(state.focus.current, Some(sort_menu_id(LibrarySortMode::ReleaseDate)));
        assert_eq!(model.sort_mode, LibrarySortMode::Recent);
        assert!(!state.handle_press(Press::A, 0.2));
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, vec![]);
        assert_eq!((action, close), (Some(LibraryAction::SetSort(LibrarySortMode::ReleaseDate)), true));

        let mut compact = LibraryFilterDrawerState::sort_menu(0.0);
        model.sort_mode = LibrarySortMode::Size; // last selectable row; must scroll at 1.3x
        let selected = sort_menu_id(LibrarySortMode::Size);
        let small = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        // Keep the large -> small transition. At end_pass egui swaps its widget
        // maps; a post-frame read_response may describe the old 1280x720 layout.
        let mut geometry = None;
        let (action, close, _) = sort_frame_observe(&ctx, &mut textures, &mut compact, small, 1.3, &model, vec![], |ui, state| {
            let full = state.focus.focused().expect("current frame focus registration").0;
            let hit = ui.ctx().read_response(selected).expect("current compact hit area").interact_rect;
            geometry = Some((full, hit));
        });
        assert_eq!((action, close), (None, false));
        assert_eq!(compact.focus.current, Some(selected));
        assert!(compact.scroll.pos > 0.0, "checked choice needs initial reveal on compact layouts");
        let (full, hit) = geometry.unwrap();
        assert!(hit.is_positive() && small.contains_rect(hit), "compact click region: {hit:?}");
        // The whole row, not a barely visible sliver, must have scrolled into view.
        assert!(hit.expand(0.5).contains_rect(full), "full row {full:?} vs compact hit area {hit:?}");
        assert!(!compact.handle_press(Press::A, 0.3));
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut compact, small, 1.3, &model, vec![]);
        assert_eq!((action, close), (Some(LibraryAction::SetSort(LibrarySortMode::Size)), true));
    }

    #[test]
    fn w177_sort_real_picker_activates_each_mode_and_preserves_selection_on_cancel() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 1600.0));
        for entry in SORT_MENU_ENTRIES {
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut model = sample_model(LibraryTab::AllGames);
            let mode = entry.selectable().expect("typed sort key");
            model.sort_mode = mode;
            let mut state = LibraryFilterDrawerState::sort_menu(0.0);
            let (action, closed, _) = w07_sort_frame(&ctx, &mut textures,&mut state,screen,1.0,&model,vec![]);
            assert_eq!((action, closed, state.focus.current),(None,false,Some(entry.id())));
            assert!(!state.handle_press(Press::A,0.2));
            let (action,closed,_) = w07_sort_frame(&ctx, &mut textures,&mut state,screen,1.0,&model,vec![]);
            assert_eq!((action,closed),(Some(LibraryAction::SetSort(mode)),true));
        }
    }

    #[test]
    fn w34_sort_one_visible_pixel_and_wheel_confirm_only_reveal_then_fresh_select() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 360.0));
        let model = sample_model(LibraryTab::AllGames);
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let scale = 1.3;
        assert_eq!((w07_sort_frame(&ctx, &mut textures, &mut state, screen, scale, &model, vec![]).0), None);
        let clip = state.sort_choice_painted.as_ref().expect("settled opening paint").scope.clip;
        let id = sort_menu_id(LibrarySortMode::Size);
        state.focus.current = Some(id);
        let old = state.focus.focused().expect("real registered sort row").0;
        let offset = old.top() - clip.bottom() + state.scroll.pos + 1.0;
        assert!(offset > 0.0);
        state.scroll.pos = offset;
        state.scroll.target = offset;
        state.handle_press(Press::A, 0.1);
        let (action, close, _) = sort_frame_observe(&ctx, &mut textures, &mut state, screen, scale, &model, vec![], |ui, state| {
            let full = state.focus.focused().expect("still focused row").0;
            let hit = ui.ctx().read_response(id).expect("visible sliver").interact_rect;
            assert!(!clip.contains_rect(full));
            assert!((hit.height() - 1.0).abs() < 0.5, "{hit:?}");
        });
        assert_eq!((action, close), (None, false));
        assert!(state.scroll.target > offset);
        for _ in 0..3 {
            state.scroll.pos = state.scroll.target;
            let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, scale, &model, vec![]);
            assert_eq!((action, close), (None, false), "reveal never queues an A");
        }
        let settled_pos = state.scroll.pos;
        let target = state.sort_choice_painted.as_ref().unwrap().rows.iter()
            .find(|row| row.entry == SortMenuEntry::Mode(LibrarySortMode::Size)).unwrap().rect.center();
        let wheel = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, -12.0),
            phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Unknown,
            modifiers: egui::Modifiers::NONE,
        };
        state.handle_press(Press::A, 0.2);
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, scale, &model,
            vec![egui::Event::PointerMoved(target), wheel]);
        assert_eq!((action, close), (None, false), "wheel+A cannot write");
        state.handle_press(Press::A, 0.3);
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, scale, &model, vec![]);
        assert_eq!((action, close), (None, false), "unsettled/freshly moved paint cannot write");
        // Restore the known revealed scroll coordinate in the isolated
        // fixture while real wheel smoothing drains; only a genuinely stable
        // painted witness may permit a later independent confirm.
        for _ in 0..64 {
            state.scroll.pos = settled_pos;
            state.scroll.target = settled_pos;
            let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, scale, &model, vec![]);
            assert_eq!((action, close), (None, false));
            if state.sort_choice_painted.as_ref().is_some_and(|paint| paint.rows.iter().any(|row| row.entry.id() == id)) {
                break;
            }
        }
        assert_eq!(state.focus.current, Some(id));
        assert!(state.sort_choice_painted.as_ref().unwrap().rows.iter().any(|row| row.entry.id() == id));
        state.handle_press(Press::A, 0.4);
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, scale, &model, vec![]);
        assert_eq!((action, close), (Some(LibraryAction::SetSort(LibrarySortMode::Size)), true));
        state.handle_press(Press::A, 0.5);
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, scale, &model, vec![]);
        assert_eq!((action, close), (None, true), "the terminal picker cannot write again");
        assert_eq!(model.sort_mode, LibrarySortMode::Title);
    }

    #[test]
    fn m28g_sort_reopens_current_choice_and_retires_same_visit_category() {
        for scale in [1.0, 1.5] {
            let ctx = egui::Context::default();
            let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
            let mut model = sample_model(LibraryTab::AllGames);
            model.sort_mode = LibrarySortMode::Size;
            let frame = |state: &mut LibraryFilterDrawerState, m: &LibraryModel| {
                let mut action = (None, false);
                let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                    action = draw_library_overlay(state, ui, screen, scale, 2.0, m, true);
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
                action
            };
            let mut state = LibraryFilterDrawerState::sort_menu(1.0);
            assert_eq!(frame(&mut state, &model), (None, false));
            assert_eq!(state.focus.current, Some(sort_menu_id(LibrarySortMode::Size)));
            assert!(!state.handle_press(Press::Move(Dir::Left), 2.1));
            assert!(!state.handle_press(Press::A, 2.1));
            assert_eq!(frame(&mut state, &model), (None, false));
            assert_eq!(model.sort_mode, LibrarySortMode::Size);
            // Same page scope, different category: even a held confirm cannot
            // transfer to an equal sort row or a different non-Steam action.
            model.active_tab = LibraryTab::Favorites;
            model.sort_mode = LibrarySortMode::Recent;
            assert!(!state.handle_press(Press::A, 2.2));
            assert_eq!(frame(&mut state, &model), (None, true));
            assert_eq!(frame(&mut state, &model), (None, true));
            let mut reopened = LibraryFilterDrawerState::sort_menu(3.0);
            assert_eq!(frame(&mut reopened, &model), (None, false));
            assert_eq!(reopened.focus.current, Some(sort_menu_id(LibrarySortMode::Recent)));
            model.sort_mode = LibrarySortMode::Title;
            assert!(!reopened.handle_press(Press::A, 3.1));
            assert_eq!(frame(&mut reopened, &model), (None, false));
            assert_eq!(reopened.focus.current, Some(sort_menu_id(LibrarySortMode::Title)));

            model.active_tab = LibraryTab::NonSteam;
            model.shortcut_view.sort = ShortcutSort::Recent;
            let mut shortcuts = LibraryFilterDrawerState::sort_menu(4.0);
            assert_eq!(frame(&mut shortcuts, &model), (None, false));
            let key = Id::unique(("bp-shortcut-filter", true));
            assert_eq!(shortcuts.focus.current, Some(key.with(2usize)));
            assert!(!shortcuts.handle_press(Press::Move(Dir::Right), 4.1));
            assert!(!shortcuts.handle_press(Press::A, 4.1));
            assert_eq!(frame(&mut shortcuts, &model), (None, false));
            assert_eq!(shortcuts.shortcut_draft.as_ref().unwrap().3.sort, ShortcutSort::Recent);
            assert_eq!(model.shortcut_view.sort, ShortcutSort::Recent);

            model.active_tab = LibraryTab::Collections;
            let who = model.filter_scope.unwrap().owner;
            set_root_collection_sort(&ctx, who, CollectionSort::CountAscending);
            assert_eq!(frame(&mut shortcuts, &model), (None, true));
            let mut collections = LibraryFilterDrawerState::sort_menu(5.0);
            assert_eq!(frame(&mut collections, &model), (None, false));
            assert_eq!(collections.focus.current,
                Some(SortMenuEntry::Collection(CollectionSort::CountAscending).id()));
            assert_eq!(root_collection_sort(&ctx, who), CollectionSort::CountAscending);
        }
    }

    #[test]
    fn w34_collection_sort_stale_touch_cannot_transfer_across_reordered_rows() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        state.w08_controls = true;
        let current = SortMenuEntry::Collection(CollectionSort::NameAscending);
        let selected = SortMenuEntry::Collection(CollectionSort::NameDescending);
        let entries = COLLECTION_SORT_MENU_ENTRIES;
        let mut reordered = entries;
        reordered.swap(1, 2);
        let frame = |state: &mut LibraryFilterDrawerState, entries: &[SortMenuEntry], events| {
            let mut result = (None, false);
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput { screen_rect: Some(screen), events, ..Default::default() }, |ui| {
                result = draw_sort_picker(state, ui, screen, 1.0, current, entries, true);
            }));
            result
        };
        let edge = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let touch = |pos, phase| egui::Event::Touch {
            device_id: egui::TouchDeviceId(1), id: egui::TouchId(1), phase, pos, force: None,
        };
        assert_eq!(frame(&mut state, &entries, vec![]), (None, false));
        let at = state.sort_choice_painted.as_ref().unwrap().rows.iter()
            .find(|row| row.entry == selected).unwrap().rect.center();
        assert_eq!(frame(&mut state, &entries, vec![egui::Event::PointerMoved(at),
            touch(at, egui::TouchPhase::Start), edge(at, true)]), (None, false));
        assert!(state.sort_choice_pointer.is_some());
        assert_eq!(frame(&mut state, &reordered, vec![touch(at, egui::TouchPhase::End), edge(at, false)]),
            (None, false), "new row under the stale touch is not authorized");
        assert_eq!(frame(&mut state, &reordered, vec![]), (None, false));
        let at = state.sort_choice_painted.as_ref().unwrap().rows.iter()
            .find(|row| row.entry == selected).unwrap().rect.center();
        assert_eq!(frame(&mut state, &reordered, vec![egui::Event::PointerMoved(at),
            touch(at, egui::TouchPhase::Start), edge(at, true)]), (None, false));
        assert_eq!(frame(&mut state, &reordered, vec![touch(at, egui::TouchPhase::End), edge(at, false)]),
            (Some(selected), true));
        assert_eq!(frame(&mut state, &reordered, vec![edge(at, false)]), (None, true));
    }

    #[test]
    fn w12_sort_cancel_requires_fully_settled_same_row_pointer() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(360.0, 300.0));
        let row = Rect::from_min_size(pos2(0.0, 256.0), vec2(360.0, 44.0));
        let mut scroll = Scroller::default();
        assert!(!sort_cancel_is_settled(row.translate(vec2(0.0, 1.0)), clip, 0.0, &scroll));
        scroll.target = 18.0;
        assert!(!sort_cancel_is_settled(row, clip, 0.0, &scroll));
        scroll.pos = 18.0;
        assert!(!sort_cancel_is_settled(row, clip, 0.0, &scroll));
        assert!(sort_cancel_is_settled(row, clip, 18.0, &scroll));
        let edge = |pressed| egui::Event::PointerButton {
            pos: row.center(), button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut armed = None;
        assert!(!sort_cancel_pointer_release(&mut armed, row, false, &[edge(true)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[edge(false)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[edge(true)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row.translate(vec2(0.0, -1.0)), true, &[edge(false)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[edge(true)]));
        assert!(sort_cancel_pointer_release(&mut armed, row, true, &[edge(false)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[edge(false)]));
    }

    #[test]
    fn w12_sort_explicit_cancel_at_100_125_150_percent(){
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1920.,1080.));
        for scale in [1.,1.25,1.5]{
            let ctx=egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let model=sample_model(LibraryTab::AllGames);
            let mut state=LibraryFilterDrawerState::sort_menu(0.);
            let (action,close,_)=w07_sort_frame(&ctx, &mut textures,&mut state,screen,scale,&model,vec![]);
            assert_eq!((action,close),(None,false));
            let id=w08_sort_cancel_id();
            assert!(state.focus.exists(id));
            state.focus.current=Some(SORT_MENU_ENTRIES.last().unwrap().id());
            assert!(!state.handle_press(Press::Move(Dir::Down),0.1));
            assert!(!state.handle_press(Press::A,0.1));
            let (action,close,_)=w07_sort_frame(&ctx, &mut textures,&mut state,screen,scale,&model,vec![]);
            assert_eq!((action,close),(None,false),"direction and A only reveal Cancel");
            assert_eq!(state.focus.current,Some(id));
            if state.scroll.pos != state.scroll.target {
                assert!(!state.handle_press(Press::A,0.2));
                let (action,close,_)=w07_sort_frame(&ctx, &mut textures,&mut state,screen,scale,&model,vec![]);
                assert_eq!((action,close),(None,false),"unsettled A cannot cancel");
            }
            state.scroll.pos=state.scroll.target;
            let (action,close,_)=sort_frame_observe(&ctx, &mut textures,&mut state,screen,scale,&model,vec![],|ui,state|{
                let (row,clip)=state.sort_cancel_painted.expect("fully painted Cancel");
                assert!(clip.contains_rect(row));
                assert!(ui.ctx().read_response(id).is_some_and(|r|r.interact_rect.is_positive()));
            });
            assert_eq!((action,close),(None,false),"no queued activation");
            let (action,close,_)=w07_sort_frame(&ctx, &mut textures,&mut state,screen,scale,&model,vec![]);
            assert_eq!((action,close),(None,false));
            assert!(ctx.read_response(id).is_some_and(|r|r.interact_rect.is_positive()));
            // Independently exercise direct focus and A before a settled paint.
            // The direction+A route above must not stand in for this case.
            // Standard now genuinely shows Cancel at the first paint. Use
            // the real short viewport for the independent offscreen branch.
            let direct_screen=Rect::from_min_size(Pos2::ZERO,vec2(640.,360.));
            let direct_ctx=egui::Context::default();
            let mut direct_textures = crate::test_textures::FrameTextures::default();
            let mut direct=LibraryFilterDrawerState::sort_menu(0.);
            let (action,close,_)=w07_sort_frame(&direct_ctx, &mut direct_textures,&mut direct,direct_screen,scale,&model,vec![]);
            assert_eq!((action,close),(None,false));
            assert!(direct.sort_cancel_painted.is_none());
            direct.focus.current=Some(id);
            assert!(!direct.handle_press(Press::A,0.2));
            let (action,close,_)=w07_sort_frame(&direct_ctx, &mut direct_textures,&mut direct,direct_screen,scale,&model,vec![]);
            assert_eq!((action,close),(None,false));
            direct.scroll.pos=direct.scroll.target;
            let (action,close,_)=sort_frame_observe(&direct_ctx, &mut direct_textures,&mut direct,direct_screen,scale,&model,vec![],|ui,state|{
                let (row,clip)=state.sort_cancel_painted.expect("fully painted direct Cancel");
                assert!(clip.contains_rect(row));
                assert!(ui.ctx().read_response(id).is_some_and(|r|r.interact_rect.is_positive()));
            });
            assert_eq!((action,close),(None,false));
            let (action,close,_)=w07_sort_frame(&direct_ctx, &mut direct_textures,&mut direct,direct_screen,scale,&model,vec![]);
            assert_eq!((action,close),(None,false));
            assert!(direct_ctx.read_response(id).is_some_and(|r|r.interact_rect.is_positive()));
            assert!(!direct.handle_press(Press::A,0.3));
            let (action,close,_)=w07_sort_frame(&direct_ctx, &mut direct_textures,&mut direct,direct_screen,scale,&model,vec![]);
            assert_eq!((action,close),(None,true));
            assert_eq!(model.sort_mode,LibrarySortMode::Title);
            assert!(!state.handle_press(Press::A,0.3));
            let (action,close,_)=w07_sort_frame(&ctx, &mut textures,&mut state,screen,scale,&model,vec![]);
            assert_eq!((action,close),(None,true));
            assert_eq!(model.sort_mode,LibrarySortMode::Title);
        }
    }

    #[test]
    fn w177_sort_navigation_preserves_review_on_cancel() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 1600.0));
        let mut model = sample_model(LibraryTab::AllGames);
        model.sort_mode = LibrarySortMode::ReviewScore;
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let _ = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, vec![]);
        assert_eq!(state.focus.current, Some(sort_menu_id(LibrarySortMode::ReviewScore)));
        assert!(!state.handle_press(Press::Move(Dir::Up), 0.1));
        let _ = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, vec![]);
        assert_eq!(state.focus.current, Some(sort_menu_id(LibrarySortMode::Metacritic)));
        assert!(state.handle_press(Press::B, 0.2));
        assert_eq!(model.sort_mode, LibrarySortMode::ReviewScore);
    }

    #[test]
    fn w07_sort_pointer_selects_only_on_release_and_scrim_cancels() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let model = sample_model(LibraryTab::AllGames);
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let btn = |pos, pressed| egui::Event::PointerButton {
            pos, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
        };
        let _ = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, vec![]);
        let id = sort_menu_id(LibrarySortMode::Size);
        let row = ctx.read_response(id).expect("real sort choice").rect.center();
        for events in [vec![egui::Event::PointerMoved(row)], vec![btn(row, true)]] {
            let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, events);
            assert_eq!((action, close), (None, false));
        }
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, vec![btn(row, false)]);
        assert_eq!((action, close), (Some(LibraryAction::SetSort(LibrarySortMode::Size)), true));

        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let scrim = pos2(50.0, 110.0);
        for events in [vec![egui::Event::PointerMoved(scrim)], vec![btn(scrim, true)]] {
            let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, events);
            assert_eq!((action, close), (None, false));
        }
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, &mut state, screen, 1.0, &model, vec![btn(scrim, false)]);
        assert_eq!((action, close), (None, true));
        assert_eq!(model.sort_mode, LibrarySortMode::Title);
    }

    #[test]
    fn w52_library_overlay_cues_follow_painted_focus_instead_of_raw_edges() {
        use crate::bigpicture::nav_sound::{self, Cue, PlaybackPolicy};
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 800.0));
        let model = sample_model(LibraryTab::AllGames);
        let policy = PlaybackPolicy { ui_nav_sounds: true, do_not_disturb: false,
            system_muted: false, volume_percent: Some(60) };
        let frame = |drawer: &mut LibraryFilterDrawerState, key: Option<Press>| {
            let mut edge = key;
            let (_, cues) = nav_sound::record_test_cues(|| {
                let mut out = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(screen), ..Default::default()
                }, |ui| {
                    let _owner = nav_sound::input_frame(ui.ctx());
                    let policy = nav_sound::set_input_policy(ui.ctx(), policy);
                    if edge == Some(Press::Move(Dir::Up)) {
                        ui.ctx().request_discard("provisional library movement");
                        assert!(ui.ctx().will_discard());
                    }
                    if let Some(press) = edge.take()
                        && drawer.handle_press_with_feedback(press, 1.0, policy)
                    {
                        assert_eq!(press, Press::B);
                        return;
                    }
                    assert_eq!(draw_library_overlay_with_filter_batch(
                        drawer, ui, screen, 1.0, 1.0, &model, true,
                    ), (None, false, vec![]));
                });
                crate::test_textures::finish_frame(&ctx, &mut out);
            });
            cues
        };
        for (mut drawer, first) in [
            (LibraryFilterDrawerState::sort_menu(0.0), sort_menu_id(LibrarySortMode::Title)),
            (LibraryFilterDrawerState::options_menu(0.0), Id::unique("bp-steam-library-options").with(0usize)),
        ] {
            assert!(frame(&mut drawer, None).is_empty());
            let initial = drawer.focus.current.unwrap();
            assert_eq!(initial, first, "first rendered row");
            for dir in [Dir::Left, Dir::Right] {
                assert!(frame(&mut drawer, Some(Press::Move(dir))).is_empty(), "{first:?} {dir:?}");
                assert_eq!(drawer.focus.current, Some(initial));
                assert_eq!(drawer.focus.last_dir, None, "horizontal edge must not enter list focus");
            }
            assert_eq!(frame(&mut drawer, Some(Press::Move(Dir::Down))), [Cue::FocusMove]);
            assert_ne!(drawer.focus.current, Some(initial));
            assert!(frame(&mut drawer, Some(Press::Move(Dir::Up))).is_empty());
            assert_eq!(drawer.focus.current, Some(initial));
            assert!(frame(&mut drawer, Some(Press::Scroll(1))).is_empty());
            assert_eq!(frame(&mut drawer, Some(Press::B)), [Cue::Back]);
        }
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert!(frame(&mut drawer, None).is_empty());
        assert!(frame(&mut drawer, None).is_empty());
        let cancel = Id::unique("bp-filter-cancel");
        drawer.focus.current = Some(cancel);
        assert!(frame(&mut drawer, Some(Press::Move(Dir::Right))).is_empty());
        assert_eq!(drawer.focus.current, Some(cancel));
        drawer.stage_filter(LibraryAction::ToggleCategory(2));
        assert!(frame(&mut drawer, None).is_empty());
        assert_eq!(frame(&mut drawer, Some(Press::Move(Dir::Right))), [Cue::FocusMove]);
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-apply")));
        assert!(frame(&mut drawer, Some(Press::Move(Dir::Right))).is_empty());
        assert_eq!(frame(&mut drawer, Some(Press::Move(Dir::Left))), [Cue::FocusMove]);
        assert_eq!(drawer.focus.current, Some(cancel));
    }

    #[test]
    fn w16_filter_native_footer_can_reach_apply_and_emit_only_one_scoped_snapshot() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(700.0, 480.0));
        let model = sample_model(LibraryTab::AllGames);
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        let frame = |drawer: &mut LibraryFilterDrawerState| {
            let mut output = None;
            let mut rendered = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            }, |ui| {
                output = Some(draw_library_overlay_with_filter_batch(drawer, ui, screen, 1.5, 0.0, &model, true));
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            output.unwrap()
        };
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        drawer.focus.current = Some(Id::unique("bp-filter-cancel"));
        assert!(!drawer.focus.exists(Id::unique("bp-filter-apply")));
        // The original offscreen tail is not an immediate cancel; first
        // reveal the focused content row and settle its current paint.
        assert!(!drawer.handle_press(Press::A, 0.4));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-cancel")));
        assert!(drawer.scroll.target > 0.0);
        drawer.scroll.pos = drawer.scroll.target;
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert!(!drawer.handle_press(Press::Move(Dir::Right), 0.5));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-cancel")),
            "clean Apply is disabled, Right cannot escape into the body");
        drawer.stage_filter(LibraryAction::ToggleCategory(2));
        drawer.stage_filter(LibraryAction::SetPlayed(Some(true)));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert!(model.gap16_facets.categories.is_empty());
        assert_eq!(model.gap16_facets.played, None);

        drawer.focus.current = Some(Id::unique("bp-filter-cancel"));
        assert!(!drawer.handle_press(Press::Move(Dir::Right), 1.0));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-apply")));
        assert!(!drawer.handle_press(Press::Move(Dir::Left), 1.1));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-cancel")));
        assert!(!drawer.handle_press(Press::Move(Dir::Left), 1.2));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-cancel")));
        assert!(!drawer.handle_press(Press::Move(Dir::Right), 1.3));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-apply")));
        assert!(!drawer.handle_press(Press::Move(Dir::Right), 1.4));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-apply")));
        drawer.scroll.pos = drawer.scroll.target;
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert_eq!(frame(&mut drawer), (None, false, vec![]));
        assert!(!drawer.handle_press(Press::A, 2.0));
        let (action, close, batch) = frame(&mut drawer);
        assert!(close && batch.is_empty());
        let Some(LibraryAction::ScopedFilter { scope, change, .. }) = action else {
            panic!("one scoped Apply expected");
        };
        assert_eq!(Some(scope), model.filter_scope);
        let LibraryAction::ApplyFilters(draft) = *change else {
            panic!("signed whole-draft action expected");
        };
        assert_eq!(draft.gap16_facets.categories.as_slice(), &[2]);
        assert_eq!(draft.gap16_facets.played, Some(true));
        assert_eq!(frame(&mut drawer), (None, true, vec![]));
    }

    #[test]
    fn w16_filter_cancel_is_zero_write_and_refresh_retires_only_stale_drafts() {
        let mut model = sample_model(LibraryTab::AllGames);
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert!(drawer.draft_for(&model).is_some());
        drawer.stage_filter(LibraryAction::SetFacetLanguage(Some("german".into())));
        drawer.gap16.edit = Some(gap16_filter::Group::Language);
        assert!(!drawer.handle_press(Press::A, 1.0));
        assert!(!drawer.handle_press(Press::B, 1.0));
        assert_eq!(drawer.focus.current, Some(gap16_filter::Group::Language.id()));
        assert!(drawer.draft_dirty() && !drawer.press && drawer.dir.is_none());
        assert!(!drawer.handle_press(Press::A, 1.0));
        assert!(!drawer.press, "B fences a second same-frame A");
        drawer.gap16.suppress_input = false;
        assert!(drawer.handle_press(Press::B, 2.0));
        assert_eq!(drawer.finish_filter(true), (None, true));
        assert_eq!(model.gap16_facets.language, None);

        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert!(drawer.draft_for(&model).is_some());
        drawer.stage_filter(LibraryAction::ToggleTag(Some("RPG".into())));
        model.available_tags.clear();
        assert_eq!(drawer.draft_for(&model).unwrap().selected_tag.as_deref(), Some("RPG"));
        model.controller_full_only = true;
        assert!(drawer.draft_for(&model).is_none());
        assert_eq!(drawer.finish_filter(true), (None, true));

        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert!(drawer.draft_for(&model).is_some());
        drawer.stage_filter(LibraryAction::ToggleTag(Some("RPG".into())));
        model.filter_scope.as_mut().unwrap().visit += 1;
        assert!(drawer.draft_for(&model).is_none());
        assert_eq!(drawer.finish_filter(true), (None, true));
    }

    #[test]
    fn w15b_centered_ready_obeys_same_owner_apply_and_cancel() {
        let ctx = egui::Context::default();
        let mut model = sample_model(LibraryTab::AllGames);
        let scope = model.filter_scope.unwrap();
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            let view = W08View {
                owner: scope.owner, frame: ui.ctx().cumulative_frame_nr(),
                tab: model.active_tab, ready: false, shortcut_scope: ShortcutScope::All,
                shortcut_alphabetical: false, shortcut_opener: None,
            };
            w08_store_view(ui, view);
            let mut drawer = LibraryFilterDrawerState::new(0.0);
            drawer.bind_scope(scope);
            assert!(drawer.draft_for_live(&model, w08_live_view(ui, &model)).is_some());
            drawer.stage_ready(true);
            assert!(drawer.draft_dirty());
            assert_eq!(drawer.draft_ready(), Some(true));
            assert!(!w08_live_view(ui, &model).unwrap().ready);
            assert_eq!(drawer.finish_filter_live(ui, w08_live_view(ui, &model), false), (None, true));
            assert!(!w08_live_view(ui, &model).unwrap().ready);
            assert_eq!(drawer.finish_filter_live(ui, w08_live_view(ui, &model), true), (None, true));

            let mut drawer = LibraryFilterDrawerState::new(0.0);
            drawer.bind_scope(scope);
            assert!(drawer.draft_for_live(&model, w08_live_view(ui, &model)).is_some());
            drawer.stage_ready(true);
            drawer.stage_filter(LibraryAction::ToggleCategory(2));
            let (action, close) = drawer.finish_filter_live(ui, w08_live_view(ui, &model), true);
            assert!(close);
            let Some(LibraryAction::ApplyFilters(draft)) = action else {
                panic!("one committed draft alongside Ready");
            };
            assert_eq!(draft.gap16_facets.categories.as_slice(), &[2]);
            assert!(draft.ready_only);
            assert!(!w08_live_view(ui, &model).unwrap().ready,
                "eligibility cannot publish the candidate before the actual host applies");
            assert!(model.gap16_facets.categories.is_empty());
            assert_eq!(drawer.finish_filter_live(ui, w08_live_view(ui, &model), true), (None, true));
            // Simulate the host's observed committed snapshot, not a temp W08 write.
            model.ready_only = draft.ready_only;
            model.gap16_facets = draft.gap16_facets;
            assert!(w08_live_view(ui, &model).unwrap().ready);

            let mut drawer = LibraryFilterDrawerState::new(0.0);
            drawer.bind_scope(scope);
            assert!(drawer.draft_for_live(&model, w08_live_view(ui, &model)).is_some());
            drawer.stage_filter(LibraryAction::ClearFilters);
            assert_eq!(drawer.draft_ready(), Some(false));
            assert!(w08_live_view(ui, &model).unwrap().ready);
            let other = W08View { owner: scope.owner + 1, ready: true, ..view };
            w08_store_view(ui, other);
            assert_eq!(drawer.finish_filter_live(ui, w08_live_view(ui, &model), true), (None, true));
            let current = w08_live_view(ui, &model).unwrap();
            assert_eq!(current.owner, other.owner);
            assert!(current.ready);
        }));
    }

    #[test]
    fn w17_sort_cancel_gate_uses_the_entire_painted_row_and_scroll_settlement() {
        let clip = Rect::from_min_max(pos2(0.0, 0.0), pos2(360.0, 300.0));
        let row = |y| Rect::from_min_size(pos2(0.0, y), vec2(360.0, 44.0));
        let mut scroll = Scroller::default();
        assert!(!sort_cancel_is_settled(row(305.0), clip, 0.0, &scroll));
        assert!(!sort_cancel_is_settled(row(278.0), clip, 0.0, &scroll));
        assert!(!sort_cancel_is_settled(row(-1.0), clip, 0.0, &scroll));
        scroll.target = 18.0;
        assert!(!sort_cancel_is_settled(row(256.0), clip, 0.0, &scroll));
        scroll.pos = 18.0;
        assert!(!sort_cancel_is_settled(row(256.0), clip, 0.0, &scroll),
            "settling after paint cannot retroactively authorize that frame");
        assert!(sort_cancel_is_settled(row(256.0), clip, 18.0, &scroll));
    }

    #[test]
    fn w17_sort_cancel_touch_must_start_and_end_on_the_same_settled_paint() {
        let row = Rect::from_min_size(pos2(0.0, 256.0), vec2(360.0, 44.0));
        let press = |pressed| egui::Event::PointerButton {
            pos: row.center(),
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let mut armed = None;
        assert!(!sort_cancel_pointer_release(&mut armed, row, false, &[press(true)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[press(false)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[press(true)]));
        let shifted = row.translate(vec2(0.0, -1.0));
        assert!(!sort_cancel_pointer_release(&mut armed, shifted, true, &[press(false)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[press(true)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, false, &[]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[press(false)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[press(true)]));
        assert!(sort_cancel_pointer_release(&mut armed, row, true, &[press(false)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[press(false)]));
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[press(true)]));
        let outside = egui::Event::PointerButton {
            pos: row.left_top() - vec2(1.0, 1.0),
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: egui::Modifiers::NONE,
        };
        assert!(!sort_cancel_pointer_release(&mut armed, row, true, &[outside]));
    }

    #[test]
    fn w17_sort_cancel_direction_and_a_only_reveal_then_require_a_new_a() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(640.0, 300.0));
        let scale = 1.5;
        let model = sample_model(LibraryTab::AllGames);
        let mut state = LibraryFilterDrawerState::sort_menu(0.0);
        let mut frame = |state: &mut LibraryFilterDrawerState| {
            let (action, close, _) = w07_sort_frame(&ctx, &mut textures, state, screen, scale, &model, vec![]);
            (action, close)
        };
        assert_eq!(frame(&mut state), (None, false));
        assert!(state.focus.exists(w08_sort_cancel_id()));
        state.focus.current = Some(SORT_MENU_ENTRIES.last().unwrap().id());
        assert!(!state.handle_press(Press::Move(Dir::Down), 0.1));
        assert!(!state.handle_press(Press::A, 0.1));
        assert_eq!(frame(&mut state), (None, false));
        assert_eq!(state.focus.current, Some(w08_sort_cancel_id()));
        assert!(state.scroll.target > state.scroll.pos);
        assert!(!state.handle_press(Press::A, 0.2));
        assert_eq!(frame(&mut state), (None, false));
        state.scroll.pos = state.scroll.target;
        assert_eq!(frame(&mut state), (None, false), "no queued activation");
        assert!(!state.handle_press(Press::A, 0.3));
        assert_eq!(frame(&mut state), (None, true));
        assert_eq!(model.sort_mode, LibrarySortMode::Title);
    }

    #[test]
    fn w07_sort_cancel_restores_same_card_and_commit_reveals_same_app_after_reorder() {
        use super::super::super::{Page, Tab, steam_skin_switch::ActiveSkin};

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 40.0), pos2(1280.0, 680.0));
        let (mut model, cols, stride) = multirow_fixture(view);
        let cards = model.games.iter().map(|item| (item.app_id, FixtureArt::Missing, FixtureArt::Missing))
            .collect::<Vec<_>>();
        let (_cover, _) = install_fixture_covers(&ctx, &cards);
        let i = cols * 6 + 1;
        let app_id = model.games[i].app_id;
        let id = model.games[i].focus_id;
        let mut bp = BigPicture::default();
        bp.skin.set_skin(ActiveSkin::SteamGameMode);
        bp.tab = Tab::Library;
        bp.stack.clear();
        bp.focus.current = Some(id);
        let offset = stride * 6.0 + 18.0;
        bp.scroller("page").pos = offset;
        bp.scroller("page").target = offset;
        let _ = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        let original_rect = bp.focus.focused().unwrap().0;
        let source = Page::Tab(Tab::Library);
        let opening = [(Press::A, false), (Press::Y, false)];
        assert!(bp.consume_library_sort_open(&source, &opening, 1.0));
        bp.focus.pause_frame();
        let state = bp.library_filter_drawer.as_mut().unwrap();
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, state, screen, 1.0, &model, vec![]);
        assert_eq!((action, close), (None, false), "opening A must not confirm");
        assert!(state.handle_press(Press::B, 2.0));
        bp.close_library_filter_drawer();
        let (returned, _, action) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert_eq!(returned, offset);
        assert!(action.is_none());
        assert_eq!(bp.focus.current, Some(id));
        assert_eq!(bp.focus.focused().unwrap().0, original_rect);

        assert!(bp.consume_library_sort_open(&source, &[(Press::Y, false)], 3.0));
        bp.focus.pause_frame();
        let state = bp.library_filter_drawer.as_mut().unwrap();
        let _ = w07_sort_frame(&ctx, &mut textures, state, screen, 1.0, &model, vec![]);
        // Title -> friends -> achievements -> playtime -> Recent.
        for now in [3.04, 3.08, 3.12, 3.16] {
            assert!(!state.handle_press(Press::Move(Dir::Down), now));
            let (action, close, _) = w07_sort_frame(&ctx, &mut textures, state, screen, 1.0, &model, vec![]);
            assert_eq!((action, close), (None, false));
        }
        assert!(!state.handle_press(Press::A, 3.2));
        let (action, close, _) = w07_sort_frame(&ctx, &mut textures, state, screen, 1.0, &model, vec![]);
        assert!(close);
        let Some(LibraryAction::SetSort(LibrarySortMode::Recent)) = action else { panic!("explicit SetSort expected") };
        bp.close_library_filter_drawer();
        // Fixture for the rebuilt Recent model: the same AppId moved six rows.
        // The production SetSort handler already persists the mode and builds that model.
        model.sort_mode = LibrarySortMode::Recent;
        model.games.rotate_left(i);
        assert_eq!(model.games[0].app_id, app_id);
        let (_, _, blocked) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true);
        assert!(blocked.is_none(), "never open a hidden/virtual card during reposition");
        for _ in 0..90 {
            let _ = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
            let at_rest = {
                let sc = bp.scroller("page");
                (sc.pos - sc.target).abs() < 0.01
            };
            if at_rest && bp.focus.focused().is_some_and(|(rect, _)| view.contains_rect(rect)) {
                break;
            }
        }
        let _ = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, false);
        assert_eq!(bp.focus.current, Some(id));
        assert!(bp.focus.focused().is_some_and(|(rect, _)| rect.intersect(view).is_positive()));
        let (_, _, confirm) = multirow_frame(&ctx, &mut textures, &mut bp, screen, view, &model, true);
        assert_eq!(confirm, Some(LibraryAction::OpenGame(app_id)));
    }

    #[test]
    fn p0_03_steamos_filter_drawer_uses_distinct_modes_and_localized_labels() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1100.0));
        let mut model = sample_model(LibraryTab::AllGames);
        model.deck_filter = DeckFilter::Verified;
        for lang in i18n::Lang::ALL {
            let labels = steamos_filter_labels(lang);
            assert!(labels.iter().all(|label| !label.is_empty()));
            assert!(labels[1] != labels[2] && labels[2] != labels[3] && labels[1] != labels[3]);
        }

        for (index, mode) in SteamOsFilter::MODES.into_iter().enumerate() {
            let ctx = egui::Context::default();
            let mut drawer = LibraryFilterDrawerState::new(0.0);
            drawer.gap16.started = true;
            drawer.focus.current = Some(steamos_filter_id(mode));
            let run = |drawer: &mut LibraryFilterDrawerState, now, events| {
                let mut result = (None, false);
                let mut out = ctx.run_ui(
                    egui::RawInput { screen_rect: Some(screen), time: Some(now), events, ..Default::default() },
                    |ui| result = draw_filter_drawer(drawer, ui, screen, 1.0, now, 0.0, &model),
                );
                crate::test_textures::finish_frame(&ctx, &mut out);
                result
            };
            assert_eq!(run(&mut drawer, 1.0, vec![]), (None, false));
            assert_eq!(drawer.focus.current, Some(steamos_filter_id(mode)));
            let result = if index == 1 {
                // Pointer and controller choose the same draft row without publishing.
                let target = ctx.read_response(steamos_filter_id(mode)).expect("actual SteamOS row").interact_rect.intersect(screen);
                assert!(target.is_positive());
                let pos = target.center();
                let pointer = |pressed| egui::Event::PointerButton {
                    pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE,
                };
                assert_eq!(run(&mut drawer, 1.8, vec![egui::Event::PointerMoved(pos)]), (None, false));
                assert_eq!(run(&mut drawer, 1.9, vec![pointer(true)]), (None, false));
                run(&mut drawer, 2.0, vec![pointer(false)])
            } else {
                assert!(!drawer.handle_press(Press::A, 1.1));
                run(&mut drawer, 1.1, vec![])
            };
            assert_eq!(result, (None, false), "a row only stages");
            assert_eq!(drawer.focus.current, Some(steamos_filter_id(mode)));
            assert_eq!(drawer.draft_for(&model).unwrap().steamos_filter, mode);
            if mode != model.steamos_filter {
                assert_eq!(run(&mut drawer, 2.1, vec![]), (None, false));
                drawer.focus.current = Some(Id::unique("bp-filter-apply"));
                assert!(!drawer.handle_press(Press::A, 2.2));
                assert_eq!(run(&mut drawer, 2.2, vec![]), (None, false));
                assert!(drawer.draft_dirty());
                drawer.scroll.pos = drawer.scroll.target;
                assert_eq!(run(&mut drawer, 2.3, vec![]), (None, false));
                assert_eq!(run(&mut drawer, 2.4, vec![]), (None, false));
                assert!(!drawer.handle_press(Press::A, 2.5));
                let (action, close) = run(&mut drawer, 2.5, vec![]);
                assert!(close);
                let Some(LibraryAction::ApplyFilters(draft)) = action else {
                    panic!("explicit Apply must emit one whole draft");
                };
                assert_eq!(draft.steamos_filter, mode);
                assert_eq!(draft.deck_filter, DeckFilter::Verified);
                model.steamos_filter = mode;
            }
            assert_eq!(model.deck_filter, DeckFilter::Verified);
        }
    }

    #[test]
    fn lb_rb_x_y_shortcuts_and_filter_drawer_lifecycle() {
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
            crate::test_textures::finish_frame(&ctx, &mut out);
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
            Some(LibraryAction::OpenSort)
        );

        // Centered filter lifecycle: B/X close, and opening A cannot modify a facet.
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert!(!drawer.handle_press(Press::Move(Dir::Down), 0.1));
        assert!(drawer.handle_press(Press::B, 0.2));
        assert!(drawer.handle_press(Press::X, 0.3));

        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert!(!drawer.handle_press(Press::A, 0.5));
        let drawer_screen = Rect::from_min_max(pos2(0.0, 0.0), pos2(1280.0, 680.0));
        let frame = |drawer: &mut LibraryFilterDrawerState| {
            let mut result = (None, false);
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(screen), ..Default::default() },
                |ui| result = draw_filter_drawer(drawer, ui, drawer_screen, 1.0, 1.0, 0.0, &model),
            );
            crate::test_textures::finish_frame(&ctx, &mut out);
            (result, flatten_clipped_shapes(&out.shapes))
        };
        let (result, shapes) = frame(&mut drawer);
        assert_eq!(result, (None, false), "opening A must not alter any facet");
        assert!(drawer.gap16.started);
        assert!(!drawer.draft_dirty());
        assert_eq!(drawer.focus.current, Some(steamos_filter_id(SteamOsFilter::All)));
        let has_centered_panel = shapes.iter().any(|sh| match sh {
            Shape::Rect(r) => {
                r.fill == Color32::from_rgb(16, 22, 29)
                    && (r.rect.width() - drawer_screen.width() * 0.488).abs() < 0.01
                    && (r.rect.center().x - drawer_screen.center().x).abs() < 0.01
                    && r.rect.left() > drawer_screen.left()
                    && r.rect.right() < drawer_screen.right()
            }
            _ => false,
        });
        assert!(has_centered_panel, "expected the actual centered filter sheet");
        let deck = gap16_filter::deck_options_id();
        assert!(drawer.focus.exists(deck));
        drawer.focus.current = Some(deck);
        assert_eq!(frame(&mut drawer).0, (None, false));
        drawer.scroll.pos = drawer.scroll.target;
        assert_eq!(frame(&mut drawer).0, (None, false));
        assert!(ctx.read_response(deck).is_some_and(|r| r.interact_rect.is_positive()));
        assert!(!drawer.handle_press(Press::A, 0.6));
        assert_eq!(frame(&mut drawer).0, (None, false));
        assert!(drawer.gap16.advanced);
        assert!(!drawer.draft_dirty());
        let verified = drawer_deck_verified_id();
        // Expansion consumes A after this layout's rows have been registered.
        // The real Verified row only belongs to the next completed draw.
        assert_eq!(drawer.focus.current, Some(deck));
        assert!(!drawer.focus.exists(verified));
        assert_eq!(frame(&mut drawer).0, (None, false));
        assert!(drawer.focus.exists(verified));
        assert!(!drawer.draft_dirty(), "expansion cannot stage a hidden row");
        assert!(!drawer.handle_press(Press::Move(Dir::Down), 0.61));
        assert_eq!(frame(&mut drawer).0, (None, false));
        // The official Installed summary is not a focusable intervening row.
        // Its actual toggle is still registered in the Play state group.
        assert!(drawer.focus.exists(drawer_scope_id(InstallScope::InstalledLocal)));
        assert_eq!(drawer.focus.current, Some(verified));
        drawer.scroll.pos = drawer.scroll.target;
        assert_eq!(frame(&mut drawer).0, (None, false));
        assert_eq!(drawer.focus.current, Some(verified));
        assert!(ctx.read_response(verified).is_some_and(|r| r.interact_rect.height() + 0.01 >= paint::MIN_HIT_TARGET_PX));
        assert!(!drawer.handle_press(Press::A, 0.7));
        assert_eq!(frame(&mut drawer).0, (None, false), "a real Verified press stages only");
        assert!(drawer.draft_dirty());
        let mut expected = FilterDraft::from_model(&model);
        expected.stage(LibraryAction::ToggleDeckFilter(DeckFilter::Verified));
        assert_eq!(drawer.filter_draft.as_ref().unwrap().draft, expected);
        assert_eq!(model.deck_filter, DeckFilter::Any);
        assert_eq!(frame(&mut drawer).0, (None, false));
        drawer.focus.current = Some(Id::unique("bp-filter-cancel"));
        assert!(!drawer.handle_press(Press::Move(Dir::Right), 0.8));
        assert_eq!(frame(&mut drawer).0, (None, false));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-apply")));
        assert!(!drawer.handle_press(Press::A, 0.9));
        assert_eq!(frame(&mut drawer).0, (None, false), "A while revealing the tail is not Apply");
        assert_eq!(drawer.filter_draft.as_ref().unwrap().draft, expected);
        drawer.scroll.pos = drawer.scroll.target;
        assert_eq!(frame(&mut drawer).0, (None, false));
        assert_eq!(frame(&mut drawer).0, (None, false));
        assert!(!drawer.handle_press(Press::A, 1.1));
        assert_eq!(frame(&mut drawer).0, (Some(LibraryAction::ApplyFilters(expected)), true));
        assert_eq!(frame(&mut drawer).0, (None, true), "no replay after Apply");
        assert_eq!(model.deck_filter, DeckFilter::Any);
    }

    #[test]
    fn w42_nested_collection_return_accepts_only_causal_direct_back() {
        let mut ticket = CollectionReturnWindow::new(15);
        assert!(!ticket.restore(15, true)); // the host handles the ordinary exit
        assert!(!ticket.observe_drill(17, true)); // no member departure
        ticket.departure();
        assert!(!ticket.observe_drill(17, false));
        assert!(!ticket.observe_drill(18, true));
        assert!(ticket.observe_drill(17, true));
        assert!(ticket.restore(17, false)); // a subsequent collection-level B
        assert!(!ticket.restore(19, true));
        ticket.departure();
        assert!(ticket.observe_drill(19, true));
        assert!(ticket.restore(19, false));
        let first = CollectionKey::LocalGroup { owner: 41, id: 7 };
        let same_title_elsewhere = CollectionKey::LocalGroup { owner: 41, id: 9 };
        assert_ne!(collection_card_id(&first), collection_card_id(&same_title_elsewhere));
    }

    #[test]
    fn w52_hidden_root_visible_receipt_same_scope_touch_and_controller() {
        let ctx=egui::Context::default();
        let view=Rect::from_min_size(Pos2::ZERO,vec2(900.,600.));
        let theme=Theme::default();
        let mut model=sample_model(LibraryTab::Collections);
        model.collections.clear();
        let owner=model.filter_scope.unwrap().owner;
        let id=hidden_root_paint_id();
        assert_eq!(id,Id::unique("bp-steam-lib-account-hidden-preview"));
        let mut bp=BigPicture::default();
        let pos=pos2(120.,120.);
        let edge=|pressed|egui::Event::PointerButton {pos,pressed,button:egui::PointerButton::Primary,
            modifiers:egui::Modifiers::NONE};
        let frame=|bp:&mut BigPicture, count, offer_owner, login, active, recovering, confirm, events| {
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            let scope=crate::bigpicture::collections::LibraryHiddenRootOffer::fixture(
                offer_owner,7,login,11,count).paint_scope();
            #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
            let scope=(offer_owner,7,login,11,count);
            let root=HiddenRootFrame {scope,active,recovering,
                accepted:std::cell::Cell::new(None),registered:std::cell::Cell::new(None)};
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(view),focused:true,events,..Default::default()},|ui|{
                ui.set_clip_rect(view);
                bp.focus.current=Some(id);
                bp.focus.begin(ui,None,confirm);
                let mut input=base_draw_input(view,&theme);
                input.hidden_root=Some(&root);
                let mut activation=LibraryCardActivation::begin(bp,ui,&input,&model,"hidden-root-fixture",false);
                let _=draw_hidden_root_entry(bp,ui,&root,&mut activation,30.,80.,600.,view,1.,true);
                activation.finish(ui);
                bp.focus.end(&[id],LibraryTab::Collections.id());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (root.accepted.get().is_some(),root.registered.get().is_some())
        };
        for count in [Some(0),Some(1),Some(12_000)] {
            assert_eq!(frame(&mut bp,count,owner,2,true,false,false,vec![]),(false,true));
            assert_eq!(frame(&mut bp,count,owner,2,true,false,true,vec![]),(true,true));
        }
        assert_eq!(frame(&mut bp,None,owner,2,true,false,true,vec![]),(false,false));
        assert_eq!(frame(&mut bp,Some(1),owner+1,2,true,false,true,vec![]),(false,false));
        assert_eq!(frame(&mut bp,Some(1),owner,2,true,false,false,vec![egui::Event::PointerMoved(pos)]),(false,true));
        assert_eq!(frame(&mut bp,Some(1),owner,2,true,false,false,vec![edge(true)]),(false,true));
        assert_eq!(frame(&mut bp,Some(1),owner,2,true,false,false,vec![edge(false)]),(true,true));
        assert_eq!(frame(&mut bp,Some(1),owner,2,true,false,false,vec![edge(true)]),(false,true));
        assert_eq!(frame(&mut bp,Some(1),owner,3,true,false,false,vec![edge(false)]),(false,true),
            "same owner in a later UI login cannot inherit the old down");
        assert_eq!(frame(&mut bp,Some(1),owner,3,false,true,true,vec![]),(false,true),
            "recovery registers the actual opener without accepting inherited input");
        assert_eq!(frame(&mut bp,Some(1),owner,3,false,false,true,vec![]),(false,false));
    }

    #[test]
    fn w52_dynamic_collection_badges_are_typed_only_and_count_denominators_are_not_guessed() {
        let ctx=egui::Context::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(900.,600.));
        let model=sample_model(LibraryTab::Collections);
        let mut card=model.collections[0].clone();
        card.name="An exceptionally long identical name for dynamic and static collection fixtures".into();
        let owner=model.filter_scope.unwrap().owner;
        let keys=[
            CollectionKey::AccountDynamic {owner,id:"same".into()},
            CollectionKey::DeviceDynamic {owner,id:"same".into()},
            CollectionKey::AccountStatic {owner,id:"same".into()},
            CollectionKey::LocalGroup {owner,id:7},
        ];
        assert_ne!(collection_card_id(&keys[0]),collection_card_id(&keys[1]));
        assert_ne!(collection_card_id(&keys[0]),collection_card_id(&keys[2]));
        assert_eq!(collection_count_text(0,None),"0");
        assert_eq!(collection_count_text(0,Some(6)),"0/6");
        assert_eq!(collection_count_text(3,Some(8)),"3/8");
        assert_eq!(collection_count_text(8,Some(8)),"8");
        assert_eq!(collection_count_text(5,Some(2)),"5");
        for dpr in [1.0,1.25,1.42,1.5,2.0] {
            ctx.set_pixels_per_point(dpr);
            let mut observed=Vec::new();
            let mut out=ctx.run_ui(egui::RawInput {screen_rect:Some(screen),..Default::default()},|ui|{
                for (i,key) in keys.iter().enumerate() {
                    card.key=key.clone();
                    card.count=if i==0 {0} else {12_000};
                    let area=Rect::from_min_size(pos2(25.,40.+i as f32*80.),vec2(270.,56.));
                    let badge=paint_collection_dynamic_badge(ui.painter(),&card.key,area,1.5);
                    observed.push((area,badge,collection_accessible_name(&card)));
                }
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            for (i,(area,badge,label)) in observed.into_iter().enumerate() {
                assert_eq!(badge.is_some(),i<2);
                if let Some(badge)=badge {
                    assert!(area.contains_rect(badge) && badge.center().x>area.center().x);
                    assert!(label.contains(t!("Dynamic collections")));
                } else {
                    assert_eq!(label,card.name);
                }
            }
        }
    }

    #[test]
    fn w47_root_collection_removal_returns_only_to_a_real_identity_or_empty_control() {
        let mut model = sample_model(LibraryTab::Collections);
        model.can_manage_local_collections = false;
        let scope = model.filter_scope.unwrap();
        let original = model.collections[0].clone();
        let successor = model.collections[1].clone();
        let displaced = LibraryCollectionCard {
            key: CollectionKey::LocalGroup { owner: scope.owner, id: 867_5309 },
            ..original.clone()
        };
        let id = collection_card_id(&original.key);
        let next = collection_card_id(&successor.key);
        let anchor = RootCollectionAnchor { scope, id, index: 0, following: Some(next), preceding: None };
        let replacement = |model: &LibraryModel, current| {
            let plan = RootCollectionPlan::build(model, Some(CollectionSort::NameAscending));
            anchor.replacement(RootCollectionView { model, plan: &plan }, current)
        };
        assert_eq!(replacement(&model, Some(id)), None);
        model.collections = vec![displaced, successor];
        assert_eq!(replacement(&model, Some(id)), Some(next));
        assert_eq!(replacement(&model, Some(next)), None); // intentional selection wins
        model.collections.clear();
        assert_eq!(replacement(&model, Some(id)), Some(LibraryTab::Collections.id()));
        model.active_filter_count = 1;
        assert_eq!(replacement(&model, Some(id)), Some(Id::unique("bp-steam-lib-empty-clear-filters")));
        model.can_manage_local_collections = true;
        assert_eq!(replacement(&model, Some(id)), Some(Id::unique("bp-steam-lib-manage-local-collections")));
        model.filter_scope = Some(FilterScope { epoch: scope.epoch + 1, ..scope });
        assert_eq!(replacement(&model, Some(id)), None);
    }

    #[test]
    fn w47_root_removal_discards_the_old_edge_in_the_real_grid() {
        let ctx = egui::Context::default();
        let view = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::Collections);
        model.can_manage_local_collections = false;
        model.games.clear();
        let removed = collection_card_id(&model.collections[0].key);
        let neighbor = collection_card_id(&model.collections[1].key);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(removed);
        let paint = |bp: &mut BigPicture, model: &LibraryModel, confirm: bool| {
            let mut action = None;
            let raw = egui::RawInput { screen_rect: Some(view), focused: true, ..Default::default() };
            let mut out = ctx.run_ui(raw, |ui| {
                ui.set_clip_rect(view);
                bp.preferred = None;
                bp.focus.begin(ui, None, confirm);
                let mut input = base_draw_input(view, &theme);
                input.top = view.top() - bp.scroller("page").pos;
                action = draw_inner(bp, ui, input, model).1;
                let preferred: Vec<_> = bp.preferred.into_iter().collect();
                bp.focus.end(&preferred, model.active_tab.id());
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            action
        };
        assert_eq!(paint(&mut bp, &model, false), None);
        assert_eq!(bp.focus.current, Some(removed));
        model.collections.remove(0);
        model.counts.collections = 1;
        assert_eq!(paint(&mut bp, &model, true), None, "old A cannot activate the surviving card");
        assert_eq!(bp.focus.current, Some(neighbor));
        model.collections.clear();
        model.counts.collections = 0;
        assert_eq!(paint(&mut bp, &model, true), None, "old A cannot activate the empty fallback");
        assert_eq!(bp.focus.current, Some(LibraryTab::Collections.id()));
    }

    fn w52_synthetic_root_collections() -> LibraryModel {
        let mut model = sample_model(LibraryTab::Collections);
        model.can_manage_local_collections = false;
        model.games.clear();
        model.shortcuts.clear();
        model.collections = (0..2048).map(|i| LibraryCollectionCard {
            key: if i % 11 == 0 {
                CollectionKey::AccountDynamic { owner: 7, id: format!("dynamic-{i}") }
            } else {
                CollectionKey::AccountStatic { owner: 7, id: format!("static-{i}") }
            },
            // Include case-only, non-ASCII, and exactly duplicated display names.
            name: ["Zeta", "zeta", "Élan", "élan", "合集", "Same", "Same"][i % 7].to_owned(),
            count: (i * 37) % 31,
            eligible_total: Some(32),
            read_only_steam: true,
            collage_apps: Vec::new(),
            typed_collage: Vec::new(),
            typed_missing: 0,
        }).collect();
        model.counts.collections = model.collections.len();
        model
    }

    fn w52_root_raw_input(screen: Rect, density: f32) -> egui::RawInput {
        let mut raw = egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        raw.viewports.entry(egui::ViewportId::ROOT).or_default().native_pixels_per_point = Some(density);
        raw
    }

    fn w52_root_plan_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        source: &std::sync::Arc<LibraryModel>, screen: Rect, density: f32, in_game: bool,
    ) -> std::sync::Arc<RootCollectionPlan> {
        let mut result = None;
        let mut frame = ctx.run_ui(w52_root_raw_input(screen, density), |ui| {
            result = Some(root_collection_plan(ui, in_game, source));
        });
        textures.finish(&mut frame);
        assert_eq!(frame.pixels_per_point, density);
        result.expect("root projection")
    }

    #[test]
    fn w52_root_collection_projection_reuses_exact_arc_and_rejects_same_size_replacement() {
        use std::sync::Arc;

        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let compact = Rect::from_min_size(Pos2::ZERO, vec2(1000.0, 800.0));
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut plan_frame = |source: &Arc<LibraryModel>, rect, density, in_game| {
            w52_root_plan_frame(&ctx, &mut textures, source, rect, density, in_game)
        };

        let source = Arc::new(w52_synthetic_root_collections());
        let base = plan_frame(&source, screen, 1.0, false);
        for i in 0..128 {
            let plan = if i % 2 == 0 {
                plan_frame(&source, compact, 1.5, false)
            } else {
                plan_frame(&source, screen, 1.0, false)
            };
            assert!(Arc::ptr_eq(&base, &plan), "resize and DPR changes reuse the exact plan");
        }
        assert_eq!(Arc::strong_count(&source), 1, "cache retains only a weak source");
        for sort in [CollectionSort::NameAscending, CollectionSort::NameDescending,
            CollectionSort::CountAscending, CollectionSort::CountDescending]
        {
            set_root_collection_sort(&ctx, 7, sort);
            let expected = root_collection_order(&source.collections, sort);
            let plan = plan_frame(&source, screen, 1.0, false);
            let cards = RootCollectionView { model: &source, plan: &plan };
            assert_eq!(plan.order, expected);
            assert!(cards.iter().zip(&expected).all(|(card, &i)| std::ptr::eq(card, &source.collections[i])));
            assert_eq!(cards.len(), 2048);
            assert!(plan.supports_responsive);
        }

        let before = plan_frame(&source, screen, 1.0, false);
        assert!(!Arc::ptr_eq(&base, &before), "sort changes the plan with the same Arc");
        let mut filtered = (*source).clone();
        filtered.controller_full_only = true;
        filtered.active_filter_count = 1;
        let id = collection_card_id(&filtered.collections[1].key);
        let next = collection_card_id(&filtered.collections[2].key);
        filtered.collections[1] = LibraryCollectionCard {
            key: CollectionKey::DeviceDynamic { owner: 7, id: "replacement".into() },
            name: "New".into(),
            count: 0,
            typed_missing: 1,
            ..filtered.collections[1].clone()
        };
        let scope = filtered.filter_scope.unwrap();
        let filtered = Arc::new(filtered);
        let reprojected = plan_frame(&filtered, screen, 1.0, false);
        let cards = RootCollectionView { model: &filtered, plan: &reprojected };
        assert_eq!(cards.len(), source.collections.len());
        assert!(!Arc::ptr_eq(&before, &reprojected));
        assert!(!reprojected.supports_responsive);
        assert!(!root_collection_has_target(cards, id));
        assert!(root_collection_has_target(cards, next));
        let anchor = RootCollectionAnchor { scope, id, index: 0, following: Some(next), preceding: None };
        assert_eq!(anchor.replacement(cards, Some(id)), Some(next));

        let changed_geometry = plan_frame(&filtered, compact, 1.5, false);
        assert!(Arc::ptr_eq(&reprojected, &changed_geometry));
        let other_surface = plan_frame(&filtered, screen, 1.0, true);
        assert!(!Arc::ptr_eq(&reprojected, &other_surface));
        assert_eq!(reprojected.order, other_surface.order);
        assert!(Arc::ptr_eq(&reprojected, &plan_frame(&filtered, screen, 1.0, false)));

        let mut reopened = (*filtered).clone();
        reopened.filter_scope = Some(FilterScope { epoch: scope.epoch + 1, ..scope });
        let reopened = Arc::new(reopened);
        let reopened_plan = plan_frame(&reopened, screen, 1.0, false);
        assert!(!Arc::ptr_eq(&reprojected, &reopened_plan));
        assert_eq!(anchor.replacement(RootCollectionView { model: &reopened, plan: &reopened_plan }, Some(id)), None);

        let mut other_account = (*reopened).clone();
        other_account.filter_scope = Some(FilterScope { owner: 71, ..scope });
        let other_account = Arc::new(other_account);
        let other_plan = plan_frame(&other_account, screen, 1.0, false);
        assert!(!Arc::ptr_eq(&reopened_plan, &other_plan));
        assert!(other_plan.first_owned.is_none(), "the prior account's cards are not admitted");
    }

    fn w52_render_root_projection(
        renderer: (&egui::Context, &mut crate::test_textures::FrameTextures),
        source: &std::sync::Arc<LibraryModel>, width: f32, density: f32,
        scale: f32, strip: Option<f32>, cached: bool, focused: Id,
    ) -> ((f32, Rect, Option<Id>), Option<std::sync::Arc<RootCollectionPlan>>) {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(width, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 76.0), pos2(width, 1003.0));
        let theme = Theme::default();
        let (ctx, textures) = renderer;
        let mut bp = BigPicture::default();
        bp.focus.current = Some(focused);
        let mut geometry = None;
        let mut frame = ctx.run_ui(w52_root_raw_input(screen, density), |ui| {
            bp.focus.begin(ui, None, false);
            let plan = cached.then(|| root_collection_plan(ui, false, source));
            let mut input = base_draw_input(view, &theme);
            input.scale = scale;
            input.strip_unit = strip;
            input.model_source = Some(source);
            if let Some(plan) = plan.as_deref() {
                input.root_collections = Some(RootCollectionView { model: source, plan });
            }
            let (height, action) = draw_inner(&mut bp, ui, input, source);
            geometry = Some((height, action, bp.preferred, bp.focus.current, bp.focus.focused().map(|hit| hit.0), plan));
        });
        textures.finish(&mut frame);
        let (height, action, preferred, current, rect, plan) = geometry.expect("actual root layout");
        assert!(action.is_none());
        assert_eq!(current, Some(focused));
        let rect = rect.expect("controller can find a remote key");
        assert!(rect.is_positive() && !rect.intersects(view));
        ((height, rect, preferred), plan)
    }

    #[test]
    fn w52_root_collection_projection_keeps_preferred_hit_extent_at_four_scales() {
        use crate::test_textures::FrameTextures;
        use std::sync::Arc;

        let source = Arc::new(w52_synthetic_root_collections());
        let expected = root_collection_order(&source.collections, CollectionSort::NameAscending);
        let preferred = collection_card_id(&source.collections[expected[0]].key);
        let focused = collection_card_id(&source.collections[expected[1500]].key);

        let fresh_ctx = egui::Context::default();
        let cached_ctx = egui::Context::default();
        let mut fresh_textures = FrameTextures::default();
        let mut cached_textures = FrameTextures::default();
        let mut original_plan = None;
        for (width, density) in [(1920.0, 1.0), (1000.0, 1.5)] {
            for scale in [1.0, 1.15, 1.25, 1.50] {
                for strip in [None, Some(scale)] {
                    let (fresh, _) = w52_render_root_projection(
                        (&fresh_ctx, &mut fresh_textures), &source, width, density, scale, strip, false, focused,
                    );
                    let (cached, plan) = w52_render_root_projection(
                        (&cached_ctx, &mut cached_textures), &source, width, density, scale, strip, true, focused,
                    );
                    assert_eq!(fresh, cached, "both draw paths keep live extent and hit geometry");
                    assert_eq!(cached.2, Some(preferred));
                    let plan = plan.expect("cached draw uses the retained plan");
                    let original = original_plan.get_or_insert_with(|| Arc::clone(&plan));
                    assert!(Arc::ptr_eq(original, &plan), "window, DPR, scale and strip changes do not rebuild");
                }
            }
        }
    }


    #[test]
    fn ui_w25_root_collection_order_uses_displayed_names_counts_and_durable_keys() {
        let mut index = CollectionIndex::default();
        let alpha = CollectionKey::LocalGroup { owner: 7, id: 7 };
        let zulu = CollectionKey::AccountStatic { owner: 7, id: "z".into() };
        let steam_tie = CollectionKey::AccountStatic { owner: 7, id: "same".into() };
        let snapshot_tie = CollectionKey::LocalStaticSnapshot { owner: 7, id: "same".into() };
        index.insert(zulu.clone(), "Zulu".into(), (1..=5).collect(), true);
        index.insert(snapshot_tie.clone(), "Same".into(), Default::default(), false);
        index.insert(alpha.clone(), "alpha".into(), (1..=9).collect(), true);
        index.insert(steam_tie.clone(), "Same".into(), Default::default(), false);
        assert_eq!(index.cards[0].collage_apps.len(), 4);
        assert_eq!(index.cards[2].collage_apps.len(), 4);

        for (sort, expected) in [
            (CollectionSort::NameAscending, [&alpha, &steam_tie, &snapshot_tie, &zulu]),
            (CollectionSort::NameDescending, [&zulu, &steam_tie, &snapshot_tie, &alpha]),
            (CollectionSort::CountDescending, [&alpha, &zulu, &steam_tie, &snapshot_tie]),
            (CollectionSort::CountAscending, [&steam_tie, &snapshot_tie, &zulu, &alpha]),
        ] {
            let keys = |cards: &[LibraryCollectionCard]| {
                root_collection_order(cards, sort).into_iter().map(|i| cards[i].key.clone()).collect::<Vec<_>>()
            };
            let expected = expected.map(|key| (*key).clone());
            assert_eq!(keys(&index.cards), expected);
            let mut reversed = index.cards.clone();
            reversed.reverse();
            assert_eq!(keys(&reversed), expected);
            assert!(root_collection_order(&[], sort).is_empty());
        }
    }

    #[test]
    fn ui_w25_root_collection_menu_is_account_scoped_and_never_writes_game_sort() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 900.0));
        let mut root = sample_model(LibraryTab::Collections);
        root.sort_mode = LibrarySortMode::Recent;
        let mut menu = LibraryFilterDrawerState::sort_menu(0.0);
        let desired = SortMenuEntry::Collection(CollectionSort::CountDescending);
        let paint = |menu: &mut LibraryFilterDrawerState, model: &LibraryModel| {
            let mut result = (None, false);
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                result = draw_library_overlay(menu, ui, screen, 1.0, 0.5, model, false);
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            result
        };

        assert_eq!(paint(&mut menu, &root), (None, false));
        assert_eq!(menu.focus.current, Some(SortMenuEntry::Collection(CollectionSort::NameAscending).id()));
        assert!(COLLECTION_SORT_MENU_ENTRIES.iter().all(|entry| menu.focus.exists(entry.id())));
        assert!(SORT_MENU_ENTRIES.iter().all(|entry| !menu.focus.exists(entry.id())));
        menu.focus.current = Some(desired.id());
        assert!(!menu.handle_press(Press::A, 0.2));
        assert_eq!(paint(&mut menu, &root), (Some(LibraryAction::ScopedFilter {
            scope: root.filter_scope.unwrap(), collection:None, change: Box::new(LibraryAction::SetCollectionSort(CollectionSort::CountDescending)),
        }), true));
        // The real host consumes this scoped action, never the painter.
        assert_eq!(root_collection_sort(&ctx, 7), CollectionSort::NameAscending);
        set_root_collection_sort(&ctx, 7, CollectionSort::CountDescending);
        assert_eq!(root_collection_sort(&ctx, 7), CollectionSort::CountDescending);
        assert_eq!(root_collection_sort(&ctx, 71), CollectionSort::NameAscending);
        assert_eq!(root.current_sort(), LibrarySortMode::Recent);

        let mut reopen = LibraryFilterDrawerState::sort_menu(1.0);
        assert_eq!(paint(&mut reopen, &root), (None, false));
        assert_eq!(reopen.focus.current, Some(desired.id()));
        assert!(reopen.handle_press(Press::B, 1.2));
        assert_eq!(root_collection_sort(&ctx, 7), CollectionSort::CountDescending);

        root.drilled_collection = Some((root.collections[0].key.clone(), root.collections[0].name.clone()));
        let mut child = LibraryFilterDrawerState::sort_menu(2.0);
        assert_eq!(paint(&mut child, &root), (None, false));
        assert_eq!(child.focus.current, Some(sort_menu_id(LibrarySortMode::Recent)));
        assert!(!child.focus.exists(desired.id()));
        assert!(!child.handle_press(Press::A, 2.2));
        assert_eq!(paint(&mut child, &root), (Some(LibraryAction::ScopedFilter {
            scope: root.filter_scope.unwrap(), collection:root.drilled_collection.as_ref().map(|(key,_)|key.clone()), change: Box::new(LibraryAction::SetSort(LibrarySortMode::Recent)),
        }), true));
        assert_eq!(root_collection_sort(&ctx, 7), CollectionSort::CountDescending);
    }

    #[test]
    fn ui_w25_root_collection_key_moves_across_pages_and_remains_visible_after_filter_reorder() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1280.0, 660.0));
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::Collections);
        model.games.clear();
        model.can_manage_local_collections = false;
        model.collections = (0..36).map(|n| LibraryCollectionCard {
            key: CollectionKey::LocalGroup { owner: 7, id: n },
            name: format!("Collection {n:02}"), count: n as usize, eligible_total: None, read_only_steam: false,
            collage_apps: Vec::new(),
            typed_collage: Vec::new(),
            typed_missing:0,
        }).collect();
        model.counts.collections = model.collections.len();
        let key = model.collections[0].key.clone();
        let id = collection_card_id(&key);
        let mut bp = BigPicture::default();
        bp.focus.current = Some(id);

        let paint = |bp: &mut BigPicture, model: &LibraryModel| {
            let pos = bp.scroller("page").pos;
            let mut rect = Rect::NOTHING;
            let mut rendered = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                bp.focus.begin(ui, None, false);
                let mut input = base_draw_input(view, &theme);
                input.top = view.top() - pos;
                assert!(draw_inner(bp, ui, input, model).1.is_none());
                assert_eq!(bp.focus.current, Some(id));
                rect = bp.focus.focused().expect("all keyed cards register even offscreen").0;
            });
            crate::test_textures::finish_frame(&ctx, &mut rendered);
            rect
        };
        let first = paint(&mut bp, &model);
        assert!(view.contains_rect(first));
        set_root_collection_sort(&ctx, 7, CollectionSort::NameDescending);
        assert!(!view.intersects(paint(&mut bp, &model)), "same keyed card now beyond the initial page");
        let reveal = bp.scroller("page").target;
        assert!(reveal > view.height());
        bp.scroller("page").pos = reveal;
        let revealed = paint(&mut bp, &model);
        assert!(view.expand(0.25).contains_rect(revealed));

        // Filter projection keeps the same key but removes the higher cards.
        model.collections.retain(|card| card.key == key || card.count == 1);
        model.counts.collections = model.collections.len();
        model.active_filter_count = 1;
        paint(&mut bp, &model);
        let filtered_reveal = bp.scroller("page").target;
        assert!(filtered_reveal < reveal);
        bp.scroller("page").pos = filtered_reveal;
        assert!(view.expand(0.25).contains_rect(paint(&mut bp, &model)));
        assert_eq!(bp.focus.current, Some(id));
    }

    #[test]
    fn responsive_collection_focus_and_extent_do_not_drift() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let view = Rect::from_min_max(pos2(0.0, 76.0), pos2(1920.0, 1003.0));
        let theme = Theme::default();
        let mut model = sample_model(LibraryTab::Collections);
        model.can_manage_local_collections = false;
        model.collections = (0..44).map(|n| LibraryCollectionCard {
            key: CollectionKey::AccountStatic { owner: 7, id: format!("w201-{n}") },
            // Keep this geometry fixture in lexical as well as numeric order.
            name: format!("Collection {n:02}"), count: n, eligible_total: None, read_only_steam: true,
            collage_apps: Vec::new(),
            typed_collage: Vec::new(),
            typed_missing:0,
        }).collect();
        model.counts.collections = model.collections.len();
        let mut first_extent = None;
        let inset = 24.0 * 1.8;
        let gap = 20.0 * 1.8;
        let width = view.width() - inset * 2.0;
        let cols = ((width+gap)/(210.0*1.8+gap)).floor() as usize;
        let side = (width-gap*(cols-1) as f32)/cols as f32;
        for row in [0, 1, 9] {
            let ctx = egui::Context::default();
            let mut bp = BigPicture::default();
            bp.focus.current = Some(collection_card_id(&model.collections[row * cols].key));
            let mut frame = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let mut input = base_draw_input(view, &theme);
                input.scale = 1.8;
                input.top = view.top() - row as f32 * (side+gap);
                input.strip_unit = Some(1.0);
                let (height, action) = draw_inner(&mut bp, ui, input, &model);
                assert!(action.is_none());
                let (rect, _) = bp.focus.focused().expect("real collection card");
                let expected_y = super::super::gap14::collection_body_top(
                    view.top(),
                    recent_rail_flow_height(view.width() / gallery_paint::RECENT_REFERENCE_WIDTH),
                    1.0,
                );
                assert!((rect.min - pos2(inset, expected_y)).length() < 0.01);
                assert!((rect.size() - vec2(side, side)).length() < 0.01);
                assert!((height - *first_extent.get_or_insert(height)).abs() < 0.01);
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
        }
    }

    #[test]
    fn cancel_discards_draft_without_creating_an_applied_filter() {
        let mut drawer = LibraryFilterDrawerState::new(0.);
        let model = sample_model(LibraryTab::AllGames);
        drawer.stage_batch_filter(BatchFilterDraft::fresh(&model, None),
            Some(LibraryAction::SetInstallScope(InstallScope::InstalledLocal)), None, false);
        assert!(drawer.handle_press(Press::B, 1.));
        assert!(drawer.batch_filter_draft.is_none());
    }

    #[test]
    fn w09_f3_multigroup_draft_outputs_one_ordered_batch_and_toggles_back() {
        let model = sample_model(LibraryTab::AllGames);
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        let fresh = BatchFilterDraft::fresh(&model, None);
        for intent in [
            LibraryAction::ToggleCategory(2),
            LibraryAction::SetPlayed(Some(true)),
            LibraryAction::ToggleCategory(30),
            LibraryAction::SetFacetLanguage(Some("english".into())),
            LibraryAction::ToggleCategory(2), // cancel only this checkbox
            LibraryAction::SetInstallScope(InstallScope::InstalledLocal),
        ] {
            drawer.stage_batch_filter(fresh.clone(), Some(intent), None, false);
        }
        let shown = drawer.filter_selection(&fresh);
        assert_eq!(shown.categories.into_iter().collect::<Vec<_>>(), vec![30]);
        assert_eq!(model.install_scope, InstallScope::All);
        assert!(model.gap16_facets.categories.is_empty());

        let ctx = egui::Context::default();
        crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput::default(), |ui| {
            assert_eq!(drawer.filter_apply(ui, None), (None, false), "no partial host commit");
            drawer.accepts_filter_batch = true;
            assert_eq!(drawer.filter_apply(ui, None), (None, true));
            assert_eq!(std::mem::take(&mut drawer.filter_batch), vec![
                LibraryAction::SetInstallScope(InstallScope::InstalledLocal),
                LibraryAction::ToggleCategory(30),
                LibraryAction::SetPlayed(Some(true)),
                LibraryAction::SetFacetLanguage(Some("english".into())),
            ]);
            assert_eq!(drawer.filter_apply(ui, None), (None, false));
        }));
    }

    #[test]
    fn w09_f3_clear_cancel_and_reopen_restore_the_current_model() {
        let mut model = sample_model(LibraryTab::Installed);
        model.gap16_facets.played = Some(true);
        model.active_filter_count = 1;
        let fresh = BatchFilterDraft::fresh(&model, None);
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        drawer.stage_batch_filter(fresh.clone(), Some(LibraryAction::ClearFilters), None, true);
        assert_eq!(drawer.filter_selection(&fresh).played, None);
        assert_eq!(drawer.batch_filter_draft.as_ref().unwrap().actions(), vec![LibraryAction::ClearFilters]);
        assert!(drawer.handle_press(Press::B, 1.0));
        assert_eq!(drawer.filter_selection(&fresh).played, Some(true));
        assert!(drawer.batch_filter_draft.is_none());

        drawer.stage_batch_filter(fresh, Some(LibraryAction::ToggleCategory(2)), None, true);
        model.gap16_facets.played = Some(false);
        let changed = BatchFilterDraft::fresh(&model, None);
        assert_eq!(drawer.filter_selection(&changed).played, Some(false));
        assert!(drawer.batch_filter_draft.is_none(), "discard stale draft, never overwrite new host values");
    }

    #[test]
    fn w09_f3_compact_empty_grid_can_apply_and_drain_batch_by_controller() {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
        let mut model = sample_model(LibraryTab::AllGames);
        model.games.clear();
        model.loading_library = false;
        let scope = model.filter_scope.unwrap();
        let mut drawer = LibraryFilterDrawerState::new(0.0);
        let clock = std::cell::Cell::new(1.0_f64);
        // Observe the real production control witness on the actual pass
        // that painted it, not the egui widget response after run_ui.
        let current_paint=std::cell::Cell::<Option<(u64,Id,Rect,Rect)>>::new(None);
        let frame = |drawer: &mut LibraryFilterDrawerState, model: &LibraryModel, advance: f64| {
            let time = clock.get() + advance;
            clock.set(time);
            current_paint.set(None);
            let mut out = (None, false, vec![]);
            crate::test_textures::finish_frame(&ctx, &mut ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen), time: Some(time), ..Default::default()
            }, |ui| {
                out = draw_library_overlay_with_filter_batch(
                    drawer, ui, screen, 1.0, time, model, false,
                );
                let ctx=ui.ctx();
                if ctx.current_pass_index()==0 && !ctx.will_discard() {
                    let frame=ctx.cumulative_frame_nr();
                    current_paint.set(drawer.focus.current.and_then(|id| {
                        let (focused,_) = drawer.focus.focused()?;
                        let (rect,clip)=drawer.gap16.test_current_control_paint(id,frame)?;
                        // The production witness uses the actual full control.
                        // Match its logical focus geometry to the native
                        // half-point stability tolerance; require FULL clip.
                        let matches=focused.min.distance_sq(rect.min)<=0.25
                            && focused.max.distance_sq(rect.max)<=0.25;
                        (matches && clip.contains_rect(rect)).then_some((frame,id,rect,clip))
                    }));
                }
            }));
            out
        };
        // Follow the actual controller row ordering. Repeated directions in
        // an active, unchanged drawer are normal D-pad navigation; do not
        // jump directly to an ID or force the scroll position.
        let seek = |drawer: &mut LibraryFilterDrawerState, model: &LibraryModel, target, dir| {
            for _ in 0..96 {
                if drawer.focus.current == Some(target) { break; }
                let previous = drawer.focus.current;
                assert!(!drawer.handle_press(Press::Move(dir), clock.get()));
                assert_eq!(frame(drawer, model, 0.005), (None, false, vec![]));
                assert_ne!(drawer.focus.current, previous, "controller must walk to the next live row");
            }
            assert_eq!(drawer.focus.current, Some(target), "target must be reachable by controller");
        };
        // The first paint after scrolling settles still describes the prior
        // geometry. Two subsequent stationary paints witness the current
        // complete control and its current draft before a fresh A.
        let settle = |drawer: &mut LibraryFilterDrawerState, model: &LibraryModel| {
            let mut stable_paints = 0;
            let mut previous:Option<(u64,Id,Rect,Rect)>=None;
            let near=|a:Rect,b:Rect|a.min.distance_sq(b.min)<=0.25
                &&a.max.distance_sq(b.max)<=0.25;
            for _ in 0..96 {
                let was_stable = (drawer.scroll.target - drawer.scroll.pos).abs() <= 0.5;
                assert_eq!(frame(drawer, model, 0.05), (None, false, vec![]));
                let stable = (drawer.scroll.target - drawer.scroll.pos).abs() <= 0.5;
                let painted=current_paint.get().filter(|(_,id,rect,clip)|
                    Some(*id)==drawer.focus.current && clip.contains_rect(*rect));
                if was_stable && stable {
                    if let Some(next)=painted {
                        stable_paints=if previous.is_some_and(|old|old.0.checked_add(1)==Some(next.0)
                            &&old.1==next.1&&near(old.2,next.2)&&near(old.3,next.3)) {
                            stable_paints+1
                        } else {1};
                        previous=Some(next);
                    } else {
                        stable_paints=0;
                        previous=None;
                    }
                } else {
                    stable_paints=0;
                    previous=None;
                }
                if stable_paints >= 2 { break; }
            }
            assert!(stable_paints >= 2, "fresh confirmation requires two settled full current control receipts");
            let (_,id,rect,clip)=previous.expect("actual current control paint");
            assert_eq!(drawer.focus.current,Some(id));
            assert!(clip.contains_rect(rect),"fresh confirmation requires the complete current control");
        };
        assert_eq!(frame(&mut drawer, &model, 0.05), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(steamos_filter_id(SteamOsFilter::All)));
        settle(&mut drawer, &model);
        // Empty grids must still expose and activate both real centered rows;
        // W15b replaces each immediate intent with one explicit scoped Apply.
        seek(&mut drawer, &model, steamos_filter_id(SteamOsFilter::Compatible), Dir::Up);
        settle(&mut drawer, &model);
        assert!(!drawer.handle_press(Press::A, clock.get()));
        assert_eq!(frame(&mut drawer, &model, 0.05), (None, false, vec![]));
        assert_eq!(model.steamos_filter, SteamOsFilter::All);
        assert_eq!(drawer.draft_for(&model).unwrap().steamos_filter, SteamOsFilter::Compatible);
        settle(&mut drawer, &model);
        // The live centered sheet now has a real explicit Status group.
        // Enter by fresh A, then walk its enabled children; the default All
        // scope is below Installed in this group's measured reading order.
        seek(&mut drawer, &model, gap16_filter::Group::Status.id(), Dir::Down);
        settle(&mut drawer, &model);
        assert!(!drawer.handle_press(Press::A, clock.get()));
        assert_eq!(frame(&mut drawer, &model, 0.05), (None, false, vec![]));
        assert_eq!(drawer.gap16.edit, Some(gap16_filter::Group::Status));
        seek(&mut drawer, &model, drawer_scope_id(InstallScope::InstalledLocal), Dir::Up);
        settle(&mut drawer, &model);
        assert!(!drawer.handle_press(Press::A, clock.get()));
        assert_eq!(frame(&mut drawer, &model, 0.05), (None, false, vec![]));
        assert_eq!(model.install_scope, InstallScope::All);
        assert_eq!(drawer.draft_for(&model).unwrap().install_scope, InstallScope::InstalledLocal);
        settle(&mut drawer, &model);
        assert!(!drawer.handle_press(Press::B, clock.get()));
        assert_eq!(frame(&mut drawer, &model, 0.05), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(gap16_filter::Group::Status.id()));
        assert_eq!(drawer.gap16.edit, None);
        settle(&mut drawer, &model);
        seek(&mut drawer, &model, Id::unique("bp-filter-cancel"), Dir::Down);
        assert!(!drawer.handle_press(Press::Move(Dir::Right), clock.get()));
        assert_eq!(frame(&mut drawer, &model, 0.005), (None, false, vec![]));
        assert_eq!(drawer.focus.current, Some(Id::unique("bp-filter-apply")));
        assert!((drawer.scroll.pos - drawer.scroll.target).abs() > 0.5,
            "rapid controller path reaches an Apply which is still being revealed");
        assert!(!drawer.handle_press(Press::A, clock.get()));
        assert_eq!(frame(&mut drawer, &model, 0.005), (None, false, vec![]));
        assert!(drawer.draft_dirty());
        settle(&mut drawer, &model);
        assert!(!drawer.handle_press(Press::A, clock.get()));
        let (action, close, batch) = frame(&mut drawer, &model, 0.05);
        assert!(close && batch.is_empty());
        let Some(LibraryAction::ScopedFilter { scope: accepted_scope, change, .. }) = action else {
            panic!("one scoped Apply expected even on an empty grid");
        };
        assert_eq!(accepted_scope, scope);
        let LibraryAction::ApplyFilters(draft) = *change else {
            panic!("one whole draft expected");
        };
        assert_eq!(draft.steamos_filter, SteamOsFilter::Compatible);
        assert_eq!(draft.install_scope, InstallScope::InstalledLocal);
        assert!(drawer.filter_draft.as_ref().is_some_and(|session| session.consumed));
        model.steamos_filter = draft.steamos_filter;
        model.install_scope = draft.install_scope;
        assert_eq!(frame(&mut drawer, &model, 0.05), (None, true, vec![]));

        let mut drawer = LibraryFilterDrawerState::new(0.0);
        assert_eq!(frame(&mut drawer, &model, 0.05), (None, false, vec![]));
        assert!(!drawer.handle_press(Press::A, clock.get()));
        model.filter_scope = Some(FilterScope{owner:8,visit:1,epoch:1});
        assert_eq!(frame(&mut drawer, &model, 0.05), (None, true, vec![]));
    }

    #[test]
    fn w12_filter_scope_change_closes_before_any_activation(){
        let ctx=egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let screen=Rect::from_min_size(Pos2::ZERO,vec2(1280.,720.));
        let mut model=sample_model(LibraryTab::AllGames);
        let mut drawer=LibraryFilterDrawerState::new(0.);
        drawer.bind_scope(model.filter_scope.unwrap());
        drawer.press=true;
        model.filter_scope=Some(FilterScope{owner:8,visit:1,epoch:1});
        let (action,closed,_)=w07_sort_frame(&ctx, &mut textures,&mut drawer,screen,1.,&model,vec![]);
        assert_eq!((action,closed),(None,true));
    }

    #[test]
    fn committed_chips_ignore_drawer_visits_and_implicit_installed_scope() {
        let mut m = sample_model(LibraryTab::Installed);
        m.install_scope = InstallScope::All;
        m.active_filter_count = 0;
        assert_eq!(applied_filter_label(&m), None);
        m.active_tab = LibraryTab::AllGames;
        assert_eq!(applied_filter_label(&m), None);
        m.install_scope = InstallScope::InstalledLocal;
        m.active_filter_count = 1;
        assert_eq!(applied_filter_label(&m).as_deref(),Some(InstallScope::InstalledLocal.localized_label()));
        m.active_filter_count = 0;
        assert_eq!(applied_filter_label(&m), None);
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
        crate::test_textures::finish_frame(&ctx, &mut out_col);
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
            Some((CollectionKey::LocalGroup { owner: 7, id: 42 }, "Handheld Picks".into()));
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
        crate::test_textures::finish_frame(&ctx, &mut out_drilled);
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
        let expected_notice = remote_play::filter_notice_text();
        rp_model.remote_play_notice = Some(expected_notice);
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
        crate::test_textures::finish_frame(&ctx, &mut out_rp);
        let rp_texts: Vec<String> = flatten_clipped_shapes(&out_rp.shapes)
            .iter()
            .filter_map(|sh| match sh {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(
            rp_texts.iter().any(|t| t == expected_notice),
            "RemotePlay tab must display explicit read-only remote_play::filter_notice_text()"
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
        crate::test_textures::finish_frame(&ctx, &mut out_ns);
        let ns_texts: Vec<String> = flatten_clipped_shapes(&out_ns.shapes)
            .iter()
            .filter_map(|sh| match sh {
                Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect();
        assert!(ns_texts.iter().any(|t| t == "RetroArch"));
        assert!(ns_texts.iter().any(|t| t == t!("Import from Steam")));
        assert!(ns_texts.iter().any(|t| t == t!("Add a non-Steam game")));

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
            never_played: false,
            acquired_unix: None, size_fact: Default::default(),
            last_played_unix: None,            deck_badge: CapsuleDeckBadge::None,
            full_controller: false,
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
        crate::test_textures::finish_frame(&ctx, &mut out_ost);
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


    #[test]
    fn w53_library_focused_badges_distinguish_deck_from_steamos_across_cover_states() {
        use std::sync::atomic::Ordering::Relaxed;

        const A: AppId = 4_291_530;
        const B: AppId = 4_291_531;
        const C: AppId = 4_291_532;
        const NONE: u8 = 0;
        const STEAMOS: u8 = 1;
        const VERIFIED: u8 = 2;
        const PLAYABLE: u8 = 4;
        const UNSUPPORTED: u8 = 8;

        fn mark(color: Color32) -> u8 {
            // SteamOS keeps the existing sheen/AA, so its blue may be
            // premultiplied. Deck's clean-room strokes use the detail colors.
            if color == SpPalette::PLAY_GREEN { VERIFIED }
            else if color == SpPalette::AMBER { PLAYABLE }
            else if color == SpPalette::DESTRUCTIVE_RED { UNSUPPORTED }
            else if color.b() > color.r().saturating_add(45)
                && color.g() > color.r().saturating_add(20) { STEAMOS }
            else { NONE }
        }

        fn corner(rect: Rect) -> Rect {
            // Relative to the interactive tile, including the focus raster
            // overhang. Left copy count and top-right downloads are excluded.
            Rect::from_min_max(rect.center(), rect.max + vec2(20.0, 20.0))
        }

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.5] {
                    for tab in [LibraryTab::AllGames, LibraryTab::Installed] {
                        let ctx = egui::Context::default();
                        let mut textures = crate::test_textures::FrameTextures::default();
                        let (cover, waiting) = install_fixture_covers(&ctx, &[
                            (A, FixtureArt::Ready, FixtureArt::Missing),
                            (B, FixtureArt::PendingThenReady, FixtureArt::Missing),
                            (C, FixtureArt::Missing, FixtureArt::Missing),
                        ]);
                        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1600.0, 1000.0));
                        let view = Rect::from_min_max(pos2(0.0, 60.0), pos2(1600.0, 930.0));
                        let theme = Theme::midnight();
                        let mut model = sample_model(tab);
                        model.games.truncate(3);
                        for (i, item) in model.games.iter_mut().enumerate() {
                            let app_id = [A, B, C][i];
                            item.app_id = app_id;
                            item.focus_id = Id::new(("w53-library-proof", app_id));
                            item.title = if lang == i18n::Lang::SimplifiedChinese {
                                ["甲", "乙", "丙"][i].into()
                            } else { ["Alpha", "Beta", "Gamma"][i].into() };
                            item.installed = true;
                            item.running = false;
                            item.update_pending = false;
                            item.full_controller = i == 0;
                        }
                        let mut state = client::state::State::default();
                        state.apply(&client::Event::LoggedIn { steam_id: 7, account: "w53-fixture".into() });
                        state.apply(&client::Event::Link(client::Link::Online));
                        state.apply(&client::Event::Apps(vec![
                            model::OwnedApp { app_id: A, steamos_compat: 1, ..Default::default() },
                            model::OwnedApp { app_id: B, steamos_compat: 2, ..Default::default() },
                            model::OwnedApp { app_id: C, steamos_compat: 0, ..Default::default() },
                        ]));

                        let mut bp = BigPicture::default();
                        bp.tab = crate::bigpicture::Tab::Library;
                        bp.stack.clear();

                        let mut frame = |bp: &mut BigPicture, model: &LibraryModel, state: &client::state::State,
                                         focus_app, expected, expected_art: Option<FixtureArt>, events| {
                            let item = model.games.iter().find(|item| item.app_id == focus_app).unwrap();
                            bp.focus.current = Some(item.focus_id);
                            let mut action = None;
                            let mut input = egui::RawInput { screen_rect: Some(screen), events, ..Default::default() };
                            input.viewports.get_mut(&egui::ViewportId::ROOT).unwrap().native_pixels_per_point = Some(scale);
                            let mut out = ctx.run_ui(input, |ui| {
                                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(view));
                                child.set_clip_rect(view);
                                bp.focus.begin(&child, None, false);
                                bp.focus.changed_at = -1.0;
                                let mut input = base_draw_input(view, &theme);
                                input.scale = scale;
                                input.family_state = Some(state);
                                action = draw_inner(bp, &mut child, input, model).1;
                            });
                            textures.finish(&mut out);
                            assert_eq!(bp.focus.current, Some(item.focus_id), "{tab:?} {lang:?} {scale} {focus_app}");
                            let shapes = flatten_clipped_shapes(&out.shapes);
                            let meshes = ctx.tessellate(out.shapes, out.pixels_per_point);

                            for row in &model.games {
                                let rect = ctx.read_response(row.focus_id).expect("real capsule hit").interact_rect;
                                let roi = corner(rect);
                                let mut raw = NONE;
                                let mut green_check = false;
                                let mut amber_info = false;
                                let mut red_warning = false;
                                let mut controller = false;
                                for shape in &shapes {
                                    let bounds = shape.visual_bounding_rect();
                                    if !roi.contains(bounds.center())
                                        || bounds.width() > 48.0 || bounds.height() > 48.0 { continue; }
                                    match shape {
                                        Shape::Mesh(m) => {
                                            raw |= m.vertices.iter().fold(NONE, |bits, v| bits | mark(v.color));
                                            controller |= m.vertices.iter().any(|v| v.color.r() >= 180
                                                && v.color.r().abs_diff(v.color.g()) <= 5
                                                && v.color.r().abs_diff(v.color.b()) <= 5);
                                        }
                                        Shape::Path(p) => {
                                            if let egui::epaint::ColorMode::Solid(ink) = p.stroke.color {
                                                raw |= mark(ink);
                                                green_check |= ink == SpPalette::PLAY_GREEN && !p.closed && p.points.len() == 3;
                                                red_warning |= ink == SpPalette::DESTRUCTIVE_RED && p.closed && p.points.len() == 3;
                                            }
                                        }
                                        Shape::Circle(c) => {
                                            raw |= mark(c.stroke.color) | mark(c.fill);
                                            amber_info |= c.stroke.color == SpPalette::AMBER && c.fill == Color32::TRANSPARENT;
                                        }
                                        _ => {}
                                    }
                                }
                                let mut tessellated = NONE;
                                for part in &meshes {
                                    if let egui::epaint::Primitive::Mesh(m) = &part.primitive
                                        && m.texture_id == egui::TextureId::Managed(0)
                                    {
                                        tessellated |= m.vertices.iter().filter(|v| roi.contains(v.pos))
                                            .fold(NONE, |bits, v| bits | mark(v.color));
                                    }
                                }
                                let focused = row.app_id == focus_app;
                                let want = if focused { expected } else { NONE };
                                assert_eq!((raw, tessellated), (want, want),
                                    "{tab:?} {scale} {lang:?} focus={focus_app} row={}", row.app_id);
                                assert_eq!(controller, focused && row.full_controller);
                                assert_eq!((green_check, amber_info, red_warning),
                                    (want == VERIFIED, want == PLAYABLE, want == UNSUPPORTED));
                                if focused && let Some(art) = expected_art {
                                    let picture = shapes.iter().any(|s| s.texture_id() == cover.id()
                                        && s.visual_bounding_rect().contains(rect.center()));
                                    let title = shapes.iter().any(|s| matches!(s, Shape::Text(t)
                                        if t.galley.text() == row.title && rect.contains(t.pos)));
                                    assert_eq!(picture, matches!(art, FixtureArt::Ready));
                                    assert_eq!(title, matches!(art, FixtureArt::Missing));
                                }
                            }
                            let hit = ctx.read_response(item.focus_id).unwrap().interact_rect;
                            (hit, action)
                        };

                        model.games[0].deck_badge = CapsuleDeckBadge::Verified;
                        model.games[1].deck_badge = CapsuleDeckBadge::Unsupported;
                        model.games[2].deck_badge = CapsuleDeckBadge::None;
                        // Same frame owner across Ready, Loading -> Ready, Missing and A -> B -> A.
                        for (app, want, art) in [
                            (A, VERIFIED, FixtureArt::Ready), (B, STEAMOS, FixtureArt::PendingThenReady),
                            (A, VERIFIED, FixtureArt::Ready), (C, NONE, FixtureArt::Missing),
                        ] {
                            assert_eq!(frame(&mut bp, &model, &state, app, want, Some(art), vec![]).1, None);
                        }
                        waiting.store(true, Relaxed);
                        let (hit, _) = frame(&mut bp, &model, &state, B, STEAMOS, Some(FixtureArt::Ready), vec![]);
                        model.games[1].deck_badge = CapsuleDeckBadge::None;
                        assert_eq!(frame(&mut bp, &model, &state, B, STEAMOS,
                            Some(FixtureArt::Ready), vec![]), (hit, None), "missing/disabled Deck cannot erase proof");

                        // Same visible item, exact hit/title, independent SteamOS unknown.
                        state.apply(&client::Event::Apps(vec![
                            model::OwnedApp { app_id: A, steamos_compat: 1, ..Default::default() },
                            model::OwnedApp { app_id: B, steamos_compat: 0, ..Default::default() },
                            model::OwnedApp { app_id: C, steamos_compat: 0, ..Default::default() },
                        ]));
                        for (deck, want) in [(CapsuleDeckBadge::None, NONE),
                            (CapsuleDeckBadge::Playable, PLAYABLE), (CapsuleDeckBadge::Unsupported, UNSUPPORTED)] {
                            model.games[1].deck_badge = deck;
                            assert_eq!(frame(&mut bp, &model, &state, B, want,
                                Some(FixtureArt::Ready), vec![]), (hit, None));
                        }
                        model.games[2].deck_badge = CapsuleDeckBadge::Playable;
                        assert_eq!(frame(&mut bp, &model, &state, C, PLAYABLE,
                            Some(FixtureArt::Missing), vec![]).1, None);

                        // Feed the canonical post-filter set to the same draw route, not an
                        // independently painted badge. Former neighbors cannot keep glyphs.
                        model.games.retain(|g| g.app_id == B);
                        model.active_filter_count = 1;
                        let (hit, _) = frame(&mut bp, &model, &state, B, UNSUPPORTED,
                            Some(FixtureArt::Ready), vec![]);
                        let point = pos2(hit.center().x, hit.bottom() - 15.0);
                        let button = |pressed| egui::Event::PointerButton {
                            pos: point, pressed, button: egui::PointerButton::Primary, modifiers: egui::Modifiers::NONE,
                        };
                        for events in [vec![egui::Event::PointerMoved(point)], vec![button(true)]] {
                            assert_eq!(frame(&mut bp, &model, &state, B, UNSUPPORTED, None, events).1, None);
                        }
                        assert_eq!(frame(&mut bp, &model, &state, B, UNSUPPORTED, None, vec![button(false)]).1,
                            Some(LibraryAction::OpenGame(B)));
                    }
                }
            });
        }
    }

    #[test]
    fn w96_steam_library_cards_emit_exact_qa_focused_label_with_zero_visual_drift() {
        let ctx = egui::Context::default();
        let theme = Theme::midnight();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 800.0));
        let vp = Rect::from_min_size(pos2(0.0, 56.0), vec2(1280.0, 696.0));
        let mut model = sample_model(LibraryTab::AllGames);
        model.games = vec![
            LibraryCapsuleItem {
                app_id: 3405340,
                focus_id: Id::unique(("bp-lib", 3405340_u32)),
                title: "Megabonk".into(),
                installed: true,
                update_pending: false,
                running: false,
                soundtrack: false,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None,
                never_played: false,
                deck_badge: CapsuleDeckBadge::Verified,
                full_controller: true,
            },
            LibraryCapsuleItem {
                app_id: 504230,
                focus_id: Id::unique(("bp-lib", 504230_u32)),
                title: "Celeste".into(),
                installed: true,
                update_pending: false,
                running: false,
                soundtrack: false,
                acquired_unix: None, size_fact: Default::default(),
                last_played_unix: None,
                never_played: false,
                deck_badge: CapsuleDeckBadge::Verified,
                full_controller: true,
            },
        ];

        let mut bp = BigPicture::default();
        bp.focus.current = Some(model.games[0].focus_id);
        crate::bigpicture::qa_state::begin_explicit_labels(true);
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(screen),
                ..Default::default()
            },
            |ui| {
                bp.focus.begin(ui, None, false);
                let _ = draw_inner(&mut bp, ui, base_draw_input(vp, &theme), &model);
            },
        );
        crate::test_textures::finish_frame(&ctx, &mut out);

        let (focused_rect, _) = bp.focus.focused().expect("focused library card rect");
        let label = crate::bigpicture::qa_state::lookup_explicit_label(bp.focus.current, focused_rect);
        assert_eq!(label.as_deref(), Some("Megabonk"));

        // Second card also resolves cleanly by its exact Id + rect.
        let second_id = model.games[1].focus_id;
        let second_rect = ctx.read_response(second_id).expect("second card").interact_rect;
        let second_label = crate::bigpicture::qa_state::lookup_explicit_label(Some(second_id), second_rect);
        assert_eq!(second_label.as_deref(), Some("Celeste"));

        // When QA capture is disabled, lookup returns None.
        crate::bigpicture::qa_state::begin_explicit_labels(false);
        assert_eq!(
            crate::bigpicture::qa_state::lookup_explicit_label(bp.focus.current, focused_rect),
            None
        );
    }

    #[test]
    fn re8_library_focus_zoom_281px_to_310px_keeps_exact_prefer_2x_and_sized_uri_with_zero_flash() {
        use std::sync::{Arc, Mutex};
        use egui::load::{SizeHint, SizedTexture, TextureLoadResult, TextureLoader, TexturePoll};

        struct RecordingLoader {
            calls: Mutex<Vec<String>>,
        }
        impl TextureLoader for RecordingLoader {
            fn id(&self) -> &str { "re8-library-zoom-invariant-test" }
            fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions, _: SizeHint) -> TextureLoadResult {
                self.calls.lock().unwrap().push(uri.to_owned());
                Ok(TexturePoll::Ready {
                    texture: SizedTexture::new(egui::TextureId::User(601), vec2(600.0, 900.0)),
                })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let app: AppId = 4_290_881;
        let catalog = [
            art::CatalogPath {
                language: String::new(),
                path: "low/library_600x900.jpg".into(),
                double_density: false,
                store_asset_mtime: Some(88),
            },
            art::CatalogPath {
                language: String::new(),
                path: "high/library_600x900_2x.jpg".into(),
                double_density: true,
                store_asset_mtime: Some(88),
            },
        ];
        art::replace_catalog(std::iter::once((app, catalog.as_slice())), || "english");

        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1920.0, 1080.0));
        let resting = Rect::from_min_size(pos2(69.0, 281.0), vec2(281.0, 421.5));
        let mut item = sample_model(LibraryTab::AllGames).games.remove(0);
        item.app_id = app;
        item.title = "Zero Flash Portrait".to_owned();

        let ctx = egui::Context::default();
        ctx.data_mut(|d| {
            d.insert_temp(
                Id::unique("aurora_active_skin"),
                crate::bigpicture::steam_skin_switch::ActiveSkin::SteamGameMode,
            );
        });
        let loader = Arc::new(RecordingLoader { calls: Mutex::new(Vec::new()) });
        ctx.add_texture_loader(loader.clone());

        // Multi-frame focus/unfocus sweep including inside_pixel_cover_input snapping
        // and animated focus zoom (281px -> 292.24px -> 310px drawn width):
        let mut seen_uris: Vec<String> = Vec::new();
        for (focused, glow, paint_rect) in [
            (false, 0.0_f32, resting),
            (true, 0.5_f32, inside_pixel_cover_input(resting, screen, 0.5, false, 1.0)),
            (true, 1.0_f32, inside_pixel_cover_input(resting, screen, 1.0, false, 1.0)),
            (true, 1.0_f32, Rect::from_center_size(resting.center(), vec2(310.0, 465.0))),
            (false, 0.0_f32, resting),
        ] {
            loader.calls.lock().unwrap().clear();
            let hit = Hit { focused, glow, activated: false, response: None };
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                ui.set_clip_rect(screen);
                let _ = paint_game_capsule_with_base(
                    ui,
                    resting,
                    paint_rect,
                    &item,
                    &hit,
                    LibraryPosterPaint { spread: 0.0, quiet_portrait_edge: true },
                    SpCapsuleStyle::default(),
                    1.42,
                    false,
                    None,
                );
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            let shapes = flatten_clipped_shapes(&out.shapes);
            assert!(
                shapes.iter().all(|s| !matches!(s, Shape::Text(t) if t.galley.text() == item.title)),
                "focus transition must paint 0 title-text flash glyphs"
            );
            assert!(
                shapes.iter().any(|s| match s {
                    Shape::Mesh(m) => m.texture_id == egui::TextureId::User(601),
                    Shape::Rect(r) => r.brush.as_ref().is_some_and(|b| b.fill_texture_id == egui::TextureId::User(601)),
                    _ => false,
                }),
                "every frame across focus zoom must paint the resident cover texture"
            );
            let calls = loader.calls.lock().unwrap();
            assert_eq!(calls.len(), 1, "expected exactly 1 texture request per frame, got {calls:?}");
            seen_uris.push(calls[0].clone());
        }

        // Every frame across unfocused -> zooming -> 310px -> unfocused emitted the EXACT SAME URI!
        let first = &seen_uris[0];
        for uri in &seen_uris[1..] {
            assert_eq!(uri, first, "focus zoom MUST NOT change #sir-fit= URI or prefer_2x: {seen_uris:?}");
        }
        let (base_url, cover, w_bucket, h_bucket) = w::parse_sized(first).expect("sized uri");
        assert!(cover && w_bucket == 384 && h_bucket == 512, "invariant bucket for 281x421.5: {first}");
        let chain = art::candidate_urls(base_url).unwrap();
        assert!(
            chain[0].ends_with("/high/library_600x900_2x.jpg?t=88"),
            "SteamGameMode must lock 2x portrait even at 281px: {chain:?}"
        );

        art::replace_catalog(std::iter::once((app, &[][..])), || "english");
    }
}

#[cfg(test)]
mod w37_program_cta_tests {
    use super::*;
    #[test]
    fn multilingual_add_program_fits_the_rendered_bold_label_and_icon() {
        let ctx = egui::Context::default();
        ui::theme::install_fonts(&ctx);
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            for label in ["Add a non-Steam game", "添加非 Steam 游戏", "Ajouter un jeu non-Steam", "Добавить стороннюю игру"] {
                for s in [0.85, 1.0, 1.5] {
                    let actual = paint::text_width(p, label, w::font_bold(SpTypography::FIELD_LABEL * s));
                    let icon = paint::text_width(p, icons::PLUS, w::font(16.0 * s));
                    assert!(program_cta_width(p, label, s, 900.0) >= actual + icon + 36.0 * s);
                    assert_eq!(program_cta_width(p, label, s, 50.0), 50.0);
                }
            }
        });
        crate::test_textures::finish_frame(&ctx, &mut out);
    }
}

#[cfg(test)]
#[test]
fn ui_w15_focus_art_reuses_an_in_scope_source_and_retires_identity_and_size() {
    let mut c = FocusArtCache::default();
    let a = std::sync::Arc::new(egui::ColorImage::filled([2, 3], Color32::WHITE));
    let b = std::sync::Arc::new(egui::ColorImage::filled([2, 3], Color32::BLACK));
    let source = std::sync::Arc::downgrade(&a);
    c.bind(Id::new(1));
    c.entries.push_back(FocusArtEntry { key: Id::new((3, 25)), source_key: Id::new(3), source: source.clone(), handles: None });
    c.entries.push_back(FocusArtEntry { key: Id::new((4, 25)), source_key: Id::new(4), source: std::sync::Arc::downgrade(&b), handles: None });
    assert!(c.take_matching(Id::new((3, 26)), &source).is_none());
    assert!(c.take_matching(Id::new((3, 25)), &std::sync::Arc::downgrade(&b)).is_none());
    assert!(c.take_matching(Id::new((3, 25)), &source).is_some());
    c.bind(Id::new(2));
    assert!(c.entries.is_empty());
}

#[cfg(test)]
#[test]
fn w50_focus_raster_reuses_exact_source_across_scale_without_readmitting_stale_job() {
    use std::sync::Arc;
    let mut cache = FocusArtCache::default();
    let owner = Id::new(1);
    let other_owner = Id::new(2);
    let key = Id::new((3, 100));
    let scaled = Id::new((3, 150));
    let source_key = Id::new((owner, 3, "file://synthetic-cover.png"));
    let same_pixels_other_allocation = Arc::new(egui::ColorImage::filled([2, 3], Color32::WHITE));
    let image = Arc::new(egui::ColorImage::filled([2, 3], Color32::WHITE));
    let source = Arc::downgrade(&image);
    cache.bind(owner);
    cache.entries.push_back(FocusArtEntry { key, source_key, source: source.clone(), handles: None });

    assert!(cache.take_matching(scaled, &source).is_none());
    assert!(cache.take_reusable_source(Id::new((owner, 4, "file://synthetic-cover.png")), &source).is_none());
    assert!(cache.take_reusable_source(source_key, &Arc::downgrade(&same_pixels_other_allocation)).is_none());
    let pending = cache.take_reusable_source(source_key, &source).expect("same decoded image may reuse a pending job at 150%");
    assert!(pending.handles.is_none(), "reuse must not fabricate readiness");
    assert_eq!(pending.key, key, "retain original worker publication identity");
    cache.entries.push_back(pending);
    assert!(cache.accepts(owner, key, &source));
    assert!(!cache.accepts(owner, scaled, &source));
    assert!(!cache.accepts(other_owner, key, &source));
    cache.bind(other_owner);
    assert!(!cache.accepts(owner, key, &source));
    assert!(cache.take_reusable_source(source_key, &source).is_none());
}

#[cfg(test)]
#[test]
fn w52_library_custom_cover_resize_replace_neighbor_and_reset_keep_exact_pixels() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};

    const STOCK: &str = "https://cover-fixture.invalid/library_600x900.jpg";
    const OLD: &str = "file:///aurora-local-art/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.png";
    const NEW: &str = "file:///aurora-local-art/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.png";
    struct Loader(AtomicU8, [egui::TextureId; 3]);
    impl egui::load::TextureLoader for Loader {
        fn id(&self) -> &str { "w52-library-custom-cover-fixture" }
        fn load(&self, _: &egui::Context, uri: &str, _: egui::TextureOptions,
            _: egui::load::SizeHint) -> egui::load::TextureLoadResult
        {
            use egui::load::{LoadError, TexturePoll, SizedTexture};
            let url = w::parse_sized(uri).map_or(uri, |(url, ..)| url);
            let slot = match (url, self.0.load(Relaxed)) {
                (STOCK, 5) | (OLD, 2) | (NEW, 3) => return Ok(TexturePoll::Pending { size: None }),
                (STOCK, _) => 0,
                (OLD, _) => 1,
                (NEW, _) => 2,
                _ => return Err(LoadError::NotSupported),
            };
            Ok(TexturePoll::Ready { texture: SizedTexture { id: self.1[slot],
                size: vec2(280.0, 420.0) } })
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    fn records(shape: &egui::Shape, id: egui::TextureId) -> bool {
        match shape {
            egui::Shape::Mesh(m) => m.texture_id == id,
            egui::Shape::Rect(r) => r.brush.as_ref().is_some_and(|r| r.fill_texture_id == id),
            egui::Shape::Vec(nested) => nested.iter().any(|s| records(s, id)),
            _ => false,
        }
    }
    let ctx = egui::Context::default();
    let sources = [30, 90, 150].map(|seed| egui::ColorImage::new([280, 420],
        (0..280 * 420).map(|i| Color32::from_rgb(seed, (i % 280) as u8, (i / 280) as u8)).collect()));
    let handles: [egui::TextureHandle; 3] = std::array::from_fn(|i| ctx.load_texture(
        [STOCK, OLD, NEW][i], sources[i].clone(), egui::TextureOptions::NEAREST));
    let ids = handles.each_ref().map(|handle| handle.id());
    let loader = Arc::new(Loader(AtomicU8::new(0), ids));
    let mut textures = crate::test_textures::FrameTextures::default();
    ctx.add_texture_loader(loader.clone());
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 900.0));
    let upstream = Id::new("same checked Steam root");
    for (stage, app, width, upstream_pending, revision, urls, expected) in [
        (0, 701, 230., false, None, &[STOCK][..], Some(101)),
        (1, 701, 230., false, Some(OLD), &[OLD, STOCK][..], Some(102)),
        (2, 701, 460., true, Some(OLD), &[OLD][..], Some(102)), // Same revision, resized and loading.
        (3, 701, 460., false, Some(NEW), &[NEW, STOCK][..], Some(101)), // New pending revision: stock, never OLD.
        (4, 701, 460., false, Some(NEW), &[NEW, STOCK][..], Some(103)),
        (4, 702, 460., true, None, &[][..], None), // Same-named adjacent app cannot borrow the art.
        (5, 701, 230., true, None, &[][..], Some(101)), // Reset/Back: retain only prior stock.
    ] {
        loader.0.store(stage, Relaxed);
        let probe = if upstream_pending { gap15::CardArtProbe::Pending(upstream) }
            else { gap15::CardArtProbe::Checked(upstream) };
        let rect = Rect::from_min_size(pos2(20.0, 20.0), vec2(width, width * 1.5));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            paint::set_reduced_motion_ctx(ui.ctx(), true);
            let hit = Hit { focused: true, glow: 1.0, activated: false, response: None };
            primitives::sp_capsule_card_with_meta(ui, rect, urls,
                primitives::CapsuleCoverMeta {
                    account: 7, app_id: app, kind: primitives::CapsuleCoverKind::Portrait,
                    request_size: rect.size(), upstream_pending: library_portrait_probe(probe, revision),
                }, &hit, SpCapsuleStyle::default(), 1.0, 0.0,
                primitives::CapsuleArtTreatment::Standard, |_, _| {});
        });
        textures.with_frame(&mut out, |frame, output| {
            for (i, id) in ids.iter().copied().enumerate() {
                let painted = output.shapes.iter().any(|layer| records(&layer.shape, id));
                assert_eq!(painted, expected == Some(101 + i), "stage={stage}, app={app}, texture={id:?}");
                if painted {
                    let seen = frame.image(id).expect("painted a nonresident cover");
                    assert_eq!(seen.size, sources[i].size);
                    assert!(seen.pixels == sources[i].pixels, "cover content changed at stage={stage}, app={app}");
                }
            }
        });
    }
    drop(handles);
    let mut retired = ctx.run_ui(Default::default(), |_| {});
    textures.finish(&mut retired);
    let mut after_retirement = ctx.run_ui(Default::default(), |_| {});
    textures.with_frame(&mut after_retirement, |frame, _| {
        assert!(ids.iter().all(|id| frame.image(*id).is_none()), "retired covers must leave the renderer");
    });
}

#[cfg(test)]
#[test]
fn w52_library_focused_material_rejects_late_same_name_and_unpainted_visit() {
    let owner = Id::new("owner");
    let art = std::sync::Arc::new(egui::ColorImage::filled([2, 3], Color32::WHITE));
    let weak = std::sync::Arc::downgrade(&art);
    let a = Id::new((701, "same filename", "revision1"));
    let b = Id::new((702, "same filename", "revision1"));
    let a2 = Id::new((701, "same filename", "revision2"));
    let request = Id::new((a, [256, 384]));
    let old_job = || FocusArtEntry { key: request, source_key: a, source: weak.clone(), handles: None };
    let mut cache = FocusArtCache::default();
    cache.observe(owner, a, 10);
    cache.entries.push_back(old_job());
    cache.observe(owner, a, 11); // Same exact decoded source across zoom.
    assert!(cache.accepts_focused(owner, a, request, &weak, 11));
    cache.observe(owner, b, 11);
    cache.observe(owner, a, 12);
    assert!(!cache.accepts_focused(owner, a, request, &weak, 12));
    cache.entries.push_back(old_job());
    assert!(!cache.accepts_focused(owner, a, request, &weak, 14)); // The gallery was not painted.
    cache.observe(owner, a2, 14);
    assert!(!cache.accepts_focused(owner, a, request, &weak, 14));
    cache.observe(owner, a, 15); // A reset cannot revive the earlier custom job.
    assert!(!cache.accepts_focused(owner, a, request, &weak, 15));
}

#[cfg(test)]
#[test]
fn w52_library_size_added_caption_uses_same_verified_facts() {
    use super::super::screens::library_search::LibrarySizeFact;
    let mut item = LibraryCapsuleItem {
        app_id: 8_752_001, focus_id: Id::new("w52-metric-caption"), title: "Synthetic".into(),
        installed: true, update_pending: false, running: false, soundtrack: false,
        never_played: false, last_played_unix: Some(88), acquired_unix: Some(100),
        size_fact: LibrarySizeFact::Known(4096), full_controller: false, deck_badge: CapsuleDeckBadge::None,
    };
    assert_eq!(library_metric_caption(&item, LibrarySortMode::Size, Some(150)).as_deref(),
        Some(ui::bytes(4096).as_str()));
    assert_eq!(library_metric_caption(&item, LibrarySortMode::AddedDate, Some(150)),
        Some(format_recent_card_date(100, None)));
    assert_eq!(library_metric_caption(&item, LibrarySortMode::AddedDate, Some(99)).as_deref(),
        Some(t!("Unknown")));
    item.size_fact = LibrarySizeFact::InstalledUnknown;
    assert_eq!(library_metric_caption(&item, LibrarySortMode::Size, Some(150)).as_deref(),
        Some(t!("Unknown")));
    item.size_fact = LibrarySizeFact::NotInstalled;
    assert_eq!(library_metric_caption(&item, LibrarySortMode::Size, Some(150)).as_deref(),
        Some(t!("Not installed")));
    assert!(library_metric_caption(&item, LibrarySortMode::Recent, Some(150)).is_none());
}

#[cfg(test)]
#[test]
fn w52_nonsteam_alphabetical_uses_source_name_not_numbered_label() {
    let item = |id, label: &str, raw: &str| LibraryShortcutItem {
        owner: 7, index: 0, focus_id: Id::new(id), name: label.into(), sort_name: raw.into(),
        needs_import: false, import_source: None, cover_path: None, has_custom_cover: false,
        stop: None, history: None,
    };
    let alpha = item(1, "Alpha", "Alpha");
    let first = item(2, "#1 · Zulu", "Zulu");
    let second = item(3, "#2 · Zulu", "Zulu");
    let mut rows = vec![second.clone(), alpha.clone(), first.clone()];
    let view = ShortcutView { scope: ShortcutScope::All, sort: ShortcutSort::Alphabetical };
    view.project(&mut rows);
    assert_eq!(rows[0].focus_id, alpha.focus_id);
    let ids: Vec<_> = rows.iter().map(|r| r.focus_id).collect();
    rows.reverse();
    // The display ordinals can change without changing the source identity or order.
    for row in &mut rows { if row.sort_name == "Zulu" { row.name = "Changed label".into(); } }
    view.project(&mut rows);
    assert_eq!(rows.iter().map(|r| r.focus_id).collect::<Vec<_>>(), ids);
}

#[cfg(test)]
#[test]
fn m27a_library_download_ring_compat_controller_focus_zoom_and_no_black_flash() {
    use super::super::screens::library_search::LibrarySizeFact;
    use client::{Event, Link};

    let app = 4_270_101;
    let missing_app = 4_270_102;
    let mut state = client::state::State::default();
    state.apply(&Event::LoggedIn { steam_id: 7, account: "m27a".into() });
    state.apply(&Event::Link(Link::Online));
    state.apply(&Event::Apps(vec![
        model::OwnedApp { app_id: app, steamos_compat: 2, name: "Active Download".into(), ..Default::default() },
        model::OwnedApp { app_id: missing_app, steamos_compat: 2, name: "Missing Art".into(), ..Default::default() },
    ]));
    state.apply(&Event::Download(model::DownloadStatus {
        app_id: app,
        phase: model::DownloadPhase::Downloading,
        downloaded: 450,
        download_total: 1000,
        ..Default::default()
    }));

    let mut item = LibraryCapsuleItem {
        app_id: app,
        focus_id: Id::unique(("m27a-lib", app)),
        title: "Active Download".into(),
        installed: true,
        update_pending: true,
        running: false,
        soundtrack: false,
        last_played_unix: None,
        acquired_unix: None,
        size_fact: LibrarySizeFact::Known(1000),
        never_played: false,
        deck_badge: CapsuleDeckBadge::Verified,
        full_controller: true,
    };

    // Truthful live badge derivation: active -> paused -> queued -> terminal Done/Failed -> logged out.
    let active = live_card_badges(Some(&state), &item);
    assert_eq!(active.download, Some(gallery_paint::DownloadRingBadge { progress: Some(0.45), paused: false }));
    assert!(active.standard.controller_full && active.standard.steam_os_compatible);

    state.apply(&Event::Download(model::DownloadStatus {
        app_id: app,
        phase: model::DownloadPhase::Downloading,
        downloaded: 450,
        download_total: 1000,
        paused: true,
        ..Default::default()
    }));
    assert_eq!(
        live_card_badges(Some(&state), &item).download,
        Some(gallery_paint::DownloadRingBadge { progress: Some(0.45), paused: true })
    );

    state.downloads.remove(&app);
    state.apply(&Event::DownloadQueue(vec![app]));
    assert_eq!(
        live_card_badges(Some(&state), &item).download,
        Some(gallery_paint::DownloadRingBadge { progress: None, paused: false })
    );

    state.apply(&Event::DownloadQueue(vec![]));
    state.apply(&Event::Download(model::DownloadStatus {
        app_id: app,
        phase: model::DownloadPhase::Done,
        downloaded: 1000,
        download_total: 1000,
        ..Default::default()
    }));
    assert_eq!(live_card_badges(Some(&state), &item).download, None);

    // Restore active download for production draw_capsule_grid paint verification.
    state.apply(&Event::Download(model::DownloadStatus {
        app_id: app,
        phase: model::DownloadPhase::Downloading,
        downloaded: 600,
        download_total: 1000,
        ..Default::default()
    }));

    // Soundtrack / shortcut / logged-out / miskeyed download never fabricate a ring.
    item.soundtrack = true;
    assert_eq!(live_card_badges(Some(&state), &item).download, None);
    item.soundtrack = false;

    let ctx = egui::Context::default();
    let screen = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 720.0));
    // Place the clip edge right at the resting card's top/bottom to verify focus zoom overhang never clips corner badges.
    let metrics = compute_library_grid_metrics(screen, 1.0);
    let left = screen.left() + metrics.gutter;
    let top = 120.0;
    let clip = Rect::from_min_max(pos2(0.0, top), pos2(screen.right(), top + metrics.card_h));
    let theme = Theme::default();
    let mut model = LibraryModel {
        filter_scope: Some(FilterScope { owner: 7, visit: 1, epoch: 1 }),
        ready_only: false,
        shortcut_view: ShortcutView::default(),
        shortcut_revision: 0,
        import_scope: None,
        active_tab: LibraryTab::AllGames,
        counts: LibraryTabCounts { all_games: 2, installed: 1, ..Default::default() },
        sort_mode: LibrarySortMode::Title,
        explicit_search_sort: None,
        active_filter_count: 0,
        search_open: false,
        search_query: String::new(),
        deck_filter: DeckFilter::Any,
        steamos_filter: SteamOsFilter::All,
        controller_full_only: false,
        install_scope: InstallScope::All,
        selected_tag: None,
        gap16_facets: Default::default(),
        gap16_languages: Vec::new(),
        available_tags: Vec::new(),
        drilled_collection: None,
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        typed_members: Default::default(),
        games: vec![
            item.clone(),
            LibraryCapsuleItem {
                app_id: missing_app,
                focus_id: Id::unique(("m27a-lib", missing_app)),
                title: "Missing Art Game".into(),
                installed: false,
                update_pending: false,
                ..item
            },
        ],
        collections: Vec::new(),
        shortcuts: Vec::new(),
        can_manage_local_collections: false,
        remote_play_notice: None,
        loading_library: false,
        offline_library_empty: false,
    };
    let mut bp = BigPicture::default();
    bp.focus.current = Some(model.games[0].focus_id);
    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
        let mut child = ui.new_child(egui::UiBuilder::new().max_rect(clip));
        child.set_clip_rect(clip);
        bp.focus.begin(&child, None, false);
        bp.focus.changed_at = -1.0;
        let input = LibraryDrawInput {
            view: screen,
            top,
            scale: 1.0,
            now: 1.0,
            wall_unix: None,
            model_source: None,
            root_collections: None,
            theme: &theme,
            create_program: None,
            hidden_root: None,
            shortcut_recent_options: false,
            x: false,
            y: false,
            lb: false,
            rb: false,
            lt: false,
            rt: false,
            stick_scroll: 0.0,
            glyph_family: GlyphFamily::SteamDeck,
            reduced_motion: false,
            gallery_contrast: Some(false),
            standard_auto_grid: None,
            strip_unit: None,
            shelf: None,
            game_art: None,
            family_state: Some(&state),
            remote_active_count: None,
            caret_scope: None,
            motion: None,
        };
        let _ = draw_capsule_grid(&mut bp, &child, left, top, screen.width() - 2.0 * metrics.gutter, clip, &input, &metrics, &model, 1.0);
    });
    crate::test_textures::finish_frame(&ctx, &mut out);
    // Focused card 0 zooms past `clip` top & bottom; verify download arc & compat/controller meshes remain strictly inside `clip`.
    fn collect_shapes<'a>(shapes: &'a [egui::epaint::ClippedShape], out: &mut Vec<(Rect, &'a Shape)>) {
        fn push<'a>(clip: Rect, shape: &'a Shape, out: &mut Vec<(Rect, &'a Shape)>) {
            match shape {
                Shape::Vec(v) => { for s in v { push(clip, s, out); } }
                other => out.push((clip, other)),
            }
        }
        for s in shapes { push(s.clip_rect, &s.shape, out); }
    }
    let mut flat = Vec::new();
    collect_shapes(&out.shapes, &mut flat);
    let has_download_arc = flat.iter().any(|(_, sh)| matches!(sh, Shape::Path(path)
        if path.stroke.color == egui::epaint::ColorMode::Solid(gallery_paint::STEAMOS_COMPAT_COLOR)
            && path.points.iter().all(|pt| clip.expand(0.1).contains(*pt))));
    assert!(has_download_arc, "focused card download ring arc must remain unclipped on zoom overhang");
    let card0 = Rect::from_min_size(pos2(left, top), vec2(metrics.card_w, metrics.card_h));
    let has_compat_mesh = flat.iter().any(|(_, sh)| matches!(sh, Shape::Mesh(mesh)
        if !mesh.vertices.is_empty()
            && mesh.vertices.iter().any(|v| v.color.b() > v.color.r().saturating_add(40))
            && clip.expand(0.5).contains_rect(mesh.calc_bounds())
            && mesh.calc_bounds().center().x > card0.center().x
            && mesh.calc_bounds().center().y > card0.center().y));
    assert!(has_compat_mesh, "focused card compat icon mesh must remain unclipped on zoom overhang");
    // Unavailable art on card 1 paints neutral matte (GREYNEUTRAL_6) + title, never pure black fill.
    let card1 = Rect::from_min_size(pos2(left + metrics.card_w + metrics.gap, top), vec2(metrics.card_w, metrics.card_h));
    assert!(flat.iter().any(|(_, sh)| matches!(sh, Shape::Rect(r)
        if r.fill == SpPalette::GREYNEUTRAL_6 && r.rect.intersects(card1))));
    assert!(flat.iter().any(|(_, sh)| matches!(sh, Shape::Text(t)
        if t.galley.text() == "Missing Art Game" && card1.contains(t.pos))));
    // A direct identity switch (even without LoggedOut) must retire both
    // the previous owner's byte progress and their separately queued rows.
    state.apply(&Event::DownloadQueue(vec![missing_app]));
    assert_eq!(live_card_badges(Some(&state), &model.games[1]).download,
        Some(gallery_paint::DownloadRingBadge { progress: None, paused: false }));
    state.apply(&Event::LoggedIn { steam_id: 9, account: "other".into() });
    assert_eq!(live_card_badges(Some(&state), &model.games[0]).download, None);
    assert_eq!(live_card_badges(Some(&state), &model.games[1]).download, None);
    // Even ownership of the same titles cannot revive the previous transfer.
    state.apply(&Event::Apps(vec![
        model::OwnedApp { app_id: app, ..Default::default() },
        model::OwnedApp { app_id: missing_app, ..Default::default() },
    ]));
    assert_eq!(live_card_badges(Some(&state), &model.games[0]).download, None);
    assert_eq!(live_card_badges(Some(&state), &model.games[1]).download, None);
    state.apply(&Event::Download(model::DownloadStatus {
        app_id: app, phase: model::DownloadPhase::Downloading, downloaded: 250,
        download_total: 1000, ..Default::default()
    }));
    assert_eq!(live_card_badges(Some(&state), &model.games[0]).download,
        Some(gallery_paint::DownloadRingBadge { progress: Some(0.25), paused: false }));
    let _ = &mut model;
}

#[cfg(test)]
#[test]
fn m27a_library_ultra_long_title_tiny_cells_and_every_scale_keep_valid_click() {
    use super::super::screens::library_search::LibrarySizeFact;

    let long_title = format!(
        "超长无空格标题{}SuperLongUnbrokenGameTitleWithSymbols_日本語_Русский_1234567890",
        "W".repeat(160)
    );
    let app_id = 4_270_201;
    let theme = Theme::default();

    // 1. Every scale and compact/tiny viewport keeps card_w >= MIN_HIT_TARGET_PX whenever space permits.
    for scale in [0.75_f32, 1.0, 1.25, 1.42, 1.5, 1.8, 2.0] {
        for (w, h) in [(320.0_f32, 110.0_f32), (320.0, 240.0), (480.0, 320.0), (800.0, 480.0), (1280.0, 720.0), (1920.0, 1080.0)] {
            let vp = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
            let m = compute_library_grid_metrics(vp, scale);
            assert!(m.card_w >= paint::MIN_HIT_TARGET_PX - 0.01,
                "tiny cell width collapsed below hit floor at {w}x{h} scale={scale}: {}", m.card_w);
            assert!(m.card_h >= paint::MIN_HIT_TARGET_PX - 0.01,
                "tiny cell height collapsed below hit floor at {w}x{h} scale={scale}: {}", m.card_h);
            let sm = shelf_metrics(vp, scale);
            assert!(sm.card_w >= paint::MIN_HIT_TARGET_PX - 0.01,
                "shelf cell width collapsed below hit floor at {w}x{h} scale={scale}: {}", sm.card_w);
        }
    }

    // 2. Real production draw_capsule_grid: ultra-long title stays clipped & elided inside card,
    //    and real pointer click activates OpenGame across scales and tiny/short viewports.
    for (scale, w, h, top) in [
        (0.75_f32, 480.0_f32, 320.0_f32, 8.0_f32),
        (1.0, 320.0, 110.0, 8.0),
        (1.0, 320.0, 60.0, 0.0),
        (1.25, 480.0, 320.0, 8.0),
        (1.5, 640.0, 360.0, 8.0),
        (2.0, 1280.0, 720.0, 8.0),
    ] {
        let ctx = egui::Context::default();
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(w, h));
        let metrics = compute_library_grid_metrics(screen, scale);
        let left = screen.left() + metrics.gutter;
        let card0 = Rect::from_min_size(pos2(left, top), vec2(metrics.card_w, metrics.card_h));
        let visible0 = card0.intersect(screen);
        assert!(visible0.is_positive());

        let model = LibraryModel {
            filter_scope: Some(FilterScope { owner: 7, visit: 1, epoch: 1 }),
            ready_only: false,
            shortcut_view: ShortcutView::default(),
            shortcut_revision: 0,
            import_scope: None,
            active_tab: LibraryTab::AllGames,
            counts: LibraryTabCounts { all_games: 1, ..Default::default() },
            sort_mode: LibrarySortMode::Title,
            explicit_search_sort: None,
            active_filter_count: 0,
            search_open: false,
            search_query: String::new(),
            deck_filter: DeckFilter::Any,
            steamos_filter: SteamOsFilter::All,
            controller_full_only: false,
            install_scope: InstallScope::All,
            selected_tag: None,
            gap16_facets: Default::default(),
            gap16_languages: Vec::new(),
            available_tags: Vec::new(),
            drilled_collection: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            typed_members: Default::default(),
            games: vec![LibraryCapsuleItem {
                app_id,
                focus_id: Id::unique(("m27a-click", app_id, scale.to_bits(), w.to_bits())),
                title: long_title.clone(),
                installed: false,
                update_pending: false,
                running: false,
                soundtrack: false,
                last_played_unix: None,
                acquired_unix: None,
                size_fact: LibrarySizeFact::NotInstalled,
                never_played: false,
                deck_badge: CapsuleDeckBadge::None,
                full_controller: false,
            }],
            collections: Vec::new(),
            shortcuts: Vec::new(),
            can_manage_local_collections: false,
            remote_play_notice: None,
            loading_library: false,
            offline_library_empty: false,
        };
        let mut bp = BigPicture::default();
        bp.focus.current = Some(model.games[0].focus_id);
        let mut step = |events: Vec<egui::Event>, time: f64| {
            let mut action = None;
            let mut out = ctx.run_ui(egui::RawInput {
                screen_rect: Some(screen),
                time: Some(time),
                focused: true,
                events,
                ..Default::default()
            }, |ui| {
                bp.focus.begin(ui, None, false);
                let input = LibraryDrawInput {
                    view: screen,
                    top,
                    scale,
                    now: time,
                    wall_unix: None,
                    model_source: None,
                    root_collections: None,
                    theme: &theme,
                    create_program: None,
                    hidden_root: None,
                    shortcut_recent_options: false,
                    x: false,
                    y: false,
                    lb: false,
                    rb: false,
                    lt: false,
                    rt: false,
                    stick_scroll: 0.0,
                    glyph_family: GlyphFamily::SteamDeck,
                    reduced_motion: true,
                    gallery_contrast: Some(false),
                    standard_auto_grid: None,
                    strip_unit: None,
                    shelf: None,
                    game_art: None,
                    family_state: None,
                    remote_active_count: None,
                    caret_scope: None,
                    motion: None,
                };
                let (_, act) = draw_capsule_grid(&mut bp, ui, left, top, screen.width() - 2.0 * metrics.gutter, screen, &input, &metrics, &model, scale);
                action = act;
            });
            crate::test_textures::finish_frame(&ctx, &mut out);
            (out.shapes, action)
        };

        // Frame 1: settle paint & verify ultra-long title stays strictly inside card0 and elides.
        let (shapes1, act1) = step(Vec::new(), 1.0);
        assert_eq!(act1, None);
        fn find_title<'a>(clip: Rect, shape: &'a Shape) -> Option<(Rect, &'a egui::epaint::TextShape)> {
            match shape {
                Shape::Text(t) if !t.galley.text().is_empty() => Some((clip, t)),
                Shape::Vec(v) => v.iter().find_map(|s| find_title(clip, s)),
                _ => None,
            }
        }
        let title_shape = shapes1.iter().find_map(|sh| find_title(sh.clip_rect, &sh.shape))
            .expect("missing-cover title must paint");
        assert!(card0.expand(0.5).contains_rect(title_shape.0),
            "ultra-long title clip escaped card at scale={scale} {w}x{h}");
        assert!(title_shape.1.galley.rows.len() <= 2 && title_shape.1.galley.elided,
            "ultra-long title must elide within 2 rows at scale={scale} {w}x{h}");

        // Frame 2 + 3: real primary pointer press and release inside visible card rect triggers OpenGame.
        let pt = visible0.center();
        let (_, act2) = step(vec![
            egui::Event::PointerMoved(pt),
            egui::Event::PointerButton {
                pos: pt,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: egui::Modifiers::NONE,
            },
        ], 1.1);
        assert_eq!(act2, None);
        let (_, act3) = step(vec![
            egui::Event::PointerMoved(pt),
            egui::Event::PointerButton {
                pos: pt,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: egui::Modifiers::NONE,
            },
        ], 1.2);
        assert_eq!(act3, Some(LibraryAction::OpenGame(app_id)),
            "settled click must activate card at scale={scale} {w}x{h}");
    }
}

#[cfg(test)]
mod m29l_library_facets_tests {
    use super::*;
    use crate::bigpicture::shortcuts::{discover_library_imports, ImportOrigin, LibraryImportScope, LibraryImportTicket};

    #[test]
    fn m29l_nonsteam_inline_query_live_cards_zero_hit_clear_reorder_and_fallback() {
        let owner = 53_u64;
        let filter_scope = FilterScope { owner, visit: 1, epoch: 1 };
        let import_scope = LibraryImportScope {
            parent: filter_scope,
            login: 9,
            viewport: egui::ViewportId::ROOT,
        };
        let hades_a = Id::unique(("m29l-ui-hades", 1_u32));
        let hades_b = Id::unique(("m29l-ui-hades", 2_u32));
        let celeste = Id::unique("m29l-ui-celeste");
        let import_src = discover_library_imports(vec![(
            local::shortcuts::Shortcut {
                app_id: 0x8100_0053,
                name: "Hades".into(),
                exe: "/synthetic/vdf/hades".into(),
                ..Default::default()
            },
            true,
        )])
        .remove(0)
        .key;
        let import_card_id = ImportOrigin::Card(import_src).opener(owner);

        let make_added = |index, focus_id, name: &str, sort_name: &str| LibraryShortcutItem {
            owner,
            needs_import: false,
            import_source: None,
            index,
            focus_id,
            name: name.into(),
            sort_name: sort_name.into(),
            cover_path: None,
            has_custom_cover: false,
            stop: None,
            history: None,
        };
        let make_import = |index| LibraryShortcutItem {
            owner,
            needs_import: true,
            import_source: Some(import_src),
            index,
            focus_id: import_card_id,
            name: "Hades".into(),
            sort_name: "Hades".into(),
            cover_path: None,
            has_custom_cover: false,
            stop: None,
            history: None,
        };

        let make_model = |query: &str, view: ShortcutView, rev: u64, shortcuts: Vec<LibraryShortcutItem>| LibraryModel {
            filter_scope: Some(filter_scope),
            ready_only: false,
            shortcut_view: view,
            shortcut_revision: rev,
            import_scope: Some(import_scope),
            active_tab: LibraryTab::NonSteam,
            counts: LibraryTabCounts { non_steam: 4, ..Default::default() },
            sort_mode: LibrarySortMode::Title,
            explicit_search_sort: None,
            active_filter_count: view.active_count(),
            search_open: !query.is_empty(),
            search_query: query.into(),
            deck_filter: DeckFilter::Any,
            steamos_filter: SteamOsFilter::All,
            controller_full_only: false,
            install_scope: InstallScope::All,
            selected_tag: None,
            gap16_facets: Default::default(),
            gap16_languages: Vec::new(),
            available_tags: Vec::new(),
            drilled_collection: None,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            typed_members: Default::default(),
            games: Vec::new(),
            collections: Vec::new(),
            shortcuts,
            can_manage_local_collections: false,
            remote_play_notice: None,
            loading_library: false,
            offline_library_empty: false,
        };

        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let theme = Theme::default();
        // Tall enough so both Added and Importable sections sit unclipped inside the viewport.
        let view_rect = Rect::from_min_size(Pos2::ZERO, vec2(1280.0, 1200.0));
        let mut bp = BigPicture::default();

        let mut step = |bp: &mut BigPicture, model: &LibraryModel, press: bool| -> Option<LibraryAction> {
            let mut action = None;
            let mut out = ctx.run_ui(
                egui::RawInput { screen_rect: Some(view_rect), focused: true, ..Default::default() },
                |ui| {
                    bp.focus.begin(ui, None, press);
                    let metrics = shortcut_grid_metrics(view_rect, 1.0);
                    let input = LibraryDrawInput {
                        view: view_rect,
                        top: 0.0,
                        scale: 1.0,
                        now: 1.0,
                        wall_unix: None,
                        model_source: None,
                        root_collections: None,
                        theme: &theme,
                        create_program: None,
                        hidden_root: None,
                        shortcut_recent_options: false,
                        x: false,
                        y: false,
                        lb: false,
                        rb: false,
                        lt: false,
                        rt: false,
                        stick_scroll: 0.0,
                        glyph_family: GlyphFamily::SteamDeck,
                        reduced_motion: true,
                        gallery_contrast: Some(false),
                        standard_auto_grid: None,
                        strip_unit: None,
                        shelf: None,
                        game_art: None,
                        family_state: None,
                        remote_active_count: None,
                        caret_scope: None,
                        motion: None,
                    };
                    action = draw_non_steam_grid(
                        bp,
                        ui,
                        metrics.gutter,
                        0.0,
                        view_rect.width() - 2.0 * metrics.gutter,
                        view_rect,
                        &input,
                        &metrics,
                        model,
                        1.0,
                    )
                    .1;
                },
            );
            textures.finish(&mut out);
            action
        };

        // 1. Same-name cross-source match ("hades"): Added #1/#2 Hades + Importable Hades live;
        //    non-matching Added Celeste is excluded and cannot be activated or targeted by Options.
        let matched = make_model(
            "hades",
            ShortcutView { scope: ShortcutScope::All, sort: ShortcutSort::Library },
            1,
            vec![
                make_added(0, hades_a, "#1 · Hades", "Hades"),
                make_added(1, hades_b, "#2 · Hades", "Hades"),
                make_import(0),
            ],
        );
        bp.focus.current = Some(celeste);
        assert_eq!(step(&mut bp, &matched, false), None);
        assert_eq!(step(&mut bp, &matched, true), None, "excluded Added card cannot activate");
        assert!(shortcut_options_target(
            &matched.shortcuts,
            W08View {
                owner,
                frame: 1,
                tab: LibraryTab::NonSteam,
                ready: true,
                shortcut_scope: ShortcutScope::All,
                shortcut_alphabetical: false,
                shortcut_opener: Some(celeste),
            }
        )
        .is_none());

        // Settling on live Added #1 · Hades opens only that exact card; Options targets it too.
        bp.focus.current = Some(hades_a);
        assert_eq!(step(&mut bp, &matched, false), None);
        assert_eq!(
            step(&mut bp, &matched, true),
            Some(LibraryAction::OpenShortcut { owner, key: hades_a })
        );
        assert_eq!(
            shortcut_options_target(
                &matched.shortcuts,
                W08View {
                    owner,
                    frame: 1,
                    tab: LibraryTab::NonSteam,
                    ready: true,
                    shortcut_scope: ShortcutScope::All,
                    shortcut_alphabetical: false,
                    shortcut_opener: Some(hades_a),
                }
            )
            .map(|item| (item.owner, item.focus_id)),
            Some((owner, hades_a))
        );

        // 2. Zero-hit query: prior focused Added card cannot activate or target Options.
        let empty = make_model(
            "zzz-zero",
            ShortcutView { scope: ShortcutScope::Added, sort: ShortcutSort::Library },
            2,
            Vec::new(),
        );
        bp.focus.current = Some(hades_a);
        assert_eq!(step(&mut bp, &empty, true), None);
        assert!(shortcut_options_target(
            &empty.shortcuts,
            W08View {
                owner,
                frame: 2,
                tab: LibraryTab::NonSteam,
                ready: true,
                shortcut_scope: ShortcutScope::Added,
                shortcut_alphabetical: false,
                shortcut_opener: Some(hades_a),
            }
        )
        .is_none());

        // 3. Clear query + Alphabetical reorder: Celeste leads ahead of Hades; first frame does not
        //    spend stale input, settled frame activates exact Added Celeste and exact Importable Hades.
        let reordered = make_model(
            "",
            ShortcutView { scope: ShortcutScope::All, sort: ShortcutSort::Alphabetical },
            3,
            vec![
                make_added(2, celeste, "Celeste", "Celeste"),
                make_added(0, hades_a, "#1 · Hades", "Hades"),
                make_added(1, hades_b, "#2 · Hades", "Hades"),
                make_import(0),
            ],
        );
        bp.focus.current = Some(celeste);
        assert_eq!(step(&mut bp, &reordered, true), None, "first paint after clear/reorder must not activate");
        assert_eq!(
            step(&mut bp, &reordered, true),
            Some(LibraryAction::OpenShortcut { owner, key: celeste })
        );

        // Importable same-name Hades opens the exact ImportOrigin::Card ticket and is rejected by Options.
        bp.focus.current = Some(import_card_id);
        assert_eq!(step(&mut bp, &reordered, false), None);
        assert_eq!(
            step(&mut bp, &reordered, true),
            Some(LibraryAction::OpenImportShortcuts(LibraryImportTicket {
                scope: import_scope,
                revision: 3,
                source: ImportOrigin::Card(import_src),
            }))
        );
        assert!(shortcut_options_target(
            &reordered.shortcuts,
            W08View {
                owner,
                frame: 3,
                tab: LibraryTab::NonSteam,
                ready: true,
                shortcut_scope: ShortcutScope::All,
                shortcut_alphabetical: true,
                shortcut_opener: Some(import_card_id),
            }
        )
        .is_none());

        // 4. Fallback to Importable-only scope retires stale Added card focus.
        let importable_only = make_model(
            "hades",
            ShortcutView { scope: ShortcutScope::Importable, sort: ShortcutSort::Library },
            4,
            vec![make_import(0)],
        );
        bp.focus.current = Some(hades_a);
        assert_eq!(step(&mut bp, &importable_only, true), None);
        bp.focus.current = Some(import_card_id);
        assert_eq!(step(&mut bp, &importable_only, false), None);
        assert_eq!(
            step(&mut bp, &importable_only, true),
            Some(LibraryAction::OpenImportShortcuts(LibraryImportTicket {
                scope: import_scope,
                revision: 4,
                source: ImportOrigin::Card(import_src),
            }))
        );
    }
}
