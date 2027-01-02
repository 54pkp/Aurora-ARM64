//! Additional library facets. No fetch, file write, or fabricated default for missing catalog data.

/// A library facet's affirmative evidence is defeated by an explicit denial
/// of the same canonical library identity, even when Steam's raw tokens
/// differ. Keep the original positive spelling for the established drawer's
/// canonical grouping and captions. Missing denial fields in old cache rows
/// are empty, not inferred refusals; unrelated script/region keys stay distinct.
fn confirmed_library_languages<'a>(
    positive: &'a [String], denied: &'a [String],
) -> impl Iterator<Item = &'a str> + 'a {
    positive.iter().map(String::as_str).filter(move |raw| {
        !raw.trim().is_empty() && !denied.iter().any(|no| i18n::library_languages_match(raw, no))
    })
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Extra {
    pub categories: Vec<u32>,
    pub language: Option<String>,
    pub played: Option<bool>,
}

impl Extra {
    pub(crate) fn confirmed_library_languages<'a>(
        positive: &'a [String], denied: &'a [String],
    ) -> impl Iterator<Item = &'a str> + 'a {
        confirmed_library_languages(positive, denied)
    }

    /// Restore an exact old identity, or the closest surviving identity from the
    /// old presentation (following neighbor first on a tie). A new row occupying
    /// the same ordinal is never a substitute, and a recovery is focus-only.
    pub(crate) fn retained_neighbor<T: Copy + Eq + std::hash::Hash>(
        previous: &[T], wanted: T, current: impl IntoIterator<Item = T>,
    ) -> Option<T> {
        let mut live = std::collections::HashSet::new();
        let mut ambiguous = std::collections::HashSet::new();
        for id in current {
            if !live.insert(id) { ambiguous.insert(id); }
        }
        let present = |id: &T| live.contains(id) && !ambiguous.contains(id);
        let index = previous.iter().position(|&id| id == wanted);
        let mut seen = std::collections::HashSet::new();
        let mut previous_ambiguous = std::collections::HashSet::new();
        for &id in previous {
            if !seen.insert(id) { previous_ambiguous.insert(id); }
        }
        if previous_ambiguous.contains(&wanted) { return None; }
        if present(&wanted) { return Some(wanted); }
        let index = index?;
        for distance in 1..previous.len() {
            for candidate in [previous.get(index + distance),
                index.checked_sub(distance).and_then(|i| previous.get(i))].into_iter().flatten() {
                if present(candidate) && !previous_ambiguous.contains(candidate) {
                    return Some(*candidate);
                }
            }
        }
        None
    }

    pub fn count(&self) -> usize {
        // The host draft compares a set; duplicated receipts must not add
        // extra invisible checkboxes to the committed filter count.
        self.categories.iter().copied().collect::<std::collections::BTreeSet<_>>().len()
            + usize::from(self.language.as_deref().is_some_and(|v| !v.trim().is_empty()))
            + usize::from(self.played.is_some())
    }
    pub fn toggle_category(&mut self, id: u32) {
        if self.categories.contains(&id) {
            self.categories.retain(|&n| n != id);
        } else {
            self.categories.push(id);
        }
    }
    pub fn catalog_matches(&self, categories: &[u32], languages: &[String]) -> bool {
        self.catalog_matches_declared(categories, languages, &[])
    }

    pub(crate) fn catalog_matches_declared(
        &self, categories: &[u32], positive: &[String], denied: &[String],
    ) -> bool {
        self.categories.iter().all(|n| categories.contains(n))
            && self
                .language
                .as_deref()
                .map(str::trim).filter(|wanted| !wanted.is_empty())
                .is_none_or(|wanted| confirmed_library_languages(positive, denied)
                    .any(|v| i18n::library_languages_match(v, wanted)))
    }
    pub fn history_matches(&self, minutes: Option<u64>, last: Option<u64>, never: bool) -> bool {
        match self.played {
            None => true,
            Some(true) => minutes.is_some_and(|m| m > 0) || last.is_some_and(|t| t > 0),
            Some(false) => never,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w52_retained_neighbor_large_reordered_empty_and_ambiguous_sets() {
        let prior: Vec<_> = (1..=1000).collect();
        let pick = |live: &[i32]| Extra::retained_neighbor(&prior, 500, live.iter().copied());
        assert_eq!(pick(&[1001, 503, 499]), Some(499));
        assert_eq!(pick(&[501, 1001, 499]), Some(501));
        assert_eq!(pick(&[501, 500, 499]), Some(500));
        assert_eq!(pick(&[500, 501, 500, 499]), Some(501));
        assert_eq!(pick(&[501, 501, 499]), Some(499));
        assert_eq!(pick(&[]), None);
        assert_eq!(pick(&[1001, 1002]), None);
        assert_eq!(Extra::retained_neighbor(&[1, 2, 2, 3], 2, [1, 3]), None);
        assert_eq!(Extra::retained_neighbor(&[1, 2, 2, 3], 2, [1, 2, 3]), None);
        assert_eq!(Extra::retained_neighbor(&[1, 2, 3, 3, 4], 2, [1, 3, 4]), Some(1));
        assert_eq!(Extra::retained_neighbor(&[1, 2, 3], 99, [99]), Some(99));
    }

    #[test]
    fn w196_gap16_category_language_use_catalog_and_compose() {
        let mut f = Extra::default();
        assert!(f.catalog_matches(&[], &[]));
        f.toggle_category(2);
        f.toggle_category(29);
        assert!(f.catalog_matches(&[2, 29], &[]));
        assert!(!f.catalog_matches(&[29], &[]));
        f.language = Some("schinese".into());
        assert!(!f.catalog_matches(&[2, 29], &[]));
        assert!(f.catalog_matches(&[2, 29], &["SCHINESE".into()]));
        f.toggle_category(2);
        assert_eq!(f.count(), 2);
        assert!(!f.catalog_matches(&[], &["schinese".into()]));
    }
    #[test]
    fn w47_extra_count_and_match_share_canonical_categories_and_language() {
        let mut f = Extra { categories: vec![2, 29, 2], language: Some("  ".into()), played: None };
        assert_eq!(f.count(), 2);
        assert!(f.catalog_matches(&[29, 2], &[]));
        assert!(!f.catalog_matches(&[2], &[]));
        f.toggle_category(2);
        assert_eq!(f.categories, vec![29]);
        assert_eq!(f.count(), 1);
        f.language = Some("  schinese ".into());
        assert_eq!(f.count(), 2);
        assert!(f.catalog_matches(&[29], &["SCHINESE ".into()]));
        assert!(!f.catalog_matches(&[29], &["english".into()]));
        assert!(!f.catalog_matches(&[29], &[]), "unknown offline catalog never proves language");
        f.played = Some(true);
        assert_eq!(f.count(), 3);
        assert!(!f.history_matches(None, None, false));
        assert!(f.history_matches(Some(1), None, false));
        f = Extra::default();
        assert_eq!(f.count(), 0);
        assert!(f.catalog_matches(&[], &[]));
    }
    #[test]
    fn w196_gap16_missing_history_is_not_unplayed() {
        let mut f = Extra {
            played: Some(false),
            ..Default::default()
        };
        assert!(!f.history_matches(None, None, false));
        assert!(f.history_matches(Some(0), None, true));
        f.played = Some(true);
        assert!(f.history_matches(Some(1), None, false));
        assert!(f.history_matches(None, Some(1), false));
        assert!(!f.history_matches(Some(0), None, true));
    }

    #[test]
    fn w53_library_language_declared_denial_defeats_canonical_positive_only() {
        let positive = ["korean", " KOREANA ", "zh-cn", "pt-br", "latam", "english", "foo_bar", "  "]
            .map(str::to_owned);
        let denied = [" KO ", "tchinese", "portuguese", "spanish", "ENGLISH", "FOO BAR", ""]
            .map(str::to_owned);
        let keys = confirmed_library_languages(&positive, &denied)
            .map(|raw| i18n::library_language_key(raw).into_owned())
            .collect::<Vec<_>>();
        assert_eq!(keys, ["schinese", "brazilian", "latam", "foo_bar"]);
        for (raw, expected) in [("koreana",false),("ko",false),("korean",false),
            ("en",false),("Simplified Chinese",true),("zh-tw",false),
            ("brazilian",true),("pt-pt",false),("es-419",true),("es",false),("FOO_BAR",true)] {
            let f=Extra { categories:vec![2],language:Some(raw.into()),played:None };
            assert_eq!(f.catalog_matches_declared(&[2],&positive,&denied),expected, "{raw}");
            assert!(!f.catalog_matches_declared(&[],&positive,&denied), "{raw}: category still required");
            assert_eq!(f.count(),2);
        }
        // Exact contradictory cache token, unlike a missing old denial field.
        let f=Extra { language:Some("KO".into()),..Default::default() };
        let only_positive=["Korean".to_owned()];
        assert!(!f.catalog_matches_declared(&[],&only_positive,&["korean".into()]));
        assert!(f.catalog_matches_declared(&[],&only_positive,&[]));
        assert!(f.catalog_matches(&[],&only_positive));
        let no_language=Extra { categories:vec![2],language:None,played:None };
        assert!(no_language.catalog_matches_declared(&[2],&positive,&denied));
    }

    #[test]
    fn m27n_language_aliases_match_canonically_without_cross_variant_leak() {
        for saved in ["koreana", "korean", "KO", "  Korean "] {
            let f = Extra { categories: vec![2], language: Some(saved.into()), played: None };
            assert!(f.catalog_matches(&[2], &["koreana".into()]));
            assert!(f.catalog_matches(&[2], &["korean".into()]));
            assert!(f.catalog_matches(&[2], &["ko".into()]));
            assert!(!f.catalog_matches(&[2], &["韩语".into()]));
            assert!(!f.catalog_matches(&[2], &["japanese".into()]));
            assert!(!f.catalog_matches(&[2], &[]));
            assert!(!f.catalog_matches(&[], &["koreana".into()]));
        }
        let sc = Extra { language: Some("zh-cn".into()), ..Default::default() };
        assert!(sc.catalog_matches(&[], &["schinese".into()]));
        assert!(sc.catalog_matches(&[], &["Simplified Chinese".into()]));
        assert!(!sc.catalog_matches(&[], &["tchinese".into()]));
        assert!(!sc.catalog_matches(&[], &["zh-tw".into()]));
        assert!(!sc.catalog_matches(&[], &["zh".into()]));

        let pt_br = Extra { language: Some("pt-br".into()), ..Default::default() };
        assert!(pt_br.catalog_matches(&[], &["brazilian".into()]));
        assert!(!pt_br.catalog_matches(&[], &["portuguese".into()]));
        assert!(!pt_br.catalog_matches(&[], &["pt-pt".into()]));

        let unknown = Extra { language: Some("foo_bar".into()), ..Default::default() };
        assert!(unknown.catalog_matches(&[], &["FOO_BAR".into()]));
        assert!(!unknown.catalog_matches(&[], &["foo bar".into()]));
    }

    #[test]
    fn m46q_favorites_and_hidden_refresh_keep_facet_counts_and_clear_consistent() {
        use crate::bigpicture::screens::library_search::{LibraryFilterState, LibrarySortMode};
        use crate::bigpicture::screens::{
            SteamLibraryFacetMember, matches_steam_library_filter, steam_library_catalog_facets,
        };
        use crate::bigpicture::steam_ui::library::LibraryTab;
        use std::collections::BTreeSet;

        let game = |app_id, categories, genres, denied| model::OwnedApp {
            app_id,
            name: "Same synthetic game name".into(),
            categories,
            genres,
            supported_languages: vec!["koreana".into()],
            denied_languages: denied,
            ..Default::default()
        };
        let games = [
            game(10, vec![2, 29], vec![1, 23], vec![]),
            game(20, vec![2, 29], vec![1, 23], vec![]),
            game(30, vec![2, 29], vec![1, 23], vec!["KO".into()]),
            game(40, vec![2], vec![1, 23], vec![]),
            game(50, vec![2, 29], vec![1], vec![]),
            game(60, vec![2, 29], vec![1, 23], vec![]),
        ];

        // Fixture supplies only membership snapshots and known history.
        // Use the real parent-tab, catalog/tag and play-history predicates.
        let cards = |tab,
                     favorites: &BTreeSet<_>,
                     hidden: &BTreeSet<_>,
                     filters: &LibraryFilterState| {
            games
                .iter()
                .filter_map(|app| {
                    let id = app.app_id;
                    if hidden.contains(&id) {
                        return None;
                    }
                    let member = SteamLibraryFacetMember {
                        favorite: favorites.contains(&id),
                        ..Default::default()
                    };
                    (steam_library_catalog_facets(tab, id, member, None).genres
                        && matches_steam_library_filter(filters, false, Some(app), false, false)
                        && filters
                            .extra
                            .history_matches((id != 60).then_some(15), None, false))
                    .then_some(id)
                })
                .collect::<Vec<_>>()
        };

        let mut filter = LibraryFilterState {
            sort_mode: LibrarySortMode::Recent,
            ..Default::default()
        };
        filter.extra.categories = vec![2, 29, 2]; // Duplicate legacy declaration.
        filter.extra.language = Some(" korean ".into());
        filter.extra.played = Some(true);
        filter.genre_tags.toggle(Some("action".into()));
        filter.genre_tags.toggle(Some("indie".into()));
        let mut favorites = BTreeSet::from([10, 30, 40, 50]);
        let mut hidden = BTreeSet::new();
        let current =
            |favorites: &BTreeSet<_>, hidden: &BTreeSet<_>, filter: &LibraryFilterState| {
                cards(LibraryTab::Favorites, favorites, hidden, filter)
            };

        assert_eq!(filter.active_filter_count(), 6);
        assert_eq!(
            cards(LibraryTab::AllGames, &favorites, &hidden, &filter),
            [10, 20]
        );
        assert_eq!(current(&favorites, &hidden, &filter), [10]);

        // A hidden favorite cannot be counted as a hit. Fav/unfav while
        // hidden or outside the tab must not mutate the active selection.
        hidden.insert(10);
        assert!(current(&favorites, &hidden, &filter).is_empty());
        favorites.insert(20);
        assert_eq!(current(&favorites, &hidden, &filter), [20]);
        favorites.remove(&10);
        hidden.remove(&10);
        assert_eq!(current(&favorites, &hidden, &filter), [20]);
        assert_eq!(filter.active_filter_count(), 6);

        // Removing a duplicate category means removing that checkbox once;
        // case/whitespace-equivalent tags also toggle exactly one condition.
        filter.extra.toggle_category(2);
        assert_eq!(filter.extra.categories.as_slice(), &[29]);
        assert_eq!(filter.active_filter_count(), 5);
        filter.extra.toggle_category(29);
        assert_eq!(filter.active_filter_count(), 4);
        assert_eq!(current(&favorites, &hidden, &filter), [20, 40]);
        filter.genre_tags.toggle(Some("  INDIE ".into()));
        assert_eq!(filter.active_filter_count(), 3);
        assert_eq!(current(&favorites, &hidden, &filter), [20, 40, 50]);

        hidden.extend([20, 40, 50]);
        assert!(current(&favorites, &hidden, &filter).is_empty());
        assert_eq!(filter.active_filter_count(), 3); // Conditions, not hits.
        filter.clear_filters();
        assert_eq!(filter.active_filter_count(), 0);
        assert_eq!(filter.sort_mode, LibrarySortMode::Recent);
        assert_eq!(current(&favorites, &hidden, &filter), [30]);
        assert_eq!(
            cards(LibraryTab::AllGames, &favorites, &hidden, &filter),
            [10, 30, 60]
        );
    }

    #[test]
    fn m56n_zero_results_undo_one_criterion_and_clear_keep_facet_identities() {
        use crate::bigpicture::screens::library_search::{
            GenreTags, LibraryFilterState, LibraryInstallObservation, LibraryInstallScope,
            LibrarySortMode, SteamOsFilter,
        };
        use crate::bigpicture::screens::matches_steam_library_filter_observed;

        use LibraryInstallObservation::{Absent, Pending, Unavailable, Verified};

        let game = |app_id, steamos_compat, genres, denied_languages| model::OwnedApp {
            app_id,
            name: "Same synthetic title".into(),
            kind: "game".into(),
            deck: 3, // A Verified Deck rating cannot prove SteamOS compatibility.
            steamos_compat,
            genres,
            supported_languages: vec!["pt-br".into()],
            denied_languages,
            ..Default::default()
        };
        let games = [
            (game(101, 2, vec![1], vec![]), Verified, false),
            (game(102, 2, vec![1, 23], vec![]), Absent, true),
            (game(103, 2, vec![1, 23], vec![]), Pending, false),
            (game(104, 1, vec![1, 23], vec![]), Verified, false),
            (game(105, 2, vec![1, 23], vec!["brazilian".into()]), Verified, false),
            (game(106, 2, vec![1], vec!["portuguese".into()]), Verified, false),
            (game(107, 2, vec![1, 23], vec![]), Unavailable, false),
        ];
        let hits = |filter: &LibraryFilterState| {
            games.iter().filter_map(|(game, local, remote)| {
                matches_steam_library_filter_observed(filter, false, Some(game), *local, *remote)
                    .then_some(game.app_id)
            }).collect::<Vec<_>>()
        };

        let mut filters = LibraryFilterState {
            steamos: SteamOsFilter::Compatible,
            install_scope: LibraryInstallScope::InstalledLocal,
            sort_mode: LibrarySortMode::Size,
            ..Default::default()
        };
        filters.extra.language = Some(" Brazilian Portuguese ".into());
        filters.genre_tags.toggle(Some("ACTION".into()));
        assert_eq!(hits(&filters), [101, 106]);
        assert_eq!(filters.active_filter_count(), 4);
        filters.genre_tags.toggle(Some("Indie".into()));
        assert_eq!(hits(&filters), Vec::<u32>::new(), "no row satisfies all five conditions");
        assert_eq!(filters.active_filter_count(), 5);
        assert!(filters.genre_tags.contains("action") && filters.genre_tags.contains("indie"));

        // Genre control identities are independent of the zero-row result set
        // and do not change when the catalog refresh changes the display spelling.
        let action = GenreTags::key("Action");
        let last = GenreTags::key("  INDIE ");
        let reordered = [GenreTags::key("indie"), GenreTags::key("ACTION")];
        assert_eq!(
            Extra::retained_neighbor(&[action.as_str(), last.as_str()], last.as_str(),
                reordered.iter().map(String::as_str)),
            Some(last.as_str()),
        );

        filters.genre_tags.toggle(Some("  INDIE ".into()));
        assert_eq!(hits(&filters), [101, 106]);
        assert_eq!(filters.active_filter_count(), 4);
        assert!(filters.genre_tags.contains("action") && !filters.genre_tags.contains("indie"));
        assert_eq!(filters.steamos, SteamOsFilter::Compatible);
        assert_eq!(filters.install_scope, LibraryInstallScope::InstalledLocal);
        assert_eq!(filters.extra.language.as_deref(), Some(" Brazilian Portuguese "));

        filters.clear_filters();
        assert_eq!(hits(&filters), [101, 102, 103, 104, 105, 106, 107]);
        assert_eq!(filters.active_filter_count(), 0);
        assert_eq!(filters.sort_mode, LibrarySortMode::Size);
        assert_eq!(filters, LibraryFilterState { sort_mode: LibrarySortMode::Size, ..Default::default() });
    }
}
