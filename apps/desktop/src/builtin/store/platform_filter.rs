//! A projection of the existing StoreClient. Captures the current platform
//! selection by value; workers that outlive a settings change own old slots.

use super::platforms::{PlatformSelection, front_witness, query_witness, windows_confirmed};
use model::AppId;
use std::collections::{HashMap, HashSet};
use store::{Item, Result, Section, StoreClient, query::{Filters, QueryItem, QueryPage, SearchPage}};

/// Page and suggestion fetches already cap their ranked windows; bound the
/// additional Store item lookups even for Creator and front-page collections.
const MAX_PLATFORM_CARDS: usize = 100;

#[derive(Clone, Default)]
pub(super) struct PlatformCatalog {
    client: StoreClient,
    pub(super) selection: PlatformSelection,
}

impl std::ops::Deref for PlatformCatalog {
    type Target = StoreClient;

    fn deref(&self) -> &Self::Target {
        &self.client
    }
}

impl PlatformCatalog {
    pub(super) fn with_locale(&self, country: &str, language: &str) -> Self {
        Self { client: self.client.with_locale(country, language), selection: self.selection }
    }

    pub(super) async fn front(&self) -> Result<(Vec<Item>, Vec<Section>)> {
        let (mut spotlight, mut sections) = self.client.front().await?;
        if self.selection.active() {
            let mut seed = HashMap::new();
            for item in spotlight.iter().chain(sections.iter().flat_map(|s| &s.items)) {
                *seed.entry(item.app_id).or_default() |= front_witness(item.windows);
            }
            let mut ordered = spotlight.iter().chain(sections.iter().flat_map(|s| &s.items))
                .map(|row| row.app_id).collect::<Vec<_>>();
            let seed_ref = &seed;
            ordered.retain(|id| !self.selection.accepts(seed_ref.get(id).copied().unwrap_or(0)));
            match self.lookup(ordered.into_iter()).await {
                Ok(witnesses) => {
                    for (id, witness) in witnesses { *seed.entry(id).or_default() |= witness; }
                }
                Err(error) if seed.values().any(|witness| self.selection.accepts(*witness)) => {
                    // The independent featured Windows proof still holds.
                    tracing::warn!("store platform hydration: {error}");
                }
                Err(error) => return Err(error),
            }
            retain_items(&mut spotlight, self.selection, &seed);
            for section in &mut sections { retain_items(&mut section.items, self.selection, &seed); }
        }
        Ok((spotlight, sections))
    }

    pub(super) async fn creator(&self, kind: &str, name: &str) -> Result<Vec<Item>> {
        let mut items = self.client.creator(kind, name).await?;
        self.filter_items(&mut items).await?;
        Ok(items)
    }

    pub(super) async fn search(&self, term: &str) -> Result<Vec<Item>> {
        Ok(self.search_with_total(term).await?.items)
    }

    pub(super) async fn search_with_total(&self, term: &str) -> Result<SearchPage> {
        self.filter_search(self.client.search_with_total(term).await?).await
    }

    pub(super) async fn search_suggestions(&self, term: &str, limit: u32, excluded: &[u32]) -> Result<SearchPage> {
        self.filter_search(self.client.search_suggestions(term, limit, excluded).await?).await
    }

    async fn filter_search(&self, mut page: SearchPage) -> Result<SearchPage> {
        if self.selection.active() {
            page.store_total = projected_total(page.store_total, page.items.is_empty());
            self.filter_items(&mut page.items).await?;
        }
        Ok(page)
    }

    async fn filter_items(&self, items: &mut Vec<Item>) -> Result<()> {
        if self.selection.active() {
            let evidence = self.lookup(items.iter().map(|item| item.app_id)).await?;
            retain_items(items, self.selection, &evidence);
        }
        Ok(())
    }

    async fn lookup(&self, ids: impl Iterator<Item = AppId>) -> Result<HashMap<AppId, u8>> {
        let mut seen = HashSet::new();
        let ids: Vec<_> = ids.filter(|id| *id != 0 && seen.insert(*id)).take(MAX_PLATFORM_CARDS).collect();
        if ids.is_empty() { return Ok(HashMap::new()); }
        let mut evidence = HashMap::new();
        for item in self.client.items(&ids).await? {
            if seen.contains(&item.app_id) {
                *evidence.entry(item.app_id).or_default() |= query_witness(item.platforms);
            }
        }
        Ok(evidence)
    }

    pub(super) async fn recommendation_cards(&self, ids: &[AppId]) -> Result<Vec<QueryItem>> {
        let mut items = self.client.items(ids).await?;
        retain_query_items(&mut items, self.selection);
        Ok(items)
    }

    /// Keep source cursor intact. A successful source total does not describe
    /// the platform-filtered list (nor does the number of cards in a window).
    pub(super) async fn query_page(&self, f: &Filters, start: u32, count: u32) -> Result<QueryPage> {
        self.client.query_page(f, start, count).await.map(|page| filter_query_page(page, self.selection))
    }

    pub(super) async fn query_under(&self, f: &Filters, start: u32, count: u32) -> Result<(Vec<QueryItem>, Option<u32>)> {
        let (mut items, next) = self.client.query_under(f, start, count).await?;
        retain_query_items(&mut items, self.selection);
        Ok((items, next))
    }
}

fn filter_query_page(mut page: QueryPage, selection: PlatformSelection) -> QueryPage {
    if selection.active() {
        page.store_total = projected_total(page.store_total, page.items.is_empty());
        retain_query_items(&mut page.items, selection);
    }
    page
}

fn projected_total(total: Option<u64>, no_source_items: bool) -> Option<u64> {
    (total == Some(0) && no_source_items).then_some(0)
}

fn retain_items(items: &mut Vec<Item>, selection: PlatformSelection, evidence: &HashMap<AppId, u8>) {
    items.retain_mut(|item| {
        let witness = evidence.get(&item.app_id).copied().unwrap_or(0);
        item.windows = windows_confirmed(witness);
        selection.accepts(witness)
    });
}

fn retain_query_items(items: &mut Vec<QueryItem>, selection: PlatformSelection) {
    if selection.active() {
        items.retain(|item| selection.accepts(query_witness(item.platforms)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: AppId) -> Item {
        Item { app_id: id, name: id.to_string(), header: String::new(), large: None,
            price: store::Price::default(), windows: true }
    }

    #[test]
    fn ranked_projection_keeps_order_and_never_uses_lossy_item_flag() {
        let mut items = vec![item(5), item(1), item(3), item(8), item(2)];
        let evidence = HashMap::from([(5, 0b100), (3, 0b001), (8, 0b010), (2, 0b101)]);
        retain_items(&mut items, PlatformSelection::from_mask(0b101), &evidence);
        assert_eq!(items.iter().map(|row| row.app_id).collect::<Vec<_>>(), [5, 3, 2]);
        assert!(!items[0].windows && items[1].windows);
    }

    #[test]
    fn truncated_or_unknown_totals_do_not_become_a_filtered_count() {
        assert_eq!(projected_total(Some(81), false), None);
        assert_eq!(projected_total(Some(81), true), None);
        assert_eq!(projected_total(Some(0), false), None);
        assert_eq!(projected_total(Some(0), true), Some(0));
        assert_eq!(projected_total(None, true), None);
        let page = filter_query_page(QueryPage { items: Vec::new(), store_total: Some(89), next_start: Some(48) },
            PlatformSelection::from_mask(2));
        assert_eq!(page.store_total, None);
        assert_eq!(page.next_start, Some(48));
        assert!(page.items.is_empty());
    }
}
