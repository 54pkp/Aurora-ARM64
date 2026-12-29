//! Store browsing with filters, via Steam's `IStoreQueryService` (the same
//! query engine the Steam store's search and category pages use).

use crate::{Price, Result, StoreClient};
use model::AppId;
use serde::{Deserialize, Serialize};

const ASSETS: &str = "https://shared.akamai.steamstatic.com/store_item_assets/";

/// Sort orders. Numbers are Steam's (found by probing the API).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Sort {
    #[default]
    Popular,
    TopSellers,
    MostPlayed,
    NewAndTrending,
    TopRated,
    Name,
    Oldest,
}

impl Sort {
    pub const ALL: [Sort; 7] = [Sort::Popular, Sort::TopSellers, Sort::MostPlayed, Sort::NewAndTrending, Sort::TopRated, Sort::Name, Sort::Oldest];
    fn id(self) -> i32 {
        match self {
            Sort::Name => 1,
            Sort::Oldest => 2,
            Sort::TopSellers => 10,
            Sort::Popular => 11,
            Sort::MostPlayed => 13,
            Sort::NewAndTrending => 20,
            Sort::TopRated => 21,
        }
    }
    /// English label (translate with i18n).
    pub fn label(self) -> &'static str {
        match self {
            Sort::Popular => "Popular",
            Sort::TopSellers => "Top sellers",
            Sort::MostPlayed => "Most played",
            Sort::NewAndTrending => "New & trending",
            Sort::TopRated => "Top rated",
            Sort::Name => "Name",
            Sort::Oldest => "Oldest first",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Filters {
    pub sort: Sort,
    pub tags: Vec<u32>,
    pub exclude_tags: Vec<u32>,
    /// Minor units in the query's store currency; use query_under for local filtering.
    pub max_price: Option<u32>,
    pub only_discounted: bool,
    pub only_free: bool,
    pub games: bool,
    pub dlc: bool,
    pub software: bool,
    pub demos: bool,
    pub soundtracks: bool,
    pub coming_soon: bool,
    /// Minimum review score (1-9; 7 = "Mostly positive" and up).
    pub min_review_score: Option<u32>,
    pub hidden_descriptors: Vec<u32>,
}

impl Default for Filters {
    fn default() -> Self {
        Self {
            sort: Sort::Popular,
            tags: Vec::new(),
            exclude_tags: Vec::new(),
            max_price: None,
            only_discounted: false,
            only_free: false,
            games: true,
            dlc: false,
            software: false,
            demos: false,
            soundtracks: false,
            coming_soon: false,
            min_review_score: None,
            hidden_descriptors: vec![3, 4],
        }
    }
}

#[derive(Debug, Clone)]
pub struct QueryItem {
    pub app_id: AppId,
    pub name: String,
    pub header: String,
    pub capsule: Option<String>,
    pub price: Price,
    pub formatted_price: Option<String>,
    /// The price before the discount, as Steam formats it (sales only).
    pub formatted_original: Option<String>,
    pub package_id: Option<u32>,
    pub giftable: bool,
    pub review_label: Option<String>,
    pub review_percent: u32,
    pub review_score: u32,
    /// How many reviews.
    pub review_count: u64,
    pub platforms: (bool, bool, bool),
    /// Release date (unix seconds), 0 if unknown.
    pub released: u64,
    /// Steam's top user tags (ids), most applied first.
    pub tags: Vec<u32>,
    /// Not out yet.
    pub coming_soon: bool,
    /// When an unreleased game is due, as Steam shows it ("Q1 2027",
    /// "Dec 2026", "To be announced"); empty if released.
    pub release_text: String,
    pub is_free: bool,
    /// Its demo, if it has one.
    pub demo: Option<AppId>,
    /// When the discount ends (unix seconds, 0 = no end date or no discount).
    pub discount_ends: u64,
}

/// Maximum number of items requested per `IStoreQueryService/Query` page.
pub const MAX_QUERY_COUNT: u32 = 100;

/// Clamp a requested page limit into `[0, MAX_QUERY_COUNT]`.
pub fn clamp_limit(limit: u32) -> u32 {
    limit.min(MAX_QUERY_COUNT)
}

/// Compute `(start, count)` for a 0-based page index without offset overflow.
///
/// `page = 0` maps to `start = 0`; `limit` is clamped to [`MAX_QUERY_COUNT`],
/// and large `page * count` saturates at `u32::MAX`.
pub fn page_window(page: u32, limit: u32) -> (u32, u32) {
    let count = clamp_limit(limit);
    (page.saturating_mul(count), count)
}

/// Compute `(start, count)` for a 1-based page number without underflow or overflow.
///
/// `page = 0` safely clamps to the first page (`start = 0`).
pub fn page_window_1based(page: u32, limit: u32) -> (u32, u32) {
    page_window(page.saturating_sub(1), limit)
}

/// Advance a pagination offset safely without `u32` overflow.
pub fn next_offset(start: u32, count: u32) -> u32 {
    start.saturating_add(clamp_limit(count))
}

// MIT port of SteamInRust 80754ac6 / efe5e1d0, copyright 2026 SteamInRust contributors.
// Steam does not support max_price_cents in this query. Keep the real
// discount field; local price filtering must use the bounded cursor API.
fn price_filters(f: &Filters) -> serde_json::Map<String, serde_json::Value> {
    let mut price = serde_json::Map::new();
    if f.only_discounted { price.insert("min_discount_percent".into(), 1.into()); }
    if f.only_free { price.insert("only_free_items".into(), true.into()); }
    price
}

fn query_contract_error(reason: &'static str) -> crate::Error {
    crate::Error::Json(<serde_json::Error as serde::de::Error>::custom(reason))
}

fn build_query_input(f: &Filters, start: u32, count: u32, language: &str, country: &str) -> serde_json::Value {
    let mut filters = serde_json::json!({
        "released_only": !f.coming_soon,
        "coming_soon_only": f.coming_soon,
        "type_filters": {
            "include_games": f.games,
            "include_dlc": f.dlc,
            "include_software": f.software,
            "include_demos": f.demos,
            "include_soundtracks": f.soundtracks,
        },
        "content_descriptors_excluded": f.hidden_descriptors,
    });
    if !f.tags.is_empty() {
        filters["tagids_must_match"] = f.tags.iter().map(|t| serde_json::json!({ "tagids": [t] })).collect();
    }
    if !f.exclude_tags.is_empty() {
        filters["tagids_exclude"] = serde_json::json!(f.exclude_tags);
    }
    let price = price_filters(f);
    if !price.is_empty() {
        filters["price_filters"] = price.into();
    }
    if let Some(min) = f.min_review_score {
        filters["review_score_filter"] = serde_json::json!({ "review_score_min": min.clamp(1, 9) });
    }
    serde_json::json!({
        "query_name": "Aurora",
        "query": { "start": start, "count": clamp_limit(count), "sort": f.sort.id(), "filters": filters },
        "context": { "language": language, "country_code": country.to_uppercase() },
        "data_request": { "include_basic_info": true, "include_assets": true, "include_reviews": true, "include_platforms": true, "include_release": true, "include_tag_count": 12 }
    })
}

/// Optional fields preserve missing/null values separately from explicit false.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlatformEvidence {
    pub windows: Option<bool>,
    pub mac: Option<bool>,
    pub linux: Option<bool>,
}

impl PlatformEvidence {
    /// Legacy tuple consumers only get affirmative signals; an omitted object
    /// must never look like a Windows-only release.
    pub fn positive(self) -> (bool, bool, bool) {
        (self.windows == Some(true), self.mac == Some(true), self.linux == Some(true))
    }
}

pub type SearchPlatformEvidence = (SearchPage, std::collections::HashMap<AppId, PlatformEvidence>);

/// A server total is not the number of rows in a truncated page. Tags never
/// become launchable application IDs even when their numeric IDs collide.
#[derive(Debug, Clone, Default)]
pub struct SearchPage {
    pub items: Vec<crate::Item>,
    pub store_total: Option<u64>,
    pub tag_ids: Vec<u32>,
    pub spellcheck_suggestions: Vec<String>,
    // Only the SearchSuggestions response can attest this ordered prefix.
    // Other Store services and synthetic/default pages do not mint it.
    pub suggestion_window: Option<SuggestionWindow>,
}

#[derive(Debug, Clone)]
pub struct SuggestionWindow {
    requested: u32,
    raw_apps: Vec<(AppId, AppId)>,
    decoded_apps: Vec<AppId>,
    raw_total: Option<u64>,
    // Public app metadata from this ranked response only, no account data.
    observed_tags: std::sync::Arc<std::collections::HashMap<AppId, Vec<u32>>>,
}

impl SearchPage {
    /// Remove observed matches of the current account's exclusions locally.
    /// A nonempty filter may not reuse the unfiltered server count. Top tags
    /// are a bounded positive witness, never proof of a full server filter.
    /// Returns whether any rows were withheld for missing/ambiguous evidence.
    pub fn project_account_excluded_tags(&mut self, sorted_excluded: &[u32]) -> bool {
        if sorted_excluded.is_empty() {
            return false;
        }
        if !(self.items.is_empty() && self.store_total == Some(0)) {
            self.store_total = None;
        }
        let witness = self.suggestion_window.as_ref().map(|window| &window.observed_tags);
        let mut withheld_unknown = false;
        self.items.retain(|item| match witness.and_then(|tags| tags.get(&item.app_id)) {
            Some(ids) => !ids.iter().any(|id| sorted_excluded.binary_search(id).is_ok()),
            None => {
                withheld_unknown = true;
                false
            }
        });
        withheld_unknown
    }

    /// Expand the actual bounded suggestion limit, never invent an offset.
    pub fn next_suggestion_limit(&self) -> Option<u32> {
        let window = self.suggestion_window.as_ref()?;
        (window.requested > 0 && window.requested < MAX_QUERY_COUNT
            && !window.raw_apps.is_empty()
            && window.raw_total.map_or(window.raw_apps.len() == window.requested as usize,
                |total| total > window.raw_apps.len() as u64))
            .then(|| window.requested.saturating_add(19).min(MAX_QUERY_COUNT))
    }

    /// Exact raw ordered app prefix (including duplicates), decoded unique
    /// prefix, and current platform-filtered result prefix must all survive.
    /// Some(true) means a real visible-provider increment; Some(false) means
    /// a valid but exhausted extension. None forbids concatenating the replies.
    pub fn verified_suggestion_growth(&self, expanded: &Self, requested: u32) -> Option<bool> {
        let old = self.suggestion_window.as_ref()?;
        let new = expanded.suggestion_window.as_ref()?;
        if self.next_suggestion_limit() != Some(requested) || new.requested != requested
            || !new.raw_apps.starts_with(&old.raw_apps)
            || !new.decoded_apps.starts_with(&old.decoded_apps)
            || expanded.items.len() < self.items.len()
            || !self.items.iter().zip(&expanded.items).all(|(a,b)| a.app_id == b.app_id)
        {
            return None;
        }
        Some(new.raw_apps.len() > old.raw_apps.len()
            && expanded.items.len() > self.items.len())
    }
}

#[derive(Serialize)]
struct SuggestionsContext<'a> { language: &'a str, country_code: String }
#[derive(Serialize)]
struct SuggestionsTypes { include_apps: bool, include_software: bool }
#[derive(Serialize)]
struct SuggestionsFilters<'a> { type_filters: SuggestionsTypes, content_descriptors_excluded: &'a [u32] }
// Local official StoreItem loader's bounded top-tag request. Item tags are
// public result metadata. Never put account exclusion IDs in the HTTP request.
const SUGGESTION_TAG_LIMIT: usize = 20;
#[derive(Serialize)]
struct SuggestionsData {
    include_basic_info: bool,
    include_assets: bool,
    include_platforms: bool,
    include_tag_count: usize,
}
#[derive(Serialize)]
struct SuggestionsRequest<'a> {
    query_name: &'static str,
    context: SuggestionsContext<'a>,
    search_term: &'a str,
    max_results: u32,
    filters: SuggestionsFilters<'a>,
    data_request: SuggestionsData,
    use_spellcheck: bool,
    search_tags: bool,
    search_creators: bool,
}

impl StoreClient {
    // StoreQuery.SearchSuggestions#1's WebAPI projection; no CM session is owned by this crate.
    fn suggestions_request(&self, term: &str, limit: u32, excluded: &[u32]) -> Result<reqwest::RequestBuilder> {
        let input = SuggestionsRequest {
            query_name: "SearchStore.FetchSearchSuggestions",
            context: SuggestionsContext { language: &self.language, country_code: self.country.to_ascii_uppercase() },
            search_term: term, max_results: clamp_limit(limit),
            filters: SuggestionsFilters { type_filters: SuggestionsTypes { include_apps: true, include_software: true }, content_descriptors_excluded: excluded },
            data_request: SuggestionsData {
                include_basic_info: true, include_assets: true, include_platforms: true,
                include_tag_count: SUGGESTION_TAG_LIMIT,
            },
            use_spellcheck: true, search_tags: true, search_creators: false,
        };
        Ok(self.http()?.get("https://api.steampowered.com/IStoreQueryService/SearchSuggestions/v1/")
            .query(&[("input_json", serde_json::to_string(&input)?)]))
    }

    /// Never downgrade a descriptor-filtered lookup to an unfiltered endpoint.
    pub async fn search_suggestions(&self, term: &str, limit: u32, excluded: &[u32]) -> Result<SearchPage> {
        self.search_suggestions_with_platforms(term, limit, excluded).await.map(|(page, _)| page)
    }

    pub async fn search_suggestions_with_platforms(&self, term: &str, limit: u32, excluded: &[u32]) -> Result<SearchPlatformEvidence> {
        if term.trim().is_empty() {
            return Ok((SearchPage { store_total: Some(0), ..Default::default() }, Default::default()));
        }
        let Some(term) = crate::sanitize_search_term(term).filter(|_| limit > 0) else {
            return Ok((SearchPage::default(), Default::default()));
        };
        let requested = clamp_limit(limit);
        let body = self.suggestions_request(term, requested, excluded)?
            .send().await?.error_for_status()?.bytes().await?;
        decode_suggestion_response(&body, requested)
    }
}

#[cfg(test)]
#[test]
fn w52_suggestion_tag_evidence_is_ranked_exact_app_and_local_only() {
    let row = |id, tags| serde_json::json!({"id":id,"appid":id,"item_type":0,"name":"Fake","tags":tags});
    let response = serde_json::json!({"response":{
        "metadata":{"total_matching_records":200},
        "store_items":[
            row(9, serde_json::json!([{"tagid":7}])),
            row(8, serde_json::json!([{"tagid":"11"}])),
            row(7, serde_json::json!([])),
            row(6, serde_json::Value::Null),
            row(5, serde_json::json!([{"tagid":0}])),
            row(4, serde_json::json!([{"tagid":11}])),
            row(4, serde_json::json!([{"tagid":13}])),
            {"id":3,"appid":2,"item_type":0,"name":"Conflict","tags":[{"tagid":7}]},
            {"id":10,"appid":8,"item_type":1,"name":"Package","tags":[{"tagid":7}]}
        ],
        "ids":[{"tagid":8}]
    }}).to_string();
    let (page, _) = decode_suggestion_response(response.as_bytes(), 19).unwrap();
    let ids = |page: &SearchPage| page.items.iter().map(|item| item.app_id).collect::<Vec<_>>();
    let mut left = page.clone();
    assert!(left.project_account_excluded_tags(&[7]));
    assert_eq!(ids(&left), [8, 7]);
    assert_eq!(left.store_total, None);
    assert_eq!(left.next_suggestion_limit(), Some(38));
    let mut same_size = page.clone();
    assert!(same_size.project_account_excluded_tags(&[11]));
    assert_eq!(ids(&same_size), [9, 7]);
    let mut explicit_empty = page.clone();
    assert!(!explicit_empty.project_account_excluded_tags(&[]));
    assert_eq!(ids(&explicit_empty), ids(&page));
    assert_eq!(explicit_empty.store_total, Some(200));

    let client = StoreClient::default();
    let request = client.suggestions_request("portal", 19, &[3, 4]).unwrap().build().unwrap();
    let (_, input) = request.url().query_pairs().find(|(key, _)| key == "input_json").unwrap();
    let input: serde_json::Value = serde_json::from_str(&input).unwrap();
    assert_eq!(input["data_request"]["include_tag_count"], SUGGESTION_TAG_LIMIT);
    assert_eq!(input["filters"]["content_descriptors_excluded"], serde_json::json!([3, 4]));
    assert!(input["filters"].get("tagids_exclude").is_none());
}

#[cfg(test)]
fn decode_suggestions(r: RawResponse) -> SearchPage {
    decode_suggestions_with_platforms(r).0
}

/// Decode the exact wire response for the caller's actual requested
/// suggestion limit. Also useful for offline replay of the same contract.
pub fn decode_suggestion_response(body: &[u8], requested: u32) -> Result<SearchPlatformEvidence> {
    let envelope: Envelope = serde_json::from_slice(body)?;
    Ok(decode_suggestion_window(envelope.response, requested))
}

fn decode_suggestion_window(r: RawResponse, requested: u32) -> SearchPlatformEvidence {
    // Capture raw app identity before decode drops invalid/duplicate rows,
    // before PlatformCatalog projects the current platform entitlement.
    let raw_apps: Vec<_> = r.store_items.iter().filter(|item| item.item_type == 0)
        .map(|item| (item.id, item.appid)).collect();
    let valid_window = requested > 0 && requested <= MAX_QUERY_COUNT && raw_apps.len() <= requested as usize;
    let observed_tags = valid_window.then(|| suggestion_app_tags(&r.store_items));
    let (mut page, evidence) = decode_suggestions_with_platforms(r);
    if let Some(observed_tags) = observed_tags {
        page.suggestion_window = Some(SuggestionWindow {
            requested, raw_apps, decoded_apps: page.items.iter().map(|item| item.app_id).collect(),
            raw_total: page.store_total, observed_tags: observed_tags.into(),
        });
    }
    (page, evidence)
}

fn suggestion_app_tags(rows: &[RawItem]) -> std::collections::HashMap<AppId, Vec<u32>> {
    let mut by_app = std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    for row in rows.iter().filter(|row| row.item_type == 0) {
        let id = row.resolved_app_id();
        if row.id != 0 && row.appid != 0 && row.id != row.appid {
            // An inconsistent route identity cannot authorize either of its IDs.
            for ambiguous in [row.id, row.appid] {
                seen.insert(ambiguous);
                by_app.remove(&ambiguous);
            }
            continue;
        }
        if !seen.insert(id) {
            by_app.remove(&id);
            continue;
        }
        if id == 0 || row.name.is_empty() || row.success.as_ref().is_some_and(|value| {
            suggestion_numeric_id(value) != Some(1)
        }) {
            continue;
        }
        if let Some(ids) = &row.suggestion_tags {
            by_app.insert(id, ids.clone());
        }
    }
    by_app
}

fn decode_suggestions_with_platforms(mut r: RawResponse) -> SearchPlatformEvidence {
    let (store_total, spellcheck_suggestions) = r.metadata
        .map(|m| (m.total_matching_records, m.spellcheck_suggestions)).unwrap_or_default();
    let mut tag_ids: Vec<u32> = r.ids.into_iter().filter_map(|id| id.tagid).filter(|id| *id != 0).collect();
    for row in &r.store_items {
        if row.item_type == 4 && row.id != 0 { tag_ids.push(row.id); }
    }
    let mut tags_seen = std::collections::HashSet::new();
    tag_ids.retain(|id| tags_seen.insert(*id));
    r.store_items.retain(|row| row.item_type == 0);
    let evidence = decode_platform_evidence(&r.store_items);
    let mut seen = std::collections::HashSet::new();
    let items = decode_store_items(r.store_items).into_iter().filter(|i| seen.insert(i.app_id))
        .map(|i| crate::Item { app_id: i.app_id, name: i.name, header: i.header, large: i.capsule,
            price: i.price, windows: evidence.get(&i.app_id).is_some_and(|p| p.windows == Some(true)) }).collect();
    (SearchPage { items, store_total, tag_ids, spellcheck_suggestions, suggestion_window: None }, evidence)
}

fn decode_query_response(resp: Envelope) -> (Vec<QueryItem>, Option<u64>) {
    let total = resp.response.metadata.and_then(|m| m.total_matching_records);
    let mut items = decode_store_items(resp.response.store_items);
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    items.retain(|i| seen.insert(i.app_id));
    (items, total)
}

/// One server query window. The total is absent if Steam omitted it; the next
/// offset belongs to the source window, not the visible or unique row count.
#[derive(Debug, Default)]
pub struct QueryPage {
    pub items: Vec<QueryItem>,
    pub store_total: Option<u64>,
    pub next_start: Option<u32>,
}

fn decode_query_page(resp: Envelope, start: u32, count: u32) -> Result<QueryPage> {
    let raw_count = resp.response.store_items.len();
    if raw_count > count as usize {
        return Err(query_contract_error("oversized store query window"));
    }
    let (items, store_total) = decode_query_response(resp);
    let next_start = start.checked_add(count).filter(|next| {
        count != 0 && store_total.map_or(raw_count == count as usize, |total| u64::from(*next) < total)
    });
    Ok(QueryPage { items, store_total, next_start })
}

impl StoreClient {
    /// Compatibility for list consumers. Pagers should use query_page to
    /// distinguish an absent total from a real zero.
    pub async fn query(&self, f: &Filters, start: u32, count: u32) -> Result<(Vec<QueryItem>, u64)> {
        let page = self.query_page(f, start, count).await?;
        Ok((page.items, page.store_total.unwrap_or(0)))
    }

    pub async fn query_page(&self, f: &Filters, start: u32, count: u32) -> Result<QueryPage> {
        let count = clamp_limit(count);
        if count == 0 {
            return Ok(QueryPage::default());
        }
        if f.max_price.is_some() { return Err(query_contract_error("use query_under for a price limit")); }
        decode_query_page(self.query_raw(f, start, count).await?, start, count)
    }

    async fn query_raw(&self, f: &Filters, start: u32, count: u32) -> Result<Envelope> {
        let input = build_query_input(f, start, count, &self.language, &self.country);
        let resp: Envelope = self
            .http()?
            .get("https://api.steampowered.com/IStoreQueryService/Query/v1/")
            .query(&[("input_json", input.to_string())])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp)
    }

    // Scan no more than eight source windows per user page, and ask for no
    // more rows than the remaining capacity. A window may omit entries or
    // contain duplicate/bad app IDs; advance by the requested count, never
    // by the filtered list index. This avoids inventing a cursor within a
    // sparse response. Totals after local filtering are intentionally unknown.
    pub async fn query_under(&self, f: &Filters, start: u32, count: u32) -> Result<(Vec<QueryItem>, Option<u32>)> {
        let max = f.max_price.ok_or_else(|| query_contract_error("price limit required"))?;
        let count = clamp_limit(count);
        if count == 0 { return Ok((Vec::new(), None)); }
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut at = start;
        for _ in 0..8 {
            let remaining = count.saturating_sub(out.len() as u32);
            if remaining == 0 { return Ok((out, Some(at))); }
            let resp = self.query_raw(f, at, remaining).await?;
            let total = resp.response.metadata.as_ref().and_then(|m| m.total_matching_records);
            let raw_count = resp.response.store_items.len();
            if raw_count > remaining as usize {
                return Err(query_contract_error("oversized store query window"));
            }
            for item in decode_query_response(resp).0 {
                if price_within(&item, max) && seen.insert(item.app_id) { out.push(item); }
            }
            let Some(next) = at.checked_add(remaining) else { return Ok((out, None)); };
            if total.is_some_and(|n| u64::from(next) >= n) || raw_count == 0 && total.is_none()
            {
                return Ok((out, None));
            }
            at = next;
            if out.len() == count as usize { break; }
        }
        Ok((out, Some(at)))
    }
}

fn price_within(item: &QueryItem, max: u32) -> bool {
    if item.coming_soon { return false; }
    if item.is_free { return item.price.final_.is_none_or(|n| n == 0); }
    let purchase_evidence = item.package_id.is_some()
        || item.formatted_price.as_deref().is_some_and(|s| !s.trim().is_empty());
    purchase_evidence && item.price.final_.is_some_and(|n| n <= u64::from(max))
}

const ITEMS_CHUNK_SIZE: usize = 50;
const MISSING_RETRY_CHUNK_SIZE: usize = 25;
const MAX_CHUNK_ATTEMPTS: usize = 2;

impl StoreClient {
    async fn items_batch_raw(&self, chunk: &[AppId]) -> Result<Vec<RawItem>> {
        let input = serde_json::json!({
            "ids": chunk.iter().map(|id| serde_json::json!({ "appid": id })).collect::<Vec<_>>(),
            "context": { "language": self.language, "country_code": self.country.to_uppercase() },
            "data_request": { "include_basic_info": true, "include_assets": true, "include_reviews": true, "include_platforms": true, "include_release": true, "include_tag_count": 12 }
        });
        let resp: GetItems = self
            .http()?
            .get("https://api.steampowered.com/IStoreBrowseService/GetItems/v1/")
            .query(&[("input_json", input.to_string())])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp.response.store_items)
    }

    async fn items_batch(&self, chunk: &[AppId]) -> Result<Vec<QueryItem>> {
        Ok(decode_store_items(self.items_batch_raw(chunk).await?))
    }

    /// Positive/explicit-negative witnesses from the existing GetItems
    /// response, never an ownership or license lookup. Scope the returned
    /// evidence to the requested AppIDs; at most 50 IDs per call.
    pub async fn item_platform_evidence(&self, ids: &[AppId])
        -> Result<std::collections::HashMap<AppId, PlatformEvidence>>
    {
        let mut requested = std::collections::HashSet::new();
        let batch: Vec<_> = ids.iter().copied().filter(|id| *id != 0 && requested.insert(*id))
            .take(ITEMS_CHUNK_SIZE).collect();
        if batch.is_empty() { return Ok(Default::default()); }
        let mut evidence = decode_platform_evidence(&self.items_batch_raw(&batch).await?);
        evidence.retain(|id, _| requested.contains(id));
        Ok(evidence)
    }

    /// Cards (price, art, reviews) for specific apps, e.g. a wishlist.
    pub async fn items(&self, ids: &[AppId]) -> Result<Vec<QueryItem>> {
        self.items_progressive(ids, || false, |_| {}).await
    }

    /// Progressively hydrate cards in caller input order, invoking `on_chunk`
    /// after each batch succeeds and stopping early if `should_cancel` returns `true`.
    pub async fn items_progressive<C, S>(
        &self,
        ids: &[AppId],
        should_cancel: C,
        on_chunk: S,
    ) -> Result<Vec<QueryItem>>
    where
        C: Fn() -> bool + Send,
        S: FnMut(Vec<QueryItem>) + Send,
    {
        fetch_items_chunked_progressive(
            ids,
            ITEMS_CHUNK_SIZE,
            MISSING_RETRY_CHUNK_SIZE,
            |batch| async move { self.items_batch(&batch).await },
            should_cancel,
            on_chunk,
        )
        .await
    }

    /// Names and art for packages (cart lines are packages, not apps).
    /// (package id, name, header art, first app in it) for each package.
    pub async fn packages(&self, ids: &[u32]) -> Result<Vec<(u32, String, String, AppId)>> {
        let mut unique = Vec::with_capacity(ids.len());
        let mut seen = std::collections::HashSet::with_capacity(ids.len());
        for &id in ids {
            if id != 0 && seen.insert(id) {
                unique.push(id);
            }
        }
        if unique.is_empty() {
            return Ok(Vec::new());
        }
        let input = serde_json::json!({
            "ids": unique.iter().map(|id| serde_json::json!({ "packageid": id })).collect::<Vec<_>>(),
            "context": { "language": self.language, "country_code": self.country.to_uppercase() },
            "data_request": { "include_assets": true }
        });
        let resp: GetPackages = self
            .http()?
            .get("https://api.steampowered.com/IStoreBrowseService/GetItems/v1/")
            .query(&[("input_json", input.to_string())])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(decode_packages(resp.response.store_items))
    }
}

fn resolve_asset_url(fmt: Option<&str>, file: Option<&str>) -> Option<String> {
    let fmt = fmt?.trim().trim_start_matches('/');
    let file = file?.trim().trim_start_matches('/');
    if fmt.is_empty() || file.is_empty() || fmt.contains("..") || file.contains("..") {
        return None;
    }
    let path = fmt.replace("${FILENAME}", file);
    if path.contains("..") {
        return None;
    }
    crate::html::valid_http_url(&format!("{ASSETS}{path}"))
}

fn decode_packages(raw: Vec<RawPackage>) -> Vec<(u32, String, String, AppId)> {
    raw.into_iter()
        .filter_map(|p| {
            let pkg_id = if p.id != 0 { p.id } else { p.packageid };
            if pkg_id == 0 {
                return None;
            }
            let first_app = p.included_appids.iter().copied().find(|&id| id != 0).unwrap_or(0);
            let art = p
                .assets
                .as_ref()
                .and_then(|a| resolve_asset_url(a.asset_url_format.as_deref(), a.header.as_deref()))
                .unwrap_or_else(|| model::art::header(first_app));
            Some((pkg_id, p.name, art, first_app))
        })
        .collect()
}

#[derive(Deserialize)]
struct GetItems {
    response: RawResponse,
}

#[derive(Deserialize)]
struct GetPackages {
    response: RawPackages,
}

#[derive(Deserialize)]
struct RawPackages {
    #[serde(default, deserialize_with = "null_default")]
    store_items: Vec<RawPackage>,
}

#[derive(Deserialize)]
struct RawPackage {
    /// Steam answers with the package id in `id` (older answers: `packageid`).
    #[serde(default, deserialize_with = "u32_string_or_num")]
    id: u32,
    #[serde(default, deserialize_with = "u32_string_or_num")]
    packageid: u32,
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    assets: Option<RawAssets>,
    #[serde(default, deserialize_with = "vec_u32_string_or_num")]
    included_appids: Vec<AppId>,
}

fn decode_platform_evidence(raw: &[RawItem]) -> std::collections::HashMap<AppId, PlatformEvidence> {
    let mut evidence = std::collections::HashMap::new();
    let mut conflicted = std::collections::HashSet::new();
    for row in raw {
        let id = row.resolved_app_id();
        if row.item_type != 0 || id == 0 || (row.appid == 0 && row.name.is_empty())
            || (row.id != 0 && row.appid != 0 && row.id != row.appid) || conflicted.contains(&id)
        {
            continue;
        }
        let flags = row.platform_evidence();
        if evidence.get(&id).is_some_and(|old| *old != flags) {
            evidence.remove(&id);
            conflicted.insert(id);
        } else {
            evidence.insert(id, flags);
        }
    }
    evidence
}

fn decode_store_items(raw: Vec<RawItem>) -> Vec<QueryItem> {
    let evidence = decode_platform_evidence(&raw);
    raw.into_iter()
        .filter_map(|i| {
            let app_id = i.resolved_app_id();
            if app_id == 0 || (i.appid == 0 && i.name.is_empty()) {
                return None;
            }
            let exact_app = i.item_type == 0 && (i.id == 0 || i.appid == 0 || i.id == i.appid);
            let mut decoded = QueryItem::from(i);
            decoded.platforms = if exact_app {
                evidence.get(&app_id).copied().unwrap_or_default().positive()
            } else {
                (false, false, false)
            };
            Some(decoded)
        })
        .collect()
}

async fn fetch_items_chunked_progressive<F, Fut, C, S>(
    ids: &[AppId],
    chunk_size: usize,
    retry_chunk_size: usize,
    mut fetch_batch: F,
    should_cancel: C,
    mut on_chunk: S,
) -> Result<Vec<QueryItem>>
where
    F: FnMut(Vec<AppId>) -> Fut,
    Fut: std::future::Future<Output = Result<Vec<QueryItem>>>,
    C: Fn() -> bool,
    S: FnMut(Vec<QueryItem>),
{
    let mut unique = Vec::with_capacity(ids.len());
    let mut seen_req = std::collections::HashSet::with_capacity(ids.len());
    for &id in ids {
        if id != 0 && seen_req.insert(id) {
            unique.push(id);
        }
    }
    if unique.is_empty() || should_cancel() {
        return Ok(Vec::new());
    }

    let chunk_size = chunk_size.max(1);
    let retry_chunk_size = retry_chunk_size.max(1);
    let mut by_id: std::collections::HashMap<AppId, QueryItem> = std::collections::HashMap::with_capacity(unique.len());
    let mut failed_ids: std::collections::HashSet<AppId> = std::collections::HashSet::new();
    let mut queue: std::collections::VecDeque<Vec<AppId>> = unique.chunks(chunk_size).map(|c| c.to_vec()).collect();
    let mut last_err: Option<crate::Error> = None;
    let mut cancelled = false;

    while let Some(batch) = queue.pop_front() {
        if should_cancel() {
            cancelled = true;
            break;
        }
        let mut attempt_res = None;
        for _ in 0..MAX_CHUNK_ATTEMPTS {
            if should_cancel() {
                cancelled = true;
                break;
            }
            match fetch_batch(batch.clone()).await {
                Ok(items) => {
                    attempt_res = Some(Ok(items));
                    break;
                }
                Err(e) => {
                    attempt_res = Some(Err(e));
                }
            }
        }
        if cancelled || should_cancel() {
            cancelled = true;
            break;
        }
        let Some(res) = attempt_res else {
            break;
        };
        match res {
            Ok(items) => {
                let mut fresh = Vec::new();
                for item in items {
                    if item.app_id != 0 && seen_req.contains(&item.app_id) && !by_id.contains_key(&item.app_id) {
                        fresh.push(item.clone());
                        by_id.insert(item.app_id, item);
                    }
                }
                if !fresh.is_empty() {
                    on_chunk(fresh);
                }
            }
            Err(e) => {
                if batch.len() > 1 {
                    let mid = batch.len() / 2;
                    let (left, right) = batch.split_at(mid);
                    queue.push_front(right.to_vec());
                    queue.push_front(left.to_vec());
                } else {
                    if let Some(&id) = batch.first() {
                        failed_ids.insert(id);
                    }
                    last_err = Some(e);
                }
            }
        }
    }

    // If the server silently omitted some IDs from larger batches, retry the missing IDs once
    // in smaller chunks so truncated responses don't leave entries unhydrated.
    if !cancelled && !should_cancel() {
        let missing: Vec<AppId> = unique
            .iter()
            .copied()
            .filter(|id| !by_id.contains_key(id) && !failed_ids.contains(id))
            .collect();
        if !missing.is_empty() && (!by_id.is_empty() || last_err.is_none()) {
            for chunk in missing.chunks(retry_chunk_size) {
                if should_cancel() {
                    cancelled = true;
                    break;
                }
                if let Ok(items) = fetch_batch(chunk.to_vec()).await {
                    if should_cancel() {
                        cancelled = true;
                        break;
                    }
                    let mut fresh = Vec::new();
                    for item in items {
                        if item.app_id != 0 && seen_req.contains(&item.app_id) && !by_id.contains_key(&item.app_id) {
                            fresh.push(item.clone());
                            by_id.insert(item.app_id, item);
                        }
                    }
                    if !fresh.is_empty() {
                        on_chunk(fresh);
                    }
                }
            }
        }
    }

    if !cancelled && by_id.is_empty() {
        if let Some(err) = last_err {
            return Err(err);
        }
    }

    let mut out = Vec::with_capacity(by_id.len());
    for id in unique {
        if let Some(item) = by_id.remove(&id) {
            out.push(item);
        }
    }
    Ok(out)
}

fn null_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn opt_u64_string_or_num<'de, D>(d: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StrOrNum {
        Num(u64),
        Str(String),
    }
    Ok(match Option::<StrOrNum>::deserialize(d)? {
        Some(StrOrNum::Num(n)) => Some(n),
        Some(StrOrNum::Str(s)) => s.trim().parse::<u64>().ok(),
        None => None,
    })
}

fn u64_string_or_num<'de, D>(d: D) -> std::result::Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(opt_u64_string_or_num(d)?.unwrap_or(0))
}

fn opt_u32_string_or_num<'de, D>(d: D) -> std::result::Result<Option<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(opt_u64_string_or_num(d)?.and_then(|n| u32::try_from(n).ok()))
}

fn u32_string_or_num<'de, D>(d: D) -> std::result::Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(opt_u32_string_or_num(d)?.unwrap_or(0))
}

fn opt_u8_discount_str_or_num<'de, D>(d: D) -> std::result::Result<Option<u8>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StrOrNum {
        Num(i64),
        Str(String),
    }
    Ok(match Option::<StrOrNum>::deserialize(d)? {
        Some(StrOrNum::Num(n)) => Some(n.clamp(0, 100) as u8),
        Some(StrOrNum::Str(s)) => s.trim().parse::<i64>().ok().map(|n| n.clamp(0, 100) as u8),
        None => None,
    })
}

fn vec_u32_string_or_num<'de, D>(d: D) -> std::result::Result<Vec<u32>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Item {
        Num(u64),
        Str(String),
    }
    let Some(items) = Option::<Vec<Option<Item>>>::deserialize(d)? else {
        return Ok(Vec::new());
    };
    Ok(items
        .into_iter()
        .flatten()
        .filter_map(|item| match item {
            Item::Num(n) => u32::try_from(n).ok(),
            Item::Str(s) => s.trim().parse::<u32>().ok(),
        })
        .collect())
}

impl From<RawItem> for QueryItem {
    fn from(i: RawItem) -> Self {
        let app_id = i.resolved_app_id();
        let platforms = i.platform_evidence().positive();
        let asset = |file: &Option<String>| -> Option<String> {
            let fmt = i.assets.as_ref()?.asset_url_format.as_deref();
            resolve_asset_url(fmt, file.as_deref())
        };
        let assets = i.assets.as_ref();
        let header = assets.and_then(|a| asset(&a.header)).unwrap_or_else(|| model::art::header(app_id));
        let capsule = assets.and_then(|a| asset(&a.main_capsule));
        let bpo = i.best_purchase_option;
        let (final_, initial, discount) = match &bpo {
            Some(b) => (b.final_price_in_cents, b.original_price_in_cents, b.discount_pct.unwrap_or(0).min(100)),
            None => (i.is_free.unwrap_or(false).then_some(0), None, 0),
        };
        let reviews = i.reviews.and_then(|r| r.summary_filtered);
        QueryItem {
            app_id,
            name: i.name,
            header,
            capsule,
            price: Price { initial: initial.or(final_), final_, discount, currency: String::new() },
            formatted_price: bpo.as_ref().and_then(|b| b.formatted_final_price.clone()),
            formatted_original: bpo.as_ref().filter(|b| b.discount_pct.unwrap_or(0) > 0).and_then(|b| b.formatted_original_price.clone()),
            package_id: bpo.as_ref().and_then(|b| b.packageid),
            giftable: bpo.as_ref().and_then(|b| b.user_can_purchase_as_gift).unwrap_or(false),
            discount_ends: bpo.as_ref().filter(|b| b.discount_pct.unwrap_or(0) > 0).and_then(|b| b.active_discounts.iter().filter_map(|d| d.discount_end_date).filter(|d| *d > 0).min()).unwrap_or(0),
            review_label: reviews.as_ref().map(|r| r.review_score_label.clone()).filter(|l| !l.is_empty()),
            review_percent: reviews.as_ref().map(|r| r.percent_positive).unwrap_or(0),
            review_score: reviews.as_ref().map(|r| r.review_score).unwrap_or(0),
            review_count: reviews.as_ref().map(|r| r.review_count).unwrap_or(0),
            platforms,
            released: i.release.as_ref().and_then(|r| r.steam_release_date.or(r.original_release_date)).unwrap_or(0),
            tags: i.tagids,
            coming_soon: i.release.as_ref().and_then(|r| r.is_coming_soon).unwrap_or(false),
            release_text: i.release.as_ref().filter(|r| r.is_coming_soon == Some(true)).map(release_text).unwrap_or_default(),
            is_free: i.is_free.unwrap_or(false),
            demo: i.related_items.and_then(|r| r.demo_appid.first().copied()),
        }
    }
}

#[derive(Deserialize)]
struct Envelope {
    response: RawResponse,
}

#[derive(Deserialize)]
struct SuggestionId {
    #[serde(default, deserialize_with = "opt_u32_string_or_num")]
    tagid: Option<u32>,
}

#[derive(Deserialize)]
struct RawResponse {
    #[serde(default, deserialize_with = "null_default")]
    ids: Vec<SuggestionId>,
    metadata: Option<RawMeta>,
    #[serde(default, deserialize_with = "null_default")]
    store_items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawMeta {
    #[serde(default, deserialize_with = "opt_u64_string_or_num")]
    total_matching_records: Option<u64>,
    #[serde(default, deserialize_with = "null_default")]
    spellcheck_suggestions: Vec<String>,
}

fn store_item_type<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<i32, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_i64().and_then(|n| n.try_into().ok()).or_else(|| v.as_str()?.parse().ok()).unwrap_or(-1))
}

#[derive(Deserialize)]
struct RawItem {
    // Missing enum defaults to App (0) in the protocol; malformed/explicit null is not an app.
    #[serde(default, deserialize_with = "store_item_type")]
    item_type: i32,
    #[serde(default, deserialize_with = "u32_string_or_num")]
    id: AppId,
    #[serde(default, deserialize_with = "u32_string_or_num")]
    appid: AppId,
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    assets: Option<RawAssets>,
    best_purchase_option: Option<RawPurchase>,
    reviews: Option<RawReviews>,
    platforms: Option<RawPlatforms>,
    release: Option<RawRelease>,
    #[serde(default, deserialize_with = "vec_u32_string_or_num")]
    tagids: Vec<u32>,
    success: Option<serde_json::Value>,
    #[serde(default, rename = "tags", deserialize_with = "decode_suggestion_tags")]
    suggestion_tags: Option<Vec<u32>>,
    is_free: Option<bool>,
    related_items: Option<RawRelated>,
}

fn suggestion_numeric_id(value: &serde_json::Value) -> Option<u32> {
    value.as_u64().and_then(|value| u32::try_from(value).ok())
        .or_else(|| value.as_str()?.parse::<u32>().ok())
        .filter(|id| *id != 0)
}

fn decode_suggestion_tags<'de, D: serde::Deserializer<'de>>(d: D)
    -> std::result::Result<Option<Vec<u32>>, D::Error>
{
    let value = serde_json::Value::deserialize(d)?;
    Ok((|| {
        let tags = value.as_array()?;
        if tags.len() > SUGGESTION_TAG_LIMIT { return None; }
        let mut seen = std::collections::HashSet::with_capacity(tags.len());
        tags.iter().map(|tag| suggestion_numeric_id(tag.get("tagid")?)
            .filter(|id| seen.insert(*id))).collect()
    })())
}

impl RawItem {
    fn platform_evidence(&self) -> PlatformEvidence {
        if self.item_type != 0 || (self.id != 0 && self.appid != 0 && self.id != self.appid) {
            return PlatformEvidence::default();
        }
        self.platforms.as_ref().map(|p| PlatformEvidence {
            windows: p.windows, mac: p.mac, linux: p.steamos_linux,
        }).unwrap_or_default()
    }

    fn resolved_app_id(&self) -> AppId {
        if self.appid != 0 { self.appid } else { self.id }
    }
}

#[derive(Deserialize)]
struct RawRelease {
    #[serde(default, deserialize_with = "opt_u64_string_or_num")]
    steam_release_date: Option<u64>,
    #[serde(default, deserialize_with = "opt_u64_string_or_num")]
    original_release_date: Option<u64>,
    is_coming_soon: Option<bool>,
    custom_release_date_message: Option<String>,
    coming_soon_display: Option<String>,
}

/// An unreleased game's due date the way Steam words it.
fn release_text(r: &RawRelease) -> String {
    if let Some(m) = r.custom_release_date_message.as_deref().filter(|m| !m.trim().is_empty()) {
        return m.trim().to_string();
    }
    let Some(t) = r.steam_release_date.filter(|t| *t > 0) else { return "Coming soon".into() };
    let (y, m, d) = ymd(t);
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let month = MONTHS[(m as usize).saturating_sub(1).min(11)];
    match r.coming_soon_display.as_deref().unwrap_or("date_full") {
        "date_year" => y.to_string(),
        "date_quarter" => format!("Q{} {y}", (m - 1) / 3 + 1),
        "date_month" => format!("{month} {y}"),
        "text_comingsoon" => "Coming soon".into(),
        "text_tba" => "To be announced".into(),
        _ => format!("{d} {month} {y}"),
    }
}

/// Unix seconds to (year, month, day) in UTC.
fn ymd(t: u64) -> (i64, u32, u32) {
    // Howard Hinnant's days-to-civil.
    let z = (t / 86_400) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod release_tests {
    use super::{RawRelease, release_text, ymd};
    fn r(t: u64, display: &str, msg: Option<&str>) -> RawRelease {
        RawRelease { steam_release_date: Some(t), original_release_date: None, is_coming_soon: Some(true), custom_release_date_message: msg.map(String::from), coming_soon_display: Some(display.into()) }
    }
    #[test]
    fn words_due_dates_like_steam() {
        assert_eq!(ymd(1_700_000_000), (2023, 11, 14));
        assert_eq!(release_text(&r(1_700_000_000, "date_full", None)), "14 Nov 2023");
        assert_eq!(release_text(&r(1_700_000_000, "date_month", None)), "Nov 2023");
        assert_eq!(release_text(&r(1_700_000_000, "date_quarter", None)), "Q4 2023");
        assert_eq!(release_text(&r(1_700_000_000, "date_year", None)), "2023");
        assert_eq!(release_text(&r(1_700_000_000, "date_full", Some("Early 2027"))), "Early 2027");
        assert_eq!(release_text(&r(0, "date_full", None)), "Coming soon");
    }
}

#[derive(Deserialize)]
struct RawRelated {
    #[serde(default, deserialize_with = "vec_u32_string_or_num")]
    demo_appid: Vec<AppId>,
}

#[derive(Deserialize)]
struct RawAssets {
    asset_url_format: Option<String>,
    header: Option<String>,
    main_capsule: Option<String>,
}

#[derive(Deserialize)]
struct RawPurchase {
    #[serde(default, deserialize_with = "opt_u32_string_or_num")]
    packageid: Option<u32>,
    #[serde(default, deserialize_with = "opt_u64_string_or_num")]
    final_price_in_cents: Option<u64>,
    #[serde(default, deserialize_with = "opt_u64_string_or_num")]
    original_price_in_cents: Option<u64>,
    #[serde(default, deserialize_with = "opt_u8_discount_str_or_num")]
    discount_pct: Option<u8>,
    formatted_final_price: Option<String>,
    formatted_original_price: Option<String>,
    user_can_purchase_as_gift: Option<bool>,
    #[serde(default, deserialize_with = "null_default")]
    active_discounts: Vec<RawDiscount>,
}

#[derive(Deserialize)]
struct RawDiscount {
    #[serde(default, deserialize_with = "opt_u64_string_or_num")]
    discount_end_date: Option<u64>,
}

#[derive(Deserialize)]
struct RawReviews {
    summary_filtered: Option<RawSummary>,
}

#[derive(Deserialize)]
struct RawSummary {
    #[serde(default, deserialize_with = "u32_string_or_num")]
    percent_positive: u32,
    #[serde(default, deserialize_with = "u32_string_or_num")]
    review_score: u32,
    #[serde(default, deserialize_with = "null_default")]
    review_score_label: String,
    #[serde(default, deserialize_with = "u64_string_or_num")]
    review_count: u64,
}

#[derive(Deserialize)]
struct RawPlatforms {
    windows: Option<bool>,
    mac: Option<bool>,
    steamos_linux: Option<bool>,
}

#[cfg(test)]
mod package_tests {
    use super::*;

    #[test]
    fn suggestions_use_store_locale_filter_and_server_total_not_page_size() {
        for lang in crate::TEST_STEAM_LANGUAGES {
            let api = crate::test_locale_client(lang);
            let req = api.suggestions_request("portal", 7, &[3, 4]).unwrap().build().unwrap();
            assert_eq!(req.url().path(), "/IStoreQueryService/SearchSuggestions/v1/");
            let q: serde_json::Value = serde_json::from_str(&crate::test_request_query(&req)["input_json"]).unwrap();
            assert_eq!(q["context"], serde_json::json!({"language":lang,"country_code":"CN"}));
            assert_eq!(q["filters"]["content_descriptors_excluded"], serde_json::json!([3,4]));
            assert_eq!(q["max_results"], 7);
            assert_eq!(q["use_spellcheck"], true);
            assert_eq!(q["search_tags"], true);
            assert_eq!(q["search_creators"], false);
        }
        let response = serde_json::json!({"metadata":{"total_matching_records":"81","spellcheck_suggestions":["portal"]},
            "ids":[{"tagid":5}], "store_items":[{"item_type":0,"id":5,"name":"Game"},{"item_type":"4","id":5,"name":"Tag"},{"item_type":1,"id":6,"name":"Package"},{"item_type":null,"id":9,"name":"Unknown"}]});
        let page = super::decode_suggestions(serde_json::from_value(response).unwrap());
        assert_eq!(page.store_total, Some(81));
        assert_eq!(page.items.iter().map(|i| i.app_id).collect::<Vec<_>>(), [5]);
        assert_eq!(page.tag_ids, [5]);
        assert_eq!(page.spellcheck_suggestions, ["portal"]);
        for (raw, expected) in [(serde_json::json!({"metadata":{}}), None), (serde_json::json!({"metadata":{"total_matching_records":0}}), Some(0))] {
            assert_eq!(super::decode_suggestions(serde_json::from_value(raw).unwrap()).store_total, expected);
        }
    }

    #[test]
    fn w52_suggestions_only_expand_verified_raw_dedup_and_platform_prefix() {
        let page = |requested, ids: &[u32], visible: &[u32]| {
            let body = serde_json::json!({"response":{"metadata":{"total_matching_records":250},
                "store_items":ids.iter().map(|id|serde_json::json!({"item_type":0,"id":id,"name":"Fixture"})).collect::<Vec<_>>() }});
            let (mut page, _) = decode_suggestion_response(&serde_json::to_vec(&body).unwrap(), requested).unwrap();
            page.items.retain(|item| visible.contains(&item.app_id)); // established platform projection
            page.store_total = None; // platform projection can withhold total
            page
        };
        let first = page(19,&[1,1,2,3],&[1,3]);
        assert_eq!(first.next_suggestion_limit(),Some(38));
        let second = page(38,&[1,1,2,3,4,5,5],&[1,3,5]);
        assert_eq!(first.verified_suggestion_growth(&second,38),Some(true));
        assert_eq!(second.items.iter().map(|item|item.app_id).collect::<Vec<_>>(),[1,3,5]);
        // Same unique set and filtered prefix, but raw duplicate order changed.
        let reordered = page(38,&[1,2,1,3,4,5],&[1,3,5]);
        assert_eq!(first.verified_suggestion_growth(&reordered,38),None);
        // New platform visibility inserts a previously hidden old row.
        let projected = page(38,&[1,1,2,3,4,5],&[1,2,3,5]);
        assert_eq!(first.verified_suggestion_growth(&projected,38),None);
        let filtered_no_growth = page(38,&[1,1,2,3,4,5],&[1,3]);
        assert_eq!(first.verified_suggestion_growth(&filtered_no_growth,38),Some(false));
        let duplicate_only = page(38,&[1,1,2,3,3,3],&[1,3]);
        assert_eq!(first.verified_suggestion_growth(&duplicate_only,38),Some(false));
        let empty = page(38,&[],&[]);
        assert_eq!(first.verified_suggestion_growth(&empty,38),None);
        assert_eq!(first.verified_suggestion_growth(&second,57),None);
        assert_eq!(page(95,&[1],&[1]).next_suggestion_limit(),Some(100));
        assert_eq!(page(100,&[1],&[1]).next_suggestion_limit(),None);
        assert_eq!(SearchPage::default().next_suggestion_limit(),None);
        // The actual wire definition holds the text/filter/locale and only
        // changes its bounded maximum, no synthetic start/cursor field.
        let api=crate::test_locale_client("english");
        let req=api.suggestions_request("portal",38,&[3,4]).unwrap().build().unwrap();
        let q:serde_json::Value=serde_json::from_str(&crate::test_request_query(&req)["input_json"]).unwrap();
        assert_eq!(q["search_term"],"portal");
        assert_eq!(q["max_results"],38);
        assert_eq!(q["filters"]["content_descriptors_excluded"],serde_json::json!([3,4]));
        assert!(q.get("start").is_none() && q.get("cursor").is_none());
    }

    #[test]
    fn store_platform_raw_presence_and_ranked_search_keep_exact_flags() {
        let fixture = serde_json::json!({"metadata":{"total_matching_records":81},
            "store_items":[
            {"item_type":0,"id":101,"name":"Win","platforms":{"windows":true,"mac":false,"steamos_linux":false}},
            {"item_type":0,"id":102,"name":"Unknown"},
            {"item_type":0,"id":103,"name":"Mac/Linux","platforms":{"windows":null,"mac":true,"steamos_linux":true}},
            {"item_type":0,"id":104,"name":"Duplicate","platforms":{"windows":true}},
            {"item_type":0,"id":104,"name":"Duplicate","platforms":{"windows":false}},
            {"item_type":4,"id":101,"name":"Tag","platforms":{"steamos_linux":true}}]});
        let (page, evidence) = super::decode_suggestions_with_platforms(serde_json::from_value(fixture.clone()).unwrap());
        assert_eq!(page.store_total, Some(81));
        assert_eq!(page.items.iter().map(|i| i.app_id).collect::<Vec<_>>(), [101, 102, 103, 104]);
        assert_eq!(evidence[&101].positive(), (true, false, false));
        assert_eq!(evidence[&101].mac, Some(false));
        assert_eq!(evidence[&102], PlatformEvidence::default());
        assert_eq!(evidence[&103].windows, None);
        assert_eq!(evidence[&103].positive(), (false, true, true));
        assert!(!evidence.contains_key(&104));
        assert!(!page.items[1].windows && !page.items[3].windows);
        let rows: RawResponse = serde_json::from_value(fixture).unwrap();
        let projected = decode_store_items(rows.store_items);
        assert_eq!(projected[0].platforms, (true, false, false));
        assert_eq!(projected[1].platforms, (false, false, false));
        assert_eq!(projected[2].platforms, (false, true, true));
        assert_eq!(projected[3].platforms, (false, false, false));
        assert_eq!(projected[5].platforms, (false, false, false)); // numeric tag collision
    }

    #[test]
    fn reads_package_ids_from_id() {
        // Trimmed from a real IStoreBrowseService/GetItems answer.
        let json = r#"{"response":{"store_items":[{"item_type":1,"id":244390,"success":1,"name":"Rust","appid":252490,"included_appids":[252490],"best_purchase_option":{"packageid":244390}}]}}"#;
        let r: GetPackages = serde_json::from_str(json).unwrap();
        let p = &r.response.store_items[0];
        assert_eq!((p.id, p.name.as_str(), p.included_appids.clone()), (244390, "Rust", vec![252490]));
    }

    #[test]
    fn decodes_store_items_with_id_fallback_and_null_fields() {
        let json = r#"{"response":{"store_items":[
            {"item_type":0,"id":570,"success":1,"name":"Dota 2","tagids":null,"best_purchase_option":{"final_price_in_cents":0,"active_discounts":null}},
            {"item_type":0,"id":999999,"success":2,"name":""},
            {"item_type":0,"id":620,"appid":620,"success":1,"name":"Portal 2","reviews":{"summary_filtered":{"review_score_label":null,"percent_positive":98,"review_score":9,"review_count":300000}},"best_purchase_option":{"final_price_in_cents":"999","formatted_final_price":"₹ 480"}}
        ]}}"#;
        let parsed: GetItems = serde_json::from_str(json).unwrap();
        let items = decode_store_items(parsed.response.store_items);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].app_id, 570);
        assert_eq!(items[0].name, "Dota 2");
        assert_eq!(items[1].app_id, 620);
        assert_eq!(items[1].formatted_price.as_deref(), Some("₹ 480"));
    }

    fn fake_item(id: AppId) -> QueryItem {
        QueryItem {
            app_id: id,
            name: format!("Game {id}"),
            header: String::new(),
            capsule: None,
            price: Price::default(),
            formatted_price: Some("₹ 356".into()),
            formatted_original: None,
            package_id: None,
            giftable: false,
            discount_ends: 0,
            review_label: None,
            review_percent: 0,
            review_score: 0,
            review_count: 0,
            platforms: (true, false, true),
            released: 0,
            tags: vec![],
            coming_soon: false,
            release_text: String::new(),
            is_free: false,
            demo: None,
        }
    }

    #[tokio::test]
    async fn hydrates_large_389_plus_wishlist_with_retry_bisect_and_missing_pass() {
        use std::sync::{Arc, Mutex};

        let ids: Vec<AppId> = (1..=412).collect();
        let poison_id: AppId = 277;
        let transient_fail_once = Arc::new(Mutex::new(true));
        let calls = Arc::new(Mutex::new(Vec::<usize>::new()));

        let res = fetch_items_chunked_progressive(
            &ids,
            ITEMS_CHUNK_SIZE,
            MISSING_RETRY_CHUNK_SIZE,
            |batch| {
                let transient_fail_once = transient_fail_once.clone();
                let calls = calls.clone();
                async move {
                    calls.lock().unwrap().push(batch.len());
                    // Simulate a transient error on the first batch.
                    if batch.first() == Some(&1) {
                        let mut fail = transient_fail_once.lock().unwrap();
                        if *fail {
                            *fail = false;
                            return Err(crate::Error::NotFound(1));
                        }
                    }
                    // Simulate a poison item failing any batch that contains it.
                    if batch.contains(&poison_id) {
                        return Err(crate::Error::NotFound(poison_id));
                    }
                    // Simulate Steam silently truncating batches larger than 30 items.
                    let limit = if batch.len() > 30 { 30 } else { batch.len() };
                    Ok(batch.into_iter().take(limit).map(fake_item).collect())
                }
            },
            || false,
            |_| {},
        )
        .await
        .unwrap();

        // All 411 healthy items hydrated despite transient error, poison item, and >30 truncation.
        assert_eq!(res.len(), 411);
        assert!(!res.iter().any(|i| i.app_id == poison_id));
        assert_eq!(res.first().unwrap().app_id, 1);
        assert_eq!(res.last().unwrap().app_id, 412);
        // Every requested batch respected ITEMS_CHUNK_SIZE.
        assert!(calls.lock().unwrap().iter().all(|&n| n <= ITEMS_CHUNK_SIZE));
    }

    #[tokio::test]
    async fn progressive_fetch_preserves_rank_order_emits_chunk1_first_and_cancels_early() {
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::{Arc, Mutex};

        // Non-sorted rank order with duplicates and zero: chunk 1 must be [900, 42, 777].
        let ids: Vec<AppId> = vec![0, 900, 42, 900, 777, 10, 20, 30, 40, 50, 60];
        let requested_batches = Arc::new(Mutex::new(Vec::<Vec<AppId>>::new()));
        let emitted_chunks = Arc::new(Mutex::new(Vec::<Vec<AppId>>::new()));
        let cancel = Arc::new(AtomicBool::new(false));

        let req_ref = requested_batches.clone();
        let emit_ref = emitted_chunks.clone();
        let cancel_ref = cancel.clone();
        let cancel_flip = cancel.clone();

        let res = fetch_items_chunked_progressive(
            &ids,
            3,
            2,
            move |batch| {
                let req_ref = req_ref.clone();
                async move {
                    req_ref.lock().unwrap().push(batch.clone());
                    Ok(batch.into_iter().map(fake_item).collect())
                }
            },
            move || cancel_ref.load(Ordering::Acquire),
            move |chunk| {
                let chunk_ids: Vec<AppId> = chunk.iter().map(|i| i.app_id).collect();
                emit_ref.lock().unwrap().push(chunk_ids);
                // Cancel immediately after chunk 1 arrives so chunk 2+ never run.
                cancel_flip.store(true, Ordering::Release);
            },
        )
        .await
        .unwrap();

        let batches = requested_batches.lock().unwrap();
        assert_eq!(batches.len(), 1, "cancellation after chunk 1 must stop further batches");
        assert_eq!(batches[0], vec![900, 42, 777], "chunk 1 must preserve caller rank order");

        let chunks = emitted_chunks.lock().unwrap();
        assert_eq!(chunks.len(), 1);
        assert_eq!(chunks[0], vec![900, 42, 777]);
        assert_eq!(res.iter().map(|i| i.app_id).collect::<Vec<_>>(), vec![900, 42, 777]);
    }

    #[tokio::test]
    async fn progressive_fetch_emits_chunks_incrementally_in_order() {
        use std::sync::{Arc, Mutex};

        let ids: Vec<AppId> = vec![500, 100, 300, 200, 400];
        let emitted = Arc::new(Mutex::new(Vec::<Vec<AppId>>::new()));
        let emit_ref = emitted.clone();

        let res = fetch_items_chunked_progressive(
            &ids,
            2,
            2,
            |batch| async move { Ok(batch.into_iter().map(fake_item).collect()) },
            || false,
            move |chunk| {
                emit_ref.lock().unwrap().push(chunk.iter().map(|i| i.app_id).collect());
            },
        )
        .await
        .unwrap();

        let chunks = emitted.lock().unwrap();
        assert_eq!(chunks.as_slice(), &[vec![500, 100], vec![300, 200], vec![400]]);
        assert_eq!(res.iter().map(|i| i.app_id).collect::<Vec<_>>(), vec![500, 100, 300, 200, 400]);
    }

    #[test]
    fn pagination_boundaries_clamp_limits_handle_page_zero_and_prevent_overflow() {
        assert_eq!(clamp_limit(0), 0);
        assert_eq!(clamp_limit(48), 48);
        assert_eq!(clamp_limit(MAX_QUERY_COUNT), MAX_QUERY_COUNT);
        assert_eq!(clamp_limit(MAX_QUERY_COUNT + 500), MAX_QUERY_COUNT);
        assert_eq!(clamp_limit(u32::MAX), MAX_QUERY_COUNT);

        // 0-based page_window
        assert_eq!(page_window(0, 48), (0, 48));
        assert_eq!(page_window(0, 0), (0, 0));
        assert_eq!(page_window(1, 48), (48, 48));
        assert_eq!(page_window(u32::MAX, 48), (u32::MAX, 48));
        assert_eq!(page_window(100_000_000, 10_000), (u32::MAX, MAX_QUERY_COUNT));

        // 1-based page_window_1based: page=0 must not underflow
        assert_eq!(page_window_1based(0, 48), (0, 48));
        assert_eq!(page_window_1based(1, 48), (0, 48));
        assert_eq!(page_window_1based(2, 48), (48, 48));
        assert_eq!(page_window_1based(u32::MAX, u32::MAX), (u32::MAX, MAX_QUERY_COUNT));

        // Offset advancement saturates instead of overflowing
        assert_eq!(next_offset(0, 48), 48);
        assert_eq!(next_offset(u32::MAX - 10, 48), u32::MAX);
        assert_eq!(next_offset(u32::MAX, u32::MAX), u32::MAX);

        // build_query_input clamps count and min_review_score
        let mut f = Filters::default();
        f.min_review_score = Some(99);
        let input = build_query_input(&f, u32::MAX, 9999, "english", "us");
        assert_eq!(input["query"]["count"], MAX_QUERY_COUNT);
        assert_eq!(input["query"]["start"], u32::MAX);
        assert_eq!(input["query"]["filters"]["review_score_filter"]["review_score_min"], 9);

        f.min_review_score = Some(0);
        let input_low = build_query_input(&f, 0, 10, "english", "us");
        assert_eq!(input_low["query"]["filters"]["review_score_filter"]["review_score_min"], 1);
    }

    #[test]
    fn w11_query_page_binds_pagination_to_the_wire_window_not_unique_rows() {
        let envelope = |response| serde_json::from_value(serde_json::json!({ "response": response })).unwrap();
        let dupes = serde_json::json!([
            { "appid": 91, "name": "A" },
            { "appid": 91, "name": "A again" }
        ]);
        let page = super::decode_query_page(envelope(serde_json::json!({ "store_items": dupes })), 48, 2).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.store_total, None);
        assert_eq!(page.next_start, Some(50));

        let empty = |total| envelope(serde_json::json!({"store_items": [], "metadata": {"total_matching_records": total}}));
        assert_eq!(super::decode_query_page(empty(0), 0, 48).unwrap().store_total, Some(0));
        assert_eq!(super::decode_query_page(empty(90), 0, 48).unwrap().next_start, Some(48));
        assert_eq!(super::decode_query_page(empty(90), 48, 48).unwrap().next_start, None);
        assert_eq!(super::decode_query_page(empty(u64::MAX), u32::MAX - 1, 2).unwrap().next_start, None);
        let sparse = envelope(serde_json::json!({"store_items": [{"appid":91}]}));
        assert_eq!(super::decode_query_page(sparse, 0, 2).unwrap().next_start, None);
        let oversized = envelope(serde_json::json!({"store_items": [{"appid":91}, {"appid":93}]}));
        assert!(super::decode_query_page(oversized, 0, 1).is_err());
    }

    #[test]
    fn w10_real_discount_wire_and_unknown_price() {
        let f = Filters { only_discounted: true, max_price: Some(500), ..Default::default() };
        let payload = build_query_input(&f, 0, 48, "english", "pl");
        assert_eq!(payload["query"]["filters"]["price_filters"], serde_json::json!({"min_discount_percent": 1}));
        let read = |v| QueryItem::from(serde_json::from_value::<RawItem>(v).unwrap());
        let unknown = read(serde_json::json!({"appid":101,"name":"Unknown"}));
        let free = read(serde_json::json!({"appid":102,"name":"Free","is_free":true}));
        let paid = read(serde_json::json!({"appid":103,"name":"Paid","best_purchase_option":{"packageid":3,"final_price_in_cents":"500","original_price_in_cents":"999","formatted_final_price":"5,00 zł","formatted_original_price":"9,99 zł","discount_pct":50}}));
        assert_eq!(unknown.price.final_, None);
        assert!(!price_within(&unknown, 500));
        assert_eq!(free.price.final_, Some(0));
        assert!(price_within(&free, 0));
        assert_eq!(paid.formatted_price.as_deref(), Some("5,00 zł"));
        assert_eq!(paid.formatted_original.as_deref(), Some("9,99 zł"));
        assert!(price_within(&paid, 500));
        assert!(!price_within(&paid, 499));
        assert_eq!(next_offset(200, 48), 248);
    }

    #[test]
    fn query_and_package_decoders_handle_malformed_partial_json_and_asset_paths() {
        let json = r#"{
            "response": {
                "metadata": { "total_matching_records": "42" },
                "store_items": [
                    {
                        "id": "570",
                        "name": "Dota 2",
                        "assets": { "asset_url_format": "steam/apps/570/${FILENAME}", "header": "../evil.png", "main_capsule": "   " },
                        "best_purchase_option": { "packageid": "123", "discount_pct": 150, "final_price_in_cents": "0" },
                        "reviews": { "summary_filtered": { "percent_positive": "90", "review_score": "8", "review_count": "1000" } }
                    },
                    { "appid": 570, "name": "Dota 2 Duplicate" },
                    { "id": 0, "appid": 0, "name": "Invalid Zero" }
                ]
            }
        }"#;
        let env: Envelope = serde_json::from_str(json).unwrap();
        let (items, total) = decode_query_response(env);
        assert_eq!(total, Some(42));
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].app_id, 570);
        assert_eq!(items[0].price.discount, 100);
        assert_eq!(items[0].package_id, Some(123));
        assert_eq!(items[0].review_count, 1000);
        // Traversal header falls back to canonical Steam header URL, blank capsule becomes None.
        assert!(items[0].header.starts_with("https://") && !items[0].header.contains(".."));
        assert_eq!(items[0].capsule, None);

        // Missing metadata is distinct from an authoritative zero; malformed packages drop zero IDs.
        let env_no_meta: Envelope = serde_json::from_str(r#"{"response":{"store_items":null}}"#).unwrap();
        let (empty_items, empty_total) = decode_query_response(env_no_meta);
        assert!(empty_items.is_empty());
        assert_eq!(empty_total, None);

        let pkgs: GetPackages = serde_json::from_str(
            r#"{"response":{"store_items":[
                {"id":0,"packageid":0,"name":"Bad"},
                {"id":"244390","name":null,"included_appids":["252490",null],"assets":{"asset_url_format":"../bad/${FILENAME}","header":"h.jpg"}}
            ]}}"#,
        )
        .unwrap();
        let decoded = decode_packages(pkgs.response.store_items);
        assert_eq!(decoded.len(), 1);
        assert_eq!(decoded[0].0, 244390);
        assert_eq!(decoded[0].3, 252490);
        assert!(!decoded[0].2.contains(".."));
    }

    #[tokio::test]
    async fn progressive_fetch_ignores_unsolicited_app_ids() {
        use std::sync::{Arc, Mutex};
        let emitted = Arc::new(Mutex::new(Vec::<Vec<AppId>>::new()));
        let emit_ref = emitted.clone();
        let res = fetch_items_chunked_progressive(
            &[10, 20],
            2,
            2,
            |batch| async move {
                let mut out: Vec<QueryItem> = batch.into_iter().map(fake_item).collect();
                out.push(fake_item(9999)); // unsolicited item from backend
                Ok(out)
            },
            || false,
            move |chunk| emit_ref.lock().unwrap().push(chunk.iter().map(|i| i.app_id).collect()),
        )
        .await
        .unwrap();
        assert_eq!(res.iter().map(|i| i.app_id).collect::<Vec<_>>(), vec![10, 20]);
        assert_eq!(emitted.lock().unwrap().as_slice(), &[vec![10, 20]]);
    }

    #[test]
    fn ymd_handles_extreme_timestamps_without_overflow() {
        assert_eq!(ymd(0), (1970, 1, 1));
        let (y, m, d) = ymd(u64::MAX);
        assert!(y > 1970 && (1..=12).contains(&m) && (1..=31).contains(&d));
    }
}
