//! Additional library facets. No fetch, file write, or fabricated default for missing catalog data.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Extra {
    pub categories: Vec<u32>,
    pub language: Option<String>,
    pub played: Option<bool>,
}

impl Extra {
    pub fn count(&self) -> usize {
        self.categories.len()
            + usize::from(self.language.is_some())
            + usize::from(self.played.is_some())
    }
    pub fn toggle_category(&mut self, id: u32) {
        if let Some(i) = self.categories.iter().position(|&n| n == id) {
            self.categories.remove(i);
        } else {
            self.categories.push(id);
        }
    }
    pub fn catalog_matches(&self, categories: &[u32], languages: &[String]) -> bool {
        self.categories.iter().all(|n| categories.contains(n))
            && self
                .language
                .as_deref()
                .is_none_or(|wanted| languages.iter().any(|v| v.eq_ignore_ascii_case(wanted)))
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
