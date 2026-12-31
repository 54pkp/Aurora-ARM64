//! The Steam store, natively: JSON endpoints in, Rust structs out. The UI
//! renders everything itself; no embedded browser.
//!
//! Checkout is the one exception: Steam only takes payments on its website,
//! so "Purchase" opens the store page in the system browser.

pub mod browse;
pub mod disk;
pub mod edition_options;
pub mod gift;
pub mod events;
pub mod itad;
pub mod points;
pub mod query;
pub mod html;

use model::AppId;
use serde::Deserialize;
use std::collections::HashMap;

const BASE: &str = "https://store.steampowered.com/api";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("Store unavailable in offline preview")]
    OfflinePreview,
    #[error("network error: {0}")]
    Http(#[from] reqwest::Error),
    #[error("app {0} isn't available in the store")]
    NotFound(AppId),
    #[error("unexpected answer from Steam: {0}")]
    Json(#[from] serde_json::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// How long saved store pages are used before asking Steam again.
const DETAILS_FOR: std::time::Duration = std::time::Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Price {
    /// Minor units (cents). `Some(0)` means explicitly free; `None` means unknown/not for sale.
    pub initial: Option<u64>,
    pub final_: Option<u64>,
    pub discount: u8,
    pub currency: String,
}

impl Price {
    /// Like Steam writes it: "$19.99", "4 480₸", "1 999 ₽"…
    pub fn format(cents: u64, currency: &str) -> String {
        model::format_price(i64::try_from(cents).unwrap_or(i64::MAX), currency)
    }
    // MIT SteamInRust 1037b03a / 80754ac6: an absent price is not free.
    pub fn label(&self) -> String {
        match self.final_ {
            None => String::new(),
            Some(0) => "Free".into(),
            Some(c) if !self.currency.trim().is_empty() => Self::format(c, &self.currency),
            Some(_) => String::new(),
        }
    }
    pub fn original_label(&self) -> Option<String> {
        (self.discount > 0 && !self.currency.trim().is_empty()).then(|| self.initial.map(|c| Self::format(c, &self.currency))).flatten()
    }
}

/// A store listing card.
#[derive(Debug, Clone)]
pub struct Item {
    pub app_id: AppId,
    pub name: String,
    /// 460x215 header.
    pub header: String,
    /// 616x353 capsule, when the endpoint provides one.
    pub large: Option<String>,
    pub price: Price,
    pub windows: bool,
}

#[derive(Debug, Clone)]
pub struct Section {
    pub id: String,
    pub title: String,
    pub items: Vec<Item>,
}

/// Official Steam Deck compatibility category reported by Steam.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SteamDeckCompat {
    #[default]
    Unknown,
    Unsupported,
    Playable,
    Verified,
}

impl SteamDeckCompat {
    pub fn from_category(code: u8) -> Self {
        match code {
            1 => Self::Unsupported,
            2 => Self::Playable,
            3 => Self::Verified,
            _ => Self::Unknown,
        }
    }
}

/// Controller support level declared on the Steam store page.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ControllerSupport {
    #[default]
    None,
    Partial,
    Full,
}

#[derive(Debug, Clone, Default)]
pub struct Details {
    pub app_id: AppId,
    pub name: String,
    pub kind: String,
    pub short_description: String,
    pub about: Vec<html::Block>,
    pub header: String,
    pub background: String,
    pub developers: Vec<String>,
    pub publishers: Vec<String>,
    pub genres: Vec<String>,
    pub categories: Vec<String>,
    pub release_date: String,
    pub coming_soon: bool,
    pub is_free: bool,
    pub price: Option<Price>,
    pub price_text: Option<String>,
    /// Regional browse-only options. Use `for_current` before displaying them.
    pub edition_options: edition_options::EditionOptions,
    pub screenshots: Vec<Screenshot>,
    pub requirements_min: Vec<html::Block>,
    pub requirements_rec: Vec<html::Block>,
    pub metacritic: Option<u32>,
    pub recommendations: Option<u64>,
    pub platforms: (bool, bool, bool),
    /// Official Steam Deck compatibility rating (separate from Odin 3 runtime).
    pub steam_deck: SteamDeckCompat,
    /// Distinct SteamOS verdict: absence is not a Valve-reported category 0.
    pub steamos_resolved_category: Option<u8>,
    /// Ordered localized report entries, including fields unknown to this version.
    pub resolved_items: Vec<serde_json::Value>,
    /// Controller support level declared on the Steam store page.
    pub controller_support: ControllerSupport,
    pub languages: String,
    pub website: Option<String>,
    /// Steam content descriptor ids (1 = some nudity, 2 = violence/gore,
    /// 3 = adult-only sexual content, 4 = frequent nudity, 5 = mature).
    pub content_descriptors: Vec<u32>,
    pub content_notes: Option<String>,
    /// Package to add to the cart (the default purchase option).
    pub package_id: Option<u32>,
    /// DLC app ids.
    pub dlc: Vec<AppId>,
}

#[derive(Debug, Clone)]
pub struct Screenshot {
    pub thumb: String,
    pub full: String,
}

/// Maximum number of curators or curator recommendations fetched per page.
pub const MAX_CURATORS_COUNT: u32 = 24;
const CURATORS_CACHE_TTL: std::time::Duration = std::time::Duration::from_secs(15 * 60);

/// Public read-only Steam Curator summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CuratorSummary {
    pub clan_id: u64,
    pub name: String,
    pub tagline: String,
    pub avatar: Option<String>,
    pub followers: u64,
}

/// Recommendation stance reported by a Steam Curator.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CuratorRecommendationKind {
    #[default]
    Recommended,
    NotRecommended,
    Informational,
}

/// A single read-only game recommendation from a Steam Curator.
#[derive(Debug, Clone)]
pub struct CuratorRecommendation {
    pub app_id: AppId,
    pub item: Item,
    pub blurb: String,
    pub kind: CuratorRecommendationKind,
    pub content_descriptors: Vec<u32>,
}

/// Bounded page of public Steam Curators.
#[derive(Debug, Clone, Default)]
pub struct CuratorsPage {
    pub curators: Vec<CuratorSummary>,
    pub total_count: Option<u64>,
}

/// Bounded page of recommendations for one Steam Curator.
#[derive(Debug, Clone, Default)]
pub struct CuratorRecommendationsPage {
    pub clan_id: u64,
    pub recommendations: Vec<CuratorRecommendation>,
    pub total_count: Option<u64>,
}

/// Filter curator recommendations against excluded Steam content descriptor IDs.
pub fn filter_curator_recommendations(
    recs: Vec<CuratorRecommendation>,
    excluded_descriptors: &[u32],
) -> Vec<CuratorRecommendation> {
    if excluded_descriptors.is_empty() {
        return recs;
    }
    recs.into_iter()
        .filter(|rec| !rec.content_descriptors.iter().any(|d| excluded_descriptors.contains(d)))
        .collect()
}

// Choose once, before any store clients are created. A preview has no
// transport, including when clients are cloned or switch locale.
static HTTP: std::sync::OnceLock<Option<reqwest::Client>> = std::sync::OnceLock::new();

pub fn disable_for_preview() -> std::io::Result<()> {
    HTTP.set(None).map_err(|_| std::io::Error::other("store already initialized"))
}

#[derive(Clone)]
pub struct StoreClient {
    transport: Option<reqwest::Client>,
    pub country: String,
    pub language: String,
}

impl Default for StoreClient {
    fn default() -> Self {
        Self::new("us", "english")
    }
}

impl StoreClient {
    pub fn new(country: &str, language: &str) -> Self {
        let transport = HTTP.get_or_init(|| {
            Some(reqwest::Client::builder()
                .user_agent(concat!("Aurora/", env!("CARGO_PKG_VERSION")))
                .connect_timeout(std::time::Duration::from_secs(10))
                .timeout(std::time::Duration::from_secs(20))
                .build()
                .expect("http client"))
        });
        Self { transport: transport.clone(), country: country.into(), language: language.into() }
    }

    fn http(&self) -> Result<&reqwest::Client> {
        self.transport.as_ref().ok_or(Error::OfflinePreview)
    }

    /// Price history from IsThereAnyDeal (needs the user's API key).
    pub async fn price_history(&self, key: &str, app: AppId) -> Result<itad::PriceHistory> {
        itad::history(self.http()?, key, app, &self.country).await
    }

    /// Same client with a different region/language (prices and text follow them).
    pub fn with_locale(&self, country: &str, language: &str) -> Self {
        Self { transport: self.transport.clone(), country: country.to_lowercase(), language: language.into() }
    }

    async fn get_locale<T: for<'de> Deserialize<'de>>(&self, path: &str) -> Result<T> {
        Ok(self
            .http()?
            .get(format!("{BASE}/{path}"))
            .query(&[("cc", self.country.as_str()), ("l", self.language.as_str())])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    /// JSON through the disk cache ([`disk`]): an answer saved less than
    /// `max_age` ago is used without asking Steam, and when Steam can't be
    /// reached an older one is used.
    pub(crate) async fn cached_json<T: for<'de> Deserialize<'de>>(&self, req: reqwest::RequestBuilder, max_age: std::time::Duration) -> Result<T> {
        let req = req.build()?;
        let key = req.url().to_string();
        if let Some(v) = disk::read(&key, max_age).and_then(|b| serde_json::from_slice(&b).ok()) {
            return Ok(v);
        }
        let fetched: Result<Vec<u8>> = async { Ok(self.http()?.execute(req).await?.error_for_status()?.bytes().await?.to_vec()) }.await;
        match fetched {
            Ok(bytes) => {
                let v = serde_json::from_slice(&bytes)?;
                disk::write(&key, &bytes);
                Ok(v)
            }
            Err(e) => disk::read_any(&key).and_then(|b| serde_json::from_slice(&b).ok()).ok_or(e),
        }
    }

    // Validate producer-specific payloads before writing the disk cache.
    // Invalid old bytes are a miss, not a permanent successful empty result.
    // A stale response on transport failure must pass the identical validation.
    pub(crate) async fn cached_json_checked<R>(
        &self, req: reqwest::RequestBuilder, max_age: std::time::Duration,
        namespace: &str, decode: impl Fn(&serde_json::Value) -> Result<R>,
    ) -> Result<R> {
        self.cached_json_checked_observed(req, Some(max_age), namespace, decode).await.map(|(value, _)| value)
    }

    // A caller with independently managed freshness can bypass the disk hit.
    // False means validated old bytes on transport failure, not revalidation.
    pub(crate) async fn cached_json_checked_observed<R>(
        &self, req: reqwest::RequestBuilder, max_age: Option<std::time::Duration>,
        namespace: &str, decode: impl Fn(&serde_json::Value) -> Result<R>,
    ) -> Result<(R, bool)> {
        let req = req.build()?;
        let key = format!("{namespace}|{}|{}", self.country.to_ascii_uppercase(), req.url());
        let parse = |bytes: &[u8]| -> Result<R> {
            let value: serde_json::Value = serde_json::from_slice(bytes)?;
            decode(&value)
        };
        if let Some(v) = max_age.and_then(|age| disk::read(&key, age)).and_then(|b| parse(&b).ok()) {
            return Ok((v, true));
        }
        let fetched: Result<Vec<u8>> = async {
            Ok(self.http()?.execute(req).await?.error_for_status()?.bytes().await?.to_vec())
        }.await;
        match fetched {
            Ok(bytes) => {
                let v = parse(&bytes)?;
                disk::write(&key, &bytes);
                Ok((v, true))
            }
            Err(e) => disk::read_any(&key).and_then(|b| parse(&b).ok())
                .map(|v| (v, false)).ok_or(e),
        }
    }

    /// Store front page: spotlight items plus the standard rows.
    pub async fn front(&self) -> Result<(Vec<Item>, Vec<Section>)> {
        let featured: RawFeatured = self.get_locale("featured").await?;
        let cats: HashMap<String, serde_json::Value> = self.get_locale("featuredcategories").await?;
        let (mut spotlight, mut sections) = parse_front(featured, &cats);
        self.check_free(spotlight.iter_mut().chain(sections.iter_mut().flat_map(|s| s.items.iter_mut())).collect()).await;
        Ok((spotlight, sections))
    }

    // MIT upstream 80754ac6: Featured/Search omit a price for free games
    // and for products not sold here. A bounded authoritative GetItems read
    // distinguishes them; unknown responses never manufacture "Free".
    async fn check_free(&self, items: Vec<&mut Item>) {
        let mut uncertain: Vec<_> = items.into_iter()
            .filter(|i| i.price.final_.is_none_or(|n| n == 0)).collect();
        let mut ids: Vec<AppId> = uncertain.iter().map(|i| i.app_id).filter(|id| *id != 0).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.truncate(100);
        let known: HashMap<AppId, query::QueryItem> = if ids.is_empty() { HashMap::new() } else {
            self.items(&ids).await.map(|rows| rows.into_iter().map(|r| (r.app_id, r)).collect())
                .unwrap_or_default()
        };
        for item in &mut uncertain {
            let old = item.price.clone();
            item.price = Price::default();
            let Some(row) = known.get(&item.app_id) else { continue; };
            if row.coming_soon { continue; }
            let confirmed_zero = row.price.final_ == Some(0)
                && (row.is_free || row.package_id.is_some() || row.formatted_price.as_deref().is_some_and(|s| !s.trim().is_empty()));
            if !(confirmed_zero || row.is_free && row.price.final_.is_none()) {
                continue;
            }
            item.price.final_ = Some(0);
            if row.price.discount > 0 && row.price.initial == old.initial && !old.currency.trim().is_empty() {
                item.price.initial = old.initial;
                item.price.currency = old.currency;
                item.price.discount = row.price.discount;
            }
        }
    }

    /// Everything by one developer or publisher (`kind` is "developer" or
    /// "publisher"), like the store's developer and publisher pages.
    pub async fn creator(&self, kind: &str, name: &str) -> Result<Vec<Item>> {
        let Some(kind) = sanitize_creator_kind(kind) else {
            return Ok(Vec::new());
        };
        let Some(name) = sanitize_search_term(name) else {
            return Ok(Vec::new());
        };
        const CREATOR_PAGE_SIZE: u32 = 50;
        let mut ids: Vec<AppId> = Vec::new();
        // Steam's search pages give 50 at a time; a few pages covers almost anyone.
        for page in 0..4u32 {
            let start = page.saturating_mul(CREATOR_PAGE_SIZE);
            let resp: serde_json::Value = self
                .http()?
                .get("https://store.steampowered.com/search/results/")
                .query(&[
                    (kind, name),
                    ("json", "1"),
                    ("infinite", "1"),
                    ("start", &start.to_string()),
                    ("count", &CREATOR_PAGE_SIZE.to_string()),
                    ("cc", &self.country),
                    ("l", &self.language),
                ])
                .send()
                .await?
                .error_for_status()?
                .json()
                .await?;
            let (added, total) = parse_creator_page(&resp, &mut ids);
            if added == 0 || total.is_some_and(|t| ids.len() >= t) {
                break;
            }
        }
        let cards = self.items(&ids).await?;
        // Keep Steam's order (by relevance / release).
        Ok(ids
            .iter()
            .filter_map(|id| cards.iter().find(|c| c.app_id == *id))
            .map(|c| Item { app_id: c.app_id, name: c.name.clone(), header: c.header.clone(), large: None, price: c.price.clone(), windows: c.platforms.0 })
            .collect())
    }

    /// Existing list-only API. Count-aware consumers can use search_with_total;
    /// consumers with content preferences should pass exclusions to search_suggestions.
    pub async fn search(&self, term: &str) -> Result<Vec<Item>> {
        Ok(self.search_with_total(term).await?.items)
    }

    pub async fn search_with_total(&self, term: &str) -> Result<query::SearchPage> {
        self.search_with_total_platforms(term).await.map(|(page, _)| page)
    }

    pub async fn search_with_total_platforms(&self, term: &str) -> Result<query::SearchPlatformEvidence> {
        // A blank query is a known empty Store result, not a not-yet-loaded page.
        if term.trim().is_empty() {
            return Ok((query::SearchPage { store_total: Some(0), ..Default::default() }, Default::default()));
        }
        let Some(term) = sanitize_search_term(term) else {
            return Ok((query::SearchPage::default(), Default::default()));
        };
        // Legacy callers never supplied descriptor preferences. The scoped API never
        // retries an explicitly filtered request against the unfiltered legacy service.
        match self.search_suggestions_with_platforms(term, 50, &[]).await {
            Ok(page) => return Ok(page),
            Err(Error::OfflinePreview) => return Err(Error::OfflinePreview),
            Err(_) => {}
        }
        let resp: RawSearch = self
            .http()?
            .get(format!("{BASE}/storesearch/"))
            .query(&[("term", term), ("cc", &self.country), ("l", &self.language)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let store_total = resp.total;
        let mut evidence = std::collections::HashMap::new();
        let mut conflicted = std::collections::HashSet::new();
        for row in &resp.items {
            if row.kind.eq_ignore_ascii_case("app") && row.id != 0 && !conflicted.contains(&row.id) {
                let flags = row.platforms.evidence();
                if evidence.get(&row.id).is_some_and(|old| *old != flags) {
                    evidence.remove(&row.id);
                    conflicted.insert(row.id);
                } else {
                    evidence.insert(row.id, flags);
                }
            }
        }
        let mut items = parse_search_items(resp);
        for item in &mut items {
            item.windows = evidence.get(&item.app_id).is_some_and(|p| p.windows == Some(true));
        }
        self.check_free(items.iter_mut().collect()).await;
        Ok((query::SearchPage { items, store_total, ..Default::default() }, evidence))
    }

    pub async fn details(&self, id: AppId) -> Result<Details> {
        self.details_with_platforms(id).await.map(|(details, _)| details)
    }

    /// Like details(), this may use the existing disk-cache fallback. The
    /// witness is parsed field presence, not a new fresh-read guarantee.
    pub async fn details_with_platforms(&self, id: AppId) -> Result<(Details, query::PlatformEvidence)> {
        self.details_with_cache(id, DETAILS_FOR).await
    }

    /// Reload a page on explicit retry, even if its previous response was cached.
    pub async fn refresh_details(&self, id: AppId) -> Result<Details> {
        self.details_with_cache(id, std::time::Duration::ZERO).await.map(|(details, _)| details)
    }

    async fn details_with_cache(&self, id: AppId, max_age: std::time::Duration) -> Result<(Details, query::PlatformEvidence)> {
        if id == 0 {
            return Err(Error::NotFound(0));
        }
        let req = self
            .http()?
            .get(format!("{BASE}/appdetails"))
            .query(&[("appids", id.to_string()), ("cc", self.country.clone()), ("l", self.language.clone())]);
        let mut raw: HashMap<String, RawEnvelope> = self.cached_json(req, max_age).await?;
        let d = raw.remove(&id.to_string()).filter(|e| e.success).and_then(|e| e.data).ok_or(Error::NotFound(id))?;
        let edition_options = edition_options::EditionOptions::from_app_details(id, &self.country, &self.language, &d);
        let (min, rec) = match d.pc_requirements {
            serde_json::Value::Object(m) => (
                m.get("minimum").and_then(|v| v.as_str()).map(requirements).unwrap_or_default(),
                m.get("recommended").and_then(|v| v.as_str()).map(requirements).unwrap_or_default(),
            ),
            _ => Default::default(),
        };
        let controller_support = parse_controller_support(d.controller_support.as_deref(), &d.categories);
        let compatibility = self.deck_compat_with_cache(id, max_age).await;
        let platform_evidence = d.platforms.as_ref().map(RawPlatforms::evidence).unwrap_or_default();
        Ok((Details {
            app_id: id,
            name: d.name,
            kind: d.kind,
            short_description: html::text(&d.short_description),
            about: html::parse(&d.about_the_game),
            header: html::valid_http_url(&d.header_image).unwrap_or_else(|| model::art::header(id)),
            background: d.background_raw.or(d.background).and_then(|s| html::valid_http_url(&s)).unwrap_or_default(),
            developers: d.developers,
            publishers: d.publishers,
            genres: d.genres.into_iter().map(|g| g.description).collect(),
            categories: d.categories.into_iter().map(|g| g.description).collect(),
            release_date: d.release_date.as_ref().map(|r| r.date.clone()).unwrap_or_default(),
            coming_soon: d.release_date.map(|r| r.coming_soon).unwrap_or(false),
            is_free: d.is_free,
            price_text: d.price_overview.as_ref().and_then(RawPrice::formatted),
            price: d.price_overview.map(RawPrice::into_price),
            edition_options,
            screenshots: d
                .screenshots
                .into_iter()
                .filter_map(|s| Some(Screenshot { thumb: html::valid_http_url(&s.path_thumbnail)?, full: html::valid_http_url(&s.path_full)? }))
                .collect(),
            requirements_min: min,
            requirements_rec: rec,
            metacritic: d.metacritic.map(|m| m.score),
            recommendations: d.recommendations.map(|r| r.total),
            platforms: platform_evidence.positive(),
            steam_deck: SteamDeckCompat::from_category(compatibility.resolved_category),
            steamos_resolved_category: compatibility.steamos_resolved_category,
            resolved_items: compatibility.resolved_items,
            controller_support,
            languages: html::text(&d.supported_languages),
            website: d.website.and_then(|w| html::valid_http_url(&w)),
            content_descriptors: d.content_descriptors.as_ref().map(|c| c.ids.clone()).unwrap_or_default(),
            content_notes: d.content_descriptors.and_then(|c| c.notes).filter(|n| !n.is_empty()),
            package_id: d
                .package_groups
                .iter()
                .find(|g| g.name == "default")
                .or(d.package_groups.first())
                .and_then(|g| g.subs.first())
                .map(|s| s.packageid)
                .or(d.packages.first().copied()),
            dlc: d.dlc,
        }, platform_evidence))
    }

    fn deck_compat_request(&self, id: AppId) -> Result<reqwest::RequestBuilder> {
        Ok(self.http()?.get("https://store.steampowered.com/saleaction/ajaxgetdeckappcompatibilityreport")
            .query(&[("nAppID", id.to_string()), ("l", self.language.clone()), ("cc", self.country.clone())]))
    }

    async fn deck_compat_with_cache(&self, id: AppId, max_age: std::time::Duration) -> RawDeckResults {
        let Ok(req) = self.deck_compat_request(id) else {
            return RawDeckResults::default();
        };
        // cached_json keys by URL: the locale naturally isolates localized reports.
        match self.cached_json::<RawDeckReport>(req, max_age).await {
            Ok(report) => report.into_results(),
            Err(_) => RawDeckResults::default(),
        }
    }

    fn curators_request(&self, start: u32, count: u32) -> Result<reqwest::RequestBuilder> {
        let clamped = count.min(MAX_CURATORS_COUNT);
        Ok(self
            .http()?
            .get("https://store.steampowered.com/curators/ajaxgetcurators/render/")
            .query(&[
                ("start", start.to_string()),
                ("count", clamped.to_string()),
                ("cc", self.country.clone()),
                ("l", self.language.clone()),
            ]))
    }

    /// Public read-only Steam Curators directory (no follow/unfollow or account writes).
    pub async fn curators(&self, start: u32, count: u32) -> Result<CuratorsPage> {
        if count == 0 {
            return Ok(CuratorsPage::default());
        }
        let req = self.curators_request(start, count)?;
        self.cached_json_checked(req, CURATORS_CACHE_TTL, "curators-directory", parse_curators_response)
            .await
    }

    fn curator_recommendations_request(&self, clan_id: u64, start: u32, count: u32) -> Result<reqwest::RequestBuilder> {
        let clamped = count.min(MAX_CURATORS_COUNT);
        Ok(self
            .http()?
            .get(format!("https://store.steampowered.com/curator/{clan_id}/ajaxgetfilteredrecommendations/render/"))
            .query(&[
                ("start", start.to_string()),
                ("count", clamped.to_string()),
                ("sort", "recent".to_string()),
                ("filter", "all".to_string()),
                ("cc", self.country.clone()),
                ("l", self.language.clone()),
            ]))
    }

    /// Public read-only recommendations for one Steam Curator, hydrated with
    /// localized store cards and filtered against `excluded_descriptors`.
    pub async fn curator_recommendations(
        &self,
        clan_id: u64,
        start: u32,
        count: u32,
        excluded_descriptors: &[u32],
    ) -> Result<CuratorRecommendationsPage> {
        if clan_id == 0 || count == 0 {
            return Ok(CuratorRecommendationsPage { clan_id, ..Default::default() });
        }
        let req = self.curator_recommendations_request(clan_id, start, count)?;
        let raw = self
            .cached_json_checked(req, CURATORS_CACHE_TTL, "curator-recommendations", |value| {
                parse_curator_recommendations_response(clan_id, value)
            })
            .await?;
        if raw.entries.is_empty() {
            return Ok(CuratorRecommendationsPage {
                clan_id,
                recommendations: Vec::new(),
                total_count: raw.total_count,
            });
        }
        let app_ids: Vec<AppId> = raw.entries.iter().map(|entry| entry.app_id).collect();
        let cards: HashMap<AppId, query::QueryItem> = self
            .items(&app_ids)
            .await?
            .into_iter()
            .map(|item| (item.app_id, item))
            .collect();
        let browse_map: HashMap<AppId, Vec<u32>> = if excluded_descriptors.is_empty() {
            self.browse(&app_ids)
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|info| (info.app_id, info.content_descriptors))
                .collect()
        } else {
            self.browse(&app_ids)
                .await?
                .into_iter()
                .map(|info| (info.app_id, info.content_descriptors))
                .collect()
        };

        let mut hydrated = Vec::with_capacity(raw.entries.len());
        let mut filtered_any = false;
        for entry in raw.entries {
            let descriptors = if let Some(desc) = browse_map.get(&entry.app_id) {
                desc.clone()
            } else if !entry.content_descriptors.is_empty() {
                entry.content_descriptors
            } else if !excluded_descriptors.is_empty() {
                // Fail closed when mature content filters are active and descriptor evidence is missing.
                filtered_any = true;
                continue;
            } else {
                Vec::new()
            };
            let item = if let Some(card) = cards.get(&entry.app_id) {
                Item {
                    app_id: card.app_id,
                    name: card.name.clone(),
                    header: card.header.clone(),
                    large: card.capsule.clone(),
                    price: card.price.clone(),
                    windows: card.platforms.0,
                }
            } else {
                Item {
                    app_id: entry.app_id,
                    name: if entry.fallback_name.is_empty() {
                        format!("App {}", entry.app_id)
                    } else {
                        entry.fallback_name
                    },
                    header: model::art::header(entry.app_id),
                    large: None,
                    price: Price::default(),
                    windows: false,
                }
            };
            hydrated.push(CuratorRecommendation {
                app_id: entry.app_id,
                item,
                blurb: entry.blurb,
                kind: entry.kind,
                content_descriptors: descriptors,
            });
        }
        let before = hydrated.len();
        let recommendations = filter_curator_recommendations(hydrated, excluded_descriptors);
        filtered_any |= recommendations.len() != before;
        Ok(CuratorRecommendationsPage {
            clan_id,
            recommendations,
            total_count: if filtered_any { None } else { raw.total_count },
        })
    }
}

fn parse_controller_support(raw: Option<&str>, categories: &[RawDesc]) -> ControllerSupport {
    if let Some(level) = raw.map(|s| s.trim().to_ascii_lowercase()) {
        match level.as_str() {
            "full" => return ControllerSupport::Full,
            "partial" => return ControllerSupport::Partial,
            _ => {}
        }
    }
    let mut partial = false;
    for cat in categories {
        match cat.id {
            Some(28) => return ControllerSupport::Full,
            Some(18) => partial = true,
            _ => {
                let lower = cat.description.to_ascii_lowercase();
                if lower.contains("full controller") || cat.description.contains("完全支持控制器") {
                    return ControllerSupport::Full;
                }
                if lower.contains("partial controller") || cat.description.contains("部分支持控制器") {
                    partial = true;
                }
            }
        }
    }
    if partial { ControllerSupport::Partial } else { ControllerSupport::None }
}

impl RawDeckReport {
    fn into_results(self) -> RawDeckResults {
        if self.success == 1 { self.results.unwrap_or_default() } else { RawDeckResults::default() }
    }
}

// Preserve the existing category-only fixtures alongside the richer report assertions.
#[cfg(test)]
fn deck_compat_from_report(report: RawDeckReport) -> SteamDeckCompat {
    SteamDeckCompat::from_category(report.into_results().resolved_category)
}

#[derive(Deserialize)]
struct RawDeckReport {
    #[serde(default, deserialize_with = "bool_or_u32_str_or_num")]
    success: u32,
    #[serde(default)]
    results: Option<RawDeckResults>,
}

#[derive(Default, Deserialize)]
struct RawDeckResults {
    #[serde(default, deserialize_with = "u8_str_or_num")]
    resolved_category: u8,
    #[serde(default, deserialize_with = "opt_compat_category")]
    steamos_resolved_category: Option<u8>,
    #[serde(default, deserialize_with = "null_default")]
    resolved_items: Vec<serde_json::Value>,
}

fn opt_compat_category<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<Option<u8>, D::Error> {
    Ok(opt_u64_str_or_num(d)?.and_then(|n| n.try_into().ok()))
}

/// System requirements without the leading "Minimum:" / "Recommended:" label
/// (the UI shows its own heading).
fn requirements(src: &str) -> Vec<html::Block> {
    let mut blocks = html::parse(src);
    if let Some(html::Block::Paragraph(runs)) = blocks.first() {
        if runs.len() == 1 && runs[0].0.trim_end().ends_with(':') && runs[0].0.len() < 40 {
            blocks.remove(0);
        }
    }
    blocks
}

fn sanitize_search_term(term: &str) -> Option<&str> {
    let trimmed = term.trim();
    if trimmed.is_empty() || trimmed.chars().all(|c| c.is_control() || c.is_whitespace()) {
        None
    } else {
        Some(trimmed)
    }
}

fn sanitize_creator_kind(kind: &str) -> Option<&'static str> {
    let trimmed = kind.trim();
    if trimmed.eq_ignore_ascii_case("developer") {
        Some("developer")
    } else if trimmed.eq_ignore_ascii_case("publisher") {
        Some("publisher")
    } else {
        None
    }
}

fn parse_front(featured: RawFeatured, cats: &HashMap<String, serde_json::Value>) -> (Vec<Item>, Vec<Section>) {
    let mut spotlight: Vec<Item> = featured
        .large_capsules
        .into_iter()
        .chain(featured.featured_win)
        .filter(|i| i.kind == 0 && i.id != 0)
        .map(Item::from)
        .collect();
    dedup(&mut spotlight);

    let mut sections = Vec::new();
    for key in ["specials", "top_sellers", "new_releases", "coming_soon"] {
        let Some(v) = cats.get(key) else { continue };
        let Ok(cat) = serde_json::from_value::<RawCategory>(v.clone()) else { continue };
        let mut items: Vec<Item> = cat
            .items
            .into_iter()
            .filter(|i| i.kind == 0 && i.id != 0)
            .map(Item::from)
            .collect();
        dedup(&mut items);
        if !items.is_empty() {
            sections.push(Section { id: key.into(), title: cat.name, items });
        }
    }
    (spotlight, sections)
}

fn parse_search_items(resp: RawSearch) -> Vec<Item> {
    let mut items: Vec<Item> = resp
        .items
        .into_iter()
        .filter(|i| i.kind.eq_ignore_ascii_case("app") && i.id != 0)
        .map(|i| Item {
            app_id: i.id,
            header: model::art::header(i.id),
            large: None,
            name: i.name,
            windows: i.platforms.windows == Some(true),
            price: i
                .price
                .map(|p| Price {
                    discount: p.initial.zip(p.final_).map_or(0, |(initial, final_)| discount(initial, final_)),
                    initial: p.initial,
                    final_: p.final_,
                    currency: p.currency,
                })
                .unwrap_or_default(),
        })
        .collect();
    dedup(&mut items);
    items
}

fn parse_creator_page(resp: &serde_json::Value, ids: &mut Vec<AppId>) -> (usize, Option<usize>) {
    let html = resp.get("results_html").and_then(|h| h.as_str()).unwrap_or_default();
    let before = ids.len();
    for part in html.split("data-ds-appid=\"").skip(1) {
        // Require a closing quote so truncated HTML at EOF never parses a partial app ID.
        let Some((attr_val, _)) = part.split_once('"') else {
            continue;
        };
        // Bundles list several ids ("10,20"); the first non-zero valid app id is the main app.
        let first = attr_val.split(',').next().unwrap_or_default().trim();
        if let Ok(id) = first.parse::<AppId>()
            && id != 0
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    let total = resp.get("total_count").and_then(|v| {
        v.as_u64()
            .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            .map(|n| usize::try_from(n).unwrap_or(usize::MAX))
    });
    (ids.len().saturating_sub(before), total)
}

#[derive(Debug, Clone)]
struct RawCuratorRecEntry {
    app_id: AppId,
    fallback_name: String,
    blurb: String,
    kind: CuratorRecommendationKind,
    content_descriptors: Vec<u32>,
}

#[derive(Debug, Default)]
struct RawCuratorRecsPage {
    entries: Vec<RawCuratorRecEntry>,
    total_count: Option<u64>,
}

fn curator_contract_error(reason: &'static str) -> Error {
    Error::Json(<serde_json::Error as serde::de::Error>::custom(reason))
}

fn json_opt_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().replace(',', "").parse::<u64>().ok()))
}

fn json_success_explicitly_false(value: &serde_json::Value) -> bool {
    match value.get("success") {
        Some(serde_json::Value::Bool(false)) => true,
        Some(serde_json::Value::Number(n)) => n.as_u64() == Some(0),
        Some(serde_json::Value::String(s)) => {
            let trimmed = s.trim();
            trimmed == "0" || trimmed.eq_ignore_ascii_case("false")
        }
        _ => false,
    }
}

fn parse_curator_rec_kind(raw: &str) -> CuratorRecommendationKind {
    let lower = raw.trim().to_ascii_lowercase();
    if lower == "1" || lower.contains("not_recommended") || lower.contains("not recommended") {
        CuratorRecommendationKind::NotRecommended
    } else if lower == "2" || lower.contains("informational") {
        CuratorRecommendationKind::Informational
    } else {
        CuratorRecommendationKind::Recommended
    }
}

fn extract_html_attr<'a>(fragment: &'a str, attr: &str) -> Option<&'a str> {
    let needle = format!("{attr}=\"");
    let rest = fragment.split_once(&needle)?.1;
    rest.split_once('"').map(|(val, _)| val)
}

fn extract_html_class_text(fragment: &str, class_needle: &str) -> String {
    let Some((_, after_class)) = fragment.split_once(class_needle) else {
        return String::new();
    };
    let Some((_, after_gt)) = after_class.split_once('>') else {
        return String::new();
    };
    let inner = after_gt.split_once("</").map(|(head, _)| head).unwrap_or(after_gt);
    html::text(inner).trim().to_string()
}

fn parse_curators_response(value: &serde_json::Value) -> Result<CuratorsPage> {
    if !value.is_object() || json_success_explicitly_false(value) {
        return Err(curator_contract_error("invalid curators response"));
    }
    let total_count = value
        .get("total_count")
        .or_else(|| value.get("response").and_then(|r| r.get("total_count")))
        .and_then(json_opt_u64);

    let mut curators = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if let Some(list) = value
        .get("curators")
        .or_else(|| value.get("response").and_then(|r| r.get("curators")))
        .and_then(|v| v.as_array())
    {
        for row in list {
            let Some(clan_id) = row
                .get("clan_id")
                .or_else(|| row.get("clanid"))
                .and_then(json_opt_u64)
                .filter(|&id| id != 0)
            else {
                continue;
            };
            if !seen.insert(clan_id) {
                continue;
            }
            let raw_name = row.get("name").and_then(|v| v.as_str()).unwrap_or_default();
            let name = html::text(raw_name).trim().to_string();
            if name.is_empty() {
                continue;
            }
            let tagline = row
                .get("tagline")
                .or_else(|| row.get("desc"))
                .and_then(|v| v.as_str())
                .map(|s| html::text(s).trim().to_string())
                .unwrap_or_default();
            let avatar = row
                .get("avatar")
                .or_else(|| row.get("avatar_url"))
                .and_then(|v| v.as_str())
                .and_then(html::valid_http_url);
            let followers = row
                .get("followers")
                .or_else(|| row.get("total_followers"))
                .and_then(json_opt_u64)
                .unwrap_or(0);
            curators.push(CuratorSummary { clan_id, name, tagline, avatar, followers });
        }
        return Ok(CuratorsPage { curators, total_count });
    }

    let html_src = value.get("results_html").and_then(|v| v.as_str()).unwrap_or_default();
    if !html_src.is_empty() {
        for block in html_src.split("data-clanid=\"").skip(1) {
            let Some((raw_id, rest)) = block.split_once('"') else {
                continue;
            };
            let Ok(clan_id) = raw_id.trim().parse::<u64>() else {
                continue;
            };
            if clan_id == 0 || !seen.insert(clan_id) {
                continue;
            }
            let name = {
                let by_class = extract_html_class_text(rest, "curator_name");
                if !by_class.is_empty() {
                    by_class
                } else {
                    extract_html_class_text(rest, "name")
                }
            };
            if name.is_empty() {
                continue;
            }
            let tagline = {
                let by_tagline = extract_html_class_text(rest, "tagline");
                if !by_tagline.is_empty() {
                    by_tagline
                } else {
                    extract_html_class_text(rest, "desc")
                }
            };
            let avatar = extract_html_attr(rest, "src").and_then(html::valid_http_url);
            let followers = extract_html_class_text(rest, "num_followers")
                .chars()
                .filter(|c| c.is_ascii_digit())
                .collect::<String>()
                .parse::<u64>()
                .unwrap_or(0);
            curators.push(CuratorSummary { clan_id, name, tagline, avatar, followers });
        }
    }
    Ok(CuratorsPage { curators, total_count })
}

fn parse_curator_recommendations_response(clan_id: u64, value: &serde_json::Value) -> Result<RawCuratorRecsPage> {
    if clan_id == 0 || !value.is_object() || json_success_explicitly_false(value) {
        return Err(curator_contract_error("invalid curator recommendations response"));
    }
    let total_count = value
        .get("total_count")
        .or_else(|| value.get("response").and_then(|r| r.get("total_count")))
        .and_then(json_opt_u64);

    let mut entries = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if let Some(list) = value
        .get("recommendations")
        .or_else(|| value.get("response").and_then(|r| r.get("recommendations")))
        .and_then(|v| v.as_array())
    {
        for row in list {
            let Some(app_id) = row
                .get("appid")
                .or_else(|| row.get("app_id"))
                .and_then(json_opt_u64)
                .and_then(|n| AppId::try_from(n).ok())
                .filter(|&id| id != 0)
            else {
                continue;
            };
            if !seen.insert(app_id) {
                continue;
            }
            let fallback_name = row
                .get("name")
                .and_then(|v| v.as_str())
                .map(|s| html::text(s).trim().to_string())
                .unwrap_or_default();
            let blurb = row
                .get("blurb")
                .or_else(|| row.get("recommendation_blurb"))
                .and_then(|v| v.as_str())
                .map(|s| html::text(s).trim().to_string())
                .unwrap_or_default();
            let kind = row
                .get("recommendation_state")
                .or_else(|| row.get("kind"))
                .map(|v| match v {
                    serde_json::Value::Number(n) => parse_curator_rec_kind(&n.to_string()),
                    serde_json::Value::String(s) => parse_curator_rec_kind(s),
                    _ => CuratorRecommendationKind::Recommended,
                })
                .unwrap_or_default();
            let content_descriptors = row
                .get("content_descriptors")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(json_opt_u64)
                        .filter_map(|n| u32::try_from(n).ok())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            entries.push(RawCuratorRecEntry {
                app_id,
                fallback_name,
                blurb,
                kind,
                content_descriptors,
            });
        }
        return Ok(RawCuratorRecsPage { entries, total_count });
    }

    let html_src = value.get("results_html").and_then(|v| v.as_str()).unwrap_or_default();
    if !html_src.is_empty() {
        for block in html_src.split("data-ds-appid=\"").skip(1) {
            let Some((raw_id, rest)) = block.split_once('"') else {
                continue;
            };
            let first = raw_id.split(',').next().unwrap_or_default().trim();
            let Ok(app_id) = first.parse::<AppId>() else {
                continue;
            };
            if app_id == 0 || !seen.insert(app_id) {
                continue;
            }
            let blurb = extract_html_class_text(rest, "recommendation_desc");
            let kind = if rest.contains("color_not_recommended") {
                CuratorRecommendationKind::NotRecommended
            } else if rest.contains("color_informational") {
                CuratorRecommendationKind::Informational
            } else {
                CuratorRecommendationKind::Recommended
            };
            let fallback_name = extract_html_class_text(rest, "title");
            entries.push(RawCuratorRecEntry {
                app_id,
                fallback_name,
                blurb,
                kind,
                content_descriptors: Vec::new(),
            });
        }
    }
    Ok(RawCuratorRecsPage { entries, total_count })
}

fn dedup(items: &mut Vec<Item>) {
    let mut seen = std::collections::HashSet::new();
    items.retain(|i| seen.insert(i.app_id));
}

fn discount(initial: u64, final_: u64) -> u8 {
    if initial == 0 || final_ >= initial {
        0
    } else {
        let saved = u128::from(initial - final_);
        ((saved * 100) / u128::from(initial)).min(100) as u8
    }
}

/// Store page URL, used for checkout in the browser.
pub fn store_url(id: AppId) -> String {
    format!("https://store.steampowered.com/app/{id}")
}

// ---- raw JSON ----

fn null_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn opt_u32_str_or_num<'de, D>(d: D) -> std::result::Result<Option<u32>, D::Error>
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
        Some(StrOrNum::Num(n)) => u32::try_from(n).ok(),
        Some(StrOrNum::Str(s)) => s.trim().parse::<u32>().ok(),
        None => None,
    })
}

fn u32_str_or_num<'de, D>(d: D) -> std::result::Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(opt_u32_str_or_num(d)?.unwrap_or(0))
}

fn opt_u64_str_or_num<'de, D>(d: D) -> std::result::Result<Option<u64>, D::Error>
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

fn u64_str_or_num<'de, D>(d: D) -> std::result::Result<u64, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(opt_u64_str_or_num(d)?.unwrap_or(0))
}

fn u8_str_or_num<'de, D>(d: D) -> std::result::Result<u8, D::Error>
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
        Some(StrOrNum::Num(n)) => u8::try_from(n).unwrap_or(0),
        Some(StrOrNum::Str(s)) => s.trim().parse::<u8>().unwrap_or(0),
        None => 0,
    })
}

fn vec_u32_str_or_num<'de, D>(d: D) -> std::result::Result<Vec<u32>, D::Error>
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

fn bool_or_u32_str_or_num<'de, D>(d: D) -> std::result::Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum BoolOrStrOrNum {
        Bool(bool),
        Num(u64),
        Str(String),
    }
    Ok(match Option::<BoolOrStrOrNum>::deserialize(d)? {
        Some(BoolOrStrOrNum::Bool(b)) => u32::from(b),
        Some(BoolOrStrOrNum::Num(n)) => u32::try_from(n).unwrap_or(0),
        Some(BoolOrStrOrNum::Str(s)) => {
            let trimmed = s.trim();
            if trimmed.eq_ignore_ascii_case("true") {
                1
            } else if trimmed.eq_ignore_ascii_case("false") {
                0
            } else {
                trimmed.parse::<u32>().unwrap_or(0)
            }
        }
        None => 0,
    })
}

#[derive(Deserialize)]
struct RawFeatured {
    #[serde(default, deserialize_with = "null_default")]
    large_capsules: Vec<RawItem>,
    #[serde(default, deserialize_with = "null_default")]
    featured_win: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawCategory {
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    #[serde(default, deserialize_with = "null_default")]
    items: Vec<RawItem>,
}

#[derive(Deserialize)]
struct RawItem {
    #[serde(default, deserialize_with = "u32_str_or_num")]
    id: AppId,
    #[serde(rename = "type", default, deserialize_with = "u8_str_or_num")]
    kind: u8,
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    #[serde(default, deserialize_with = "u8_str_or_num")]
    discount_percent: u8,
    #[serde(default, deserialize_with = "opt_u64_str_or_num")]
    original_price: Option<u64>,
    #[serde(default, deserialize_with = "opt_u64_str_or_num")]
    final_price: Option<u64>,
    #[serde(default, deserialize_with = "null_default")]
    currency: String,
    #[serde(default, deserialize_with = "null_default")]
    header_image: String,
    #[serde(default)]
    large_capsule_image: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    windows_available: bool,
}

impl From<RawItem> for Item {
    fn from(i: RawItem) -> Self {
        Item {
            app_id: i.id,
            header: html::valid_http_url(&i.header_image).unwrap_or_else(|| model::art::header(i.id)),
            large: i.large_capsule_image.and_then(|s| html::valid_http_url(&s)),
            name: i.name,
            windows: i.windows_available,
            price: Price {
                initial: i.original_price,
                final_: i.final_price,
                discount: i.discount_percent.min(100),
                currency: i.currency,
            },
        }
    }
}

#[derive(Deserialize)]
struct RawSearch {
    #[serde(default, deserialize_with = "opt_u64_str_or_num")]
    total: Option<u64>,
    #[serde(default, deserialize_with = "null_default")]
    items: Vec<RawSearchItem>,
}

#[derive(Deserialize)]
struct RawSearchItem {
    #[serde(rename = "type", default, deserialize_with = "null_default")]
    kind: String,
    #[serde(default, deserialize_with = "u32_str_or_num")]
    id: AppId,
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    #[serde(default)]
    price: Option<RawSearchPrice>,
    #[serde(default, deserialize_with = "null_default")]
    platforms: RawPlatforms,
}

#[derive(Deserialize)]
struct RawSearchPrice {
    #[serde(default, deserialize_with = "null_default")]
    currency: String,
    #[serde(default, deserialize_with = "opt_u64_str_or_num")]
    initial: Option<u64>,
    #[serde(rename = "final", default, deserialize_with = "opt_u64_str_or_num")]
    final_: Option<u64>,
}

#[derive(Deserialize, Default)]
struct RawPlatforms {
    windows: Option<bool>,
    mac: Option<bool>,
    linux: Option<bool>,
}

impl RawPlatforms {
    fn evidence(&self) -> query::PlatformEvidence {
        query::PlatformEvidence { windows: self.windows, mac: self.mac, linux: self.linux }
    }
}

fn opt_raw_details<'de, D>(d: D) -> std::result::Result<Option<RawDetails>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let val = serde_json::Value::deserialize(d)?;
    if !val.is_object() {
        return Ok(None);
    }
    Ok(serde_json::from_value::<RawDetails>(val).ok())
}

#[derive(Deserialize)]
struct RawEnvelope {
    #[serde(default, deserialize_with = "null_default")]
    success: bool,
    #[serde(default, deserialize_with = "opt_raw_details")]
    data: Option<RawDetails>,
}

#[derive(Deserialize)]
struct RawDetails {
    // Non-authoritative for legacy details; the browse-only edition projector
    // uses a present value to cross-check the requested AppID.
    #[serde(default)]
    steam_appid: serde_json::Value,
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    #[serde(rename = "type", default, deserialize_with = "null_default")]
    kind: String,
    #[serde(default, deserialize_with = "null_default")]
    short_description: String,
    #[serde(default, deserialize_with = "null_default")]
    about_the_game: String,
    #[serde(default, deserialize_with = "null_default")]
    header_image: String,
    #[serde(default)]
    background: Option<String>,
    #[serde(default)]
    background_raw: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    is_free: bool,
    #[serde(default, deserialize_with = "null_default")]
    developers: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    publishers: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    genres: Vec<RawDesc>,
    #[serde(default, deserialize_with = "null_default")]
    categories: Vec<RawDesc>,
    #[serde(default)]
    release_date: Option<RawRelease>,
    #[serde(default)]
    price_overview: Option<RawPrice>,
    #[serde(default, deserialize_with = "null_default")]
    screenshots: Vec<RawShot>,
    #[serde(default)]
    pc_requirements: serde_json::Value,
    #[serde(default)]
    metacritic: Option<RawMeta>,
    #[serde(default)]
    recommendations: Option<RawRecs>,
    #[serde(default)]
    platforms: Option<RawPlatforms>,
    #[serde(default)]
    controller_support: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    supported_languages: String,
    #[serde(default)]
    website: Option<String>,
    #[serde(default)]
    content_descriptors: Option<RawDescriptors>,
    #[serde(default, deserialize_with = "vec_u32_str_or_num")]
    packages: Vec<u32>,
    #[serde(default, deserialize_with = "null_default")]
    package_groups: Vec<RawPackageGroup>,
    #[serde(default, deserialize_with = "vec_u32_str_or_num")]
    dlc: Vec<AppId>,
}

#[derive(Deserialize)]
struct RawPackageGroup {
    #[serde(default, deserialize_with = "null_default")]
    name: String,
    #[serde(default)]
    title: serde_json::Value,
    #[serde(default, deserialize_with = "null_default")]
    subs: Vec<RawSub>,
}

// Only this row supplies the package identity, caption and final amount.
// RawPrice is App-level and does not supply any missing package fields.
#[derive(Deserialize)]
struct RawSub {
    #[serde(default, deserialize_with = "u32_str_or_num")]
    packageid: u32,
    #[serde(default)]
    option_text: serde_json::Value,
    #[serde(default)]
    price_in_cents_with_discount: serde_json::Value,
    #[serde(default)]
    currency: serde_json::Value,
}

#[derive(Deserialize)]
struct RawDescriptors {
    #[serde(default, deserialize_with = "vec_u32_str_or_num")]
    ids: Vec<u32>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Deserialize)]
struct RawDesc {
    #[serde(default, deserialize_with = "opt_u32_str_or_num")]
    id: Option<u32>,
    #[serde(default, deserialize_with = "null_default")]
    description: String,
}
#[derive(Deserialize)]
struct RawRelease {
    #[serde(default, deserialize_with = "null_default")]
    coming_soon: bool,
    #[serde(default, deserialize_with = "null_default")]
    date: String,
}
#[derive(Deserialize)]
struct RawPrice {
    #[serde(default, deserialize_with = "null_default")]
    currency: String,
    #[serde(default, deserialize_with = "detail_amount")]
    initial: Option<u64>,
    #[serde(rename = "final", default, deserialize_with = "detail_amount")]
    final_: Option<u64>,
    #[serde(default, deserialize_with = "u8_str_or_num")]
    discount_percent: u8,
    #[serde(default, deserialize_with = "null_default")]
    final_formatted: String,
}

fn detail_amount<'de, D>(d: D) -> std::result::Result<Option<u64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(edition_options::unsigned(&serde_json::Value::deserialize(d)?))
}

impl RawPrice {
    fn formatted(&self) -> Option<String> {
        (!self.final_formatted.trim().is_empty()).then(|| self.final_formatted.clone())
    }

    fn into_price(self) -> Price {
        Price {
            initial: self.initial,
            final_: self.final_,
            discount: self.discount_percent.min(100),
            currency: self.currency,
        }
    }
}
#[derive(Deserialize)]
struct RawShot {
    #[serde(default, deserialize_with = "null_default")]
    path_thumbnail: String,
    #[serde(default, deserialize_with = "null_default")]
    path_full: String,
}
#[derive(Deserialize)]
struct RawMeta {
    #[serde(default, deserialize_with = "u32_str_or_num")]
    score: u32,
}
#[derive(Deserialize)]
struct RawRecs {
    #[serde(default, deserialize_with = "u64_str_or_num")]
    total: u64,
}

#[cfg(test)]
const TEST_STEAM_LANGUAGES: [&str; 5] = ["schinese", "english", "russian", "french", "spanish"];

#[cfg(test)]
fn test_locale_client(language: &str) -> StoreClient {
    // Request building only: deliberately avoid the global transport and networking.
    StoreClient {
        transport: Some(reqwest::Client::builder().no_proxy().build().unwrap()),
        country: "us".into(),
        language: "unused-test-initial-locale".into(),
    }.with_locale("CN", language)
}

#[cfg(test)]
fn test_request_query(req: &reqwest::Request) -> std::collections::HashMap<String, String> {
    let pairs: Vec<_> = req.url().query_pairs().into_owned().collect();
    let result: std::collections::HashMap<_, _> = pairs.iter().cloned().collect();
    assert_eq!(pairs.len(), result.len(), "duplicate query parameter");
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn deck_compatibility_request_has_locale_specific_cache_key() {
        let mut urls = std::collections::HashSet::new();
        for language in super::TEST_STEAM_LANGUAGES {
            let api = super::test_locale_client(language);
            let req = api.deck_compat_request(440).unwrap().build().unwrap();
            assert_eq!(req.url().host_str(), Some("store.steampowered.com"));
            assert_eq!(req.url().path(), "/saleaction/ajaxgetdeckappcompatibilityreport");
            let q = super::test_request_query(&req);
            assert_eq!(q.len(), 3);
            assert_eq!(q["cc"], "cn");
            assert_eq!(q["nAppID"], "440");
            assert_eq!(q["l"], language);
            assert!(urls.insert(req.url().to_string()));
        }
        assert_eq!(urls.len(), 5);
    }

    #[test]
    fn distinct_steamos_verdict_and_localized_rows_survive() {
        let rows = serde_json::json!([{"display_type":2,"loc_token":"#SteamOS_Test","localized_string":"texte","new_field":43}]);
        let raw = serde_json::json!({"success":1,"results":{"resolved_category":3,"steamos_resolved_category":"1","resolved_items":rows}});
        let results = serde_json::from_value::<super::RawDeckReport>(raw.clone()).unwrap().into_results();
        assert_eq!((results.resolved_category, results.steamos_resolved_category), (3, Some(1)));
        assert_eq!(serde_json::json!(results.resolved_items), rows);
        for value in [serde_json::json!({"success":true,"results":{"resolved_category":3}}), serde_json::json!({"success":0,"results":raw["results"]})] {
            let results = serde_json::from_value::<super::RawDeckReport>(value).unwrap().into_results();
            assert!(results.steamos_resolved_category.is_none() && results.resolved_items.is_empty());
        }
    }

    #[test]
    fn legacy_store_total_is_not_the_truncated_result_length() {
        for (raw, expected) in [
            (serde_json::json!({"items":[{"type":"app","id":10}],"total":"23"}), Some(23)),
            (serde_json::json!({"items":[],"total":0}), Some(0)),
            (serde_json::json!({"items":[{"type":"app","id":10}]}), None),
        ] {
            let search: super::RawSearch = serde_json::from_value(raw).unwrap();
            assert_eq!(search.total, expected);
        }
    }

    #[test]
    fn w10_unknown_price_never_claims_free_or_guesses_currency() {
        use super::Price;
        assert_eq!(Price::default().label(), "");
        assert_eq!(Price { final_: Some(400), ..Default::default() }.label(), "");
        assert_eq!(Price { final_: Some(0), ..Default::default() }.label(), "Free");
        let sale = Price { initial: Some(1000), final_: Some(500), discount: 50, currency: "EUR".into() };
        assert!(!sale.label().is_empty());
        assert!(sale.original_label().is_some());
    }

    #[test]
    fn w52_app_details_only_explicit_final_amount_becomes_zero() {
        use serde_json::json;
        for (raw, expected_amount, expected_text) in [
            (json!({}), None, None),
            (json!({"initial":450,"final":null}), None, None),
            (json!({"final":-1}), None, None),
            (json!({"final":"malformed"}), None, None),
            (json!({"final":false,"final_formatted":"$4.50"}), None, Some("$4.50")),
            (json!({"final_formatted":"$4.50"}), None, Some("$4.50")),
            (json!({"final":0}), Some(0), None),
            (json!({"final":"0"}), Some(0), None),
            (json!({"final":450,"currency":"USD"}), Some(450), None),
        ] {
            let raw: super::RawPrice = serde_json::from_value(raw).unwrap();
            assert_eq!(raw.formatted().as_deref(), expected_text);
            let price = raw.into_price();
            assert_eq!(price.final_, expected_amount);
            if expected_amount.is_none() {
                assert!(price.label().is_empty());
            } else if expected_amount == Some(0) {
                assert_eq!(price.label(), "Free");
            }
        }
    }

    #[test]
    fn w52_app_details_free_flag_is_separate_from_a_missing_amount() {
        let synthetic = serde_json::json!({
            "42":{"success":true,"data":{"is_free":true,"price_overview":{"currency":"USD"}}},
            "43":{"success":true,"data":{"is_free":false,"price_overview":{"currency":"USD","final":0}}},
            "44":{"success":true,"data":{"is_free":true}}
        });
        let d: std::collections::HashMap<String, super::RawEnvelope> = serde_json::from_value(synthetic).unwrap();
        assert!(d["42"].data.as_ref().unwrap().is_free);
        assert_eq!(d["42"].data.as_ref().unwrap().price_overview.as_ref().unwrap().final_, None);
        assert!(!d["43"].data.as_ref().unwrap().is_free);
        assert_eq!(d["43"].data.as_ref().unwrap().price_overview.as_ref().unwrap().final_, Some(0));
        assert!(d["44"].data.as_ref().unwrap().is_free);
        assert!(d["44"].data.as_ref().unwrap().price_overview.is_none());
    }

    #[test]
    fn w53_raw_details_independent_packages_do_not_inherit_the_app_price() {
        use super::edition_options::EditionOptions;
        for amount in [None, Some(0)] {
            let mut payload = serde_json::json!({
                "steam_appid": 42,
                "is_free": false,
                "price_overview": {"currency": "USD"},
                "package_groups": [{"subs": [
                    {"packageid": 101, "option_text": "<b>Expansion</b>", "price_in_cents_with_discount": 2499},
                    {"packageid": 102, "option_text": "Wrong currency", "currency": "EUR",
                        "price_in_cents_with_discount": 899},
                    {"packageid": 103, "option_text": "Unknown"},
                    {"packageid": 104, "option_text": "Explicit zero", "price_in_cents_with_discount": 0}
                ]}]
            });
            if let Some(amount) = amount {
                payload["price_overview"]["final"] = serde_json::json!(amount);
            }
            let raw: super::RawDetails = serde_json::from_value(payload).unwrap();
            let options = EditionOptions::from_app_details(42, "US", "schinese", &raw);
            assert!(!raw.is_free);
            assert!(EditionOptions::from_app_details(43, "US", "schinese", &raw)
                .for_current(43, "US", "USD").is_none());
            let packages = &options.for_current(42, "US", "USD").unwrap()[0].packages;
            assert_eq!(packages[0].name.as_deref(), Some("Expansion"));
            assert_eq!(packages.iter().map(|row| row.price.as_ref()
                .and_then(|price| price.amount_for_currency("USD"))).collect::<Vec<_>>(),
                [Some(2499), None, None, Some(0)]);
            assert!(options.package_query(42, "US", "USD", "schinese", 101).is_some());
            assert!(options.package_query(42, "US", "USD", "russian", 101).is_none());
            assert!(options.for_current(42, "DE", "EUR").is_none());
            assert_eq!(raw.price_overview.unwrap().into_price().final_, amount);
        }
    }

    #[test]
    fn discount_math() {
        assert_eq!(super::discount(2000, 1000), 50);
        assert_eq!(super::discount(0, 0), 0);
    }

    #[test]
    fn store_item_rejects_non_http_images() {
        let item = super::Item::from(super::RawItem {
            id: 440,
            kind: 0,
            name: "TF2".into(),
            discount_percent: 0,
            original_price: None,
            final_price: None,
            currency: String::new(),
            header_image: "file://attacker/share/pwn.png".into(),
            large_capsule_image: Some("javascript:alert(1)".into()),
            windows_available: true,
        });
        assert!(item.header.starts_with("https://"));
        assert_eq!(item.large, None);
    }

    #[test]
    fn parses_steam_deck_compatibility_report_and_categories() {
        use super::{RawDeckReport, SteamDeckCompat, deck_compat_from_report};

        assert_eq!(SteamDeckCompat::from_category(0), SteamDeckCompat::Unknown);
        assert_eq!(SteamDeckCompat::from_category(1), SteamDeckCompat::Unsupported);
        assert_eq!(SteamDeckCompat::from_category(2), SteamDeckCompat::Playable);
        assert_eq!(SteamDeckCompat::from_category(3), SteamDeckCompat::Verified);
        assert_eq!(SteamDeckCompat::from_category(99), SteamDeckCompat::Unknown);

        let verified: RawDeckReport =
            serde_json::from_str(r#"{"success":1,"results":{"appid":620,"resolved_category":3}}"#).unwrap();
        assert_eq!(deck_compat_from_report(verified), SteamDeckCompat::Verified);

        let playable: RawDeckReport =
            serde_json::from_str(r#"{"success":1,"results":{"appid":570,"resolved_category":2}}"#).unwrap();
        assert_eq!(deck_compat_from_report(playable), SteamDeckCompat::Playable);

        let failed: RawDeckReport =
            serde_json::from_str(r#"{"success":0,"results":{"appid":570,"resolved_category":3}}"#).unwrap();
        assert_eq!(deck_compat_from_report(failed), SteamDeckCompat::Unknown);
    }

    #[test]
    fn parses_controller_support_from_field_and_categories() {
        use super::{ControllerSupport, RawDesc, parse_controller_support};

        assert_eq!(parse_controller_support(Some("full"), &[]), ControllerSupport::Full);
        assert_eq!(parse_controller_support(Some("Partial"), &[]), ControllerSupport::Partial);
        assert_eq!(
            parse_controller_support(None, &[RawDesc { id: Some(28), description: "Full controller support".into() }]),
            ControllerSupport::Full
        );
        assert_eq!(
            parse_controller_support(None, &[RawDesc { id: Some(18), description: "Partial Controller Support".into() }]),
            ControllerSupport::Partial
        );
        assert_eq!(
            parse_controller_support(None, &[RawDesc { id: None, description: "完全支持控制器".into() }]),
            ControllerSupport::Full
        );
        assert_eq!(
            parse_controller_support(None, &[RawDesc { id: Some(2), description: "Single-player".into() }]),
            ControllerSupport::None
        );
    }

    #[test]
    fn parses_brotato_style_appdetails_with_string_genre_ids_and_int_category_ids() {
        use super::{ControllerSupport, RawEnvelope, parse_controller_support};
        use std::collections::HashMap;

        let json = r#"{
            "1942280": {
                "success": true,
                "data": {
                    "type": "game",
                    "name": "Brotato",
                    "is_free": false,
                    "controller_support": "full",
                    "dlc": ["2868390", 3000001],
                    "developers": ["Blobfish"],
                    "publishers": ["Blobfish"],
                    "packages": ["707693", 707694],
                    "package_groups": [
                        { "name": "default", "subs": [{ "packageid": "707693" }] }
                    ],
                    "price_overview": {
                        "currency": "CNY",
                        "initial": "2200",
                        "final": "1760",
                        "discount_percent": "20",
                        "final_formatted": "¥ 17.60"
                    },
                    "categories": [
                        { "id": 2, "description": "单人" },
                        { "id": 28, "description": "完全支持控制器" }
                    ],
                    "genres": [
                        { "id": "1", "description": "动作" },
                        { "id": "4", "description": "休闲" }
                    ],
                    "screenshots": [
                        { "path_thumbnail": "https://cdn.example/t.jpg", "path_full": "https://cdn.example/f.jpg" },
                        {}
                    ],
                    "metacritic": { "score": "77" },
                    "recommendations": { "total": "85432" },
                    "content_descriptors": { "ids": ["2", 5], "notes": null }
                }
            }
        }"#;

        let mut parsed: HashMap<String, RawEnvelope> = serde_json::from_str(json).unwrap();
        let env = parsed.remove("1942280").unwrap();
        assert!(env.success);
        let d = env.data.unwrap();
        assert_eq!(d.name, "Brotato");
        assert_eq!(d.genres.len(), 2);
        assert_eq!(d.genres[0].id, Some(1));
        assert_eq!(d.genres[0].description, "动作");
        assert_eq!(d.genres[1].id, Some(4));
        assert_eq!(d.categories.len(), 2);
        assert_eq!(d.categories[0].id, Some(2));
        assert_eq!(d.categories[1].id, Some(28));
        assert_eq!(parse_controller_support(None, &d.categories), ControllerSupport::Full);
        assert_eq!(d.packages, vec![707693, 707694]);
        assert_eq!(d.package_groups[0].subs[0].packageid, 707693);
        assert_eq!(d.dlc, vec![2868390, 3000001]);
        let price = d.price_overview.unwrap();
        assert_eq!(price.initial, Some(2200));
        assert_eq!(price.final_, Some(1760));
        assert_eq!(price.discount_percent, 20);
        assert_eq!(d.metacritic.unwrap().score, 77);
        assert_eq!(d.recommendations.unwrap().total, 85432);
        assert_eq!(d.content_descriptors.unwrap().ids, vec![2, 5]);
        assert_eq!(d.screenshots.len(), 2);
        assert_eq!(d.screenshots[1].path_thumbnail, "");
        assert_eq!(d.screenshots[1].path_full, "");
    }

    #[test]
    fn tolerates_nulls_and_string_numbers_across_store_responses() {
        use super::{RawDeckReport, RawDetails, RawItem, RawSearch, SteamDeckCompat, deck_compat_from_report};

        let details: RawDetails = serde_json::from_str(
            r#"{
                "name": null,
                "developers": null,
                "publishers": null,
                "genres": null,
                "categories": null,
                "screenshots": null,
                "packages": null,
                "package_groups": null,
                "dlc": ["10", null, "", 20]
            }"#,
        )
        .unwrap();
        assert_eq!(details.name, "");
        assert!(details.developers.is_empty());
        assert!(details.publishers.is_empty());
        assert!(details.genres.is_empty());
        assert!(details.categories.is_empty());
        assert!(details.screenshots.is_empty());
        assert!(details.packages.is_empty());
        assert!(details.package_groups.is_empty());
        assert_eq!(details.dlc, vec![10, 20]);

        let deck_bool: RawDeckReport =
            serde_json::from_str(r#"{"success":true,"results":{"resolved_category":"3"}}"#).unwrap();
        assert_eq!(deck_compat_from_report(deck_bool), SteamDeckCompat::Verified);

        let deck_str: RawDeckReport =
            serde_json::from_str(r#"{"success":"1","results":{"resolved_category":"2"}}"#).unwrap();
        assert_eq!(deck_compat_from_report(deck_str), SteamDeckCompat::Playable);

        let deck_false: RawDeckReport =
            serde_json::from_str(r#"{"success":false,"results":{"resolved_category":3}}"#).unwrap();
        assert_eq!(deck_compat_from_report(deck_false), SteamDeckCompat::Unknown);

        let raw_item: RawItem = serde_json::from_str(
            r#"{
                "id": "1942280",
                "type": "0",
                "name": "Brotato",
                "discount_percent": "25",
                "original_price": "499",
                "final_price": "374",
                "currency": "USD"
            }"#,
        )
        .unwrap();
        assert_eq!(raw_item.id, 1942280);
        assert_eq!(raw_item.kind, 0);
        assert_eq!(raw_item.discount_percent, 25);
        assert_eq!(raw_item.original_price, Some(499));
        assert_eq!(raw_item.final_price, Some(374));

        let search: RawSearch = serde_json::from_str(
            r#"{
                "items": [{
                    "type": "app",
                    "id": "1942280",
                    "name": "Brotato",
                    "price": { "currency": "USD", "initial": "499", "final": "374" },
                    "platforms": null
                }, {
                    "type": "app",
                    "id": 1,
                    "name": "Unquoted fixture"
                }, {
                    "type": "app",
                    "id": 2,
                    "name": "Explicit zero fixture",
                    "price": { "currency": "USD", "initial": 0, "final": "0" }
                }]
            }"#,
        )
        .unwrap();
        assert_eq!(search.items.len(), 3);
        assert_eq!(search.items[0].id, 1942280);
        let sp = search.items[0].price.as_ref().unwrap();
        assert_eq!(sp.initial, Some(499));
        assert_eq!(sp.final_, Some(374));
        assert_eq!(search.items[0].platforms.windows, None);
        assert!(search.items[1].price.is_none());
        let free = search.items[2].price.as_ref().unwrap();
        assert_eq!((free.initial, free.final_), (Some(0), Some(0)));

        let items = super::parse_search_items(search);
        assert_eq!(items.iter().map(|row| row.app_id).collect::<Vec<_>>(), [1942280, 1, 2]);
        let priced = &items[0].price;
        assert_eq!((priced.initial, priced.final_, priced.discount), (Some(499), Some(374), 25));
        assert_eq!(priced.label(), "$3.74");
        assert_eq!(priced.original_label().as_deref(), Some("$4.99"));
        let unquoted = &items[1].price;
        assert_eq!((unquoted.initial, unquoted.final_, unquoted.discount), (None, None, 0));
        assert!(unquoted.label().is_empty());
        assert_eq!(unquoted.original_label(), None);
        let free = &items[2].price;
        assert_eq!((free.initial, free.final_, free.discount), (Some(0), Some(0), 0));
        assert_eq!(free.label(), "Free");
        assert_eq!(free.original_label(), None);
        let flags: super::RawPlatforms = serde_json::from_str(r#"{"windows":true,"mac":false}"#).unwrap();
        assert_eq!(flags.evidence().positive(), (true, false, false));
        assert_eq!(flags.evidence().mac, Some(false));
        assert_eq!(flags.evidence().linux, None);
    }

    #[test]
    fn discount_and_price_format_handle_overflow_bounds() {
        assert_eq!(super::discount(u64::MAX, u64::MAX - 1), 0);
        assert_eq!(super::discount(u64::MAX, 0), 100);
        assert_eq!(super::discount(1000, 1500), 0);
        assert_eq!(super::discount(0, 500), 0);
        // Huge cents must not wrap negative when formatted.
        let formatted = super::Price::format(u64::MAX, "USD");
        assert!(!formatted.contains('-'), "price format wrapped negative: {formatted}");
    }

    #[test]
    fn w53_legacy_store_search_quote_preserves_wire_presence() {
        let prices = [
            serde_json::Value::Null,
            serde_json::json!({}),
            serde_json::json!({"initial": 999, "currency": "EUR"}),
            serde_json::json!({"final": "499", "currency": "EUR"}),
            serde_json::json!({"initial": 999, "final": 499}),
            serde_json::json!({"final": 0}),
            serde_json::json!({"initial": 1000, "final": 500, "currency": "EUR"}),
            serde_json::json!({"initial": 1000, "final": "0", "currency": "EUR"}),
            serde_json::json!({"initial": null, "final": "invalid", "currency": "CNY"}),
        ];
        let raw = serde_json::json!({"items": prices.into_iter().enumerate().map(|(i, price)|
            serde_json::json!({"type": "app", "id": i + 1, "name": "fixture", "price": price})
        ).collect::<Vec<_>>()});
        let actual = super::parse_search_items(serde_json::from_value(raw).unwrap());
        let quotes: Vec<_> = actual.iter().map(|row| {
            let p = &row.price;
            (p.initial, p.final_, p.discount, p.label(), p.original_label())
        }).collect();
        assert_eq!(quotes, [
            (None, None, 0, "".into(), None),
            (None, None, 0, "".into(), None),
            (Some(999), None, 0, "".into(), None),
            (None, Some(499), 0, "4,99€".into(), None),
            (Some(999), Some(499), 50, "".into(), None),
            (None, Some(0), 0, "Free".into(), None),
            (Some(1000), Some(500), 50, "5,00€".into(), Some("10,00€".into())),
            (Some(1000), Some(0), 100, "Free".into(), Some("10,00€".into())),
            (None, None, 0, "".into(), None),
        ]);
    }

    #[test]
    fn search_and_front_parsing_filter_malformed_and_duplicate_entries() {
        let raw_search: super::RawSearch = serde_json::from_str(
            r#"{
                "items": [
                    {"type": "app", "id": 0, "name": "Zero"},
                    {"type": "app", "id": "bad", "name": "BadId"},
                    {"type": "bundle", "id": 100, "name": "Bundle"},
                    {"type": "APP", "id": 440, "name": "TF2", "price": {"currency": "USD", "initial": 18446744073709551615, "final": 9223372036854775807}},
                    {"type": "app", "id": 440, "name": "TF2 Dup"}
                ]
            }"#,
        )
        .unwrap();
        let items = super::parse_search_items(raw_search);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].app_id, 440);
        assert_eq!(items[0].price.discount, 50);

        let featured: super::RawFeatured = serde_json::from_str(
            r#"{
                "large_capsules": [
                    {"id": 0, "type": 0, "name": "Missing"},
                    {"id": 620, "type": 0, "name": "Portal 2", "discount_percent": 250}
                ],
                "featured_win": [
                    {"id": 620, "type": 0, "name": "Portal 2 Dup"},
                    {"id": 570, "type": 1, "name": "NotAnApp"}
                ]
            }"#,
        )
        .unwrap();
        let mut cats = std::collections::HashMap::new();
        cats.insert("specials".into(), serde_json::json!("malformed-not-object"));
        cats.insert("top_sellers".into(), serde_json::Value::Null);
        cats.insert(
            "new_releases".into(),
            serde_json::json!({
                "name": "New Releases",
                "items": [
                    {"id": 0, "type": 0, "name": "Zero"},
                    {"id": 730, "type": 0, "name": "CS2"}
                ]
            }),
        );
        let (spotlight, sections) = super::parse_front(featured, &cats);
        assert_eq!(spotlight.len(), 1);
        assert_eq!(spotlight[0].app_id, 620);
        assert_eq!(spotlight[0].price.discount, 100);
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].id, "new_releases");
        assert_eq!(sections[0].items.len(), 1);
        assert_eq!(sections[0].items[0].app_id, 730);
    }

    #[test]
    fn creator_html_parser_handles_partial_truncated_and_string_totals() {
        let mut ids = Vec::new();
        let page1 = serde_json::json!({
            "results_html": concat!(
                r#"<a data-ds-appid="0">zero</a>"#,
                r#"<a data-ds-appid=" 440,570 ">bundle</a>"#,
                r#"<a data-ds-appid="440">dup</a>"#,
                r#"<a data-ds-appid="620">portal</a>"#,
                r#"<a data-ds-appid="1942"# // truncated mid-attribute at EOF
            ),
            "total_count": "12"
        });
        let (added, total) = super::parse_creator_page(&page1, &mut ids);
        assert_eq!(added, 2);
        assert_eq!(total, Some(12));
        assert_eq!(ids, vec![440, 620]);

        // Malformed/empty JSON page adds nothing and yields total None.
        let empty = serde_json::json!({"results_html": null, "total_count": null});
        let (added2, total2) = super::parse_creator_page(&empty, &mut ids);
        assert_eq!(added2, 0);
        assert_eq!(total2, None);
    }

    #[test]
    fn appdetails_envelope_tolerates_non_object_data_array() {
        let raw: std::collections::HashMap<String, super::RawEnvelope> =
            serde_json::from_str(r#"{"440":{"success":true,"data":[]}}"#).unwrap();
        assert!(raw["440"].success);
        assert!(raw["440"].data.is_none());
    }

    #[tokio::test]
    async fn empty_whitespace_and_zero_boundaries_short_circuit_without_http() {
        let offline = super::StoreClient { transport: None, country: "us".into(), language: "english".into() };

        // Empty / whitespace / control-only search terms return empty without touching HTTP.
        assert!(offline.search("").await.unwrap().is_empty());
        assert!(offline.search("   \t\r\n  ").await.unwrap().is_empty());
        assert!(offline.search("\u{0000}\u{0007}").await.unwrap().is_empty());
        // Count-aware blank versus invalid nonblank input must also stay distinct.
        assert_eq!(offline.search_with_total("   ").await.unwrap().store_total, Some(0));
        assert_eq!(offline.search_with_total("\u{0000}\u{0007}").await.unwrap().store_total, None);
        assert_eq!(offline.search_suggestions("  ", 50, &[3, 4]).await.unwrap().store_total, Some(0));
        assert_eq!(offline.search_suggestions("portal", 0, &[3, 4]).await.unwrap().store_total, None);
        // Non-empty search DOES hit transport and fails with OfflinePreview.
        assert!(matches!(offline.search("portal").await, Err(super::Error::OfflinePreview)));

        // Creator boundaries.
        assert!(offline.creator("developer", "").await.unwrap().is_empty());
        assert!(offline.creator("publisher", "   ").await.unwrap().is_empty());
        assert!(offline.creator("arbitrary_param", "Valve").await.unwrap().is_empty());
        assert!(matches!(offline.creator("developer", "Valve").await, Err(super::Error::OfflinePreview)));

        // Query / browse / packages / events / news / points / details zero boundaries.
        assert_eq!(offline.query(&super::query::Filters::default(), 0, 0).await.unwrap().1, 0);
        let no_request = offline.query_page(&super::query::Filters::default(), 0, 0).await.unwrap();
        assert_eq!((no_request.store_total, no_request.next_start), (None, None));
        assert!(offline.items(&[]).await.unwrap().is_empty());
        assert!(offline.items(&[0, 0]).await.unwrap().is_empty());
        assert!(offline.packages(&[]).await.unwrap().is_empty());
        assert!(offline.packages(&[0]).await.unwrap().is_empty());
        assert!(offline.browse(&[]).await.unwrap().is_empty());
        assert!(offline.browse(&[0]).await.unwrap().is_empty());
        assert!(offline.news(440, 0).await.unwrap().is_empty());
        assert!(offline.news(0, 10).await.unwrap().is_empty());
        assert!(offline.events(440, 0).await.unwrap().is_empty());
        assert!(offline.events(0, 10).await.unwrap().is_empty());
        assert_eq!(offline.current_players(0).await.unwrap(), None);
        assert!(offline.workshop_details(&[]).await.unwrap().is_empty());
        assert!(offline.workshop_details(&[0]).await.unwrap().is_empty());
        assert_eq!(offline.reward_items(&[], &[], None, 0).await.unwrap(), super::points::RewardPage::default());
        assert!(matches!(offline.details(0).await, Err(super::Error::NotFound(0))));
        assert_eq!(offline.profile_country(0).await.unwrap(), None);
        assert_eq!(offline.base_price(0, "us").await.unwrap(), None);
        assert_eq!(offline.base_price(440, "   ").await.unwrap(), None);
        assert!(offline.curators(0, 0).await.unwrap().curators.is_empty());
        assert!(matches!(offline.curators(0, 10).await, Err(super::Error::OfflinePreview)));
        assert!(offline.curator_recommendations(0, 0, 10, &[]).await.unwrap().recommendations.is_empty());
        assert!(offline.curator_recommendations(12345, 0, 0, &[3, 4]).await.unwrap().recommendations.is_empty());
        assert!(matches!(
            offline.curator_recommendations(12345, 0, 10, &[3, 4]).await,
            Err(super::Error::OfflinePreview)
        ));
    }

    #[test]
    fn curators_requests_bind_locale_country_and_clamp_bounds() {
        let mut dir_urls = std::collections::HashSet::new();
        let mut rec_urls = std::collections::HashSet::new();
        for language in super::TEST_STEAM_LANGUAGES {
            let api = super::test_locale_client(language);
            let dir_req = api.curators_request(10, 999).unwrap().build().unwrap();
            assert_eq!(dir_req.method(), &reqwest::Method::GET);
            assert_eq!(dir_req.url().host_str(), Some("store.steampowered.com"));
            assert_eq!(dir_req.url().path(), "/curators/ajaxgetcurators/render/");
            let dq = super::test_request_query(&dir_req);
            assert_eq!(dq["start"], "10");
            assert_eq!(dq["count"], super::MAX_CURATORS_COUNT.to_string());
            assert_eq!(dq["cc"], "cn");
            assert_eq!(dq["l"], language);
            assert!(dir_urls.insert(dir_req.url().to_string()));

            let rec_req = api.curator_recommendations_request(4771848, 0, 500).unwrap().build().unwrap();
            assert_eq!(rec_req.method(), &reqwest::Method::GET);
            assert_eq!(rec_req.url().host_str(), Some("store.steampowered.com"));
            assert_eq!(rec_req.url().path(), "/curator/4771848/ajaxgetfilteredrecommendations/render/");
            let rq = super::test_request_query(&rec_req);
            assert_eq!(rq["start"], "0");
            assert_eq!(rq["count"], super::MAX_CURATORS_COUNT.to_string());
            assert_eq!(rq["sort"], "recent");
            assert_eq!(rq["filter"], "all");
            assert_eq!(rq["cc"], "cn");
            assert_eq!(rq["l"], language);
            assert!(rec_urls.insert(rec_req.url().to_string()));
        }
        assert_eq!(dir_urls.len(), 5);
        assert_eq!(rec_urls.len(), 5);
    }

    #[test]
    fn curators_directory_decodes_json_and_html_and_rejects_invalid_urls_or_failure() {
        assert!(super::parse_curators_response(&serde_json::json!({"success": 0})).is_err());
        assert!(super::parse_curators_response(&serde_json::json!({"success": false})).is_err());
        assert!(super::parse_curators_response(&serde_json::json!("not-an-object")).is_err());

        let json_payload = serde_json::json!({
            "success": 1,
            "total_count": "42",
            "curators": [
                {"clan_id": 0, "name": "Invalid Zero"},
                {"clan_id": "101", "name": "<b>Indie Gems</b>", "tagline": "Curated <i>indies</i>", "avatar": "https://cdn.example/a.jpg", "followers": "12,345"},
                {"clan_id": 101, "name": "Duplicate Clan"},
                {"clan_id": 202, "name": "Unsafe Avatar", "tagline": "", "avatar": "javascript:alert(1)", "followers": 7},
                {"clan_id": 303, "name": "   "}
            ]
        });
        let page = super::parse_curators_response(&json_payload).unwrap();
        assert_eq!(page.total_count, Some(42));
        assert_eq!(page.curators.len(), 2);
        assert_eq!(page.curators[0].clan_id, 101);
        assert_eq!(page.curators[0].name, "Indie Gems");
        assert_eq!(page.curators[0].tagline, "Curated indies");
        assert_eq!(page.curators[0].avatar.as_deref(), Some("https://cdn.example/a.jpg"));
        assert_eq!(page.curators[0].followers, 12345);
        assert_eq!(page.curators[1].clan_id, 202);
        assert_eq!(page.curators[1].avatar, None);

        let html_payload = serde_json::json!({
            "success": 1,
            "total_count": 2,
            "results_html": concat!(
                r#"<div data-clanid="555"><img src="https://cdn.example/c.png"><span class="curator_name">Linux Picks</span><div class="tagline">Works great on Deck</div><span class="num_followers">9,876 followers</span></div>"#,
                r#"<div data-clanid="555"><span class="curator_name">Dup</span></div>"#,
                r#"<div data-clanid="0"><span class="curator_name">Zero</span></div>"#,
                r#"<div data-clanid="999"#
            )
        });
        let html_page = super::parse_curators_response(&html_payload).unwrap();
        assert_eq!(html_page.total_count, Some(2));
        assert_eq!(html_page.curators.len(), 1);
        assert_eq!(html_page.curators[0].clan_id, 555);
        assert_eq!(html_page.curators[0].name, "Linux Picks");
        assert_eq!(html_page.curators[0].tagline, "Works great on Deck");
        assert_eq!(html_page.curators[0].avatar.as_deref(), Some("https://cdn.example/c.png"));
        assert_eq!(html_page.curators[0].followers, 9876);
    }

    #[test]
    fn curator_recommendations_decode_and_filter_content_descriptors() {
        assert!(super::parse_curator_recommendations_response(0, &serde_json::json!({"success": 1})).is_err());
        assert!(super::parse_curator_recommendations_response(101, &serde_json::json!({"success": 0})).is_err());

        let json_payload = serde_json::json!({
            "success": 1,
            "total_count": 3,
            "recommendations": [
                {"appid": 0, "blurb": "skip zero"},
                {"appid": "620", "name": "Portal 2", "blurb": "Must play co-op", "recommendation_state": 0, "content_descriptors": []},
                {"appid": 620, "name": "Portal 2 Dup", "blurb": "dup"},
                {"appid": 730, "name": "Mature Game", "blurb": "Action", "recommendation_state": "informational", "content_descriptors": [3, 5]},
                {"appid": 440, "name": "TF2", "blurb": "Classic", "recommendation_state": 1, "content_descriptors": [2]}
            ]
        });
        let parsed = super::parse_curator_recommendations_response(101, &json_payload).unwrap();
        assert_eq!(parsed.total_count, Some(3));
        assert_eq!(parsed.entries.len(), 3);
        assert_eq!(parsed.entries[0].app_id, 620);
        assert_eq!(parsed.entries[0].kind, super::CuratorRecommendationKind::Recommended);
        assert_eq!(parsed.entries[1].app_id, 730);
        assert_eq!(parsed.entries[1].kind, super::CuratorRecommendationKind::Informational);
        assert_eq!(parsed.entries[2].app_id, 440);
        assert_eq!(parsed.entries[2].kind, super::CuratorRecommendationKind::NotRecommended);

        let html_payload = serde_json::json!({
            "success": 1,
            "total_count": "2",
            "results_html": concat!(
                r#"<div data-ds-appid="620,621"><span class="title">Portal 2</span><div class="recommendation_desc">Great puzzles</div></div>"#,
                r#"<div data-ds-appid="440"><span class="color_not_recommended">Not Recommended</span><div class="recommendation_desc">Too many hats</div></div>"#
            )
        });
        let html_parsed = super::parse_curator_recommendations_response(101, &html_payload).unwrap();
        assert_eq!(html_parsed.entries.len(), 2);
        assert_eq!(html_parsed.entries[0].app_id, 620);
        assert_eq!(html_parsed.entries[0].blurb, "Great puzzles");
        assert_eq!(html_parsed.entries[1].app_id, 440);
        assert_eq!(html_parsed.entries[1].kind, super::CuratorRecommendationKind::NotRecommended);

        let recs: Vec<super::CuratorRecommendation> = parsed
            .entries
            .into_iter()
            .map(|e| super::CuratorRecommendation {
                app_id: e.app_id,
                item: super::Item {
                    app_id: e.app_id,
                    name: e.fallback_name,
                    header: model::art::header(e.app_id),
                    large: None,
                    price: super::Price::default(),
                    windows: true,
                },
                blurb: e.blurb,
                kind: e.kind,
                content_descriptors: e.content_descriptors,
            })
            .collect();

        // Empty exclusions keep everything.
        assert_eq!(super::filter_curator_recommendations(recs.clone(), &[]).len(), 3);
        // Excluding descriptor 3 removes app 730 while keeping 620 and 440.
        let filtered = super::filter_curator_recommendations(recs, &[3, 4]);
        let ids: Vec<model::AppId> = filtered.iter().map(|r| r.app_id).collect();
        assert_eq!(ids, vec![620, 440]);
    }
}
