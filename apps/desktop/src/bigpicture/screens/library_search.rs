//! Local title matching for the library and manual shortcut picker.
//! Only the bundled dictionary is indexed. User queries and titles stay with
//! the caller and are never added to the dictionary.

#[path = "gap16_facets.rs"]
mod gap16_facets;
pub(crate) use gap16_facets::Extra as Gap16Facets;

use std::borrow::Cow;
use std::cmp::Ordering;
use std::sync::OnceLock;

/// Installation location filter for the Steam Library Filter & Sort drawer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LibraryInstallScope {
    #[default]
    All,
    InstalledLocal,
    InstalledRemote,
    NotInstalled,
}

impl LibraryInstallScope {
    pub(crate) const ALL: [Self; 4] = [
        Self::All,
        Self::InstalledLocal,
        Self::InstalledRemote,
        Self::NotInstalled,
    ];

    #[cfg(test)]
    pub(crate) fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&v| v == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub(crate) fn localized_label(self) -> &'static str {
        match self {
            Self::All => i18n::t!("All"),
            Self::InstalledLocal => i18n::t!("Installed locally"),
            Self::InstalledRemote => i18n::t!("Installed remotely"),
            Self::NotInstalled => i18n::t!("Not installed"),
        }
    }
}

/// Steam Game Mode library sort modes (including Release Date and Review Score).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LibrarySortMode {
    Title,
    #[default]
    Recent,
    Playtime,
    Size,
    ReleaseDate,
    ReviewScore,
    FriendsPlaying,
    AchievementCompletion,
    AddedDate,
    Metacritic,
}

impl LibrarySortMode {
    pub(crate) const ALL: [Self; 10] = [
        Self::Title,
        Self::Recent,
        Self::Playtime,
        Self::Size,
        Self::ReleaseDate,
        Self::ReviewScore, Self::FriendsPlaying, Self::AchievementCompletion, Self::AddedDate, Self::Metacritic,
    ];

    #[cfg(test)]
    pub(crate) fn next(self) -> Self {
        let idx = Self::ALL.iter().position(|&v| v == self).unwrap_or(0);
        Self::ALL[(idx + 1) % Self::ALL.len()]
    }

    pub(crate) fn localized_label(self) -> &'static str {
        match self {
            Self::FriendsPlaying => i18n::t!("Friends playing|library-sort"),
            Self::AchievementCompletion => i18n::t!("Achievement completion|library-sort"),
            Self::AddedDate => i18n::t!("Date added to library|library-sort"),
            Self::Metacritic => i18n::t!("Metacritic score|library-sort"),
            Self::Title => i18n::t!("Name"),
            Self::Recent => i18n::t!("Recent"),
            Self::Playtime => i18n::t!("Playtime"),
            Self::Size => i18n::t!("Size"),
            Self::ReleaseDate => i18n::t!("Sort by release date"),
            Self::ReviewScore => i18n::t!("Sort by review score"),
        }
    }

    /// Only an actual alphabetical sort uses the user's local Sort As name.
    /// All other metrics (including their title tie breaks) stay unchanged.
    pub(crate) fn uses_sort_names(self, explicit: Option<Self>, query: &str) -> bool {
        explicit.unwrap_or(self) == Self::Title && (query.trim().is_empty() || explicit.is_some())
    }

    pub(crate) fn cmp_entries_with_sort_names(
        self, a: &LibrarySortKey<'_>, b: &LibrarySortKey<'_>,
        names: Option<&std::collections::BTreeMap<model::AppId, String>>,
    ) -> Ordering {
        self.cmp_entries_with_sort_name_ties(a, b, names.filter(|_| self == Self::Title))
    }

    /// Deterministically compare two library entries under this sort mode.
    pub(crate) fn cmp_entries(self, a: &LibrarySortKey<'_>, b: &LibrarySortKey<'_>) -> Ordering {
        self.cmp_entries_with_sort_name_ties(a, b, None)
    }

    /// The ordinary Steam grid may use owner-local names for metric ties.
    /// Borrow them only after an equal primary comparison, never for search
    /// aliases or visible captions.
    pub(crate) fn cmp_entries_with_sort_name_ties(
        self, a: &LibrarySortKey<'_>, b: &LibrarySortKey<'_>,
        names: Option<&std::collections::BTreeMap<model::AppId, String>>,
    ) -> Ordering {
        use crate::bigpicture::search_rank::cmp_normalized;

        fn name<'a>(display: &'a str, id: model::AppId,
            names: Option<&'a std::collections::BTreeMap<model::AppId, String>>,
        ) -> &'a str {
            names.and_then(|names| names.get(&id)).map(String::as_str)
                .filter(|value| !value.trim().is_empty()).unwrap_or(display)
        }
        let tiebreak = || {
            let a_name = name(a.title, a.app_id, names);
            let b_name = name(b.title, b.app_id, names);
            cmp_normalized(a_name, b_name)
                .then_with(|| a_name.cmp(b_name))
                .then_with(|| a.app_id.cmp(&b.app_id))
        };

        match self {
            Self::FriendsPlaying => b.friends.cmp(&a.friends).then_with(tiebreak),
            Self::AchievementCompletion => {
                let valid = |r: Option<(u32,u32)>| r.filter(|(n,d)| *d > 0 && n <= d);
                match (valid(a.achievements), valid(b.achievements)) {
                    (Some((an,ad)), Some((bn,bd))) =>
                        (u64::from(bn)*u64::from(ad)).cmp(&(u64::from(an)*u64::from(bd))),
                    (a,b) => b.is_some().cmp(&a.is_some()),
                }.then_with(tiebreak)
            }
            Self::AddedDate => b.acquired.cmp(&a.acquired).then_with(tiebreak),
            Self::Metacritic => b.metacritic.cmp(&a.metacritic).then_with(tiebreak),
            Self::Title => tiebreak(),
            Self::Recent => b.last_played.cmp(&a.last_played).then_with(tiebreak),
            Self::Playtime => b.playtime_mins.cmp(&a.playtime_mins).then_with(tiebreak),
            Self::Size => b.size.cmp(&a.size).then_with(tiebreak),
            Self::ReleaseDate => b.release_date.cmp(&a.release_date).then_with(tiebreak),
            Self::ReviewScore => b.review_score.cmp(&a.review_score).then_with(tiebreak),
        }
    }
}

/// Borrowed per-game metadata evaluated by [`LibraryFilterState::matches`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibraryFacetEntry<'a> {
    /// Steam Deck compatibility category (`3` = Verified, `2` = Playable, `1` = Unsupported).
    pub deck_compat: Option<u8>,
    /// SteamOS PICS category, independent of the Steam Deck rating.
    pub steamos_compat: Option<u8>,
    /// Whether the game declares full controller support.
    pub controller_full: bool,
    /// Whether the game is installed locally on this device.
    pub installed_local: bool,
    /// Whether the game is installed on a remote streaming host.
    pub installed_remote: bool,
    /// Genre / tag labels associated with the game.
    pub genres_and_tags: &'a [&'a str],
}

/// Truthful local install observation. Existing ordinary-game callers keep
/// their legacy boolean policy; soundtrack candidates require exact proof.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) enum LibraryInstallObservation {
    #[default]
    Absent,
    Verified,
    Pending,
    Unavailable,
}

impl LibraryInstallObservation {
    pub(crate) fn from_legacy(installed:bool)->Self {
        if installed {Self::Verified}else{Self::Absent}
    }
    pub(crate) fn verified(self)->bool {self==Self::Verified}
    pub(crate) fn unresolved(self)->bool {matches!(self,Self::Pending|Self::Unavailable)}

    /// Only passive uncertainty participates in a partial-result notice.
    /// While work is still in flight say so; after it finishes any failed
    /// witness keeps the total/absence unknown. A verified row is not lost.
    pub(crate) fn merge_wait(self, prior: Option<Self>) -> Option<Self> {
        match (prior, self) {
            (Some(Self::Pending), _) | (_, Self::Pending) => Some(Self::Pending),
            (Some(Self::Unavailable), _) | (_, Self::Unavailable) => Some(Self::Unavailable),
            _ => None,
        }
    }
}

#[cfg(test)]
#[test]
fn m35g_install_wait_never_manufactures_certainty_or_hides_pending() {
    use LibraryInstallObservation::*;
    assert_eq!(Verified.merge_wait(None),None);
    assert_eq!(Absent.merge_wait(None),None);
    assert_eq!(Unavailable.merge_wait(None),Some(Unavailable));
    assert_eq!(Pending.merge_wait(Some(Unavailable)),Some(Pending));
    assert_eq!(Unavailable.merge_wait(Some(Pending)),Some(Pending));
    assert_eq!(Verified.merge_wait(Some(Pending)),Some(Pending));
    assert_eq!(Absent.merge_wait(Some(Unavailable)),Some(Unavailable));
}

/// A zero or missing manifest size is not a verified byte count. Installed
/// evidence is independent of a known count; no installed copy is last.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum LibrarySizeFact {
    // Distinct non-size observations sort after known absence.
    InstallUnavailable,
    InstallPending,
    #[default]
    NotInstalled,
    InstalledUnknown,
    Known(u64),
}

impl LibrarySizeFact {
    pub(crate) fn from_observation(installed: bool, bytes: Option<u64>) -> Self {
        Self::from_install_observation(LibraryInstallObservation::from_legacy(installed),bytes)
    }
    pub(crate) fn from_install_observation(local:LibraryInstallObservation,bytes:Option<u64>)->Self {
        match local {
            LibraryInstallObservation::Absent=>Self::NotInstalled,
            LibraryInstallObservation::Pending=>Self::InstallPending,
            LibraryInstallObservation::Unavailable=>Self::InstallUnavailable,
            LibraryInstallObservation::Verified=>bytes.filter(|n|*n>0)
                .map_or(Self::InstalledUnknown,Self::Known),
        }
    }
}

/// A zero or future timestamp is not proof of a past event.
pub(crate) fn validated_past_timestamp(raw: Option<u64>, now: Option<u64>) -> Option<u64> {
    let now = now?;
    raw.filter(|&ts| ts != 0 && ts <= now)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SortClockWindow {
    built_at: Option<u64>,
    future_at: Option<u64>,
}

impl SortClockWindow {
    pub(crate) fn new(built_at: Option<u64>, raw: impl Iterator<Item=u64>) -> Self {
        let future_at = built_at.and_then(|now| raw.filter(|ts| *ts > now).min());
        Self { built_at, future_at }
    }

    pub(crate) fn matches(self, now: Option<u64>) -> bool {
        match (self.built_at, now) {
            (None, None) => true,
            (Some(built_at), Some(now)) => now >= built_at
                && self.future_at.is_none_or(|future| now < future),
            _ => false,
        }
    }
}

/// Borrowed per-game sort keys evaluated by [`LibrarySortMode::cmp_entries`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibrarySortKey<'a> {
    pub app_id: model::AppId,
    pub title: &'a str,
    pub last_played: u64,
    pub playtime_mins: u32,
    pub size: LibrarySizeFact,
    pub release_date: u64,
    pub review_score: Option<u8>,
    pub metacritic: Option<u8>,
    pub acquired: Option<u32>,
    pub friends: Option<u32>,
    pub achievements: Option<(u32,u32)>,
}

/// Library and persisted dynamic collections evaluate the exact same
/// provider ratings. SteamOS is independent of the Steam Deck category.
pub(crate) use client::collections::facets::FacetSteamOs as SteamOsFilter;
use client::collections::facets::{FacetCompatibility,FacetDeck};

/// Ordered by normalized identity, retaining the picked spelling for an offline drawer.
#[derive(Clone, Debug, Default)]
pub(crate) struct GenreTags(std::collections::BTreeMap<String, String>);

impl GenreTags {
    /// Same keyboard composition, Unicode case folding and whitespace rules as
    /// search_rank::cmp_normalized. A spelling refresh must not change an egui ID.
    pub(crate) fn key(label: &str) -> String {
        let mut key = String::with_capacity(label.len());
        let mut space = false;
        for ch in crate::bigpicture::search_rank::KeyboardChars::new(label) {
            if ch.is_whitespace() {
                space = !key.is_empty();
            } else {
                if space { key.push(' '); space = false; }
                key.extend(ch.to_lowercase());
            }
        }
        key
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &str> {
        self.0.values().map(String::as_str)
    }
    pub(crate) fn is_empty(&self) -> bool { self.0.is_empty() }
    pub(crate) fn len(&self) -> usize { self.0.len() }
    pub(crate) fn contains(&self, label: &str) -> bool {
        self.iter().any(|known| crate::bigpicture::search_rank::cmp_normalized(known, label).is_eq())
    }

    /// Some toggles exactly one identity. Only the All row carries None.
    pub(crate) fn toggle(&mut self, value: Option<String>) {
        let Some(raw) = value else { self.0.clear(); return };
        let key = Self::key(&raw);
        if !key.is_empty() && self.0.remove(&key).is_none() { self.0.insert(key, raw); }
    }
}

impl PartialEq for GenreTags {
    fn eq(&self, other: &Self) -> bool { self.0.keys().eq(other.0.keys()) }
}
impl Eq for GenreTags {}
impl std::hash::Hash for GenreTags {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        std::hash::Hash::hash(&self.0.len(), state);
        for key in self.0.keys() { std::hash::Hash::hash(key, state); }
    }
}

#[cfg(test)]
impl From<&str> for GenreTags {
    fn from(label: &str) -> Self { let mut tags = Self::default(); tags.toggle(Some(label.to_owned())); tags }
}

/// Multi-facet filter and sort state for the Steam Library Filter & Sort drawer.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct LibraryFilterState {
    pub extra: Gap16Facets,
    pub deck_verified_only: bool,
    pub deck_playable_or_verified: bool,
    pub steamos: SteamOsFilter,
    pub controller_full: bool,
    pub ready_only: bool,
    pub install_scope: LibraryInstallScope,
    pub genre_tags: GenreTags,
    pub sort_mode: LibrarySortMode,
}

impl LibraryFilterState {
    pub(crate) fn allows_ready(&self,ready:bool)->bool{!self.ready_only||ready}
    pub(crate) fn compatibility(&self)->FacetCompatibility {
        // Both Deck flags means the intersection, i.e. Verified only.
        FacetCompatibility{controller_full:self.controller_full,steamos:self.steamos,
            deck:if self.deck_verified_only{FacetDeck::Verified}
                else if self.deck_playable_or_verified{FacetDeck::PlayableOrVerified}
                else{FacetDeck::All}}
    }
    /// Number of active filter facets (excluding `sort_mode`).
    pub(crate) fn active_filter_count(&self) -> usize {
        self.extra.count() + usize::from(self.deck_verified_only)
            + usize::from(self.deck_playable_or_verified)
            + usize::from(self.steamos != SteamOsFilter::All)
            + usize::from(self.controller_full)
            + usize::from(self.ready_only)
            + usize::from(self.install_scope != LibraryInstallScope::All)
            + self.genre_tags.len()
    }

    /// Clear all active filter facets while preserving the chosen `sort_mode`.
    pub(crate) fn clear_filters(&mut self) {
        self.extra = Gap16Facets::default();
        self.deck_verified_only = false;
        self.deck_playable_or_verified = false;
        self.steamos = SteamOsFilter::All;
        self.controller_full = false;
        self.ready_only = false;
        self.install_scope = LibraryInstallScope::All;
        self.genre_tags = Default::default();
    }

    /// Pure multi-facet predicate checking whether `entry` satisfies all active filters.
    pub(crate) fn matches(&self, entry: &LibraryFacetEntry<'_>) -> bool {
        self.matches_with_local_observation(entry,LibraryInstallObservation::from_legacy(entry.installed_local))
    }

    pub(crate) fn matches_with_local_observation(&self,entry:&LibraryFacetEntry<'_>,
        local:LibraryInstallObservation)->bool
    {
        if !self.compatibility().matches(entry.controller_full,entry.deck_compat,entry.steamos_compat) {
            return false;
        }
        match self.install_scope {
            LibraryInstallScope::All => {}
            LibraryInstallScope::InstalledLocal => {
                if !local.verified() {
                    return false;
                }
            }
            LibraryInstallScope::InstalledRemote => {
                if !entry.installed_remote {
                    return false;
                }
            }
            LibraryInstallScope::NotInstalled => {
                if local!=LibraryInstallObservation::Absent || entry.installed_remote {
                    return false;
                }
            }
        }
        self.genre_tags.iter().all(|tag| entry.genres_and_tags.iter().any(|candidate|
            crate::bigpicture::search_rank::cmp_normalized(candidate, tag) == Ordering::Equal
        ))
    }
}

pub(crate) fn usable_title(title: &str) -> bool {
    let title = title.trim();
    !title.is_empty() && !title.eq_ignore_ascii_case("unknown")
}

// One snapshot only. Extra installation names are search aliases, never
// evidence that a copy is reachable or that this account owns the game.
pub(crate) fn copy_titles<'a>(rows: impl Iterator<Item = (u32, &'a str)>) -> std::collections::HashMap<u32, Vec<&'a str>> {
    let mut names = std::collections::HashMap::<_, Vec<_>>::new();
    for (id, name) in rows {
        if id != 0 && usable_title(name) {
            let copies = names.entry(id).or_default();
            if !copies.contains(&name) {
                copies.push(name);
            }
        }
    }
    names
}

// Keep the base array allocation-free when this AppID has no additional names.
// This is a platform-neutral projection, including the ordinary library path.
pub(super) fn expand_titles<'a, 'name>(base: &'a [&'name str], extra: Option<&[&'name str]>) -> Cow<'a, [&'name str]> {
    let mut names = Cow::Borrowed(base);
    for &name in extra.unwrap_or_default() {
        if !names.contains(&name) {
            names.to_mut().push(name);
        }
    }
    names
}

/// Transient, same-view grid cursor. Only IDs are retained, never titles or collection data.
#[derive(Clone, Copy, Debug)]
pub(crate) struct GridAnchor<T> {
    id: T,
    index: usize,
    after: Option<T>,
    before: Option<T>,
}

impl<T: Copy + Eq> GridAnchor<T> {
    pub(crate) fn at(index: usize, len: usize, id: impl Fn(usize) -> T) -> Option<Self> {
        (index < len).then(|| Self {
            id: id(index), index,
            after: (index + 1 < len).then(|| id(index + 1)),
            before: index.checked_sub(1).map(id),
        })
    }

    // A user who already moved to another card or back to the toolbar owns that decision.
    pub(crate) fn replacement(&self, current: Option<T>, len: usize, id: impl Fn(usize) -> T) -> Option<T> {
        if current != Some(self.id) || len == 0 { return None; }
        // A refresh can reorder the grid as well as remove cards. Prefer a
        // surviving previously adjacent card, without stealing toolbar focus.
        let mut after = None;
        let mut before = None;
        for i in 0..len {
            let candidate = id(i);
            if candidate == self.id { return None; }
            if self.after == Some(candidate) { after = Some(candidate); }
            if self.before == Some(candidate) { before = Some(candidate); }
        }
        after.or(before).or_else(|| Some(id(self.index.min(len - 1))))
    }
}

pub(crate) struct Query {
    terms: Vec<Term>,
}

impl Query {
    pub(crate) fn new(raw: &str) -> Self {
        Self { terms: raw.split_whitespace().map(Term::new).collect() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub(crate) fn matches(&self, name: &str) -> bool {
        self.matches_any(&[name])
    }

    /// Each term must match a single title, but different terms can come
    /// from different names for the same game (e.g. installed and owned).
    pub(crate) fn matches_title_or_aliases(&self, title: &str, aliases: &[&str]) -> bool {
        self.terms.iter().all(|term| term.matches(title) ||
            aliases.iter().any(|&alias| !alias.is_empty() && alias != title && term.matches(alias)))
    }

    pub(crate) fn matches_any(&self, names: &[&str]) -> bool {
        self.terms.iter().all(|term| {
            names.iter().enumerate().any(|(i, &name)| {
                !name.is_empty() && !names[..i].contains(&name) && term.matches(name)
            })
        })
    }
}

/// Rank already-filtered library entries in-place using `search_rank::CompiledQuery`
/// and zero-alloc Pinyin prefix detection so exact, prefix, acronym, substring,
/// and Pinyin-prefix matches surface ahead of mid-title/fallback matches while
/// keeping unmatched-by-title entries in their existing order.
pub(crate) fn rank_filtered_entries<T>(
    raw_query: &str,
    entries: &mut Vec<T>,
    to_candidate: impl FnMut(&T) -> (model::AppId, &str, bool, u64),
) {
    rank_filtered_entries_with_aliases(raw_query, entries, to_candidate, |_| &[]);
}

/// Alias lists belong to the current library snapshot; never cache them across accounts or scans.
pub(crate) fn rank_filtered_entries_with_aliases<'a, T>(
    raw_query: &str,
    entries: &mut Vec<T>,
    mut to_candidate: impl FnMut(&T) -> (model::AppId, &str, bool, u64),
    mut aliases_for: impl FnMut(model::AppId) -> &'a [&'a str],
) {
    use crate::bigpicture::search_rank::{CompiledQuery, MatchTier, SearchScratch, cmp_normalized};

    const TIER_PINYIN_PREFIX: u8 = 4;
    const TIER_PINYIN_SUBSTRING: u8 = 5;
    const TIER_FALLBACK: u8 = 6;

    if raw_query.trim().is_empty() || entries.len() <= 1 {
        return;
    }
    let compiled = CompiledQuery::new(raw_query);
    if compiled.is_empty() {
        return;
    }
    let pinyin_query = Query::new(raw_query);
    let mut scratch = SearchScratch::default();

    #[derive(Clone, Copy)]
    struct RankMeta {
        orig_idx: usize,
        tier: u8,
        installed: bool,
        last_played: u64,
        app_id: model::AppId,
    }

    let mut metas: Vec<RankMeta> = Vec::with_capacity(entries.len());
    for (orig_idx, entry) in entries.iter().enumerate() {
        let (app_id, title, installed, last_played) = to_candidate(entry);
        let aliases = aliases_for(app_id);
        let tier = match compiled.match_aliases(title, aliases, &mut scratch) {
            Some(MatchTier::Exact) => 0,
            Some(MatchTier::Prefix) => 1,
            Some(MatchTier::Acronym) => 2,
            Some(MatchTier::Substring) => 3,
            Some(MatchTier::Unfiltered) => TIER_FALLBACK,
            None => {
                std::iter::once(title).chain(aliases.iter().copied())
                    .filter(|name| !name.is_empty() && pinyin_query.matches(name))
                    .map(|name| if pinyin_query.terms.first().is_some_and(|t| t.matches_at_start(name)) {
                        TIER_PINYIN_PREFIX
                    } else { TIER_PINYIN_SUBSTRING })
                    .min()
                    // Admission can satisfy different terms with different titles
                    // of this same identity. That is a real match, unlike an
                    // unscored provider row, but is not a single-title prefix.
                    .or_else(|| (pinyin_query.terms.len() > 1
                        && aliases.iter().any(|&name| !name.is_empty() && name != title)
                        && pinyin_query.matches_title_or_aliases(title, aliases))
                        .then_some(TIER_PINYIN_SUBSTRING))
                    .unwrap_or(TIER_FALLBACK)
            }
        };
        metas.push(RankMeta { orig_idx, tier, installed, last_played, app_id });
    }

    metas.sort_by(|a, b| {
        a.tier.cmp(&b.tier).then_with(|| {
            if a.tier == TIER_FALLBACK {
                return a.orig_idx.cmp(&b.orig_idx);
            }
            b.installed
                .cmp(&a.installed)
                .then_with(|| b.last_played.cmp(&a.last_played))
                .then_with(|| {
                    let title_a = to_candidate(&entries[a.orig_idx]).1;
                    let title_b = to_candidate(&entries[b.orig_idx]).1;
                    cmp_normalized(title_a, title_b).then_with(|| title_a.cmp(title_b))
                })
                .then_with(|| a.app_id.cmp(&b.app_id))
                .then_with(|| a.orig_idx.cmp(&b.orig_idx))
        })
    });

    // Apply permutation in-place in O(N) swaps without cloning or moving into a second Vec<T>.
    let mut order: Vec<usize> = metas.into_iter().map(|m| m.orig_idx).collect();
    for i in 0..entries.len() {
        if order[i] == i {
            continue;
        }
        let mut cur = i;
        loop {
            let next = order[cur];
            order[cur] = cur;
            if next == i {
                break;
            }
            entries.swap(cur, next);
            cur = next;
        }
    }
}

#[inline]
fn is_han(ch: char) -> bool {
    matches!(ch, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}')
}

#[inline]
fn is_ascii_separator(b: u8) -> bool {
    const MASK: u128 = (1 << b' ')
        | (1 << b'\t')
        | (1 << b'\n')
        | (1 << 0x0b)
        | (1 << 0x0c)
        | (1 << b'\r')
        | (1 << b'-')
        | (1 << b'_')
        | (1 << b':')
        | (1 << b'.')
        | (1 << b'\'')
        | (1 << b'(')
        | (1 << b')')
        | (1 << b'[')
        | (1 << b']');
    b < 128 && (MASK & (1u128 << b)) != 0
}

#[inline]
fn for_each_folded(text: &str, mut f: impl FnMut(char) -> bool) -> bool {
    use crate::bigpicture::search_rank::KeyboardChars;

    for ch in KeyboardChars::new(text) {
        if ch.is_ascii() {
            if f(ch.to_ascii_lowercase()) {
                return true;
            }
        } else if is_han(ch) {
            if f(ch) {
                return true;
            }
        } else {
            for lower in ch.to_lowercase() {
                if f(lower) {
                    return true;
                }
            }
        }
    }
    false
}

#[inline]
fn separator(ch: char) -> bool {
    if ch.is_ascii() {
        return is_ascii_separator(ch as u8);
    }
    ch.is_whitespace()
        || matches!(ch, '–' | '—' | '·' | '・' | '‘' | '’' | '【' | '】' | '®' | '™')
}

struct Term {
    key: String,
    // Sorted byte offsets in `key` where the query had a separator (such as
    // a Pinyin apostrophe), preventing one Hanzi syllable from spanning it.
    breaks: Vec<usize>,
    skip_separators: bool,
    has_latin: bool,
    key_is_ascii: bool,
    first_ascii: u8,
    first_ascii_upper: u8,
}

impl Term {
    fn new(raw: &str) -> Self {
        let mut key = String::with_capacity(raw.len());
        let mut breaks = Vec::new();
        let mut pending_break = false;
        for_each_folded(raw, |ch| {
            if separator(ch) {
                if !key.is_empty() {
                    pending_break = true;
                }
            } else {
                if pending_break {
                    breaks.push(key.len());
                    pending_break = false;
                }
                key.push(ch);
            }
            false
        });
        // A punctuation-only query still searches for that punctuation.
        let skip_separators = !key.is_empty();
        if !skip_separators {
            for_each_folded(raw, |ch| {
                key.push(ch);
                false
            });
        } else if pending_break {
            breaks.push(key.len());
        }
        let has_latin = key.bytes().any(|b| b.is_ascii_lowercase());
        let key_is_ascii = key.is_ascii();
        let first_ascii = if key_is_ascii && !key.is_empty() { key.as_bytes()[0] } else { 0 };
        let first_ascii_upper = first_ascii.to_ascii_uppercase();
        Self { key, breaks, skip_separators, has_latin, key_is_ascii, first_ascii, first_ascii_upper }
    }

    #[inline]
    fn next_break(&self, at: usize) -> (usize, bool) {
        if self.breaks.is_empty() {
            return (self.key.len(), false);
        }
        let idx = self.breaks.partition_point(|&b| b <= at);
        match self.breaks.get(idx) {
            Some(&b) => (b, true),
            None => (self.key.len(), false),
        }
    }

    #[inline]
    fn advance_at(&self, at: usize, ch: char, readings: &[Reading], mut push: impl FnMut(usize)) -> bool {
        let rest = &self.key[at..];
        if rest.starts_with(ch) {
            let next_at = at + ch.len_utf8();
            if next_at == self.key.len() {
                return true;
            }
            push(next_at);
        }
        if readings.is_empty() {
            return false;
        }
        let (limit, has_break) = self.next_break(at);
        let seg = &self.key[at..limit];
        let seg_bytes = seg.as_bytes();
        let seg_first = seg_bytes[0];
        for (_, code) in readings {
            let code_bytes = code.as_bytes();
            if seg_first != code_bytes[0] {
                continue;
            }
            // Without a following separator, the last syllable may still be incomplete.
            if !has_break && code.starts_with(seg) {
                return true;
            }
            if at + 1 == self.key.len() {
                return true;
            }
            push(at + 1); // ASCII initial
            if matches!(code_bytes, [b'z' | b'c' | b's', b'h', ..])
                && matches!(seg_bytes, [_, b'h', ..])
            {
                if at + 2 == self.key.len() {
                    return true;
                }
                push(at + 2); // Digraph initial (zh/ch/sh)
            }
            if seg.starts_with(code.as_ref()) {
                if at + code.len() == self.key.len() {
                    return true;
                }
                push(at + code.len());
            }
        }
        false
    }

    fn matches(&self, name: &str) -> bool {
        if self.key.is_empty() {
            return true;
        }
        if name.is_empty() {
            return false;
        }
        if name.is_ascii() {
            // No title allocation or dictionary access for ASCII titles.
            if !self.key_is_ascii {
                return false;
            }
            let hay = name.as_bytes();
            let key = self.key.as_bytes();
            if hay.len() < key.len() {
                return false;
            }
            let first = self.first_ascii;
            let first_upper = self.first_ascii_upper;
            let rest = &key[1..];
            let max_start = hay.len() - key.len();
            if !self.skip_separators {
                for i in 0..=max_start {
                    let b = hay[i];
                    if (b == first || b == first_upper)
                        && hay[i + 1..i + key.len()]
                            .iter()
                            .zip(rest.iter())
                            .all(|(&h, &k)| h.to_ascii_lowercase() == k)
                    {
                        return true;
                    }
                }
                return false;
            }
            for i in 0..=max_start {
                let b = hay[i];
                if b != first && b != first_upper {
                    continue;
                }
                if rest.is_empty() {
                    return true;
                }
                let mut ki = 0;
                for &h in &hay[i + 1..] {
                    if is_ascii_separator(h) {
                        continue;
                    }
                    if h.to_ascii_lowercase() != rest[ki] {
                        break;
                    }
                    ki += 1;
                    if ki == rest.len() {
                        return true;
                    }
                }
            }
            return false;
        }

        // The literal fast path must not split a canonical keyboard pair:
        // Cafe is not a match for Cafe + acute, or カ for カ + dakuten.
        if name.contains(&self.key)
            && !name.contains(|ch| matches!(ch, '\u{0300}'..='\u{036f}' | '\u{3099}' | '\u{309a}'))
        {
            return true;
        }

        // Track matching byte offsets in the query, never combinations of
        // spellings for the title. Start a fresh match at every character.
        // Fast stack bitset path avoids per-title heap allocation and sorting
        // for all typical queries (<= 128 UTF-8 bytes).
        if self.key.len() <= 128 {
            let mut active: u128 = 0;
            return for_each_folded(name, |ch| {
                if self.skip_separators && separator(ch) {
                    return false;
                }
                let readings = if self.has_latin { spellings(ch) } else { &[] };
                let mut cur = active | 1u128;
                let mut next: u128 = 0;
                while cur != 0 {
                    let at = cur.trailing_zeros() as usize;
                    cur &= cur - 1;
                    if self.advance_at(at, ch, readings, |pos| next |= 1u128 << pos) {
                        return true;
                    }
                }
                active = next;
                false
            });
        }

        let (mut active, mut next) = (Vec::new(), Vec::new());
        for_each_folded(name, |ch| {
            if self.skip_separators && separator(ch) {
                return false;
            }
            let readings = if self.has_latin { spellings(ch) } else { &[] };
            for at in std::iter::once(0).chain(active.drain(..)) {
                if self.advance_at(at, ch, readings, |pos| next.push(pos)) {
                    return true;
                }
            }
            next.sort_unstable();
            next.dedup();
            std::mem::swap(&mut active, &mut next);
            false
        })
    }

    /// Check the first non-separator character only (Pinyin or literal prefix).
    /// Ordinary terms use a stack bitset; long multilingual terms retain the
    /// same bounded offset frontier as matches(), without restarting mid-title.
    fn matches_at_start(&self, name: &str) -> bool {
        if self.key.is_empty() || name.is_empty() {
            return false;
        }
        if self.key.len() > 128 {
            let (mut active, mut next) = (vec![0], Vec::new());
            let mut matched = false;
            for_each_folded(name, |ch| {
                if self.skip_separators && separator(ch) {
                    return false;
                }
                let readings = if self.has_latin { spellings(ch) } else { &[] };
                for at in active.drain(..) {
                    if self.advance_at(at, ch, readings, |pos| next.push(pos)) {
                        matched = true;
                        return true;
                    }
                }
                next.sort_unstable();
                next.dedup();
                std::mem::swap(&mut active, &mut next);
                active.is_empty()
            });
            return matched;
        }
        let mut active: u128 = 1u128;
        let mut matched = false;
        for_each_folded(name, |ch| {
            if self.skip_separators && separator(ch) {
                return false;
            }
            let readings = if self.has_latin { spellings(ch) } else { &[] };
            let mut cur = active;
            let mut next: u128 = 0;
            while cur != 0 {
                let at = cur.trailing_zeros() as usize;
                cur &= cur - 1;
                if self.advance_at(at, ch, readings, |pos| next |= 1u128 << pos) {
                    matched = true;
                    return true;
                }
            }
            active = next;
            // Stop scanning immediately once no prefix path remains alive.
            active == 0
        });
        matched
    }
}

type Reading = (char, Cow<'static, str>);

struct SpellingIndex {
    rows: Vec<Reading>,
    // Direct O(1) (start, len) slice table for BMP CJK Unified Ideographs U+4E00..=U+9FFF.
    bmp: Box<[(u32, u16)]>,
}

const BMP_START: u32 = 0x4E00;
const BMP_END: u32 = 0x9FFF;
const BMP_LEN: usize = (BMP_END - BMP_START + 1) as usize;

fn spellings(ch: char) -> &'static [Reading] {
    if !is_han(ch) {
        return &[];
    }
    static INDEX: OnceLock<SpellingIndex> = OnceLock::new();
    let index = INDEX.get_or_init(|| {
        let mut rows = Vec::new();
        for line in include_str!("../pinyin/lexicon.txt").lines() {
            let Some((code, words)) = line.split_once('\t') else { continue };
            if code.starts_with('~') {
                break; // The final section contains truncated IME suggestions.
            }
            for word in words.split_ascii_whitespace() {
                let mut chars = word.chars();
                let Some(c) = chars.next() else { continue };
                if chars.next().is_none() {
                    rows.push((c, Cow::Borrowed(code)));
                    if code.contains('v') {
                        rows.push((c, Cow::Owned(code.replace('v', "ü"))));
                    }
                }
            }
        }
        rows.sort_unstable_by_key(|r| r.0);
        let mut bmp = vec![(0u32, 0u16); BMP_LEN].into_boxed_slice();
        let mut i = 0;
        while i < rows.len() {
            let c = rows[i].0;
            let start = i;
            while i < rows.len() && rows[i].0 == c {
                i += 1;
            }
            let code = c as u32;
            if (BMP_START..=BMP_END).contains(&code) {
                let len = (i - start).min(u16::MAX as usize) as u16;
                bmp[(code - BMP_START) as usize] = (start as u32, len);
            }
        }
        SpellingIndex { rows, bmp }
    });
    let code = ch as u32;
    if (BMP_START..=BMP_END).contains(&code) {
        let (start, len) = index.bmp[(code - BMP_START) as usize];
        let start = start as usize;
        return &index.rows[start..start + len as usize];
    }
    let start = index.rows.partition_point(|r| r.0 < ch);
    let tail = &index.rows[start..];
    // Only a few readings per character. Avoid a second binary search.
    &tail[..tail.iter().take_while(|r| r.0 == ch).count()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wave21_grid_favorite_removal_returns_to_next_surviving_id_even_after_sort() {
        let ids = [11_u32, 22, 33, 44];
        let a = GridAnchor::at(1, ids.len(), |i| ids[i]).unwrap();
        let pick = |now: &[u32], current| a.replacement(current, now.len(), |i| now[i]);
        assert_eq!(pick(&[44, 11, 33], Some(22)), Some(33));
        assert_eq!(pick(&[44, 11], Some(22)), Some(11));
        assert_eq!(pick(&[55, 66, 77], Some(22)), Some(66));
        assert_eq!(pick(&[55], Some(22)), Some(55));
        assert_eq!(pick(&[44, 22, 11], Some(22)), None);
        assert_eq!(pick(&[44, 11, 33], Some(99)), None);
        assert_eq!(pick(&[], Some(22)), None);
        assert!(GridAnchor::<u32>::at(0, 0, |_| unreachable!()).is_none());
    }

    #[test]
    fn offline_collection_titles_use_a_named_copy_without_caching_a_removed_card() {
        let primary = [(7, "Unknown"), (8, "机身"), (9, "  ")];
        let card = [(7, "星河列车"), (8, "另一副本")];
        let both = copy_titles(primary.into_iter().chain(card));
        assert_eq!(both[&7], ["星河列车"]);
        assert_eq!(both[&8], ["机身", "另一副本"]);
        assert!(!both.contains_key(&9));
        let detached = copy_titles(primary.into_iter());
        assert!(!detached.contains_key(&7));
        assert_eq!(detached[&8], ["机身"]);
    }

    #[test]
    fn dual_disk_aliases_never_cross_game_ids_or_survive_eject() {
        let internal = [(42, "Sky Train"), (43, "Other")];
        let card = [(42, "星河列车"), (42, "Sky Train")];
        let names = copy_titles(internal.into_iter().chain(card));
        assert_eq!(names[&42], ["Sky Train", "星河列车"]);
        let query = Query::new("sky xinghe");
        let base = ["Sky Train", "Other label", ""];
        let combined = expand_titles(&base, names.get(&42).map(Vec::as_slice));
        assert_eq!(combined.len(), 4);
        assert!(query.matches_any(&combined));
        assert!(matches!(expand_titles(&base, None), Cow::Borrowed(_)));
        assert!(!query.matches_any(&expand_titles(&base, None)));
        assert!(!query.matches_any(&names[&43]));
        assert!(!query.matches_any(&copy_titles(internal.into_iter())[&42]));
    }

    #[test]
    fn terms_can_use_different_names_but_never_join_two_titles() {
        let names = ["星河列车", "Sky Train 2"];
        assert!(Query::new("TRAIN  星河　2").matches_any(&names));
        assert!(Query::new("sky lieche").matches_any(&names));
        assert!(!Query::new("列车sky").matches_any(&names));
        assert!(!Query::new("sky 3").matches_any(&names));
        assert!(!Query::new("sky").matches_any(&[]));
        let blank = Query::new(" \t　");
        assert!(blank.is_empty() && blank.matches_any(&[]) && blank.matches(""));
    }

    #[test]
    fn mixed_input_supports_literal_chars_initials_and_partial_spelling() {
        let title = "星河：音乐·Test ２";
        for key in ["星河", "xinghe", "xhyY", "he音yueTE", "xingh音乐", "yinyuetest2", "星heyi", "音Yt", "ＴｅＳＴ２"]
        {
            assert!(Query::new(key).matches(title), "{key}");
        }
        for key in ["xingyin", "河test", "yinyu3", "星河x", "xingxing"] {
            assert!(!Query::new(key).matches(title), "{key}");
        }
    }

    #[test]
    fn polyphones_and_umlaut_do_not_require_a_specific_word() {
        for key in ["chongqing", "zhongqing", "cq", "zq", "重q"] {
            assert!(Query::new(key).matches("重庆"), "{key}");
        }
        for key in ["nü", "nv", "NÜLV", "nv'lü"] {
            assert!(Query::new(key).matches("女旅"), "{key}");
        }
        assert!(!Query::new("nü").matches("NV"));
        assert!(Query::new("西’an").matches("西安"));
    }

    #[test]
    fn wave3_instant_search_accepts_composed_or_decomposed_ime_umlaut() {
        for q in ["nü", "nu\u{0308}", "ＮＵ\u{0308}"] {
            assert!(Query::new(q).matches("女旅"));
            assert!(Query::new(q).matches("aNÜ"));
            assert!(Query::new(q).matches("anu\u{0308}"));
            assert!(!Query::new(q).matches("NU"));
        }
        assert!(!Query::new("nu").matches("女"));
    }

    #[test]
    fn m29p_canonical_latin_ime_filter_exact_rank_tie_bidirectional() {
        use crate::bigpicture::search_rank::{
            CompiledQuery, MatchTier, SearchScratch, cmp_normalized, ranked_admitted_indices,
        };
        for (composed, decomposed, plain) in [
            ("Café", "CAFE\u{301}", "Cafe"),
            ("español", "espan\u{303}ol", "espanol"),
            ("NÜ", "ＮＵ\u{308}", "NU"),
            ("Trậc", "TRA\u{302}\u{323}C", "Trac"),
            ("Trậc", "trâ\u{323}c", "Trac"),
            ("ǘ", "u\u{308}\u{301}", "u"),
        ] {
            for (key, title) in [(composed, decomposed), (decomposed, composed)] {
                let q = Query::new(key);
                assert!(q.matches(title), "{key:?} against {title:?}");
                assert!(q.matches_title_or_aliases("Display title", &[title]));
                assert!(!q.matches(plain));
                assert!(!Query::new(plain).matches(title), "plain {plain:?} against {title:?}");
                assert_eq!(cmp_normalized(key, title), Ordering::Equal);
                assert_ne!(cmp_normalized(key, plain), Ordering::Equal);
                assert_eq!(CompiledQuery::new(key).match_aliases(
                    "Different title", &[title], &mut SearchScratch::default()), Some(MatchTier::Exact));

                // Actual already-admitted rank path used by All/Friends and
                // the same Query used by Library/Tools, preserving raw titles.
                let prefix = format!("{title} Extra");
                let rows = [(prefix.as_str(), vec![], false), ("Display", vec![title], false)];
                assert_eq!(ranked_admitted_indices(key, &rows), [1, 0]);
            }
        }
        assert!(Query::new("\u{301}").matches("Caf \u{301}"));
        assert!(!Query::new("\u{301}").matches("Cafe\u{301}"));
        assert!(!Query::new("Café").matches("Cafe \u{301}"));
        assert_ne!(cmp_normalized("u\u{301}\u{308}", "u\u{308}\u{301}"), Ordering::Equal);
        for q in ["nü", "nu\u{308}", "ＮＵ\u{308}"] {
            assert!(Query::new(q).matches("女旅"));
        }
    }

    #[test]
    fn w52_kana_marks_filter_composed_and_decomposed_titles_bidirectionally() {
        for (composed, decomposed, plain) in [
            ("ガ", "カ\u{3099}", "カ"),
            ("ば", "は\u{3099}", "は"),
            ("ぱ", "は\u{309a}", "は"),
            ("プ", "フ\u{309a}", "フ"),
            ("ゔ", "う\u{3099}", "う"),
            ("ヴ", "ウ\u{3099}", "ウ"),
            ("ヷ", "ワ\u{3099}", "ワ"),
            ("ヾ", "ヽ\u{3099}", "ヽ"),
        ] {
            for (key, name) in [(composed, decomposed), (decomposed, composed)] {
                let query = Query::new(key);
                let wrapped = format!("前{name}後");
                assert!(query.matches(name), "{key:?} against {name:?}");
                assert!(query.matches(&wrapped));
                assert!(query.matches_title_or_aliases("Other title", &[name]));
                assert!(Term::new(key).matches_at_start(&format!("{name}後")));
                assert!(!Term::new(key).matches_at_start(&wrapped));
                assert!(!query.matches(plain));
                assert!(!Query::new(plain).matches(&wrapped));
            }
        }

        // 43 kana = 129 bytes after composing; exercise the long frontier.
        let query = "ガ".repeat(43);
        let name = "カ\u{3099}".repeat(43);
        let term = Term::new(&query);
        assert!(term.matches(&name));
        assert!(term.matches_at_start(&name));
        assert!(!term.matches(&"カ\u{3099}".repeat(42)));
    }

    #[test]
    fn w52_kana_marks_leave_orphans_and_noncombinations_literal() {
        assert!(!Query::new("\u{3099}").matches("カ\u{3099}"));
        assert!(!Query::new("\u{309a}").matches("は\u{309a}"));
        assert!(Query::new("\u{3099}").matches("カ \u{3099}"));
        assert!(Query::new("\u{309a}").matches("カ\u{309a}"));
        for name in ["カ \u{3099}", "カ・\u{3099}", "カ\u{309a}", "カ\u{309b}", "か\u{3099}", "ｶﾞ"] {
            assert!(!Query::new("ガ").matches(name), "{name:?}");
        }
        assert!(!Query::new("ば").matches("は\u{309a}"));
        assert!(!Query::new("ぱ").matches("は\u{3099}"));
    }

    #[test]
    fn punctuation_width_and_unicode_are_handled_on_both_paths() {
        for title in ["Moon-Base: 2", "Ｍｏｏｎ—ＢＡＳＥ：２"] {
            assert!(Query::new("MOON_base2").matches(title));
            assert!(Query::new("２ Base").matches(title));
            assert!(!Query::new("moon3").matches(title));
        }
        assert!(Query::new("-").matches("A-B"));
        assert!(!Query::new("-").matches("AB"));
        assert!(!Query::new("C++").matches("CC"));
        assert!(Query::new("ÉTÉ").matches("été"));
        assert!(Query::new("мир").matches("МИР"));
        assert!(Query::new("🪐星").matches("a🪐星"));
        assert!(!Query::new("星").matches(""));
    }

    #[test]
    fn repeated_polyphones_do_not_expand_all_pronunciation_combinations() {
        let title = "重".repeat(96);
        assert!(Query::new(&"chongzhong".repeat(48)).matches(&title));
        assert!(!Query::new(&"z".repeat(97)).matches(&title));
    }

    #[test]
    fn repeated_polyphones_with_digraphs_and_breaks_stay_bounded() {
        let title = "重".repeat(96);
        assert!(Query::new(&"chzh".repeat(48)).matches(&title));
        assert!(!Query::new(&"chzh".repeat(49)).matches(&title));
        assert!(Query::new(&"zh'".repeat(96)).matches(&title));
        assert!(!Query::new(&"zh'".repeat(97)).matches(&title));
    }

    #[test]
    fn digraph_pinyin_initials_match_abbreviations_and_mixed_queries() {
        for key in ["chq", "zhq", "chqing", "zhqing", "ＣＨＱ", "ZHq", "ch'q", "zh'q"] {
            assert!(Query::new(key).matches("重庆"), "{key}");
        }
        for key in ["shq", "zhch", "chz", "chongz"] {
            assert!(!Query::new(key).matches("重庆"), "{key}");
        }

        for key in ["lch", "lch2", "liech2", "ch2"] {
            assert!(Query::new(key).matches("列车2"), "{key}");
        }
        for key in ["lch3", "lzh2", "lsh2", "zh2"] {
            assert!(!Query::new(key).matches("列车2"), "{key}");
        }
        assert!(Query::new("xhliech2").matches("星河列车2"));
        assert!(Query::new("xhlch2").matches("星河列车2"));
        assert!(Query::new("chTest").matches("车：Test"));
        assert!(Query::new("chq").matches("车庆"));
        assert!(!Query::new("zhq").matches("车庆"));
        assert!(!Query::new("chq").matches("西庆"));

        for key in ["shh", "shhe", "sh'h", "sh河", "s'h", "sh'", "shan'"] {
            assert!(Query::new(key).matches("山河"), "{key}");
        }
        for key in ["chh", "zhh", "shx"] {
            assert!(!Query::new(key).matches("山河"), "{key}");
        }
        for key in ["chzh", "zhch", "chch", "zhzh", "chongzh", "zhongch"] {
            assert!(Query::new(key).matches("重重"), "{key}");
        }
        assert!(!Query::new("chzhch").matches("重重"));
        assert!(Query::new("chzhch").matches("重重重"));

        // Non-digraph z/c/s readings must not match zh/ch/sh digraphs.
        for key in ["sh", "s'h", "san'he", "sanh", "san'"] {
            assert!(Query::new(key).matches("三河"), "{key}");
        }
        for key in ["shh", "shhe", "sh'h", "sh河"] {
            assert!(!Query::new(key).matches("三河"), "{key}");
        }
        for key in ["sh'", "sa'", "s'an", "sa'n"] {
            assert!(!Query::new(key).matches("三"), "{key}");
        }
        for key in ["cq", "c'q", "ciq", "ci'q", "ci'"] {
            assert!(Query::new(key).matches("次庆"), "{key}");
        }
        for key in ["chq", "ch'q", "chqing"] {
            assert!(!Query::new(key).matches("次庆"), "{key}");
        }
        assert!(!Query::new("ch'").matches("次"));
        for key in ["zq", "z'q", "ziq", "zi'q", "zi'"] {
            assert!(Query::new(key).matches("自庆"), "{key}");
        }
        for key in ["zhq", "zh'q", "zhqing"] {
            assert!(!Query::new(key).matches("自庆"), "{key}");
        }
        assert!(!Query::new("zh'").matches("自"));
    }

    #[test]
    fn query_separators_enforce_pinyin_syllable_boundaries_without_breaking_latin() {
        for key in ["xi'an", "xi’an", "xi‘an", "xi＇an", "西‘an", "xi-an", "x'a", "xi'a", "xi'", "x'a'", "xi'a'", "xi'an'"] {
            assert!(Query::new(key).matches("西安"), "{key}");
        }
        assert!(!Query::new("xi'an").matches("西"));
        assert!(!Query::new("xi'an").matches("星安"));
        assert!(Query::new("xian").matches("先"));
        assert!(!Query::new("xi'an").matches("先"));
        assert!(!Query::new("xi‘an").matches("先"));
        for key in ["a'", "an'"] {
            assert!(Query::new(key).matches("安"), "{key}");
        }
        assert!(!Query::new("a'n").matches("安"));

        for key in ["nv'lü", "nü'lü", "nü'lv", "nü'", "nv'", "--nü''lü--"] {
            assert!(Query::new(key).matches("女旅"), "{key}");
        }
        assert!(!Query::new("--nü''lü--").matches("女"));
        assert!(Query::new("--nü''lü--").matches("NÜ-LÜ"));
        assert!(!Query::new("n'v").matches("女"));
        assert!(!Query::new("n'ü").matches("女"));

        for key in ["xing'he", "xing'h", "x'he", "xing'河", "xing'", "'he", "xing''he", "xing：he"] {
            assert!(Query::new(key).matches("星河"), "{key}");
        }
        for key in ["xi'ng", "x'ing", "xi'n", "xi'"] {
            assert!(!Query::new(key).matches("星"), "{key}");
        }

        assert!(!Query::new("yu'e").matches("乐"));
        assert!(!Query::new("li'e").matches("列"));
        for key in ["ch'ong", "cho'ng", "zh'ong", "c'h", "z'h", "ch'o"] {
            assert!(!Query::new(key).matches("重"), "{key}");
        }
        for key in ["c'he", "ch'e", "c'h"] {
            assert!(!Query::new(key).matches("车"), "{key}");
        }
        for key in ["c'h", "c'he", "ch'h", "ch河"] {
            assert!(Query::new(key).matches("车河"), "{key}");
        }
        assert!(!Query::new("ch'e").matches("车河"));

        assert!(Query::new("sha").matches("山"));
        for key in ["sha'", "s'h", "sh'an", "sha'n"] {
            assert!(!Query::new(key).matches("山"), "{key}");
        }
        assert!(!Query::new("星heyi-").matches("星河：音乐"));
        assert!(Query::new("星heyin-").matches("星河：音乐"));

        // Punctuation-only query and Latin / mixed-script separator tolerance stay intact.
        assert!(Query::new("‘").matches("星‘河"));
        assert!(!Query::new("‘").matches("星河"));
        assert!(!Query::new("‘").matches("Moon-Base"));
        assert!(Query::new("星河").matches("星‘河"));
        assert!(Query::new("xinghe").matches("星‘河"));
        assert!(Query::new("Moon‘Base").matches("Moon-Base"));
        assert!(Query::new("xi‘an").matches("XIAN"));
        assert!(Query::new("Moon-Base").matches("MoonBase"));
        assert!(Query::new("Moon-Base").matches("ＭｏｏｎＢＡＳＥ"));
        assert!(Query::new("Moon-Base").matches("星河：MoonBase"));
        assert!(Query::new("Te-st").matches("星河：Test"));
        assert!(Query::new("xinghe-ÉTÉ").matches("星河：été"));
        assert!(Query::new("É'TÉ").matches("星河：été"));
        assert!(!Query::new("xi-ÉTÉ").matches("星：été"));
        assert!(Query::new("星-河").matches("星河"));
        assert!(Query::new("Moon-").matches("Moon-Base: 2"));
        assert!(Query::new("Moon-").matches("Ｍｏｏｎ—ＢＡＳＥ：２"));
        assert!(Query::new("xi'an").matches("星河：xian"));
    }

    #[test]
    fn ascii_separator_mask_matches_char_separator_for_all_ascii_bytes() {
        for b in 0u8..128 {
            let ch = char::from(b);
            let expected = ch.is_whitespace()
                || matches!(ch, '-' | '_' | ':' | '.' | '\'' | '(' | ')' | '[' | ']');
            assert_eq!(is_ascii_separator(b), expected, "byte {b:#04x} ({ch:?})");
            assert_eq!(separator(ch), expected, "char {b:#04x} ({ch:?})");
        }
    }

    #[test]
    fn fast_case_insensitive_ascii_and_cjk_matching_handles_trademarks_and_duplicates() {
        let query = Query::new("elden ring");
        assert!(query.matches("ELDEN RING"));
        assert!(query.matches("ELDEN RING™"));
        assert!(query.matches("Elden-Ring: Shadow of the Erdtree"));
        assert!(!query.matches("Elden"));
        assert!(query.matches_any(&["", "ELDEN RING™", "ELDEN RING™"]));
        assert!(!query.matches_any(&["", "", "DOOM® Eternal"]));

        // Single-char ASCII and punctuation-only queries on the fast path.
        assert!(Query::new("e").matches("ELDEN"));
        assert!(!Query::new("z").matches("ELDEN"));
        assert!(Query::new(":").matches("Half-Life: Alyx"));
        assert!(!Query::new(":").matches("Half-Life Alyx"));

        // CJK + Pinyin BMP direct-table lookup and bitset boundary (128 vs 129 bytes).
        assert!(Query::new("xh").matches("星河列车"));
        assert!(Query::new("xinghe 2").matches("星河列车：2"));
        let exact_128 = "a".repeat(128);
        assert!(Query::new(&exact_128).matches(&format!("星{}", exact_128.to_uppercase())));
        let over_128 = "a".repeat(129);
        assert!(Query::new(&over_128).matches(&format!("星{}", over_128.to_uppercase())));
        assert!(!Query::new(&over_128).matches(&format!("星{}", "A".repeat(128))));
    }

    #[test]
    fn wave32_alias_tier_preserves_display_title_and_grid_identity() {
        let mut rows = vec![(1, "XH Explorer"), (2, "Second"), (3, "Third"), (4, "Fourth")];
        let anchor = GridAnchor::at(1, rows.len(), |i| rows[i].0).unwrap();
        rank_filtered_entries_with_aliases("xh", &mut rows, |r| (r.0, r.1, false, 0),
            |id| match id { 2 => &["one alias", "XH"], 3 => &["\u{661f}\u{6cb3}"],
                4 => &["\u{8fdc}\u{661f}\u{6cb3}"], _ => &[] });
        assert_eq!(rows, [(2, "Second"), (1, "XH Explorer"), (3, "Third"), (4, "Fourth")]);
        assert_eq!(anchor.replacement(Some(2), rows.len(), |i| rows[i].0), None);
    }

    #[test]
    fn w52_kana_alias_preserves_exact_rank_and_original_library_rows() {
        let aliases_for = |id| -> &'static [&'static str] {
            if id == 1 { &["ガ"] } else { &[] }
        };
        let raw = "カ\u{3099}";
        let query = Query::new(raw);
        let mut rows = vec![
            (3, "前カ\u{3099}後", true, 300),
            (4, "カ未修飾", true, 400),
            (2, "ガ後", true, 200),
            (1, "Other title", false, 0),
        ];
        rows.retain(|r| query.matches_title_or_aliases(r.1, aliases_for(r.0)));
        rank_filtered_entries_with_aliases(raw, &mut rows, |r| *r, aliases_for);
        assert_eq!(rows, [
            (1, "Other title", false, 0),
            (2, "ガ後", true, 200),
            (3, "前カ\u{3099}後", true, 300),
        ]);
    }

    #[test]
    fn rank_filtered_entries_orders_exact_and_prefix_above_substring() {
        let mut entries = vec![
            (1u32, "Super Hades Quest", true, 500u64),
            (2u32, "Hades II", true, 400u64),
            (3u32, "Hades", true, 300u64),
            (4u32, "星河列车", false, 200u64),
        ];
        rank_filtered_entries("hades", &mut entries, |e| (e.0, e.1, e.2, e.3));
        let ids: Vec<u32> = entries.iter().map(|e| e.0).collect();
        assert_eq!(ids, vec![3, 2, 1, 4]);
    }

    #[test]
    fn w36_long_multilingual_pinyin_prefix_keeps_priority_over_mid_title() {
        let raw = format!("{}ÉЖ", "zhong".repeat(26));
        let title = format!("{}éж", "中".repeat(26));
        let mid = format!("前{title}");
        let term = Term::new(&raw);
        assert!(term.key.len() > 128);
        assert!(term.matches(&title) && term.matches(&mid));
        assert!(term.matches_at_start(&title));
        assert!(!term.matches_at_start(&mid));

        let mut rows = vec![(1, mid.as_str(), true, 1000), (2, title.as_str(), false, 0)];
        rank_filtered_entries(&raw, &mut rows, |r| (r.0, r.1, r.2, r.3));
        assert_eq!(rows.iter().map(|row| row.0).collect::<Vec<_>>(), [2, 1]);
    }

    #[test]
    fn rank_filtered_entries_boosts_pinyin_prefix_above_pinyin_substring_and_preserves_all_items() {
        let mut entries = vec![
            (1u32, "宇宙星河", true, 900u64),
            (2u32, "星河列车", true, 100u64),
            (3u32, "XH Arena", false, 50u64),
            (4u32, "Unrelated Alias Target", true, 999u64),
        ];
        rank_filtered_entries("xh", &mut entries, |e| (e.0, e.1, e.2, e.3));
        let ids: Vec<u32> = entries.iter().map(|e| e.0).collect();
        // Literal prefix ("XH Arena") > Pinyin prefix ("星河列车") > Pinyin substring ("宇宙星河") > fallback.
        assert_eq!(ids, vec![3, 2, 1, 4]);

        // Full Pinyin spelling prefix vs mid-title match.
        let mut cjk = vec![
            (10u32, "重返黑神话", true, 500u64),
            (11u32, "黑神话：悟空", false, 100u64),
        ];
        rank_filtered_entries("heishenhua", &mut cjk, |e| (e.0, e.1, e.2, e.3));
        assert_eq!(cjk.iter().map(|e| e.0).collect::<Vec<_>>(), vec![11, 10]);

        // In-place cycle permutation must preserve every element across 13,569+ items.
        let count = 13_569usize;
        let mut large: Vec<(u32, String, bool, u64)> = (0..count)
            .map(|i| {
                let title = match i {
                    7000 => String::from("Portal"),
                    4000 => String::from("Portal 2"),
                    9000 => String::from("Super Portal Runner"),
                    _ => format!("Title {i:05}"),
                };
                ((i + 1) as u32, title, i % 5 == 0, i as u64)
            })
            .collect();
        rank_filtered_entries("portal", &mut large, |e| (e.0, e.1.as_str(), e.2, e.3));
        assert_eq!(large.len(), count);
        assert_eq!(large[0].0, 7001); // Exact
        assert_eq!(large[1].0, 4001); // Prefix
        assert_eq!(large[2].0, 9001); // Substring
    }

    #[test]
    fn w19_ready_independent_of_installed_scope() {
        let mut f=LibraryFilterState::default();
        f.ready_only=true;
        assert!(!f.allows_ready(false)); assert!(f.allows_ready(true));
        assert_eq!(f.active_filter_count(),1);
        f.install_scope=LibraryInstallScope::InstalledLocal;
        assert_eq!(f.active_filter_count(),2);
        assert!(!f.allows_ready(false));
        f.clear_filters();
        assert!(f.allows_ready(false));assert_eq!(f.active_filter_count(),0);
    }

    #[test]
    fn library_filter_state_multi_facet_matching_and_clear_filters() {
        let mut filter = LibraryFilterState::default();
        assert_eq!(filter.active_filter_count(), 0);

        let verified_local = LibraryFacetEntry {
            deck_compat: Some(3),
            steamos_compat: None,
            controller_full: true,
            installed_local: true,
            installed_remote: false,
            genres_and_tags: &["Action", "Roguelike"],
        };
        let playable_remote = LibraryFacetEntry {
            deck_compat: Some(2),
            steamos_compat: None,
            controller_full: true,
            installed_local: false,
            installed_remote: true,
            genres_and_tags: &["RPG", "角色扮演"],
        };
        let unsupported_uninstalled = LibraryFacetEntry {
            deck_compat: Some(1),
            steamos_compat: None,
            controller_full: false,
            installed_local: false,
            installed_remote: false,
            genres_and_tags: &["Strategy"],
        };

        // Empty filter matches everything.
        assert!(filter.matches(&verified_local));
        assert!(filter.matches(&playable_remote));
        assert!(filter.matches(&unsupported_uninstalled));

        // Deck Verified only.
        filter.deck_verified_only = true;
        assert_eq!(filter.active_filter_count(), 1);
        assert!(filter.matches(&verified_local));
        assert!(!filter.matches(&playable_remote));
        assert!(!filter.matches(&unsupported_uninstalled));

        // Playable or Verified + Controller Full + Remote scope + Unicode genre tag.
        filter.deck_verified_only = false;
        filter.deck_playable_or_verified = true;
        filter.controller_full = true;
        filter.install_scope = LibraryInstallScope::InstalledRemote;
        filter.genre_tags = " 角色扮演 ".into();
        filter.sort_mode = LibrarySortMode::ReviewScore;
        assert_eq!(filter.active_filter_count(), 4);
        assert!(!filter.matches(&verified_local));
        assert!(filter.matches(&playable_remote));
        assert!(!filter.matches(&unsupported_uninstalled));

        // NotInstalled scope.
        filter.clear_filters();
        assert_eq!(filter.active_filter_count(), 0);
        // clear_filters preserves sort_mode.
        assert_eq!(filter.sort_mode, LibrarySortMode::ReviewScore);

        filter.install_scope = LibraryInstallScope::NotInstalled;
        assert_eq!(filter.active_filter_count(), 1);
        assert!(!filter.matches(&verified_local));
        assert!(!filter.matches(&playable_remote));
        assert!(filter.matches(&unsupported_uninstalled));

        // Blank genre_tags does not count as active or filter out entries.
        filter.install_scope = LibraryInstallScope::All;
        filter.genre_tags = "   ".into();
        assert_eq!(filter.active_filter_count(), 0);
        assert!(filter.matches(&verified_local));

        // Case-insensitive ASCII genre_tags match.
        filter.genre_tags = "roguelike".into();
        assert_eq!(filter.active_filter_count(), 1);
        assert!(filter.matches(&verified_local));
        assert!(!filter.matches(&playable_remote));
    }

    #[test]
    fn library_sort_mode_and_install_scope_cycle_and_order_deterministically() {
        let mut scope = LibraryInstallScope::All;
        for expected in [
            LibraryInstallScope::InstalledLocal,
            LibraryInstallScope::InstalledRemote,
            LibraryInstallScope::NotInstalled,
            LibraryInstallScope::All,
        ] {
            scope = scope.next();
            assert_eq!(scope, expected);
            assert!(!scope.localized_label().is_empty());
        }

        let mut mode = LibrarySortMode::Title;
        for expected in [
            LibrarySortMode::Recent,
            LibrarySortMode::Playtime,
            LibrarySortMode::Size,
            LibrarySortMode::ReleaseDate,
            LibrarySortMode::ReviewScore, LibrarySortMode::FriendsPlaying, LibrarySortMode::AchievementCompletion, LibrarySortMode::AddedDate, LibrarySortMode::Metacritic,
            LibrarySortMode::Title,
        ] {
            mode = mode.next();
            assert_eq!(mode, expected);
            assert!(!mode.localized_label().is_empty());
        }

        let a = LibrarySortKey {
            app_id: 10,
            title: "Alpha",
            last_played: 100,
            playtime_mins: 50,
            size: LibrarySizeFact::Known(5_000),
            release_date: 1_700_000_000,
            review_score: Some(88),
            ..Default::default()
        };
        let b = LibrarySortKey {
            app_id: 20,
            title: "Beta",
            last_played: 200,
            playtime_mins: 120,
            size: LibrarySizeFact::Known(2_000),
            release_date: 1_750_000_000,
            review_score: Some(95),
            ..Default::default()
        };
        let unrated = LibrarySortKey {
            app_id: 30,
            title: "Gamma",
            last_played: 0,
            playtime_mins: 0,
            size: LibrarySizeFact::Known(1_000),
            release_date: 1_600_000_000,
            review_score: None,
            ..Default::default()
        };

        assert_eq!(LibrarySortMode::Title.cmp_entries(&a, &b), Ordering::Less);
        assert_eq!(LibrarySortMode::Recent.cmp_entries(&b, &a), Ordering::Less);
        assert_eq!(LibrarySortMode::Playtime.cmp_entries(&b, &a), Ordering::Less);
        assert_eq!(LibrarySortMode::Size.cmp_entries(&a, &b), Ordering::Less);
        assert_eq!(LibrarySortMode::ReleaseDate.cmp_entries(&b, &a), Ordering::Less);
        assert_eq!(LibrarySortMode::ReviewScore.cmp_entries(&b, &a), Ordering::Less);
        assert_eq!(LibrarySortMode::ReviewScore.cmp_entries(&a, &unrated), Ordering::Less);
    }
}

#[cfg(test)]
mod w50_sort_as_checks {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn w50_sort_name_is_title_only_borrowed_and_stable() {
        let a = LibrarySortKey { app_id: 9, title: "Alpha", last_played: 5, ..Default::default() };
        let b = LibrarySortKey { app_id: 2, title: "Zulu", last_played: 5, ..Default::default() };
        let names = BTreeMap::from([(9, "Zed".into()), (2, "Aardvark".into())]);
        assert_eq!(LibrarySortMode::Title.cmp_entries_with_sort_names(&a, &b, Some(&names)), Ordering::Greater);
        let equal = BTreeMap::from([(9, "Same".into()), (2, "Same".into())]);
        assert_eq!(LibrarySortMode::Title.cmp_entries_with_sort_names(&a, &b, Some(&equal)), Ordering::Greater);
        for mode in LibrarySortMode::ALL.into_iter().filter(|mode| *mode != LibrarySortMode::Title) {
            assert_eq!(mode.cmp_entries_with_sort_names(&a, &b, Some(&names)), mode.cmp_entries(&a, &b));
        }
        let cleared = BTreeMap::from([(9, " ".into())]);
        assert_eq!(LibrarySortMode::Title.cmp_entries_with_sort_names(&a, &b, Some(&cleared)), Ordering::Less);
        assert_eq!(LibrarySortMode::Title.cmp_entries_with_sort_names(&a, &b, None), Ordering::Less);
        assert_eq!((a.title, b.title), ("Alpha", "Zulu"));
    }

    #[test]
    fn w50_sort_names_never_take_over_implicit_relevance_or_recent() {
        use LibrarySortMode::*;
        assert!(Title.uses_sort_names(None, ""));
        assert!(Title.uses_sort_names(None, "  "));
        assert!(!Title.uses_sort_names(None, "query"));
        assert!(Recent.uses_sort_names(Some(Title), "query"));
        assert!(!Title.uses_sort_names(Some(Recent), "query"));
        assert!(!Recent.uses_sort_names(None, ""));
    }
}

#[cfg(test)]
mod w177_sort_checks {
    use super::*;
    #[test]
    fn w177_extended_order_unknown_last_and_default_recent() {
        assert_eq!(LibrarySortMode::default(), LibrarySortMode::Recent);
        let known = LibrarySortKey { title:"Z", friends:Some(1), achievements:Some((2,3)), acquired:Some(5), metacritic:Some(60), ..Default::default() };
        let missing = LibrarySortKey { title:"A", ..Default::default() };
        for mode in [LibrarySortMode::FriendsPlaying,LibrarySortMode::AchievementCompletion,LibrarySortMode::AddedDate,LibrarySortMode::Metacritic] {
            assert_eq!(mode.cmp_entries(&known,&missing), Ordering::Less);
        }
        let half = LibrarySortKey { title:"A", achievements:Some((10,20)), ..Default::default() };
        assert_eq!(LibrarySortMode::AchievementCompletion.cmp_entries(&known,&half),Ordering::Less);
    }
}

#[cfg(test)]
mod w27b_filter {
    use super::*;
    #[test]
    fn bilingual_tag_normalization_and_reordered_focus_agree() {
        let filter = LibraryFilterState { genre_tags: "ＲＰＧ 动作".into(), ..Default::default() };
        assert!(filter.matches(&LibraryFacetEntry { genres_and_tags: &["rpg  动作"], ..Default::default() }));
        assert!(Query::new("dragon's half-life").matches("Dragon’s Half‑Life"));
        let old = [1, 2, 3, 4];
        let new = [4, 3, 1];
        let anchor = GridAnchor::at(1, old.len(), |i| old[i]).unwrap();
        assert_eq!(anchor.replacement(Some(2), new.len(), |i| new[i]), Some(3));
        assert_eq!(anchor.replacement(None, new.len(), |i| new[i]), None);
    }
}

#[cfg(test)]
#[test]
fn w52_library_size_and_past_facts_do_not_fabricate_zero_or_future() {
    use LibrarySizeFact::*;
    let key = |app_id, size| LibrarySortKey { app_id, title: "Same", size,
        ..Default::default() };
    let mut keys = [
        key(5, NotInstalled),
        key(4, LibrarySizeFact::from_observation(true, Some(0))),
        key(3, Known(7)),
        key(2, Known(u64::MAX)),
        key(1, LibrarySizeFact::from_observation(true, None)),
    ];
    keys.sort_by(|a,b| LibrarySortMode::Size.cmp_entries(a,b));
    assert_eq!(keys.map(|k| k.app_id), [2,3,1,4,5]);
    assert_eq!(LibrarySizeFact::from_observation(false, Some(99)), NotInstalled);
    assert_eq!(validated_past_timestamp(Some(0), Some(100)), None);
    assert_eq!(validated_past_timestamp(Some(101), Some(100)), None);
    assert_eq!(validated_past_timestamp(Some(100), Some(100)), Some(100));
    assert_eq!(validated_past_timestamp(Some(2), None), None);
    let gate = SortClockWindow::new(Some(100), [0, 99, 101, u64::MAX].into_iter());
    assert!(gate.matches(Some(100)));
    assert!(!gate.matches(Some(101)));
    assert!(!gate.matches(Some(99)));
    assert!(!gate.matches(None));
    assert!(SortClockWindow::new(None, [101].into_iter()).matches(None));
    assert!(!SortClockWindow::new(None, [101].into_iter()).matches(Some(100)));
}
