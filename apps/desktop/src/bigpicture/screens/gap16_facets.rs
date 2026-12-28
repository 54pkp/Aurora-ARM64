//! Additional library facets. No fetch, file write, or fabricated default for missing catalog data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Extra {
    pub categories: Vec<u32>,
    pub language: Option<String>,
    pub played: Option<bool>,
}

impl Extra {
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
        self.categories.iter().all(|n| categories.contains(n))
            && self
                .language
                .as_deref()
                .map(str::trim).filter(|wanted| !wanted.is_empty())
                .is_none_or(|wanted| languages.iter().any(|v| v.trim().eq_ignore_ascii_case(wanted)))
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
}
