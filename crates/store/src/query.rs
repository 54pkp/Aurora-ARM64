//! Store browsing with filters, via Steam's `IStoreQueryService` (the same
//! query engine the Steam store's search and category pages use).

use crate::{Price, Result, StoreClient};
use model::AppId;
use serde::Deserialize;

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
    /// In cents, in the store's currency.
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

impl StoreClient {
    /// One page of results and the total number of matches.
    pub async fn query(&self, f: &Filters, start: u32, count: u32) -> Result<(Vec<QueryItem>, u64)> {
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
        let mut price = serde_json::Map::new();
        if let Some(max) = f.max_price {
            price.insert("max_price_cents".into(), max.into());
        }
        if f.only_discounted {
            price.insert("only_discounted".into(), true.into());
        }
        if f.only_free {
            price.insert("only_free_items".into(), true.into());
        }
        if !price.is_empty() {
            filters["price_filters"] = price.into();
        }
        if let Some(min) = f.min_review_score {
            filters["review_score_filter"] = serde_json::json!({ "review_score_min": min });
        }
        let input = serde_json::json!({
            "query_name": "Aurora",
            "query": { "start": start, "count": count, "sort": f.sort.id(), "filters": filters },
            "context": { "language": self.language, "country_code": self.country.to_uppercase() },
            "data_request": { "include_basic_info": true, "include_assets": true, "include_reviews": true, "include_platforms": true, "include_release": true, "include_tag_count": 12 }
        });
        let resp: Envelope = self
            .http()?
            .get("https://api.steampowered.com/IStoreQueryService/Query/v1/")
            .query(&[("input_json", input.to_string())])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let total = resp.response.metadata.map(|m| m.total_matching_records).unwrap_or(0);
        Ok((resp.response.store_items.into_iter().filter(|i| i.appid != 0).map(QueryItem::from).collect(), total))
    }
}

const ITEMS_CHUNK_SIZE: usize = 50;
const MISSING_RETRY_CHUNK_SIZE: usize = 25;
const MAX_CHUNK_ATTEMPTS: usize = 2;

impl StoreClient {
    async fn items_batch(&self, chunk: &[AppId]) -> Result<Vec<QueryItem>> {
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
        Ok(decode_store_items(resp.response.store_items))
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
        let input = serde_json::json!({
            "ids": ids.iter().map(|id| serde_json::json!({ "packageid": id })).collect::<Vec<_>>(),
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
        Ok(resp
            .response
            .store_items
            .into_iter()
            .map(|p| {
                let art = p
                    .assets
                    .as_ref()
                    .and_then(|a| Some(format!("{ASSETS}{}", a.asset_url_format.as_deref()?.replace("${FILENAME}", a.header.as_deref()?))))
                    .unwrap_or_else(|| model::art::header(p.included_appids.first().copied().unwrap_or(0)));
                (if p.id != 0 { p.id } else { p.packageid }, p.name, art, p.included_appids.first().copied().unwrap_or(0))
            })
            .collect())
    }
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
    #[serde(default)]
    store_items: Vec<RawPackage>,
}

#[derive(Deserialize)]
struct RawPackage {
    /// Steam answers with the package id in `id` (older answers: `packageid`).
    #[serde(default)]
    id: u32,
    #[serde(default)]
    packageid: u32,
    #[serde(default)]
    name: String,
    assets: Option<RawAssets>,
    #[serde(default)]
    included_appids: Vec<AppId>,
}

fn decode_store_items(raw: Vec<RawItem>) -> Vec<QueryItem> {
    raw.into_iter()
        .filter_map(|i| {
            let app_id = i.resolved_app_id();
            if app_id == 0 || (i.appid == 0 && i.name.is_empty()) {
                return None;
            }
            Some(QueryItem::from(i))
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
                    if item.app_id != 0 && !by_id.contains_key(&item.app_id) {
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
                        if item.app_id != 0 && !by_id.contains_key(&item.app_id) {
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
        Some(StrOrNum::Str(s)) => s.parse::<u64>().ok(),
        None => None,
    })
}

impl From<RawItem> for QueryItem {
    fn from(i: RawItem) -> Self {
        let app_id = i.resolved_app_id();
        let asset = |file: &Option<String>| -> Option<String> {
            let fmt = i.assets.as_ref()?.asset_url_format.as_deref()?;
            Some(format!("{ASSETS}{}", fmt.replace("${FILENAME}", file.as_deref()?)))
        };
        let assets = i.assets.as_ref();
        let header = assets.and_then(|a| asset(&a.header)).unwrap_or_else(|| model::art::header(app_id));
        let capsule = assets.and_then(|a| asset(&a.main_capsule));
        let bpo = i.best_purchase_option;
        let (final_, initial, discount) = match &bpo {
            Some(b) => (b.final_price_in_cents, b.original_price_in_cents, b.discount_pct.unwrap_or(0)),
            None => (Some(0), None, 0),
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
            platforms: i.platforms.map(|p| (p.windows, p.mac, p.steamos_linux)).unwrap_or((true, false, false)),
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
struct RawResponse {
    metadata: Option<RawMeta>,
    #[serde(default, deserialize_with = "null_default")]
    store_items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawMeta {
    #[serde(default)]
    total_matching_records: u64,
}

#[derive(Deserialize)]
struct RawItem {
    #[serde(default)]
    id: AppId,
    #[serde(default)]
    appid: AppId,
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    assets: Option<RawAssets>,
    best_purchase_option: Option<RawPurchase>,
    reviews: Option<RawReviews>,
    platforms: Option<RawPlatforms>,
    release: Option<RawRelease>,
    #[serde(default, deserialize_with = "null_default")]
    tagids: Vec<u32>,
    is_free: Option<bool>,
    related_items: Option<RawRelated>,
}

impl RawItem {
    fn resolved_app_id(&self) -> AppId {
        if self.appid != 0 { self.appid } else { self.id }
    }
}

#[derive(Deserialize)]
struct RawRelease {
    steam_release_date: Option<u64>,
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
    #[serde(default, deserialize_with = "null_default")]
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
    packageid: Option<u32>,
    #[serde(default, deserialize_with = "opt_u64_string_or_num")]
    final_price_in_cents: Option<u64>,
    #[serde(default, deserialize_with = "opt_u64_string_or_num")]
    original_price_in_cents: Option<u64>,
    discount_pct: Option<u8>,
    formatted_final_price: Option<String>,
    formatted_original_price: Option<String>,
    user_can_purchase_as_gift: Option<bool>,
    #[serde(default, deserialize_with = "null_default")]
    active_discounts: Vec<RawDiscount>,
}

#[derive(Deserialize)]
struct RawDiscount {
    discount_end_date: Option<u64>,
}

#[derive(Deserialize)]
struct RawReviews {
    summary_filtered: Option<RawSummary>,
}

#[derive(Deserialize)]
struct RawSummary {
    #[serde(default)]
    percent_positive: u32,
    #[serde(default)]
    review_score: u32,
    #[serde(default, deserialize_with = "null_default")]
    review_score_label: String,
    #[serde(default)]
    review_count: u64,
}

#[derive(Deserialize)]
struct RawPlatforms {
    #[serde(default, deserialize_with = "null_default")]
    windows: bool,
    #[serde(default, deserialize_with = "null_default")]
    mac: bool,
    #[serde(default, deserialize_with = "null_default")]
    steamos_linux: bool,
}

#[cfg(test)]
mod package_tests {
    use super::*;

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
}
