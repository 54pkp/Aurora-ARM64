//! Richer store data from Steam's public `IStoreBrowseService` (the same
//! source Steam's own client uses): review scores, tags and trailers.
//! Also game news from `ISteamNews`.

use crate::{Result, StoreClient};
use model::AppId;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

const API: &str = "https://api.steampowered.com";
const VIDEO: &str = "https://video.akamai.steamstatic.com/store_trailers";
const IMAGES: &str = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps";
/// Maximum news entries requested in a single `ISteamNews` call.
pub const MAX_NEWS_COUNT: u32 = 100;

#[derive(Debug, Clone, Default)]
pub struct Reviews {
    /// "Very Positive", "Mixed", ...
    pub label: String,
    pub percent_positive: u32,
    pub count: u64,
    /// 1 (overwhelmingly negative) to 9 (overwhelmingly positive).
    pub score: u32,
}

#[derive(Debug, Clone)]
pub struct Trailer {
    pub name: String,
    pub thumbnail: String,
    /// Short silent loop (MP4).
    pub micro_mp4: Option<String>,
    /// Full trailer as an HLS playlist (H.264).
    pub hls: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct BrowseInfo {
    pub app_id: AppId,
    pub reviews: Option<Reviews>,
    pub tags: Vec<u32>,
    pub trailers: Vec<Trailer>,
    pub content_descriptors: Vec<u32>,
}

#[derive(Debug, Clone)]
pub struct NewsItem {
    pub title: String,
    pub url: String,
    pub author: String,
    /// Plain text excerpt.
    pub excerpt: String,
    /// Unix seconds.
    pub date: u64,
    pub feed: String,
}

impl StoreClient {
    /// One anonymous, explicitly requested edition. No session/account
    /// identity, bulk queries, persistent response cache or stale fallback.
    pub async fn package_price(&self, query: &crate::edition_options::PackageQuery)
        -> Result<Option<crate::edition_options::PackagePrice>> {
        if !query.matches_locale(&self.country, &self.language) {
            return Ok(None);
        }
        let value: serde_json::Value = self.http()?.get(format!("{}/packagedetails", crate::BASE))
            .query(&[("packageids", query.package_id().to_string()),
                ("cc", self.country.clone()), ("l", self.language.clone())])
            .timeout(std::time::Duration::from_secs(3))
            .send().await?.error_for_status()?.json().await?;
        Ok(crate::edition_options::PackagePrice::decode(query, &value))
    }

    /// Review summary, tags and trailers for a batch of apps.
    pub async fn browse(&self, ids: &[AppId]) -> Result<Vec<BrowseInfo>> {
        let Some(req) = self.browse_request(ids)? else { return Ok(Vec::new()); };
        let resp: Envelope<RawItems> = self.cached_json(req, crate::DETAILS_FOR).await?;
        Ok(resp.response.into_requested(ids))
    }

    /// An explicit retry after a classification omission needs new evidence:
    /// a successful but partial cached response can last six hours. Use the
    /// identical anonymous, localized request without reading/writing that cache.
    pub async fn browse_fresh(&self, ids: &[AppId]) -> Result<Vec<BrowseInfo>> {
        let Some(req) = self.browse_request(ids)? else { return Ok(Vec::new()); };
        let resp: Envelope<RawItems> = req.send().await?.error_for_status()?.json().await?;
        Ok(resp.response.into_requested(ids))
    }

    fn browse_request(&self, ids: &[AppId]) -> Result<Option<reqwest::RequestBuilder>> {
        let mut unique = Vec::with_capacity(ids.len());
        let mut seen = std::collections::HashSet::with_capacity(ids.len());
        for &id in ids {
            if id != 0 && seen.insert(id) {
                unique.push(id);
            }
        }
        if unique.is_empty() {
            return Ok(None);
        }
        let input = serde_json::json!({
            "ids": unique.iter().map(|id| serde_json::json!({ "appid": id })).collect::<Vec<_>>(),
            "context": { "language": self.language, "country_code": self.country.to_uppercase() },
            "data_request": { "include_reviews": true, "include_tag_count": 12, "include_trailers": true }
        });
        Ok(Some(self.http()?.get(format!("{API}/IStoreBrowseService/GetItems/v1/"))
            .query(&[("input_json", input.to_string())])))
    }

    /// Localized names for all store tags, in the current Steam language.
    pub async fn tag_names(&self) -> Result<HashMap<u32, String>> {
        // Keep an incomplete/empty localized result rather than make a second,
        // hard-coded English request and mix languages in the store.
        let resp: Envelope<RawTags> = self
            .tag_request()?
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(parse_tags(resp.response.tags))
    }

    fn tag_request(&self) -> Result<reqwest::RequestBuilder> {
        Ok(self.http()?.get(format!("{API}/IStoreService/GetTagList/v1/"))
            .query(&[("language", self.language.as_str())]))
    }

    /// How many people are playing a game on Steam right now (Steam's own
    /// count, the one SteamDB charts). `None` when Steam has no count for it.
    pub async fn current_players(&self, id: AppId) -> Result<Option<u32>> {
        if id == 0 {
            return Ok(None);
        }
        #[derive(Deserialize)]
        struct Raw {
            #[serde(default)]
            player_count: Option<u32>,
            #[serde(default)]
            result: i32,
        }
        let resp: Envelope<Raw> = self
            .http()?
            .get(format!("{API}/ISteamUserStats/GetNumberOfCurrentPlayers/v1/"))
            .query(&[("appid", id.to_string())])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp.response.player_count.filter(|_| resp.response.result == 1))
    }

    fn news_request(&self, id: AppId, count: u32) -> Result<reqwest::RequestBuilder> {
        Ok(self.http()?.get(format!("{API}/ISteamNews/GetNewsForApp/v2/"))
            .query(&[
                ("appid", id.to_string()),
                ("count", count.to_string()),
                ("maxlength", "400".into()),
                ("l", self.language.clone()),
            ]))
    }

    /// Latest news and patch notes for a game.
    pub async fn news(&self, id: AppId, count: u32) -> Result<Vec<NewsItem>> {
        let count = count.min(MAX_NEWS_COUNT);
        if id == 0 || count == 0 {
            return Ok(Vec::new());
        }
        let resp: RawNewsEnvelope = self
            .news_request(id, count)?
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(parse_news(resp))
    }
}

/// Remove `[tags]` used in Steam announcements.
fn strip_bbcode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut depth = 0;
    let mut start = 0;
    for (i, c) in s.char_indices() {
        match c {
            '[' => {
                if depth == 0 {
                    start = i;
                }
                depth += 1;
            }
            ']' if depth > 0 => depth -= 1,
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    if depth > 0 {
        out.push_str(&s[start..]);
    }
    out
}

// A nullable presentation field must not discard an entire batch. Keep
// mandatory envelopes, app identity and content descriptors strict.
fn null_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct Envelope<T> {
    response: T,
}

#[derive(Deserialize)]
struct RawItems {
    #[serde(default, deserialize_with = "null_default")]
    // An empty position carries no identity, unlike a typed item with
    // invalid descriptor data, which must still fail decoding.
    store_items: Vec<Option<RawItem>>,
}

impl RawItems {
    fn into_requested(self, ids: &[AppId]) -> Vec<BrowseInfo> {
        let requested: HashSet<_> = ids.iter().copied().filter(|&id| id != 0).collect();
        // GetItems hydrates IDs; a missing row supplies no metadata. Do not
        // collapse duplicate rows here: exact-identity consumers detect them.
        self.store_items
            .into_iter()
            .flatten()
            .filter(|item| requested.contains(&item.appid))
            .map(BrowseInfo::from)
            .collect()
    }
}

#[derive(Deserialize)]
struct RawItem {
    #[serde(default)]
    appid: AppId,
    reviews: Option<RawReviews>,
    #[serde(default, deserialize_with = "null_default")]
    tagids: Vec<u32>,
    trailers: Option<RawTrailers>,
    #[serde(default)]
    content_descriptorids: Vec<u32>,
}

#[derive(Deserialize)]
struct RawReviews {
    summary_filtered: Option<RawSummary>,
}

#[derive(Deserialize)]
struct RawSummary {
    #[serde(default)]
    review_count: u64,
    #[serde(default)]
    percent_positive: u32,
    #[serde(default)]
    review_score: u32,
    #[serde(default, deserialize_with = "null_default")]
    review_score_label: String,
}

#[derive(Deserialize)]
struct RawTrailers {
    #[serde(default, deserialize_with = "null_default")]
    highlights: Vec<RawTrailer>,
    #[serde(default, deserialize_with = "null_default")]
    other_trailers: Vec<RawTrailer>,
}

#[derive(Deserialize)]
struct RawTrailer {
    #[serde(default, deserialize_with = "null_default")]
    trailer_name: String,
    #[serde(default, deserialize_with = "null_default")]
    screenshot_full: String,
    #[serde(default, deserialize_with = "null_default")]
    microtrailer: Vec<RawFile>,
    #[serde(default, deserialize_with = "null_default")]
    adaptive_trailers: Vec<RawAdaptive>,
}

#[derive(Deserialize)]
struct RawFile {
    #[serde(default, deserialize_with = "null_default")]
    filename: String,
    #[serde(rename = "type", default, deserialize_with = "null_default")]
    kind: String,
}

#[derive(Deserialize)]
struct RawAdaptive {
    #[serde(default, deserialize_with = "null_default")]
    cdn_path: String,
    #[serde(default, deserialize_with = "null_default")]
    encoding: String,
}

fn join_cdn_path(base: &str, raw: &str) -> Option<String> {
    let clean = raw.trim().trim_start_matches('/');
    if clean.is_empty() || clean.contains("..") || clean.chars().any(|c| c.is_control()) {
        return None;
    }
    crate::html::valid_http_url(&format!("{base}/{clean}"))
}

impl From<RawItem> for BrowseInfo {
    fn from(r: RawItem) -> Self {
        let trailers = r
            .trailers
            .map(|t| t.highlights.into_iter().chain(t.other_trailers).collect::<Vec<_>>())
            .unwrap_or_default()
            .into_iter()
            .map(|t| Trailer {
                name: t.trailer_name,
                thumbnail: join_cdn_path(IMAGES, &t.screenshot_full).unwrap_or_default(),
                micro_mp4: t.microtrailer.iter().find(|f| f.kind == "video/mp4").and_then(|f| join_cdn_path(VIDEO, &f.filename)),
                hls: t.adaptive_trailers.iter().find(|a| a.encoding == "hls_h264").and_then(|a| join_cdn_path(VIDEO, &a.cdn_path)),
            })
            .collect();
        BrowseInfo {
            app_id: r.appid,
            reviews: r.reviews.and_then(|r| r.summary_filtered).filter(|s| s.review_count > 0).map(|s| Reviews {
                label: s.review_score_label,
                percent_positive: s.percent_positive,
                count: s.review_count,
                score: s.review_score,
            }),
            tags: r.tagids,
            trailers,
            content_descriptors: r.content_descriptorids,
        }
    }
}

#[derive(Deserialize)]
struct RawTags {
    #[serde(default, deserialize_with = "null_default")]
    tags: Vec<RawTag>,
}

#[derive(Deserialize)]
struct RawTag {
    #[serde(default, deserialize_with = "null_default")]
    tagid: u32,
    #[serde(default, deserialize_with = "null_default")]
    name: String,
}

fn parse_tags(tags: Vec<RawTag>) -> HashMap<u32, String> {
    let mut out = HashMap::new();
    for tag in tags {
        let name = tag.name.trim();
        if tag.tagid != 0 && !name.is_empty() {
            out.entry(tag.tagid).or_insert_with(|| name.to_owned());
        }
    }
    out
}

fn parse_news(resp: RawNewsEnvelope) -> Vec<NewsItem> {
    resp.appnews
        .newsitems
        .into_iter()
        .map(|n| NewsItem {
            title: n.title,
            url: crate::html::valid_http_url(&n.url).unwrap_or_default(),
            author: n.author,
            excerpt: crate::html::text(&strip_bbcode(&n.contents)),
            date: n.date,
            feed: n.feedlabel,
        })
        .collect()
}

#[derive(Deserialize)]
struct RawNewsEnvelope {
    #[serde(default, deserialize_with = "null_default")]
    appnews: RawNews,
}

#[derive(Deserialize, Default)]
struct RawNews {
    #[serde(default, deserialize_with = "null_default")]
    newsitems: Vec<RawNewsItem>,
}

#[derive(Deserialize)]
struct RawNewsItem {
    #[serde(default, deserialize_with = "null_default")]
    title: String,
    #[serde(default, deserialize_with = "null_default")]
    url: String,
    #[serde(default, deserialize_with = "null_default")]
    author: String,
    #[serde(default, deserialize_with = "null_default")]
    contents: String,
    #[serde(default)]
    date: u64,
    #[serde(default, deserialize_with = "null_default")]
    feedlabel: String,
}

#[cfg(test)]
mod tests {
    use super::{RawTag, parse_tags};

    #[test]
    fn steam_news_and_tags_use_the_configured_api_locale() {
        for language in crate::TEST_STEAM_LANGUAGES {
            let api = crate::test_locale_client(language);
            let news = api.news_request(440, 17).unwrap().build().unwrap();
            let q = crate::test_request_query(&news);
            assert_eq!(news.url().host_str(), Some("api.steampowered.com"));
            assert_eq!(news.url().path(), "/ISteamNews/GetNewsForApp/v2/");
            assert_eq!(q.len(), 4);
            assert_eq!(q["appid"], "440");
            assert_eq!(q["count"], "17");
            assert_eq!(q["maxlength"], "400");
            assert_eq!(q["l"], language);
            let tags = api.tag_request().unwrap().build().unwrap();
            assert_eq!(tags.url().path(), "/IStoreService/GetTagList/v1/");
            let q = crate::test_request_query(&tags);
            assert_eq!(q.len(), 1);
            assert_eq!(q["language"], language);
        }
    }

    #[test]
    fn strips_bbcode() {
        assert_eq!(super::strip_bbcode("[b]Patch[/b] notes [url=x]here[/url]"), "Patch notes here");
    }

    #[test]
    fn catalog_nullable_metadata_keeps_valid_items_and_content_policy() {
        let items: super::RawItems = serde_json::from_str(r#"{"store_items":[
            {"appid":1,"tagids":null,"trailers":{"highlights":null}},
            {"appid":2,"content_descriptorids":[4],"tagids":[19]}
        ]}"#).unwrap();
        let rows = items.into_requested(&[1, 2]);
        assert!(rows[0].tags.is_empty() && rows[0].trailers.is_empty());
        assert_eq!(rows[1].content_descriptors, [4]);
        assert_eq!(rows[1].tags, [19]);
        assert!(serde_json::from_str::<super::RawItem>(r#"{"appid":2,"content_descriptorids":null}"#).is_err());
    }

    #[test]
    fn catalog_localized_tags_and_unclosed_announcement_text() {
        let raw: super::RawTags = serde_json::from_str(r#"{"tags":[
            {"tagid":7,"name":null},{"name":"missing"},{"tagid":7,"name":" 动作 "},{"tagid":7,"name":"duplicate"}
        ]}"#).unwrap();
        let map = parse_tags(raw.tags);
        assert_eq!(map.len(), 1);
        assert_eq!(map[&7], "动作");
        assert_eq!(super::strip_bbcode("[b]更新[/b] 内容[未完成"), "更新 内容[未完成");
    }

    #[test]
    fn drops_blank_tag_names() {
        let map = parse_tags(vec![RawTag { tagid: 19, name: "Action".into() }, RawTag { tagid: 21, name: "  ".into() }]);
        assert_eq!(map.get(&19).map(String::as_str), Some("Action"));
        assert!(!map.contains_key(&21));
    }

    #[test]
    fn malformed_trailers_null_batches_and_non_http_news_urls_are_sanitized() {
        let items: super::RawItems = serde_json::from_str(r#"{"store_items":null}"#).unwrap();
        assert!(items.store_items.is_empty());

        let item: super::RawItem = serde_json::from_str(r#"{
            "appid": 440,
            "trailers": {
                "highlights": [{
                    "trailer_name": "Broken",
                    "screenshot_full": "   ",
                    "microtrailer": [{"filename": "../bad.mp4", "type": "video/mp4"}],
                    "adaptive_trailers": [{"cdn_path": "", "encoding": "hls_h264"}]
                }]
            }
        }"#).unwrap();
        let info = super::BrowseInfo::from(item);
        assert_eq!(info.trailers.len(), 1);
        assert_eq!(info.trailers[0].thumbnail, "");
        assert_eq!(info.trailers[0].micro_mp4, None);
        assert_eq!(info.trailers[0].hls, None);

        let news: super::RawNewsEnvelope = serde_json::from_str(r#"{
            "appnews": {
                "newsitems": [
                    {"title": "Good", "url": "https://store.steampowered.com/news/1", "contents": "Hello"},
                    {"title": "BadUrl", "url": "javascript:alert(1)", "contents": null}
                ]
            }
        }"#).unwrap();
        let parsed = super::parse_news(news);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].url, "https://store.steampowered.com/news/1");
        assert_eq!(parsed[1].url, "");
    }

    #[test]
    fn m48z_sparse_browse_batch_preserves_only_requested_real_rows() {
        let response: super::Envelope<super::RawItems> = serde_json::from_str(r#"{
            "response":{"store_items":[
                null, {}, {"appid":0,"tagids":[88]},
                {"appid":70,"tagids":[99]},
                {"appid":42,"tagids":null,"content_descriptorids":[4]},
                {"appid":11,"tagids":[19],"reviews":{"summary_filtered":{
                    "review_count":12,"percent_positive":75
                }}}
            ]}
        }"#).unwrap();
        let rows = response.response.into_requested(&[11, 42, 42, 0, 99]);
        assert_eq!(rows.iter().map(|row| row.app_id).collect::<Vec<_>>(), [42, 11]);
        assert!(rows[0].tags.is_empty());
        assert_eq!(rows[0].content_descriptors, [4]);
        assert_eq!(rows[1].tags, [19]);
        assert_eq!(rows[1].reviews.as_ref().unwrap().count, 12);
    }

    #[test]
    fn m48z_empty_hydration_has_no_rows_and_ambiguity_stays_visible() {
        let decode = |json: &str| {
            serde_json::from_str::<super::Envelope<super::RawItems>>(json)
        };
        for json in [
            r#"{"response":{"store_items":[null, {"appid":70}, {}, {"appid":0}]}}"#,
            r#"{"response":{"store_items":null}}"#,
            r#"{"response":{}}"#,
        ] {
            assert!(decode(json).unwrap().response.into_requested(&[42, 0]).is_empty());
        }
        let rows = decode(r#"{"response":{"store_items":[
            {"appid":42,"content_descriptorids":[4]},
            {"appid":42,"content_descriptorids":[5]}
        ]}}"#).unwrap().response.into_requested(&[42]);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].content_descriptors, [4]);
        assert_eq!(rows[1].content_descriptors, [5]);
        assert!(decode(r#"{"response":{"store_items":[{"appid":42,"content_descriptorids":null}]}}"#).is_err());
        assert!(decode(r#"{"response":{"store_items":[{"appid":42,"content_descriptorids":"missing"}]}}"#).is_err());
        assert!(decode(r#"{"response":{"store_items":[{"appid":"42"}]}}"#).is_err());
        assert!(decode("{}").is_err());
    }
}
