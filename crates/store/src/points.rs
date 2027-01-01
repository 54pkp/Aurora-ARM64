//! The Points Shop's catalog (Steam's `ILoyaltyRewardsService`). Browsing it
//! needs no sign-in; the points balance and redeeming do, and aren't here.

use crate::{Result, StoreClient};
use model::{AppId, PointRewardCommunityKey};
use serde::Deserialize;

const API: &str = "https://api.steampowered.com/ILoyaltyRewardsService/QueryRewardItems/v1/";
/// Where the items' pictures live, under the game's app id.
const IMAGES: &str = "https://shared.fastly.steamstatic.com/community_assets/images/items";

/// Kinds of items (Steam's community item classes).
pub mod class {
    pub const BACKGROUND: u32 = 3;
    pub const EMOTICON: u32 = 4;
    pub const PROFILE: u32 = 8;
    pub const STICKER: u32 = 11;
    pub const CHAT_EFFECT: u32 = 12;
    pub const MINI_BACKGROUND: u32 = 13;
    pub const AVATAR_FRAME: u32 = 14;
    pub const AVATAR: u32 = 15;
    pub const KEYBOARD: u32 = 16;
    pub const STARTUP_MOVIE: u32 = 17;
}

/// Public catalog identity, not an ownership, price, or redemption receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RewardKey {
    pub defid: u64,
    pub app_id: AppId,
    pub class: u32,
}

/// One public catalog listing. No account ownership or redemption state.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RewardItem {
    pub defid: u64,
    /// The game it comes from.
    pub app_id: AppId,
    /// What kind of item ([`class`]).
    pub class: u32,
    /// App-scoped community item type from this exact catalog definition.
    /// It is a separate wire field from defid and inventory instance ID.
    pub community_item_type: u32,
    pub name: String,
    pub description: String,
    /// A present public quote; absence is never a zero-cost item.
    pub cost: Option<u64>,
    /// A present malformed quote is not an absent or zero quote.
    pub quote_invalid: bool,
    /// Explicit, validated UTC epoch seconds from the catalog, never inferred.
    pub available_start: Option<u32>,
    pub available_end: Option<u32>,
    pub window_invalid: bool,
    /// First validated image on this definition (large preferred).
    pub image: String,
    /// A distinct, independently validated small image from this same definition.
    pub image_fallback: Option<String>,
    /// Verified relative media metadata, mapped only to the fixed Steam CDN.
    pub movie_webm: String,
    pub movie_mp4: String,
    pub animated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaleWindow { Unknown, NotStarted, Ended }

impl RewardItem {
    pub fn sale_window_at(&self, now: Option<u64>) -> SaleWindow {
        let Some(now) = now else { return SaleWindow::Unknown; };
        if self.window_invalid || self.available_start.zip(self.available_end)
            .is_some_and(|(start, end)| start >= end) { return SaleWindow::Unknown; }
        if self.available_end.is_some_and(|end| now >= u64::from(end)) {
            SaleWindow::Ended
        } else if self.available_start.is_some_and(|start| now < u64::from(start)) {
            SaleWindow::NotStarted
        } else { SaleWindow::Unknown }
    }
    /// Next explicit transition, for visible readout repaint only.
    pub fn next_window_boundary(&self, now:u64)->Option<u64>{
        if self.window_invalid || self.available_start.zip(self.available_end)
            .is_some_and(|(start,end)|start>=end){return None;}
        [self.available_start,self.available_end].into_iter().flatten()
            .map(u64::from).filter(|&t|t>now).min()
    }
    pub fn key(&self) -> Option<RewardKey> {
        (self.defid!=0).then_some(RewardKey{defid:self.defid,app_id:self.app_id,class:self.class})
    }

    pub fn community_key(&self) -> Option<PointRewardCommunityKey> {
        self.key()?;
        PointRewardCommunityKey::new(self.app_id, self.class, self.community_item_type)
    }
}

/// One page of the catalog.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RewardPage {
    pub items: Vec<RewardItem>,
    /// How many match in all.
    pub total: u64,
    /// For the next page; `None` at the end.
    pub next: Option<String>,
}

/// Maximum items requested per Points Shop catalog page.
pub const MAX_REWARD_COUNT: u32 = 100;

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

fn u32_str_or_num<'de, D>(d: D) -> std::result::Result<u32, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(opt_u64_str_or_num(d)?.and_then(|n| u32::try_from(n).ok()).unwrap_or(0))
}

#[derive(Deserialize)]
struct Raw {
    response: RawResponse,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawResponse {
    definitions: Option<Vec<RawCatalogDefinition>>,
    #[serde(deserialize_with = "u64_str_or_num")]
    total_count: u64,
    next_cursor: Option<String>,
}


// Read only the visibility discriminator for explicitly inactive rows. Their
// unrelated legacy fields must not prevent browsing the visible definitions
// or using the page cursor. Everything else still needs the typed decoder.
#[derive(Deserialize)]
#[serde(untagged)]
enum RawCatalogDefinition {
    Inactive {
        #[serde(rename = "active", deserialize_with = "explicit_inactive")]
        _active: (),
    },
    Listing(RawDef),
}

fn explicit_inactive<'de, D>(d: D) -> std::result::Result<(), D::Error>
where
    D: serde::Deserializer<'de>,
{
    if bool::deserialize(d)? {
        Err(serde::de::Error::custom("not an explicitly inactive reward"))
    } else {
        Ok(())
    }
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawDef {
    #[serde(deserialize_with = "u32_str_or_num")]
    appid: AppId,
    #[serde(deserialize_with = "u64_str_or_num")]
    defid: u64,
    name: Option<String>,
    active: Option<bool>,
    #[serde(deserialize_with = "u32_str_or_num")]
    community_item_class: u32,
    #[serde(deserialize_with = "u32_str_or_num")]
    community_item_type: u32,
    point_cost: Option<serde_json::Value>,
    timestamp_available: Option<serde_json::Value>,
    timestamp_available_end: Option<serde_json::Value>,
    community_item_data: Option<RawData>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RawData {
    item_title: Option<String>,
    item_name: Option<String>,
    item_description: Option<String>,
    item_image_large: Option<String>,
    item_image_small: Option<String>,
    item_movie_webm: Option<String>,
    item_movie_mp4: Option<String>,
    item_movie_webm_small: Option<String>,
    item_movie_mp4_small: Option<String>,
    animated: Option<bool>,
}

fn build_reward_query(
    classes: &[u32],
    apps: &[AppId],
    cursor: Option<&str>,
    count: u32,
    language: &str,
) -> Vec<(String, String)> {
    let clamped = count.min(MAX_REWARD_COUNT);
    let mut q: Vec<(String, String)> = vec![("count".into(), clamped.to_string()), ("language".into(), language.to_string())];
    for (i, c) in classes.iter().enumerate() {
        q.push((format!("community_item_classes[{i}]"), c.to_string()));
    }
    let mut app_idx = 0usize;
    for &a in apps {
        if a != 0 {
            q.push((format!("appids[{app_idx}]"), a.to_string()));
            app_idx += 1;
        }
    }
    if let Some(c) = cursor.map(str::trim).filter(|c| !c.is_empty()) {
        q.push(("cursor".into(), c.to_string()));
    }
    q
}

impl StoreClient {
    /// Points Shop items of the given kinds (all kinds when empty), from
    /// the given games (any game when empty), `count` at a time from
    /// `cursor` (`None`: the first page).
    pub async fn reward_items(&self, classes: &[u32], apps: &[AppId], cursor: Option<&str>, count: u32) -> Result<RewardPage> {
        if count == 0 {
            return Ok(RewardPage::default());
        }
        let q = build_reward_query(classes, apps, cursor, count, &self.language);
        let raw: Raw = self.http()?.get(API).query(&q).send().await?.error_for_status()?.json().await?;
        Ok(page(raw.response))
    }
}

fn first_non_empty(candidates: &[Option<&str>]) -> String {
    candidates.iter().copied().flatten().map(str::trim).find(|s| !s.is_empty()).unwrap_or_default().to_owned()
}

fn reward_media(appid: AppId, candidates: &[Option<&str>], extensions: &[&str]) -> String {
    if appid==0 { return String::new(); }
    for file in candidates.iter().copied().flatten() {
        let file=file.trim();
        // Wire fields are relative item paths, never full URLs, query strings,
        // percent-encoded traversal, or arbitrary local paths.
        if file.is_empty() || file.len()>1024 || file.split('/').any(|part|
            part.is_empty() || part=="." || part==".." ||
            !part.bytes().all(|b|b.is_ascii_alphanumeric()||matches!(b,b'.'|b'_'|b'-'|b'~'|b'+')))
        {continue;}
        let Some((_,ext))=file.rsplit_once('.') else{continue;};
        if !extensions.iter().any(|e|ext.eq_ignore_ascii_case(e)){continue;}
        if let Some(url)=crate::html::valid_http_url(&format!("{IMAGES}/{appid}/{file}")){
            return url;
        }
    }
    String::new()
}

fn wire_u64(value: Option<&serde_json::Value>) -> (Option<u64>, bool) {
    let Some(value) = value else { return (None, false); };
    let parsed = match value {
        serde_json::Value::String(s) => s.trim().parse::<u64>().ok(),
        serde_json::Value::Number(n) => n.as_u64(),
        _ => None,
    };
    let parsed = parsed.filter(|&n| n <= i64::MAX as u64);
    (parsed, parsed.is_none())
}

fn wire_time(value: Option<&serde_json::Value>) -> (Option<u32>, bool) {
    let (parsed, invalid) = wire_u64(value);
    let time = parsed.and_then(|n| u32::try_from(n).ok());
    (time.filter(|&n| n != 0), invalid || (parsed.is_some() && time.is_none()))
}

fn page(r: RawResponse) -> RewardPage {
    let items = r
        .definitions
        .unwrap_or_default()
        .into_iter()
        .filter_map(|entry| {
            let RawCatalogDefinition::Listing(d) = entry else { return None; };
            if d.active == Some(false) {
                return None;
            }
            let (cost, quote_invalid) = wire_u64(d.point_cost.as_ref());
            // Legacy incomplete inactive/unknown rows still provide no usable
            // catalog evidence. Explicit active listings remain readable.
            if cost.is_none() && d.active != Some(true) { return None; }
            let (available_start, start_invalid) = wire_time(d.timestamp_available.as_ref());
            let (available_end, end_invalid) = wire_time(d.timestamp_available_end.as_ref());
            let window_invalid = start_invalid || end_invalid
                || available_start.zip(available_end).is_some_and(|(start,end)| start >= end);
            let data = d.community_item_data.unwrap_or_default();
            let image_url = |file: Option<&str>| reward_media(d.appid, &[file],
                &["jpg", "jpeg", "png", "webp", "gif", "apng"]);
            let large = image_url(data.item_image_large.as_deref());
            let small = image_url(data.item_image_small.as_deref());
            let (image, image_fallback) = if large.is_empty() {
                (small, None)
            } else {
                let fallback = (!small.is_empty() && small != large).then_some(small);
                (large, fallback)
            };
            let movie_webm=reward_media(d.appid,&[data.item_movie_webm.as_deref(),data.item_movie_webm_small.as_deref()],&["webm"]);
            let movie_mp4=reward_media(d.appid,&[data.item_movie_mp4.as_deref(),data.item_movie_mp4_small.as_deref()],&["mp4"]);
            Some(RewardItem {
                defid: d.defid,
                app_id: d.appid,
                class: d.community_item_class,
                community_item_type: d.community_item_type,
                name: first_non_empty(&[data.item_title.as_deref(), data.item_name.as_deref(), d.name.as_deref()]),
                description: data.item_description.as_deref().unwrap_or_default().trim().to_owned(),
                cost, quote_invalid, available_start, available_end, window_invalid,
                image, image_fallback,
                movie_webm,
                movie_mp4,
                animated: data.animated.unwrap_or(false),
            })
        })
        .collect();
    let next = r
        .next_cursor
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty());
    RewardPage { items, total: r.total_count, next }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_catalog_preserves_unknown_quote_and_explicit_end() {
        let raw:Raw=serde_json::from_str(r#"{"response":{"definitions":[
            {"defid":1,"active":true,"timestamp_available":100,"timestamp_available_end":200},
            {"defid":2,"active":true,"point_cost":{"bad":1},"timestamp_available_end":"200"},
            {"defid":3,"active":true,"point_cost":0,"timestamp_available":300,"timestamp_available_end":200},
            {"defid":4,"active":true,"point_cost":"500","timestamp_available":"bad","timestamp_available_end":200},
            {"defid":5,"active":false,"point_cost":1,"timestamp_available_end":200},
            {"defid":6,"active":true,"point_cost":"100","timestamp_available":0,"timestamp_available_end":0}
        ]}}"#).unwrap();
        let items=page(raw.response).items;
        assert_eq!(items.len(),5);
        assert_eq!(items.iter().map(|i|(i.cost,i.quote_invalid)).collect::<Vec<_>>(),
            [(None,false),(None,true),(Some(0),false),(Some(500),false),(Some(100),false)]);
        assert_eq!(items[0].next_window_boundary(99),Some(100));
        assert_eq!(items[0].next_window_boundary(100),Some(200));
        assert_eq!(items[0].next_window_boundary(200),None);
        assert_eq!(items[2].next_window_boundary(99),None);
        assert_eq!(items[0].sale_window_at(Some(99)),SaleWindow::NotStarted);
        assert_eq!(items[0].sale_window_at(Some(100)),SaleWindow::Unknown);
        assert_eq!(items[0].sale_window_at(Some(199)),SaleWindow::Unknown);
        assert_eq!(items[0].sale_window_at(Some(200)),SaleWindow::Ended);
        assert_eq!(items[1].sale_window_at(Some(201)),SaleWindow::Ended);
        for item in &items[2..] { assert_eq!(item.sale_window_at(Some(201)),SaleWindow::Unknown); }
        assert!(items.iter().all(|i|i.sale_window_at(None)==SaleWindow::Unknown));
    }

    #[test]
    fn reads_a_page() {
        let json = r#"{"response":{"definitions":[{"appid":2986370,"defid":4118398,"type":1,"community_item_class":3,"point_cost":"500","community_item_data":{"item_name":"Golden Hour","item_title":"Golden Hour","item_description":"Sun down.","item_image_large":"62e7.jpg","animated":false}}],"total_count":158149,"count":1,"next_cursor":"AoJ4"}}"#;
        let raw: Raw = serde_json::from_str(json).unwrap();
        let p = page(raw.response);
        assert_eq!(p.total, 158149);
        assert_eq!(p.next.as_deref(), Some("AoJ4"));
        let i = &p.items[0];
        assert_eq!((i.app_id, i.class, i.cost, i.name.as_str()), (2986370, class::BACKGROUND, Some(500), "Golden Hour"));
        assert!(i.image.ends_with("/2986370/62e7.jpg"));
    }

    #[test]
    fn reads_localized_incomplete_free_and_unavailable_entries() {
        assert!(serde_json::from_str::<Raw>("{}").is_err());
        let json = r#"{"response":{"definitions":[
            {"appid":440,"defid":1,"community_item_class":14,"point_cost":"0","active":true,"community_item_data":{"item_title":"  ","item_name":"Free Frame","item_description":"  Nice  ","item_image_large":" ","item_image_small":"s.png","animated":null}},
            {"appid":570,"defid":2,"name":"Bundle Name","community_item_class":8,"point_cost":"2000","community_item_data":null},
            {"appid":440,"defid":3,"community_item_class":3,"point_cost":"500","active":false,"community_item_data":{"item_title":"Retired"}},
            {"appid":440,"defid":4,"active":true,"community_item_class":3,"community_item_data":{"item_title":"Missing Cost"}},
            {"appid":440,"defid":5,"active":true,"community_item_class":3,"point_cost":"bad","community_item_data":{"item_title":"Bad Cost"}}
        ],"total_count":5,"next_cursor":"c2"}}"#;
        let raw: Raw = serde_json::from_str(json).unwrap();
        let p = page(raw.response);
        assert_eq!((p.total, p.next.as_deref(), p.items.len()), (5, Some("c2"), 4));
        assert_eq!((p.items[0].defid, p.items[0].cost, p.items[0].name.as_str(), p.items[0].description.as_str()), (1, Some(0), "Free Frame", "Nice"));
        assert!(p.items[0].image.ends_with("/440/s.png") && !p.items[0].animated);
        assert_eq!(p.items[0].image_fallback, None, "valid small is the primary when large is absent");
        assert_eq!((p.items[1].defid, p.items[1].cost, p.items[1].name.as_str(), p.items[1].image.as_str()), (2, Some(2000), "Bundle Name", ""));
        assert_eq!((p.items[2].defid,p.items[2].cost,p.items[2].quote_invalid),(4,None,false));
        assert_eq!((p.items[3].defid,p.items[3].cost,p.items[3].quote_invalid),(5,None,true));

        let raw: Raw = serde_json::from_str(r#"{"response":{"definitions":[
          {"appid":440,"defid":10,"community_item_class":3,"active":true,"community_item_data":{"item_image_large":"large.gif","item_image_small":"small.png","animated":null}},
          {"appid":440,"defid":11,"community_item_class":3,"active":true,"community_item_data":{"item_image_large":" dup.png ","item_image_small":"dup.png"}},
          {"appid":440,"defid":12,"community_item_class":3,"active":true,"community_item_data":{"item_image_large":"large.png","item_image_small":"https://bad.invalid/other.png"}},
          {"appid":440,"defid":13,"community_item_class":3,"active":true,"community_item_data":{"item_image_large":"../bad.gif","item_image_small":"dir/tiny.webp"}},
          {"appid":440,"defid":14,"community_item_class":3,"active":true,"community_item_data":{"item_image_large":"clip.mp4","item_image_small":"%2e%2e/wrong.gif","item_movie_mp4":"clip.mp4"}}
        ]}}"#).unwrap();
        let rows = page(raw.response).items;
        assert_eq!(rows.len(), 5);
        for (row, (id, primary, fallback)) in rows.iter().zip([
            (10, "large.gif", Some("small.png")), (11, "dup.png", None), (12, "large.png", None),
            (13, "dir/tiny.webp", None), (14, "", None),
        ]) {
            assert_eq!((row.defid, row.app_id, row.class), (id, 440, class::BACKGROUND));
            let absolute = |leaf: &str| format!("{IMAGES}/440/{leaf}");
            assert_eq!(row.image, if primary.is_empty() { String::new() } else { absolute(primary) });
            assert_eq!(row.image_fallback, fallback.map(absolute));
        }
        assert!(!rows[0].animated, "an absent wire hint is not affirmative metadata");
        assert!(rows[4].movie_mp4.ends_with("/440/clip.mp4"));
    }

    #[test]
    fn reward_query_clamps_limit_trims_cursor_and_filters_zero_apps() {
        let q = build_reward_query(&[class::BACKGROUND], &[0, 440, 0, 620], Some("   "), 9999, "english");
        assert!(q.contains(&("count".into(), MAX_REWARD_COUNT.to_string())));
        assert!(q.contains(&("appids[0]".into(), "440".into())));
        assert!(q.contains(&("appids[1]".into(), "620".into())));
        assert!(!q.iter().any(|(k, _)| k == "cursor"), "blank cursor must be omitted");

        let q2 = build_reward_query(&[], &[], Some("  AoJ4  "), 12, "english");
        assert!(q2.contains(&("cursor".into(), "AoJ4".into())));
        assert!(q2.contains(&("count".into(), "12".into())));
    }

    #[test]
    fn w52_reward_association_requires_the_separate_community_item_type() {
        let raw: Raw = serde_json::from_str(r#"{"response":{"definitions":[
            {"appid":440,"defid":81,"community_item_class":14,"community_item_type":"7","point_cost":"1"},
            {"appid":440,"defid":7,"community_item_class":14,"point_cost":"1"},
            {"appid":440,"defid":82,"community_item_class":14,"community_item_type":4294967296,"point_cost":"1"},
            {"appid":0,"defid":83,"community_item_class":14,"community_item_type":7,"point_cost":"1"},
            {"appid":440,"community_item_class":14,"community_item_type":7,"point_cost":"1"}
        ]}}"#).unwrap();
        let items = page(raw.response).items;
        assert_eq!(items.len(), 5);
        assert_eq!(items[0].key().unwrap().defid, 81);
        assert_eq!(items[0].community_key(), PointRewardCommunityKey::new(440, 14, 7));
        assert!(items[1..].iter().all(|item| item.community_key().is_none()));
    }

    #[test]
    fn w49_reward_media_definition_identity_and_unknown_quote_are_distinct() {
        let json=r#"{"response":{"definitions":[
            {"appid":440,"defid":31,"community_item_class":17,"point_cost":"0","community_item_data":{"item_title":"Clip A","item_movie_webm":"../bad.webm","item_movie_webm_small":"a.webm","item_movie_mp4":"a.mp4","item_image_large":"poster.png"}},
            {"appid":440,"defid":32,"community_item_class":17,"point_cost":"200","community_item_data":{"item_title":"Clip B","item_movie_webm":"%2e%2e/b.webm","item_movie_mp4":"https://bad.example/b.mp4"}},
            {"appid":0,"defid":33,"community_item_class":17,"point_cost":"100","community_item_data":{"item_title":"Global","item_movie_webm":"c.webm"}},
            {"appid":440,"defid":34,"community_item_class":17,"community_item_data":{"item_title":"Unknown quote"}}
        ]}}"#;
        let words=page(serde_json::from_str::<Raw>(json).unwrap().response).items;
        assert_eq!(words.len(),3); // preserve unknown/invalid quote omission
        assert_eq!((words[0].cost,words[1].cost),(Some(0),Some(200)));
        assert_ne!(words[0].key(),words[1].key());
        assert!(words[0].image.ends_with("/440/poster.png"));
        assert!(words[0].movie_webm.ends_with("/440/a.webm"));
        assert!(words[0].movie_mp4.ends_with("/440/a.mp4"));
        assert!(words[1].movie_webm.is_empty()&&words[1].movie_mp4.is_empty());
        assert_eq!(words[2].key().unwrap().app_id,0);
        assert!(words[2].movie_webm.is_empty());
        assert_eq!(RewardItem::default().cost,None);
        assert!(RewardItem::default().key().is_none());
    }

    #[test]
    fn reward_page_handles_numeric_cost_string_total_blank_cursor_and_bad_image_paths() {
        let json = r#"{"response":{"definitions":[
            {"appid":"440","defid":"7","community_item_class":"3","point_cost":250,"community_item_data":{"item_title":"Numeric","item_image_large":"../escape.png"}}
        ],"total_count":"99","next_cursor":"   "}}"#;
        let raw: Raw = serde_json::from_str(json).unwrap();
        let p = page(raw.response);
        assert_eq!(p.total, 99);
        assert_eq!(p.next, None);
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].cost, Some(250));
        assert_eq!(p.items[0].image, "");
    }

    #[test]
    fn inactive_malformed_reward_does_not_hide_later_pages_or_visible_siblings() {
        let raw: Raw = serde_json::from_str(r#"{"response":{
            "definitions":[
                {"defid":{"retired":"old"},"active":false,"community_item_data":"old format"},
                {"appid":440,"defid":7,"community_item_class":14,"active":true},
                {"appid":440,"defid":7,"community_item_class":14,"active":true},
                {"appid":440,"defid":7,"community_item_class":14,"active":true,"point_cost":"4"}
            ],"total_count":"5","next_cursor":" page-2 "
        }}"#).unwrap();
        let first = page(raw.response);
        assert_eq!((first.items.len(), first.total, first.next.as_deref()), (3, 5, Some("page-2")));
        let first_item = &first.items[0];
        assert_eq!(first_item.cost, None);
        assert!(!first_item.quote_invalid);
        assert_eq!(first_item.community_key(), None, "missing ownership association stays unknown");
        assert_eq!(first_item, &first.items[1], "exact overlap is still available to caller dedup");
        assert_eq!(first_item.key(), first.items[2].key());
        assert_ne!(first_item, &first.items[2], "caller must still see conflicting duplicate");
        let query = build_reward_query(&[class::AVATAR_FRAME], &[440], first.next.as_deref(), 24, "english");
        for (key, value) in [("cursor", "page-2"), ("community_item_classes[0]", "14"), ("appids[0]", "440")] {
            assert!(query.iter().any(|(k, v)| k == key && v == value));
        }
        let raw: Raw = serde_json::from_str(r#"{"response":{
            "definitions":[{"active":false,"community_item_data":17}],
            "total_count":5,"next_cursor":"page-3"
        }}"#).unwrap();
        let empty = page(raw.response);
        assert!(empty.items.is_empty());
        assert_eq!(empty.next.as_deref(), Some("page-3"));
        let raw: Raw = serde_json::from_str(r#"{"response":{
            "definitions":[{"appid":440,"defid":8,"community_item_class":14,"point_cost":"1"}],
            "total_count":5,"next_cursor":" "
        }}"#).unwrap();
        let last = page(raw.response);
        assert_eq!((last.items[0].defid, last.total, last.next), (8, 5, None));
    }

    #[test]
    fn invalid_or_ambiguous_visible_reward_is_not_treated_as_explicitly_inactive() {
        for json in [
            r#"{"response":{"definitions":[{"active":true,"community_item_data":17}]}}"#,
            r#"{"response":{"definitions":[{"community_item_data":17}]}}"#,
            r#"{"response":{"definitions":[{"active":"false","community_item_data":17}]}}"#,
            r#"{"response":{"definitions":[{"active":false,"active":true,"community_item_data":17}]}}"#,
            r#"{"response":{"definitions":[{"active":true,"active":false}]}}"#,
            r#"{"response":{"definitions":[{"active":false}],"next_cursor":17}}"#,
        ] {
            assert!(serde_json::from_str::<Raw>(json).is_err(), "{json}");
        }
    }
}
