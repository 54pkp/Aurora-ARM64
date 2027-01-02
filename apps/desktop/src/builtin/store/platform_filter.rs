//! A projection of the existing StoreClient. Captures the current platform
//! selection by value; workers that outlive a settings change own old slots.

use super::platforms::{PlatformSelection, front_witness, query_witness, windows_confirmed};
use model::AppId;
use std::collections::{HashMap, HashSet};
use store::{Item, Result, Section, StoreClient, query::{Filters, PlatformEvidence, QueryItem, QueryPage, SearchPage, SearchPlatformEvidence}};
use super::{Load, Shared};
use std::time::{Duration, Instant};

/// Page and suggestion fetches already cap their ranked windows; bound the
/// additional Store item lookups even for Creator and front-page collections.
const MAX_PLATFORM_CARDS: usize = 100;

/// Preserve source evidence before platform projection; a filtered window
/// is not a certified empty search.
#[derive(Clone)]
pub(super) struct FullSearchPage {
    pub(super) page: SearchPage,
    pub(super) source_had_hits: bool,
    pub(super) source_zero: bool,
    pub(super) platform_unknown: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PopupWindow {
    ExactZero,
    EmptyWindow,
    PlatformUnknown,
}

/// The short popup owns this proof; no other Store view changes its projection.
pub(super) struct PopupSearchPage {
    pub(super) items: Vec<Item>,
    pub(super) empty: PopupWindow,
}

impl PopupSearchPage {
    pub(super) fn from_projection(page: SearchPage, source_zero: bool, platform_unknown: bool) -> Self {
        let empty = if platform_unknown {
            PopupWindow::PlatformUnknown
        } else if source_zero && page.items.is_empty() {
            PopupWindow::ExactZero
        } else {
            PopupWindow::EmptyWindow
        };
        Self { items: page.items, empty }
    }
}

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
        self.filter_search(self.client.search_with_total_platforms(term).await?).await
    }

    pub(super) async fn popup_search(&self, term: &str) -> Result<PopupSearchPage> {
        // Same existing anonymous search/fallback and hydration budget as
        // list-only search. Capture zero before filtering away the source count.
        let raw = self.client.search_with_total_platforms(term).await?;
        let source_zero = popup_source_zero(&raw.0);
        let (page, platform_unknown) = self.filter_search_with_unknown(raw).await?;
        Ok(PopupSearchPage::from_projection(page, source_zero, platform_unknown))
    }

    pub(super) async fn search_suggestions(&self, term: &str, limit: u32, excluded: &[u32]) -> Result<SearchPage> {
        self.filter_search(self.client.search_suggestions_with_platforms(term, limit, excluded).await?).await
    }

    pub(super) async fn full_search(&self, term: &str, excluded: &[u32]) -> Result<FullSearchPage> {
        // Match the existing full-search ranked window, but never use its
        // unscoped legacy fallback for a preference-scoped request.
        let raw = self.client.search_suggestions_with_platforms(term, 50, excluded).await?;
        let source_had_hits = !raw.0.items.is_empty();
        let source_zero = !source_had_hits && raw.0.store_total == Some(0);
        let (page, platform_unknown) = self.filter_search_with_unknown(raw).await?;
        Ok(FullSearchPage { page, source_had_hits, source_zero, platform_unknown })
    }

    async fn filter_search(&self, raw: SearchPlatformEvidence) -> Result<SearchPage> {
        self.filter_search_with_unknown(raw).await.map(|(page, _)| page)
    }

    async fn filter_search_with_unknown(&self, (page, mut evidence): SearchPlatformEvidence) -> Result<(SearchPage, bool)> {
        if self.selection.active() {
            let pending: Vec<_> = page.items.iter().filter(|item|
                self.selection.matches(evidence.get(&item.app_id).copied().unwrap_or_default()).is_none()
            ).map(|item| item.app_id).take(MAX_PLATFORM_CARDS).collect();
            // SearchSuggestions already supplied all positive platforms. Only
            // hydrate unresolved rows using the same established GetItems call.
            for batch in pending.chunks(50) {
                match self.client.item_platform_evidence(batch).await {
                    Ok(fresh) => {
                        for (id, flags) in fresh {
                            merge_search_platforms(evidence.entry(id).or_default(), flags);
                        }
                    }
                    Err(error) if has_confirmed_search_row(&page.items, self.selection, &evidence) => {
                        tracing::warn!("store platform hydration: {error}");
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(project_search_window(page, self.selection, &evidence))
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
        let (evidence, incomplete) = collect_platform_lookup(&ids, self.selection, |batch|
            self.client.item_platform_evidence(batch)
        ).await?;
        if let Some(error) = incomplete {
            tracing::warn!("store platform hydration: {error}");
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

/// Independent batches can prove rows even when another batch failed. Never
/// convert a failed read into an empty filtered list: require an affirmative
/// witness for the current selection before returning a partial projection.
async fn collect_platform_lookup<'a, E, Fetch, FetchResult>(
    ids: &'a [AppId],
    selection: PlatformSelection,
    mut fetch: Fetch,
) -> std::result::Result<(HashMap<AppId, u8>, Option<E>), E>
where
    Fetch: FnMut(&'a [AppId]) -> FetchResult,
    FetchResult: std::future::Future<Output = std::result::Result<HashMap<AppId, PlatformEvidence>, E>>,
{
    let mut evidence = HashMap::new();
    let mut first_error = None;
    for batch in ids.chunks(50) {
        match fetch(batch).await {
            Ok(rows) => {
                for id in batch {
                    if let Some(proof) = rows.get(id) {
                        evidence.insert(*id, query_witness(proof.positive()));
                    }
                }
            }
            Err(error) => {
                first_error.get_or_insert(error);
            }
        }
    }
    if let Some(error) = first_error {
        if !evidence.values().any(|&proof| selection.accepts(proof)) {
            return Err(error);
        }
        return Ok((evidence, Some(error)));
    }
    Ok((evidence, None))
}

pub(super) fn popup_source_zero(page: &SearchPage) -> bool {
    page.store_total == Some(0) && page.items.is_empty()
}

pub(super) fn project_search_window(
    mut page: SearchPage, selection: PlatformSelection, evidence: &HashMap<AppId, PlatformEvidence>,
) -> (SearchPage, bool) {
    let mut withheld_unknown = false;
    if selection.active() {
        page.store_total = projected_total(page.store_total, page.items.is_empty());
        page.items.retain_mut(|item| {
            let proof = evidence.get(&item.app_id).copied().unwrap_or_default();
            item.windows = proof.windows == Some(true);
            let matched = selection.matches(proof);
            withheld_unknown |= matched.is_none();
            matched == Some(true)
        });
    }
    (page, withheld_unknown)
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

/// GetItems augments the same exact AppID in the same localized search.
/// A newer explicit value supersedes a stale one; omission is not evidence.
fn merge_search_platforms(proof: &mut PlatformEvidence, fresh: PlatformEvidence) {
    proof.windows = fresh.windows.or(proof.windows);
    proof.mac = fresh.mac.or(proof.mac);
    proof.linux = fresh.linux.or(proof.linux);
}

fn has_confirmed_search_row(
    items: &[Item],
    selection: PlatformSelection,
    evidence: &HashMap<AppId, PlatformEvidence>,
) -> bool {
    items.iter().any(|row| {
        selection.matches(evidence.get(&row.app_id).copied().unwrap_or_default()) == Some(true)
    })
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

pub(super) type HomeScope = (model::SteamId, u64, Option<u64>, String, &'static str);

pub(super) fn home_scope(state: &client::State) -> Option<HomeScope> {
    if !state.online() || state.phase != client::state::Phase::LoggedIn
        || state.steam_id == 0 || state.launch_epoch == 0 || state.account == "demo" {
        return None;
    }
    let country = model::store_country(state.wallet.map(|w| w.1), state.country.trim())?;
    Some((state.steam_id, state.launch_epoch, state.connection_attempt,
        country.to_ascii_lowercase(), i18n::language().steam_name()))
}

const HOME_TTL: Duration = Duration::from_secs(60);
const MAX_HOME_PENDING: usize = 100;
const MAX_HOME_CACHED: usize = 256;

type EvidenceBatch = (Instant, HashMap<AppId, PlatformEvidence>);

/// One scoped, bounded batch at a time. Store::fetch owns repaint and weak
/// output delivery. Dropping this cache also drops the old result slot.
#[derive(Default)]
pub(super) struct HomePlatformCache {
    revision: u64,
    scope: Option<HomeScope>,
    cached: HashMap<AppId, (Instant, std::result::Result<PlatformEvidence, String>)>,
    pending: Vec<AppId>,
    flight: Option<(Vec<AppId>, Shared<EvidenceBatch>)>,
}

impl HomePlatformCache {
    pub(super) fn revision(&self) -> u64 { self.revision }

    /// Retain a monotonic presentation identity when dropping the old cache,
    /// even on a selection A -> B -> A before the next Home frame.
    pub(super) fn retire(&mut self) {
        *self = Self { revision: self.revision.saturating_add(1), ..Default::default() };
    }

    pub(super) fn sync(&mut self, scope: Option<HomeScope>) {
        if self.scope != scope {
            self.retire();
            self.scope = scope;
        }
    }

    fn settle(&mut self, now: Instant) {
        self.cached.retain(|_, (at, _)| now.saturating_duration_since(*at) < HOME_TTL);
        let snapshot = self.flight.as_ref().and_then(|(_, slot)| {
            match &*slot.lock().unwrap() {
                Load::Loading => None,
                Load::Ready((at, rows)) => Some(Ok((*at, rows.clone()))),
                Load::Failed(error) => Some(Err(error.clone())),
            }
        });
        let Some(result) = snapshot else { return; };
        let (ids, _) = self.flight.take().expect("snapshot had a flight");
        for id in ids {
            let (at, value) = match &result {
                Ok((at, rows)) if now.saturating_duration_since(*at) < HOME_TTL =>
                    (*at, Ok(rows.get(&id).copied().unwrap_or_default())),
                Ok(_) => continue, // even a late-accepted result already expired
                Err(error) => (now, Err(error.clone())),
            };
            self.cached.insert(id, (at, value));
        }
        while self.cached.len() > MAX_HOME_CACHED {
            let oldest = self.cached.iter().min_by_key(|(id, (at, _))| (*at, **id)).map(|(id, _)| *id);
            if let Some(id) = oldest { self.cached.remove(&id); } else { break; }
        }
    }

    pub(super) fn read(&mut self, selection: PlatformSelection, id: AppId, now: Instant,
        egui: &egui::Context) -> Option<std::result::Result<bool, String>>
    {
        if !selection.active() { return Some(Ok(true)); }
        self.scope.as_ref()?;
        if id == 0 { return Some(Ok(false)); }
        self.settle(now);
        if let Some((at, entry)) = self.cached.get(&id) {
            // Wake at expiry rather than keep an old affirmative indefinitely.
            egui.request_repaint_after(HOME_TTL.saturating_sub(now.saturating_duration_since(*at)));
            return match entry {
                Ok(proof) => selection.matches(*proof).map(Ok),
                Err(error) => Some(Err(error.clone())),
            };
        }
        if !self.pending.contains(&id)
            && self.flight.as_ref().is_none_or(|(ids, _)| !ids.contains(&id))
            && self.pending.len() < MAX_HOME_PENDING
        {
            self.pending.push(id);
        }
        None
    }

    pub(super) fn next_batch(&mut self, now: Instant) -> Option<Vec<AppId>> {
        self.settle(now);
        if self.scope.is_none() || self.flight.is_some() || self.pending.is_empty() { return None; }
        let count = self.pending.len().min(50);
        Some(self.pending.drain(..count).collect())
    }

    pub(super) fn attach(&mut self, ids: Vec<AppId>, output: Shared<EvidenceBatch>) {
        self.flight = Some((ids, output));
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

    fn ready_platform_lookup<F: std::future::Future>(future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        match future.as_mut().poll(&mut std::task::Context::from_waker(std::task::Waker::noop())) {
            std::task::Poll::Ready(ready) => ready,
            std::task::Poll::Pending => panic!("synthetic platform evidence must be ready"),
        }
    }

    #[test]
    fn platform_lookup_keeps_confirmed_linux_from_either_successful_batch() {
        use std::future::ready;
        let ids: Vec<AppId> = (1..=51).collect();
        let linux = PlatformSelection::from_mask(0b100);
        let windows = PlatformEvidence { windows: Some(true), ..Default::default() };
        let linux_proof = PlatformEvidence { linux: Some(true), ..Default::default() };
        for match_id in [1, 51] {
            let (proof, failure) = ready_platform_lookup(collect_platform_lookup(&ids, linux, |batch| {
                ready(if batch.contains(&match_id) {
                    // A row claimed by the wrong batch is not evidence even
                    // if that ID also belongs to the overall lookup.
                    let foreign = if match_id == 1 { 51 } else { 1 };
                    Ok(HashMap::from([(match_id, linux_proof), (foreign, linux_proof),
                        (2, windows), (3, PlatformEvidence::default())]))
                } else {
                    Err("other batch unavailable")
                })
            })).unwrap();
            assert_eq!(failure, Some("other batch unavailable"));
            let mut cards = vec![item(51), item(3), item(2), item(1)];
            retain_items(&mut cards, linux, &proof);
            assert_eq!(cards.iter().map(|row| row.app_id).collect::<Vec<_>>(), [match_id]);
            assert!(!cards[0].windows);
        }
    }

    #[test]
    fn platform_lookup_failure_is_not_an_empty_or_compatibility_verdict() {
        use std::future::ready;
        let ids: Vec<AppId> = (1..=51).collect();
        let linux = PlatformSelection::from_mask(0b100);
        for selection in [linux, PlatformSelection::from_mask(0b010)] {
            let filtered = ready_platform_lookup(collect_platform_lookup(&ids, selection, |batch| {
                ready(if batch.contains(&1) {
                    Ok(HashMap::from([
                        (1, PlatformEvidence { windows: Some(true), ..Default::default() }),
                        (2, PlatformEvidence { linux: Some(false), ..Default::default() }),
                        (3, PlatformEvidence::default()),
                    ]))
                } else {
                    Err("unresolved batch")
                })
            }));
            assert_eq!(filtered, Err("unresolved batch"));
        }
        let (proof, failure) = ready_platform_lookup(collect_platform_lookup(&ids, linux, |_| {
            ready(Ok::<_, &str>(HashMap::new()))
        })).unwrap();
        assert!(proof.is_empty() && failure.is_none());
    }

    #[test]
    fn partial_search_hydration_does_not_erase_another_platform() {
        let linux = PlatformSelection::from_mask(0b100);
        let mut proof = PlatformEvidence { windows: Some(true), mac: Some(false), linux: None };
        assert_eq!(linux.matches(proof), None);
        merge_search_platforms(&mut proof, PlatformEvidence { linux: Some(true), ..Default::default() });
        assert_eq!(linux.matches(proof), Some(true));
        assert_eq!(proof.windows, Some(true)); // The retained row still has its Windows witness.
        assert_eq!(proof.mac, Some(false));
        merge_search_platforms(&mut proof, PlatformEvidence { windows: Some(false), ..Default::default() });
        assert_eq!(proof.windows, Some(false)); // An explicit newer negative still wins.
        assert_eq!(proof.linux, Some(true));

        let rows = [item(5)];
        assert!(!has_confirmed_search_row(&rows, linux, &HashMap::from([(9, proof)])));
        assert!(has_confirmed_search_row(&rows, linux, &HashMap::from([(5, proof)])));
    }

    #[test]
    fn home_platform_batch_is_bounded_scoped_expiring_and_clearable() {
        let mut cache = HomePlatformCache::default();
        let gui = egui::Context::default();
        let now = Instant::now();
        let windows = PlatformSelection::from_mask(1);
        assert_eq!(cache.read(PlatformSelection::default(), 1, now, &gui), Some(Ok(true)));
        let scope = (7, 1, Some(2), "us".to_owned(), "english");
        cache.sync(Some(scope.clone()));
        let first_revision = cache.revision();
        cache.sync(Some(scope.clone()));
        assert_eq!(cache.revision(), first_revision);
        for id in 1..=120 {
            assert!(cache.read(windows, id, now, &gui).is_none());
        }
        assert_eq!(cache.pending.len(), 100);
        let ids = cache.next_batch(now).unwrap();
        assert_eq!(ids.len(), 50);
        let old = std::sync::Arc::new(std::sync::Mutex::new(Load::Loading));
        cache.attach(ids, old.clone());
        assert!(cache.next_batch(now).is_none());
        let flags = PlatformEvidence { windows: Some(true), ..Default::default() };
        *old.lock().unwrap() = Load::Ready((now, HashMap::from([(1, flags)])));
        assert_eq!(cache.read(windows, 1, now, &gui), Some(Ok(true)));
        assert!(cache.read(windows, 2, now, &gui).is_none());
        assert!(cache.read(windows, 1, now + HOME_TTL, &gui).is_none());
        cache.sync(Some((7, 2, Some(3), "us".to_owned(), "english")));
        assert!(cache.revision() > first_revision);
        let retired_revision = cache.revision();
        cache.retire(); // selection changes while Home is not rendering
        cache.retire(); // clearing and restoring the same mask is a new identity
        cache.sync(Some(scope));
        assert!(cache.revision() > retired_revision);
        assert!(cache.cached.is_empty() && cache.pending.is_empty() && cache.flight.is_none());
        assert!(cache.read(windows, 1, now, &gui).is_none());
        let ids = cache.next_batch(now).unwrap();
        cache.attach(ids, old);
        assert!(cache.read(windows, 1, now + HOME_TTL, &gui).is_none());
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

    #[test]
    fn browse_multi_platform_empty_projection_does_not_terminate_source_pagination() {
        fn card(app_id: AppId, name: &str, platforms: (bool, bool, bool), tags: Vec<u32>) -> QueryItem {
            QueryItem {
                app_id, name: name.to_owned(), header: String::new(), capsule: None,
                price: store::Price::default(), formatted_price: None, formatted_original: None,
                package_id: None, giftable: false, review_label: None, review_percent: 0,
                review_score: 0, review_count: 0, platforms, released: 0, tags,
                coming_soon: false, release_text: String::new(), is_free: false, demo: None,
                discount_ends: 0,
            }
        }

        // These are already ranked, tag-filtered and localized source pages.
        // Local platform projection must not rewrite the source collections.
        let first = [card(8, "Alpha", (true, false, false), vec![3, 7]),
            card(4, "Beta", (false, false, false), vec![3, 7])];
        let next = [card(5, "Jeu Linux", (false, false, true), vec![3, 7, 11]),
            card(2, "Jeu Windows", (true, false, false), vec![3, 7]),
            card(1, "Jeu macOS", (false, true, false), vec![3, 7, 13])];
        let first_page = || QueryPage { items: first.to_vec(), store_total: Some(3), next_start: Some(48) };
        let next_page = || QueryPage { items: next.to_vec(), store_total: Some(3), next_start: None };
        let both = PlatformSelection::default().toggle(2).toggle(1);
        let empty = filter_query_page(first_page(), both);
        assert!(empty.items.is_empty());
        assert_ne!(empty.store_total, Some(0));
        assert_eq!(empty.store_total, None);
        assert_eq!(empty.next_start, Some(48));

        let survivors = filter_query_page(next_page(), both);
        assert_eq!(survivors.items.iter().map(|row| row.app_id).collect::<Vec<_>>(), [5, 1]);
        assert_eq!(survivors.items[0].name, "Jeu Linux");
        assert_eq!(survivors.items[0].tags, [3, 7, 11]);
        assert_eq!(survivors.items[1].name, "Jeu macOS");
        assert_eq!(survivors.items[1].tags, [3, 7, 13]);
        assert_eq!(survivors.next_start, None);
        assert_eq!(survivors.store_total, None);

        let linux_only = filter_query_page(next_page(), both.toggle(1));
        assert_eq!(linux_only.items.iter().map(|row| row.app_id).collect::<Vec<_>>(), [5]);
        let cleared = filter_query_page(first_page(), both.toggle(1).toggle(2));
        assert_eq!(cleared.items.iter().map(|row| row.app_id).collect::<Vec<_>>(), [8, 4]);
        assert_eq!(cleared.store_total, Some(3));
        assert_eq!(cleared.next_start, Some(48));
    }

    #[test]
    fn m47r_deck_rating_is_not_native_linux_and_filter_return_retires_old_home_evidence() {
        use store::SteamDeckCompat;
        let candidates = [41, 23, 88, 37, 59];
        let ranks = [
            SteamDeckCompat::from_category(3),  // Deck verified, Windows only
            SteamDeckCompat::from_category(0),  // Deck unknown, native Linux
            SteamDeckCompat::from_category(2),  // Deck playable, OS evidence unavailable
            SteamDeckCompat::from_category(99), // Unrecognized, not verified
            SteamDeckCompat::from_category(1),  // Deck unsupported, native Linux
        ];
        assert_eq!(ranks, [
            SteamDeckCompat::Verified, SteamDeckCompat::Unknown, SteamDeckCompat::Playable,
            SteamDeckCompat::Unknown, SteamDeckCompat::Unsupported,
        ]);
        let linux_yes = PlatformEvidence { linux: Some(true), ..Default::default() };
        let windows_only = PlatformEvidence {
            windows: Some(true), linux: Some(false), ..Default::default()
        };
        let pending_proof = PlatformEvidence::default();
        let evidence = HashMap::from([
            (41, windows_only), (23, linux_yes), (88, pending_proof),
            (37, pending_proof), (59, linux_yes),
        ]);
        let source = SearchPage { items: candidates.into_iter().map(item).collect(),
            store_total: Some(31), ..Default::default() };
        let all = PlatformSelection::default();
        let linux = all.toggle(2);
        let windows = linux.toggle(2).toggle(0);
        let restored = windows.toggle(0).toggle(2);
        assert_eq!(restored, linux);
        assert_eq!(linux.matches(windows_only), Some(false));
        assert_eq!(linux.matches(pending_proof), None);
        let (visible, unknown) = project_search_window(source.clone(), linux, &evidence);
        assert_eq!(visible.items.iter().map(|item| item.app_id).collect::<Vec<_>>(), [23, 59]);
        assert!(unknown && visible.store_total.is_none());
        let (visible, _) = project_search_window(source.clone(), windows, &evidence);
        assert_eq!(visible.items.iter().map(|item| item.app_id).collect::<Vec<_>>(), [41]);
        let (cleared, unknown) = project_search_window(source, windows.toggle(0), &evidence);
        assert_eq!(cleared.items.iter().map(|item| item.app_id).collect::<Vec<_>>(), candidates);
        assert_eq!(cleared.store_total, Some(31));
        assert!(!unknown);

        let now = Instant::now();
        let gui = egui::Context::default();
        let mut home = HomePlatformCache::default();
        let scope = (7, 11, Some(2), "us".to_owned(), "english");
        home.sync(Some(scope.clone()));
        assert_eq!(home.read(linux, 41, now, &gui), None);
        let stale = std::sync::Arc::new(std::sync::Mutex::new(Load::Loading));
        let stale_ids = home.next_batch(now).unwrap();
        home.attach(stale_ids, stale.clone());
        let prior_revision = home.revision();
        // The GameMode owner's Store setters call retire on each selection change.
        home.retire();
        home.retire();
        home.sync(Some(scope));
        assert!(home.revision() > prior_revision);
        *stale.lock().unwrap() = Load::Ready((now, HashMap::from([(41, linux_yes)])));
        assert_eq!(home.read(restored, 41, now, &gui), None);
        assert_eq!(home.read(restored, 23, now, &gui), None);
        let fresh_ids = home.next_batch(now).unwrap();
        assert_eq!(fresh_ids, [41, 23]);
        home.attach(fresh_ids, std::sync::Arc::new(std::sync::Mutex::new(
            Load::Ready((now, HashMap::from([(41, windows_only), (23, linux_yes)]))),
        )));
        assert_eq!(home.read(restored, 41, now, &gui), Some(Ok(false)));
        assert_eq!(home.read(restored, 23, now, &gui), Some(Ok(true)));
    }
}
