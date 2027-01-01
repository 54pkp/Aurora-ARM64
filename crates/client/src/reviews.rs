//! Game reviews: what players say about a game (Steam's Web API
//! `IUserReviewsService/GetAppReviews`, which replaced the store's
//! `appreviews` JSON on 22 October 2026; no key needed), and writing,
//! editing or deleting your own (Steam's `recommendgame` form, through the
//! signed-in web session).

use crate::market::Web;
use model::{AppId, AppReview, AppReviews, ReviewFilter, ReviewKind, ReviewOrder, ReviewWindow, UserReview};
use serde_json::Value;
use std::collections::HashSet;

const STORE: &str = "https://store.steampowered.com";
const API: &str = "https://api.steampowered.com";
const COMMUNITY: &str = "https://steamcommunity.com";

/// Build the `input_json` query payload for `IUserReviewsService/GetAppReviews/v1/`.
pub fn request_input(app_id: AppId, language: &str, cursor: &str, filter: ReviewFilter) -> Value {
    let sort = match filter.order {
        ReviewOrder::Helpful => 0,
        ReviewOrder::Recent => 1,
        ReviewOrder::Funny => 3,
    };
    let day_range = match filter.order {
        ReviewOrder::Helpful => match filter.window {
            ReviewWindow::AllTime => 0,
            ReviewWindow::Day => 1,
            ReviewWindow::Week => 7,
            ReviewWindow::Month => 30,
            ReviewWindow::ThreeMonths => 90,
            ReviewWindow::SixMonths => 180,
            ReviewWindow::Year => 365,
        },
        _ => 0,
    };
    let review_type = match filter.kind {
        ReviewKind::All => 0,
        ReviewKind::Positive => 1,
        ReviewKind::Negative => 2,
    };
    // A review selector is not a display locale. Older callers may pass "all".
    let display = if language.is_empty() || language == "all" { i18n::language().steam_name() } else { language };
    let lang = if filter.all_languages || language == "all" { "all" } else { display };
    serde_json::json!({
        "appid": app_id,
        "filter": sort,
        "day_range": day_range,
        "languages": [lang],
        "display_language": display,
        // All reviews, also from keys bought elsewhere.
        "review_type": review_type,
        "purchase_type": 1,
        "num_per_page": 20,
        "cursor": cursor,
    })
}

/// One page (20) of a game's reviews, most helpful first. `cursor`
/// is the one the last page returned ("*" for the first page). `language`
/// is a Steam API language name ("english", "russian"…), or "all".
pub async fn load(app_id: AppId, language: &str, cursor: &str) -> Result<AppReviews, String> {
    load_filtered(app_id, language, cursor, ReviewFilter::default()).await
}

/// Filtered variant of [`load`].
pub async fn load_filtered(app_id: AppId, language: &str, cursor: &str, filter: ReviewFilter) -> Result<AppReviews, String> {
    let input = request_input(app_id, language, cursor, filter);
    let resp = crate::http()
        .get(format!("{API}/IUserReviewsService/GetAppReviews/v1/"))
        .query(&[("input_json", input.to_string())])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
        return Err("Steam is busy; try again in a minute".into());
    }
    if !resp.status().is_success() {
        return Err(format!("Steam said {}", resp.status()));
    }
    let v: Value = resp.json().await.map_err(|e| e.to_string())?;
    // Validate against the exact sent selector, including the "all" and
    // empty-language compatibility paths; never read the live locale again.
    parse_requested(&v, app_id, input["languages"][0].as_str().unwrap_or_default(), cursor, filter.kind)
}

fn review_number(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str().and_then(|s| s.parse::<u64>().ok()))
}

/// Only a response consistent with the current read may advance its cursor.
/// Keep the compatibility parser permissive for optional metadata; rejected
/// reads use the existing history's error/retry path instead of merging rows.
fn parse_requested(v: &Value, app_id: AppId, language: &str, cursor: &str, kind: ReviewKind) -> Result<AppReviews, String> {
    let response = v.get("response").unwrap_or(v);
    let incomplete = || "Steam didn't return reviews for this game".to_string();
    // App identity is not supplied on every review record. An explicitly
    // supplied conflicting or malformed identity is not safe to ignore,
    // even when this row's recommendation id repeats a valid row.
    let matches_app = |value: &Value| {
        ["appid", "app_id"].into_iter().all(|key| {
            value.get(key).filter(|field| !field.is_null())
                .is_none_or(|field| review_number(field) == Some(u64::from(app_id)))
        })
    };
    if !matches_app(response) {
        return Err(incomplete());
    }
    let requested_vote = match kind {
        ReviewKind::All => None,
        ReviewKind::Positive => Some(true),
        ReviewKind::Negative => Some(false),
    };
    if let Some(rows) = response["reviews"].as_array() {
        for row in rows {
            let vote = row["voted_up"].as_bool();
            if !matches_app(row)
                || row.get("language").filter(|field| !field.is_null()).is_some_and(|field| {
                    field.as_str().is_none_or(|actual| actual.is_empty() || (language != "all" && actual != language))
                })
                || review_number(&row["recommendationid"]).is_none_or(|id| id == 0)
                || row["review"].as_str().is_none()
                || vote.is_none()
                || requested_vote.is_some_and(|expected| vote != Some(expected))
            {
                // No silent omission of incomplete rows, fabricated negative
                // votes, or reviews inconsistent with the current filter.
                // Check even duplicate IDs before deduplication; otherwise a
                // conflicting row could still advance or exhaust the cursor.
                return Err(incomplete());
            }
        }
    }
    let mut page = parse(v)?;
    let next = page.cursor.as_deref();
    let advances = next.is_some_and(|next| next != cursor);
    let first = cursor == "*";
    let total = review_number(&response["query_summary"]["total_reviews"]);
    if (page.items.is_empty() && advances)
        || (first && page.items.is_empty() && total.is_some_and(|n| n > 0))
        || (first && advances && total.is_none_or(|n| n < page.items.len() as u64))
        || (first && next == Some(cursor) && total.is_some_and(|n| n > page.items.len() as u64))
    {
        // An advancing empty page and a first page with no usable total
        // cannot prove completion. In particular Big Picture relies on the
        // first total to offer the continuation. Never invent it.
        return Err(incomplete());
    }
    // A non-advancing opaque cursor at the end is already exhausted (and
    // prior-page cycles are separately fenced by the view's history).
    if next == Some(cursor) {
        page.cursor = None;
    }
    Ok(page)
}

/// The Web API's answer (`{"response": {...}}`). The summary's totals come
/// only with the first page; later pages leave them 0.
pub fn parse(v: &Value) -> Result<AppReviews, String> {
    let v = v.get("response").unwrap_or(v);
    let incomplete = || "Steam didn't return reviews for this game".to_string();
    let s = &v["query_summary"];
    let number = review_number;
    let num = |x: &Value| number(x).unwrap_or(0);
    let rows = match v.get("reviews") {
        Some(Value::Array(rows)) => rows.as_slice(),
        // A summary without rows is not proof of a filtered empty list unless
        // its total explicitly says zero.
        None if number(&s["total_reviews"]) == Some(0) => &[],
        _ => return Err(incomplete()),
    };
    let mut seen = HashSet::new();
    let items: Vec<_> = rows
        .iter()
        .filter_map(|r| {
            let id = number(&r["recommendationid"]).filter(|id| *id != 0)?;
            seen.insert(id).then(|| AppReview {
                id: id.to_string(),
                author: num(&r["author"]["steamid"]),
                minutes_played: num(&r["author"]["playtime_forever"]),
                minutes_at_review: num(&r["author"]["playtime_at_review"]),
                recommended: r["voted_up"].as_bool().unwrap_or(false),
                text: r["review"].as_str().unwrap_or_default().trim().to_string(),
                created: num(&r["timestamp_created"]),
                helpful: num(&r["votes_up"]).min(u64::from(u32::MAX)) as u32,
                funny: num(&r["votes_funny"]).min(u64::from(u32::MAX)) as u32,
                early_access: r["written_during_early_access"].as_bool().unwrap_or(false),
                free: r["received_for_free"].as_bool().unwrap_or(false),
            })
        })
        .collect();
    if !rows.is_empty() && items.is_empty() {
        return Err(incomplete());
    }
    Ok(AppReviews {
        label: s["review_score_desc"].as_str().unwrap_or_default().to_string(),
        positive: num(&s["total_positive"]).min(u64::from(u32::MAX)) as u32,
        negative: num(&s["total_negative"]).min(u64::from(u32::MAX)) as u32,
        total: num(&s["total_reviews"]).min(u64::from(u32::MAX)) as u32,
        items,
        cursor: v["cursor"].as_str().filter(|c| !c.trim().is_empty()).map(String::from),
    })
}

/// Your review of a game, if you wrote one: looked up on your profile's
/// Reviews pages (newest first; at most 30 pages are read).
pub async fn mine(web: &Web, app_id: AppId) -> Result<Option<UserReview>, String> {
    let mut seen = HashSet::new();
    let mut known_total = None;
    for page in 1..=30 {
        let list = crate::social::reviews(Some(web), web.me, page).await?;
        record_profile_rows(&mut seen, &mut known_total, &list)?;
        if let Some(r) = list.items.iter().find(|r| r.app_id == app_id) {
            return Ok(Some(r.clone()));
        }
        if page_complete(page, list.items.len(), known_total.unwrap_or(0))? { return Ok(None); }
    }
    Err("Couldn't verify all your reviews.".into())
}

/// A repeated page can contain ten parsed rows but establish no new coverage.
/// Never promote it (or a changed count) to proof that a review is absent.
fn record_profile_rows(
    seen: &mut HashSet<AppId>,
    known_total: &mut Option<u32>,
    list: &model::UserReviews,
) -> Result<(), String> {
    let incomplete = || "Couldn't verify all your reviews.".to_string();
    if list.total != 0 {
        if known_total.is_some_and(|old| old != list.total) {
            return Err(incomplete());
        }
        *known_total = Some(list.total);
    }
    for r in &list.items {
        if r.app_id == 0 || !seen.insert(r.app_id) {
            return Err(incomplete());
        }
    }
    if known_total.is_some_and(|total| seen.len() > total as usize) {
        return Err(incomplete());
    }
    Ok(())
}

// Do not mistake an incomplete listing for permission to replace a review.
fn page_complete(page: u32, count: usize, total: u32) -> Result<bool, String> {
    if total == 0 { return Ok(count < 10); }
    let remaining = total.saturating_sub((page - 1) * 10);
    if count < remaining.min(10) as usize {
        return Err("Couldn't verify all your reviews.".into());
    }
    Ok(remaining <= 10)
}

#[test]
fn review_listing_must_cover_reported_entries() {
    assert_eq!(page_complete(1, 0, 0), Ok(true));
    assert_eq!(page_complete(1, 10, 0), Ok(false));
    assert!(page_complete(1, 0, 1).is_err());
    assert!(page_complete(2, 2, 13).is_err());
    assert_eq!(page_complete(2, 3, 13), Ok(true));
    assert_eq!(page_complete(30, 10, 301), Ok(false));
}

/// What you're posting.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    pub text: String,
    pub recommended: bool,
    pub public: bool,
    pub allow_comments: bool,
    /// Steam language name the review is written in.
    pub language: String,
}

/// Write or replace your review (Steam keeps one review per game and
/// account, so posting again edits it).
pub async fn post(web: &Web, app_id: AppId, d: &Draft) -> Result<(), String> {
    let app = app_id.to_string();
    let form = [
        ("sessionid", web.session_id.as_str()),
        ("appid", app.as_str()),
        ("steamworksappid", app.as_str()),
        ("comment", d.text.as_str()),
        ("rated_up", if d.recommended { "true" } else { "false" }),
        ("is_public", if d.public { "true" } else { "false" }),
        ("language", if d.language.is_empty() { "english" } else { d.language.as_str() }),
        ("received_compensation", "0"),
        ("disable_comments", if d.allow_comments { "0" } else { "1" }),
    ];
    let response = web
        .http
        .post(format!("{STORE}/friends/recommendgame"))
        .header("Referer", format!("{STORE}/app/{app_id}/"))
        .form(&form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err("Review change not confirmed. Check again after reconnecting.".into());
    }
    let v: Value = response
        .json()
        .await
        .map_err(|e| format!("Steam didn't accept the review ({e})"))?;
    check(&v)
}

/// Delete your review of a game.
pub async fn delete(web: &Web, app_id: AppId) -> Result<(), String> {
    let resp = web
        .http
        .post(format!("{COMMUNITY}/profiles/{}/recommended/", web.me))
        .header("Referer", format!("{COMMUNITY}/profiles/{}/recommended/{app_id}/", web.me))
        .form(&[("action", "delete"), ("sessionid", web.session_id.as_str()), ("appid", app_id.to_string().as_str())])
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().is_success() { Ok(()) } else { Err(format!("Steam said {}", resp.status())) }
}

/// `{"success":true}` or Steam's reason.
fn check(v: &Value) -> Result<(), String> {
    if v["success"].as_bool() == Some(true) || v["success"].as_i64() == Some(1) {
        return Ok(());
    }
    let why = ["strError", "error"].iter().find_map(|&k| v[k].as_str().map(str::trim).filter(|s| !s.is_empty()))
        .unwrap_or("Steam didn't accept the review");
    Err(why.to_string())
}

#[cfg(test)]
mod tests {
    #[test]
    fn reads_steams_review_feed() {
        let v = serde_json::json!({"response": {
            "query_summary": {"review_score_desc": "Very Positive", "total_positive": 90, "total_negative": 10, "total_reviews": 100},
            "reviews": [{
                "recommendationid": "123",
                "author": {"steamid": "76561197960265729", "playtime_forever": 600, "playtime_at_review": 120},
                "review": " Great game \n", "timestamp_created": 1700000000, "voted_up": true,
                "votes_up": 5, "votes_funny": 1, "written_during_early_access": false, "received_for_free": true
            }],
            "cursor": "AoJ4"
        }});
        let r = super::parse(&v).unwrap();
        assert_eq!(r.label, "Very Positive");
        assert_eq!((r.positive, r.negative, r.total), (90, 10, 100));
        assert_eq!(r.items[0].author, 76561197960265729);
        assert_eq!(r.items[0].text, "Great game");
        assert!(r.items[0].recommended && r.items[0].free);
        assert_eq!(r.cursor.as_deref(), Some("AoJ4"));
        assert!(super::parse(&serde_json::json!({"response": {}})).is_err());
    }

    #[test]
    fn stable_review_id_is_unique_without_changing_service_totals() {
        let json = serde_json::json!({"response": {
            "query_summary": {"total_reviews": 41, "total_positive": 35, "total_negative": 6},
            "reviews": [
                {"recommendationid": "42", "review": "first"},
                {"recommendationid": 42, "review": "duplicate"},
                {"recommendationid": "00043", "review": "padded"},
                {"recommendationid": 43, "review": "duplicate"},
                {"review": "missing id"}, {"recommendationid": 0},
                {"recommendationid": "bad"}
            ],
            "cursor": "next+opaque/value="
        }});
        let feed = super::parse(&json).unwrap();
        assert_eq!((feed.total, feed.positive, feed.negative), (41, 35, 6));
        assert_eq!(feed.items.iter().map(|r| (r.id.as_str(), r.text.as_str())).collect::<Vec<_>>(),
            [("42", "first"), ("43", "padded")]);
        assert_eq!(feed.cursor.as_deref(), Some("next+opaque/value="));
        assert!(super::parse(&serde_json::json!({"reviews": [{}]})).is_err());
        assert!(super::parse(&serde_json::json!({"query_summary": {"total_reviews": 1}})).is_err());
        assert!(super::parse(&serde_json::json!({"query_summary": {"total_reviews": 0}, "reviews": null})).is_err());
        assert!(super::parse(&serde_json::json!({"query_summary": {"total_reviews": "0"}})).unwrap().items.is_empty());
        assert!(super::parse(&serde_json::json!({"reviews": []})).unwrap().items.is_empty());
    }

    #[test]
    fn duplicate_profile_page_cannot_be_absence_evidence() {
        use std::collections::HashSet;
        let page = |ids: &[model::AppId], total| model::UserReviews {
            total,
            items: ids.iter().map(|&app_id| model::UserReview { app_id, ..Default::default() }).collect(),
        };
        let mut seen = HashSet::new();
        let mut total = None;
        let first = page(&[1,2,3,4,5,6,7,8,9,10], 13);
        assert!(super::record_profile_rows(&mut seen, &mut total, &first).is_ok());
        assert_eq!(total, Some(13));
        assert_eq!(super::page_complete(1, 10, 13), Ok(false));
        assert!(super::record_profile_rows(&mut seen.clone(), &mut total.clone(), &page(&[9,11,12], 13)).is_err());
        assert!(super::record_profile_rows(&mut seen.clone(), &mut total.clone(), &page(&[11,11,12], 0)).is_err());
        assert!(super::record_profile_rows(&mut seen.clone(), &mut total.clone(), &page(&[11,12,13], 12)).is_err());
        assert!(super::record_profile_rows(&mut seen, &mut total, &page(&[11,12,13], 0)).is_ok());
        assert_eq!(super::page_complete(2, 3, total.unwrap()), Ok(true));
    }

    // Call the same request-bound parser used by both production feeds.
    #[test]
    fn m44d_requested_page_rejects_incomplete_empty_or_unusable_continuation() {
        use serde_json::json;
        let read = |v: &serde_json::Value, cursor| super::parse_requested(v, 570, "english", cursor, model::ReviewKind::All);
        let row = json!({"recommendationid": "8", "review": "valid", "voted_up": false});
        let advancing_empty = json!({"response":{"reviews":[],"cursor":"next"}});
        assert!(read(&advancing_empty, "*").is_err());
        assert!(read(&advancing_empty, "prev").is_err());
        assert!(read(&json!({"reviews":[],"query_summary":{"total_reviews":9}}), "*").is_err());
        assert!(read(&json!({"reviews":[row.clone()],"cursor":"next"}), "*").is_err());
        assert!(read(&json!({"reviews":[row.clone()],"cursor":"next","query_summary":{"total_reviews":0}}), "*").is_err());
        assert!(read(&json!({"reviews":[row.clone()],"cursor":"*","query_summary":{"total_reviews":9}}), "*").is_err());

        let first = read(&json!({"reviews":[row.clone()],"cursor":"next+opaque/value=",
            "query_summary":{"total_reviews":"9"}}), "*").unwrap();
        assert_eq!(first.total, 9);
        assert_eq!(first.items[0].id, "8");
        assert!(!first.items[0].recommended);
        assert_eq!(first.cursor.as_deref(), Some("next+opaque/value="));

        // Later pages are allowed to omit the first-page totals. An echoed
        // cursor is exhausted; a real empty terminal result is not an error.
        let last = read(&json!({"reviews":[row],"cursor":"prev"}), "prev").unwrap();
        assert_eq!(last.items.len(), 1);
        assert_eq!(last.cursor, None);
        let end = read(&json!({"reviews":[],"cursor":"prev"}), "prev").unwrap();
        assert!(end.items.is_empty() && end.cursor.is_none());
        let zero = read(&json!({"query_summary":{"total_reviews":"0"},"reviews":[]}), "*").unwrap();
        assert_eq!(zero.total, 0);
        assert!(zero.items.is_empty() && zero.cursor.is_none());
    }

    #[test]
    fn m44d_requested_page_binds_explicit_game_and_filter_without_inventing_optional_fields() {
        use serde_json::json;
        let good = json!({"recommendationid":"0042", "appid":"570", "language":"english",
            "review":" expected ", "voted_up":true});
        let optional_absent = json!({"recommendationid":43,"review":"","voted_up":false});
        let page = json!({"response":{"appid":570,"reviews":[good.clone(),optional_absent],
            "cursor":"next","query_summary":{"total_reviews":3}}});
        let result = super::parse_requested(&page, 570, "english", "*", model::ReviewKind::All).unwrap();
        assert_eq!(result.items.iter().map(|r| (r.id.as_str(), r.text.as_str(), r.recommended))
            .collect::<Vec<_>>(), [("42", "expected", true), ("43", "", false)]);
        assert_eq!(result.items[0].author, 0); // optional metadata remains optional
        assert_eq!(result.cursor.as_deref(), Some("next"));
        let mut wrong_envelope = page.clone();
        wrong_envelope["response"]["appid"] = json!(571);
        assert!(super::parse_requested(&wrong_envelope,570,"english","*", model::ReviewKind::All).is_err());
        for invalid_row in [
            json!({"recommendationid":42,"appid":571,"review":"wrong app duplicate","voted_up":true}),
            json!({"recommendationid":44,"app_id":"571","review":"wrong app","voted_up":true}),
            json!({"recommendationid":44,"appid":"bad","review":"malformed app","voted_up":true}),
            json!({"recommendationid":44,"language":"french","review":"wrong language","voted_up":true}),
            json!({"recommendationid":44,"review":"missing vote"}),
            json!({"recommendationid":44,"voted_up":true}),
            json!({"review":"missing id","voted_up":true}),
        ] {
            let bad = json!({"reviews":[good.clone(), invalid_row], "cursor":"next"});
            assert!(super::parse_requested(&bad,570,"english","prev", model::ReviewKind::All).is_err(), "{bad}");
        }
        // An explicit all-language selector accepts a different valid
        // language, still requiring the same game and complete review row.
        let mixed = json!({"reviews":[good.clone(), {"recommendationid":44,"language":"french",
            "review":"autre","voted_up":true}, good]});
        let all = super::parse_requested(&mixed,570,"all","prev", model::ReviewKind::All).unwrap();
        assert_eq!(all.items.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["42","44"]);
    }


    #[test]
    fn requested_review_kind_rejects_a_conflicting_page_even_for_a_duplicate_id() {
        use model::{ReviewFilter, ReviewKind, ReviewOrder};
        use serde_json::json;
        for (kind, expected_vote, selector) in [
            (ReviewKind::Positive, true, 1),
            (ReviewKind::Negative, false, 2),
        ] {
            let filter = ReviewFilter { kind, order: ReviewOrder::Funny, all_languages: true, ..Default::default() };
            let read = |v: &serde_json::Value, cursor| {
                let sent = super::request_input(570, "schinese", cursor, filter);
                assert_eq!(sent["review_type"], selector);
                assert_eq!(sent["filter"], 3);
                assert_eq!(sent["cursor"], cursor);
                super::parse_requested(v, 570, sent["languages"][0].as_str().unwrap(), cursor, filter.kind)
            };
            let good = json!({"recommendationid":"42","review":"","language":"schinese","voted_up":expected_vote});
            let wrong = json!({"recommendationid":42,"review":"opposite vote","language":"french","voted_up":!expected_vote});
            let first = json!({"reviews":[good.clone(), wrong.clone()], "cursor":"p2",
                "query_summary":{"total_reviews":3}});
            let tail = json!({"reviews":[good.clone(), wrong], "cursor":"p2"});
            assert!(read(&first, "*").is_err(), "incompatible filter must not publish first page");
            assert!(read(&tail, "p2").is_err(), "incompatible filter must not exhaust the retained cursor");
            let corrected = read(&json!({"reviews":[good],"cursor":"p2"}), "p2").unwrap();
            assert_eq!(corrected.items[0].text, "");
            assert_eq!(corrected.items[0].recommended, expected_vote);
            assert_eq!(corrected.cursor, None);
        }
    }

    #[test]
    fn valid_review_pages_keep_service_order_empty_body_and_long_multilingual_text() {
        use model::{ReviewFilter, ReviewKind, ReviewOrder};
        use serde_json::json;
        let filter = ReviewFilter { kind: ReviewKind::All, order: ReviewOrder::Recent, all_languages: true, ..Default::default() };
        let long = "简体中文 · Français · Русский · Español ".repeat(400);
        let row = |id, review: &str, helpful, voted_up| json!({
            "recommendationid":id, "review":review, "votes_up":helpful, "voted_up":voted_up,
        });
        let request = super::request_input(570, "schinese", "*", filter);
        assert_eq!(request["filter"], 1);
        let page = super::parse_requested(&json!({
            "reviews":[row(90, "", 1, false), row(2, &long, 100, true), row(90, "duplicate", 300, false)],
            "cursor":"opaque+/=", "query_summary":{"total_reviews":3}
        }), 570, request["languages"][0].as_str().unwrap(), "*", filter.kind).unwrap();
        assert_eq!(page.items.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(), ["90", "2"]);
        assert_eq!(page.items[0].text, "");
        assert_eq!(page.items[1].text, long.trim());
        assert_eq!(page.cursor.as_deref(), Some("opaque+/="));
    }

    /// Live check against Steam: `cargo test -p client live_review_feed -- --ignored`.
    #[test]
    #[ignore]
    fn live_review_feed() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let first = rt.block_on(super::load(1145360, "english", "*")).unwrap();
        assert!(first.total > 1000 && !first.label.is_empty() && first.items.len() == 20, "{first:?}");
        assert!(first.items.iter().all(|r| r.author > 0 && !r.id.is_empty()));
        let next = rt.block_on(super::load(1145360, "english", first.cursor.as_deref().unwrap())).unwrap();
        assert_eq!(next.items.len(), 20);
        assert!(next.items.iter().all(|r| !first.items.iter().any(|f| f.id == r.id)), "second page repeats the first");
    }

    #[test]
    fn reads_post_results() {
        assert_eq!(super::check(&serde_json::json!({"success": false, "strError": "  ", "error": "Rejected"})), Err("Rejected".into()));
        assert!(super::check(&serde_json::json!({"success": true})).is_ok());
        assert_eq!(super::check(&serde_json::json!({"success": false, "strError": "Too short"})), Err("Too short".to_string()));
    }

    #[test]
    fn review_selection_does_not_override_display_language() {
        for language in ["schinese", "english", "russian", "french", "spanish"] {
            for all_languages in [false, true] {
                let filter = model::ReviewFilter { all_languages, ..Default::default() };
                let q = super::request_input(570, language, "*", filter);
                assert_eq!(q["display_language"], language);
                assert_eq!(q["languages"][0], if all_languages { "all" } else { language });
            }
        }
        let legacy = super::request_input(570, "all", "*", Default::default());
        assert_eq!(legacy["languages"][0], "all");
        assert_eq!(legacy["display_language"], i18n::language().steam_name());
    }

    #[test]
    fn builds_filtered_query() {
        use model::{ReviewFilter, ReviewKind, ReviewOrder, ReviewWindow};
        let f = ReviewFilter { kind: ReviewKind::Negative, order: ReviewOrder::Helpful, window: ReviewWindow::Week, all_languages: true };
        let q = super::request_input(570, "russian", "*", f);
        assert_eq!((q["filter"].as_i64(), q["day_range"].as_i64(), q["review_type"].as_i64()), (Some(0), Some(7), Some(2)));
        assert_eq!(q["languages"], serde_json::json!(["all"]));
        assert_eq!(q["display_language"], "russian");

        let f2 = ReviewFilter { kind: ReviewKind::Positive, order: ReviewOrder::Funny, window: ReviewWindow::Month, all_languages: false };
        let q2 = super::request_input(570, "russian", "*", f2);
        assert_eq!((q2["filter"].as_i64(), q2["day_range"].as_i64(), q2["review_type"].as_i64()), (Some(3), Some(0), Some(1)));
        assert_eq!(q2["languages"], serde_json::json!(["russian"]));
        assert_eq!(q2["display_language"], "russian");
    }
}
