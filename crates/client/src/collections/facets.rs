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
    FacetFacts { categories: app.categories.clone(), languages: app.supported_languages.clone(),
        deck_compat: deck_rating(app.deck), steamos_compat: steamos_rating(app.steamos_compat),
        ..Default::default() }
}

/// V1 OR-category and exact-language semantics are kept; V2/V3 require all
/// selected categories and trimmed language keys. Unknown versions fail.
pub fn metadata_matches(version: u8, categories: &BTreeSet<u32>, languages: &BTreeSet<String>,
    compatibility: Option<FacetCompatibility>, facts: &FacetFacts) -> bool {
    match version {
        1 => (categories.is_empty() || facts.categories.iter().any(|c| categories.contains(c)))
            && (languages.is_empty() || facts.languages.iter().any(|l|
                languages.iter().any(|w| w.eq_ignore_ascii_case(l)))),
        // Match Gap16's actual native predicate, including trimmed
        // catalog language values. Never broaden a V2 category set.
        2 | 3 => categories.iter().all(|c| facts.categories.contains(c))
            && (languages.is_empty() || facts.languages.iter().any(|l|
                languages.iter().any(|w| w.eq_ignore_ascii_case(l.trim()))))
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
