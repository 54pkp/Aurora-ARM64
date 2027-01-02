//! Pure collection facet data and predicates shared by Library and native
//! saved collections. No members, account state, storage or writes are admitted.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum FacetInstall { Local, NotInstalled }

/// PICS category 28 is the provider's full-controller declaration.
pub const FULL_CONTROLLER_CATEGORY: u32 = 28;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FacetDeck {
    Verified, PlayableOrVerified, #[default] All,
}
impl FacetDeck {
    pub fn includes(self, category: Option<u8>) -> bool {
        match self { Self::Verified => category==Some(3),
            Self::PlayableOrVerified => matches!(category,Some(2|3)), Self::All=>true }
    }
}

/// Independent SteamOS rating, not an inference from Steam Deck.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FacetSteamOs {
    Compatible, CompatibleOrUntested, #[default] All,
}
impl FacetSteamOs {
    pub const MODES:[Self;3]=[Self::Compatible,Self::CompatibleOrUntested,Self::All];
    pub fn includes(self, category: Option<u8>) -> bool {
        match self {
            Self::Compatible => category==Some(2),
            Self::CompatibleOrUntested => matches!(category,None|Some(0|2)),
            Self::All=>true,
        }
    }
}

/// A bounded V3 predicate: all active fields AND together. Unknown
/// ratings match only an explicit All/Untested selection, never a
/// positive compatibility rating.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FacetCompatibility {
    pub controller_full: bool,
    pub deck: FacetDeck,
    pub steamos: FacetSteamOs,
}
impl FacetCompatibility {
    pub fn active(self) -> bool { self!=Self::default() }
    pub fn matches(self, controller_full:bool, deck:Option<u8>, steamos:Option<u8>) -> bool {
        (!self.controller_full||controller_full)&&self.deck.includes(deck)&&self.steamos.includes(steamos)
    }
}
/// Transient facts from this owner's current, typed catalog. A shortcut
/// does not inherit Steam metadata or installation proof from its number.
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct FacetFacts {
    pub categories: Vec<u32>,
    pub languages: Vec<String>,
    pub installed_local: Option<bool>,
    pub installed_remote: Option<bool>,
    pub deck_compat: Option<u8>,
    pub steamos_compat: Option<u8>,
}

// OwnedApp snapshots may contain ratings not recognized by the provider.
pub fn deck_rating(category: u8) -> Option<u8> {
    matches!(category, 0..=3).then_some(category)
}

pub fn steamos_rating(category: u8) -> Option<u8> {
    matches!(category, 0..=2).then_some(category)
}

/// Pure PICS facts only; current owner/install evidence is bound by the caller.
pub fn catalog_facts(app: &model::OwnedApp) -> FacetFacts {
    // Live Library facets reject an affirmative language declaration if the
    // same canonical identity is explicitly denied. Keep the raw spelling
    // for legacy V1 rules that match exact (case-insensitive) tokens.
    let languages = app.supported_languages.iter().filter(|raw| {
        !raw.trim().is_empty()
            && !app.denied_languages.iter().any(|denied| i18n::library_languages_match(raw, denied))
    }).cloned().collect();
    FacetFacts { categories: app.categories.clone(), languages,
        deck_compat: deck_rating(app.deck), steamos_compat: steamos_rating(app.steamos_compat),
        ..Default::default() }
}

/// V1 OR-category and exact-language semantics are kept; V2/V3 require all
/// selected categories and the live Library's language identities. Unknown versions fail.
pub fn metadata_matches(version: u8, categories: &BTreeSet<u32>, languages: &BTreeSet<String>,
    compatibility: Option<FacetCompatibility>, facts: &FacetFacts) -> bool {
    match version {
        1 => (categories.is_empty() || facts.categories.iter().any(|c| categories.contains(c)))
            && (languages.is_empty() || facts.languages.iter().any(|l|
                languages.iter().any(|w| w.eq_ignore_ascii_case(l)))),
        // Match Gap16's live facet identity without broadening category matches.
        2 | 3 => categories.iter().all(|c| facts.categories.contains(c))
            && (languages.is_empty() || facts.languages.iter().any(|l|
                languages.iter().any(|w| i18n::library_languages_match(l, w))))
            && compatibility.is_none_or(|c| c.matches(facts.categories.contains(&FULL_CONTROLLER_CATEGORY),
                facts.deck_compat,facts.steamos_compat)),
        _ => false,
    }
}
pub fn install_matches(install: &BTreeSet<FacetInstall>, local: Option<bool>, remote: Option<bool>) -> bool {
    install.is_empty() || install.iter().any(|i| match i {
        FacetInstall::Local => local == Some(true),
        FacetInstall::NotInstalled => local == Some(false) && remote == Some(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_public_facet_predicates_preserve_legacy_and_native_semantics() {
        let categories = BTreeSet::from([2, 29]);
        let languages = BTreeSet::from(["schinese".to_owned()]);
        let mut facts = FacetFacts {
            categories: vec![29, FULL_CONTROLLER_CATEGORY],
            languages: vec!["SCHINESE".into()],
            deck_compat: Some(3), steamos_compat: Some(2), ..Default::default()
        };
        assert!(metadata_matches(1, &categories, &languages, None, &facts));
        assert!(!metadata_matches(2, &categories, &languages, None, &facts));
        facts.categories.push(2);
        facts.languages = vec![" SCHINESE ".into()];
        assert!(!metadata_matches(1, &categories, &languages, None, &facts));
        assert!(metadata_matches(2, &categories, &languages, None, &facts));
        let compatibility = Some(FacetCompatibility { controller_full: true,
            deck: FacetDeck::Verified, steamos: FacetSteamOs::Compatible });
        assert!(metadata_matches(3, &categories, &languages, compatibility, &facts));
        facts.steamos_compat = steamos_rating(255);
        assert!(!metadata_matches(3, &categories, &languages, compatibility, &facts));
        assert!(!metadata_matches(4, &categories, &languages, None, &facts));
        let install = BTreeSet::from([FacetInstall::NotInstalled]);
        assert!(!install_matches(&install, Some(false), None));
        assert!(!install_matches(&install, Some(false), Some(true)));
        assert!(install_matches(&install, Some(false), Some(false)));
    }
}

#[cfg(test)]
mod m43m_collection_facets_tests {
    use super::*;

    fn names(raw: &[&str]) -> Vec<String> {
        raw.iter().map(|name| (*name).to_owned()).collect()
    }

    #[test]
    fn m43m_catalog_language_denials_win_without_crossing_variants() {
        let app = model::OwnedApp {
            categories: vec![2, 29],
            supported_languages: names(&["Korean", " KOREANA ", "zh-cn", "pt-br", "foo_bar", "  "]),
            denied_languages: names(&[" KO ", "zh-tw", "pt-pt", "foo bar"]),
            ..Default::default()
        };
        let facts = catalog_facts(&app);
        assert_eq!(facts.languages, names(&["zh-cn", "pt-br", "foo_bar"]));
        let categories = BTreeSet::from([2, 29]);
        for (query, expected) in [
            (&["koreana", "zh-tw"][..], false),
            (&["KO", "zh-tw", "pt-pt", "foo bar"][..], false),
            (&["ko", "Simplified Chinese"][..], true),
            (&["brazilian", "pt-pt"][..], true),
            (&["FOO_BAR"][..], true),
        ] {
            let languages = query.iter().map(|name| (*name).to_owned()).collect();
            for version in [2, 3] {
                assert_eq!(
                    metadata_matches(version, &categories, &languages, None, &facts),
                    expected,
                    "V{version} {query:?}"
                );
            }
        }
        let one_category_missing = BTreeSet::from([2, 99]);
        let raw_exact = BTreeSet::from(["PT-BR".to_owned()]);
        let alias = BTreeSet::from(["brazilian".to_owned()]);
        assert!(metadata_matches(1, &one_category_missing, &raw_exact, None, &facts));
        assert!(!metadata_matches(1, &categories, &alias, None, &facts));
        assert!(!metadata_matches(2, &one_category_missing, &alias, None, &facts));
    }

    #[test]
    fn m43m_saved_fixture_recovers_from_empty_after_confirmed_catalog_read() {
        let mut app = model::OwnedApp {
            categories: vec![2],
            supported_languages: names(&["Korean"]),
            denied_languages: names(&["ko"]),
            ..Default::default()
        };
        let categories = BTreeSet::from([2]);
        let selected = BTreeSet::from([" KO ".to_owned(), "ja".to_owned()]);
        let empty = BTreeSet::new();
        let members = |app: &model::OwnedApp, languages: &BTreeSet<String>| {
            [app].into_iter()
                .filter(|entry| metadata_matches(3, &categories, languages, None, &catalog_facts(entry)))
                .count()
        };
        assert_eq!(members(&app, &selected), 0, "contradictory declaration");
        assert_eq!(members(&app, &empty), 1, "no active language facet");
        app.supported_languages = names(&[" "]);
        assert_eq!(members(&app, &selected), 0, "blank is not positive evidence");
        app.supported_languages.clear();
        assert_eq!(members(&app, &selected), 0, "denial alone is not a match");
        app.denied_languages.clear();
        assert_eq!(members(&app, &selected), 0, "missing snapshot is not positive evidence");
        app.supported_languages = names(&["KOREANA"]);
        assert_eq!(members(&app, &selected), 1, "fresh uncontradicted declaration");
        app.categories.clear();
        assert_eq!(members(&app, &selected), 0, "all category labels must still match");
    }
}

#[cfg(test)]
mod m49b_composed_facets_tests {
    use super::*;

    #[test]
    fn removing_one_category_leaves_compatibility_and_install_witnesses_intact() {
        let row = |app_id, categories, deck, steamos_compat, installed_local, installed_remote| {
            let app = model::OwnedApp {
                app_id,
                categories,
                deck,
                steamos_compat,
                ..Default::default()
            };
            let mut facts = catalog_facts(&app);
            facts.installed_local = installed_local;
            facts.installed_remote = installed_remote;
            (app_id, facts)
        };
        let rows = [
            row(10, vec![2, 29, 28, 29], 3, 2, Some(false), Some(false)),
            row(20, vec![29, 28, 29], 3, 2, Some(false), Some(false)),
            row(30, vec![2, 29, 28], 3, 255, Some(false), Some(false)),
            row(40, vec![2, 29, 28], 2, 2, Some(false), Some(false)),
            row(50, vec![2, 29], 3, 2, Some(false), Some(false)),
            row(60, vec![2, 29, 28], 3, 2, Some(false), None),
            row(70, vec![2, 29, 28], 3, 2, Some(false), Some(true)),
            row(80, vec![2, 28], 3, 2, Some(false), Some(false)),
        ];
        let no_language = BTreeSet::new();
        let install = BTreeSet::from([FacetInstall::NotInstalled]);
        let compat = Some(FacetCompatibility {
            controller_full: true,
            deck: FacetDeck::Verified,
            steamos: FacetSteamOs::Compatible,
        });
        let members = |categories: &_, compat| {
            rows.iter()
                .filter(|(_, facts)| {
                    metadata_matches(3, categories, &no_language, compat, facts)
                        && install_matches(&install, facts.installed_local, facts.installed_remote)
                })
                .map(|(id, _)| *id)
                .collect::<Vec<_>>()
        };

        let mut categories = [2, 29, 2].into_iter().collect::<BTreeSet<_>>();
        assert_eq!(categories.len(), 2);
        assert_eq!(members(&categories, compat), [10]);
        assert!(categories.remove(&2));
        assert_eq!(members(&categories, compat), [10, 20]);
        assert!(!categories.remove(&2));
        assert!(categories.remove(&29));
        assert_eq!(members(&categories, compat), [10, 20, 80]);

        // Clear just the Deck condition: SteamOS, full controller, and
        // the independently witnessed NotInstalled rule still apply.
        let mut keep_other_conditions = compat.unwrap();
        keep_other_conditions.deck = FacetDeck::All;
        assert_eq!(members(&categories, Some(keep_other_conditions)), [10, 20, 40, 80]);
    }
}

#[cfg(test)]
mod m54j_collection_tags_tests {
    use super::*;

    #[test]
    fn widening_steamos_keeps_deck_tags_and_install_then_clear_recovers_the_catalog() {
        let steam = |categories, deck, steamos_compat, installed_local, installed_remote| {
            let app = model::OwnedApp { categories, deck, steamos_compat, ..Default::default() };
            FacetFacts { installed_local, installed_remote, ..catalog_facts(&app) }
        };
        let absent = Some(false);
        let rows = [
            ("compatible", steam(vec![2, 9, 28], 3, 2, absent, absent)),
            ("reported untested", steam(vec![2, 9, 28], 3, 0, absent, absent)),
            ("unrecognized SteamOS", steam(vec![2, 9, 28], 3, 255, absent, absent)),
            ("unsupported", steam(vec![2, 9, 28], 3, 1, absent, absent)),
            ("unknown Deck", steam(vec![2, 9, 28], 255, 2, absent, absent)),
            ("missing co-op", steam(vec![2, 28], 3, 2, absent, absent)),
            ("missing single-player", steam(vec![9, 28], 3, 2, absent, absent)),
            ("missing controller", steam(vec![2, 9], 3, 2, absent, absent)),
            ("remote copy", steam(vec![2, 9, 28], 3, 2, absent, Some(true))),
            ("unknown install", steam(vec![2, 9, 28], 3, 2, absent, None)),
            ("shortcut without Steam evidence", FacetFacts::default()),
        ];
        let no_languages = BTreeSet::new();
        let members = |categories: &_, install: &_, compatibility| {
            rows.iter().filter(|(_, facts)| {
                metadata_matches(3, categories, &no_languages, compatibility, facts)
                    && install_matches(install, facts.installed_local, facts.installed_remote)
            }).map(|(name, _)| *name).collect::<Vec<_>>()
        };
        let tags = BTreeSet::from([2, 9]);
        let uninstalled = BTreeSet::from([FacetInstall::NotInstalled]);
        let compatible = FacetCompatibility {
            controller_full: true,
            deck: FacetDeck::Verified,
            steamos: FacetSteamOs::Compatible,
        };
        assert_eq!(members(&tags, &uninstalled, Some(compatible)), ["compatible"]);
        let untested = FacetCompatibility { steamos: FacetSteamOs::CompatibleOrUntested, ..compatible };
        assert_eq!(members(&tags, &uninstalled, Some(untested)),
            ["compatible", "reported untested", "unrecognized SteamOS"]);
        let all_steamos = FacetCompatibility { steamos: FacetSteamOs::All, ..compatible };
        assert_eq!(members(&tags, &uninstalled, Some(all_steamos)),
            ["compatible", "reported untested", "unrecognized SteamOS", "unsupported"]);
        assert_eq!(members(&BTreeSet::new(), &BTreeSet::new(), None),
            rows.iter().map(|(name, _)| *name).collect::<Vec<_>>());
        assert_eq!(members(&tags, &uninstalled, Some(compatible)), ["compatible"]);
    }
}
