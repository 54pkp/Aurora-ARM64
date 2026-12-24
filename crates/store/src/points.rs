//! The Points Shop's catalog (Steam's `ILoyaltyRewardsService`). Browsing it
//! needs no sign-in; the points balance and redeeming do, and aren't here.

use crate::{Result, StoreClient};
use model::AppId;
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

/// One item you can get with points.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RewardItem {
    pub defid: u64,
    /// The game it comes from.
    pub app_id: AppId,
    /// What kind of item ([`class`]).
    pub class: u32,
    pub name: String,
    pub description: String,
    /// Price in points.
    pub cost: u64,
    /// Its picture (empty if Steam has none).
    pub image: String,
    pub animated: bool,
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
    definitions: Option<Vec<RawDef>>,
    #[serde(deserialize_with = "u64_str_or_num")]
    total_count: u64,
    next_cursor: Option<String>,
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
    #[serde(deserialize_with = "opt_u64_str_or_num")]
    point_cost: Option<u64>,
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

fn sanitize_reward_image(appid: AppId, file: &str) -> String {
    let cleaned = file.trim().trim_start_matches('/');
    if appid == 0 || cleaned.is_empty() || cleaned.contains("..") || cleaned.chars().any(|c| c.is_control()) {
        return String::new();
    }
    crate::html::valid_http_url(&format!("{IMAGES}/{appid}/{cleaned}")).unwrap_or_default()
}

fn page(r: RawResponse) -> RewardPage {
    let items = r
        .definitions
        .unwrap_or_default()
        .into_iter()
        .filter_map(|d| {
            if d.active == Some(false) {
                return None;
            }
            let cost = d.point_cost?;
            let data = d.community_item_data.unwrap_or_default();
            let file = first_non_empty(&[data.item_image_large.as_deref(), data.item_image_small.as_deref()]);
            Some(RewardItem {
                defid: d.defid,
                app_id: d.appid,
                class: d.community_item_class,
                name: first_non_empty(&[data.item_title.as_deref(), data.item_name.as_deref(), d.name.as_deref()]),
                description: data.item_description.as_deref().unwrap_or_default().trim().to_owned(),
                cost,
                image: sanitize_reward_image(d.appid, &file),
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
    fn reads_a_page() {
        let json = r#"{"response":{"definitions":[{"appid":2986370,"defid":4118398,"type":1,"community_item_class":3,"point_cost":"500","community_item_data":{"item_name":"Golden Hour","item_title":"Golden Hour","item_description":"Sun down.","item_image_large":"62e7.jpg","animated":false}}],"total_count":158149,"count":1,"next_cursor":"AoJ4"}}"#;
        let raw: Raw = serde_json::from_str(json).unwrap();
        let p = page(raw.response);
        assert_eq!(p.total, 158149);
        assert_eq!(p.next.as_deref(), Some("AoJ4"));
        let i = &p.items[0];
        assert_eq!((i.app_id, i.class, i.cost, i.name.as_str()), (2986370, class::BACKGROUND, 500, "Golden Hour"));
        assert!(i.image.ends_with("/2986370/62e7.jpg"));
    }

    #[test]
    fn reads_localized_incomplete_free_and_unavailable_entries() {
        assert!(serde_json::from_str::<Raw>("{}").is_err());
        let json = r#"{"response":{"definitions":[
            {"appid":440,"defid":1,"community_item_class":14,"point_cost":"0","active":true,"community_item_data":{"item_title":"  ","item_name":"Free Frame","item_description":"  Nice  ","item_image_large":" ","item_image_small":"s.png","animated":null}},
            {"appid":570,"defid":2,"name":"Bundle Name","community_item_class":8,"point_cost":"2000","community_item_data":null},
            {"appid":440,"defid":3,"community_item_class":3,"point_cost":"500","active":false,"community_item_data":{"item_title":"Retired"}},
            {"appid":440,"defid":4,"community_item_class":3,"community_item_data":{"item_title":"Missing Cost"}},
            {"appid":440,"defid":5,"community_item_class":3,"point_cost":"bad","community_item_data":{"item_title":"Bad Cost"}}
        ],"total_count":5,"next_cursor":"c2"}}"#;
        let raw: Raw = serde_json::from_str(json).unwrap();
        let p = page(raw.response);
        assert_eq!((p.total, p.next.as_deref(), p.items.len()), (5, Some("c2"), 2));
        assert_eq!((p.items[0].defid, p.items[0].cost, p.items[0].name.as_str(), p.items[0].description.as_str()), (1, 0, "Free Frame", "Nice"));
        assert!(p.items[0].image.ends_with("/440/s.png") && !p.items[0].animated);
        assert_eq!((p.items[1].defid, p.items[1].cost, p.items[1].name.as_str(), p.items[1].image.as_str()), (2, 2000, "Bundle Name", ""));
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
    fn reward_page_handles_numeric_cost_string_total_blank_cursor_and_bad_image_paths() {
        let json = r#"{"response":{"definitions":[
            {"appid":"440","defid":"7","community_item_class":"3","point_cost":250,"community_item_data":{"item_title":"Numeric","item_image_large":"../escape.png"}}
        ],"total_count":"99","next_cursor":"   "}}"#;
        let raw: Raw = serde_json::from_str(json).unwrap();
        let p = page(raw.response);
        assert_eq!(p.total, 99);
        assert_eq!(p.next, None);
        assert_eq!(p.items.len(), 1);
        assert_eq!(p.items[0].cost, 250);
        assert_eq!(p.items[0].image, "");
    }
}
