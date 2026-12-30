//! Game update posts ("events"), as shown on a game's library page, and
//! workshop item details. Bodies are Steam BBCode, parsed to layout blocks.

use crate::html::Block;
use crate::{Result, StoreClient};
use model::AppId;
use serde::Deserialize;

const CLAN_IMAGES: &str = "https://clan.akamai.steamstatic.com/images";
/// Maximum update posts requested in a single `events` call.
pub const MAX_EVENTS_COUNT: u32 = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    SmallUpdate,
    Update,
    MajorUpdate,
    News,
    InGameEvent,
    Other,
}

impl EventKind {
    fn from_id(id: u32) -> Self {
        match id {
            12 => Self::SmallUpdate,
            13 => Self::Update,
            14 => Self::MajorUpdate,
            28 => Self::News,
            9 | 10 | 11 | 15 | 20 | 21 | 22 | 23 | 24 | 25 | 26 | 27 | 30 | 31 | 32 | 33 | 35 => Self::InGameEvent,
            _ => Self::Other,
        }
    }

    /// English label (translate with i18n).
    pub fn label(self) -> &'static str {
        match self {
            Self::SmallUpdate => "Small update",
            Self::Update => "Regular update",
            Self::MajorUpdate => "Major update",
            Self::News => "News",
            Self::InGameEvent => "In-game event",
            Self::Other => "Announcement",
        }
    }

    pub fn is_update(self) -> bool {
        matches!(self, Self::SmallUpdate | Self::Update | Self::MajorUpdate)
    }
}

#[derive(Debug, Clone)]
pub struct GameEvent {
    pub gid: String,
    pub title: String,
    pub kind: EventKind,
    /// Unix seconds.
    pub time: u64,
    /// Wide card image.
    pub capsule: Option<String>,
    /// Header image shown above the post.
    pub header: Option<String>,
    pub body: Vec<Block>,
    pub summary: String,
    pub votes_up: u32,
    pub comments: u32,
}

/// Feed metadata separate from GameEvent, preserving existing card constructors.
#[derive(Debug, Clone, Default)]
pub struct EventRead {
    pub events: Vec<GameEvent>,
    /// Hard visibility ends of currently visible rows (Unix seconds).
    pub visibility_ends: Vec<(String, u64)>,
    /// Next explicit visibility start or end after decoding.
    pub next_boundary: Option<u64>,
    /// False on an old disk fallback; never revalidates a GID.
    pub verified: bool,
}

#[derive(Debug, Clone, Default)]
pub struct WorkshopItem {
    pub id: u64,
    pub title: String,
    pub preview: Option<String>,
    pub size: u64,
    pub time_updated: u64,
    pub subscriptions: u64,
}

// ELanguage index in localized image arrays and ordered language list for the URL cache key.
fn event_locale(language: &str) -> (usize, &'static str) {
    match language {
        "french" => (2, "2_0"),
        "spanish" => (5, "5_0"),
        "schinese" => (6, "6_0"),
        "russian" => (8, "8_0"),
        _ => (0, "0"),
    }
}

fn event_image(list: &[Option<String>], language: usize) -> Option<&str> {
    let at = |index: usize| list.get(index)?.as_deref().filter(|s| !s.trim().is_empty());
    at(language).or_else(|| at(0)).or_else(|| list.iter().flatten().map(String::as_str).find(|s| !s.trim().is_empty()))
}

#[test]
fn news_locale_prefers_interface_then_english_and_handles_sparse_images() {
    for (language, index, query) in [
        ("english", 0, "0"), ("french", 2, "2_0"), ("spanish", 5, "5_0"),
        ("schinese", 6, "6_0"), ("russian", 8, "8_0"), ("unknown", 0, "0"),
    ] {
        assert_eq!(event_locale(language), (index, query));
    }
    let mut list = vec![None; 7];
    list[0] = Some("en".into());
    list[2] = Some("fr".into());
    list[6] = Some("zh".into());
    assert_eq!(event_image(&list, 6), Some("zh"));
    assert_eq!(event_image(&list, 8), Some("en"));
    list[6] = Some(" ".into());
    assert_eq!(event_image(&list, 6), Some("en"));
    list[0] = None;
    assert_eq!(event_image(&list, 6), Some("fr"));
    assert_eq!(event_image(&[], 6), None);
}

#[test]
fn adjacent_partner_events_request_keeps_the_ordered_locale_list() {
    let mut urls = std::collections::HashSet::new();
    for (language, expected_index, expected_lang_list) in [
        ("schinese", 6, "6_0"), ("english", 0, "0"), ("russian", 8, "8_0"),
        ("french", 2, "2_0"), ("spanish", 5, "5_0"),
    ] {
        let api = crate::test_locale_client(language);
        let (index, builder) = api.events_request(440, 12).unwrap();
        let req = builder.build().unwrap();
        let q = crate::test_request_query(&req);
        assert_eq!(index, expected_index);
        assert_eq!(req.url().host_str(), Some("store.steampowered.com"));
        assert_eq!(req.url().path(), "/events/ajaxgetadjacentpartnerevents/");
        assert_eq!(q.len(), 4);
        assert_eq!(q["appid"], "440");
        assert_eq!(q["count_before"], "0");
        assert_eq!(q["count_after"], "12");
        assert_eq!(q["lang_list"], expected_lang_list);
        assert!(urls.insert(req.url().to_string()));
    }
}

impl StoreClient {
    fn events_request(&self, app: AppId, count: u32) -> Result<(usize, reqwest::RequestBuilder)> {
        let (index, lang) = event_locale(&self.language);
        let req = self.http()?
            .get("https://store.steampowered.com/events/ajaxgetadjacentpartnerevents/")
            .query(&[
                ("appid", app.to_string()),
                ("count_before", "0".into()),
                ("count_after", count.to_string()),
                ("lang_list", lang.into()),
            ]);
        Ok((index, req))
    }

    /// Recent update posts for a game, newest first.
    pub async fn events(&self, app: AppId, count: u32) -> Result<Vec<GameEvent>> {
        let count = count.min(MAX_EVENTS_COUNT);
        if app == 0 || count == 0 {
            return Ok(Vec::new());
        }
        // The legacy Vec cannot distinguish a stale fallback from an
        // authoritative result. It must not expose old cached bodies after
        // a failed revalidation; use the same permission parser as snapshots.
        let (index, req) = self.events_request(app, count)?;
        let (events, verified) = self.cached_json_checked_observed(req, None,
            "events-legacy-v3", |resp| parse_events(resp, index)).await?;
        if !verified { return Err(event_payload_error("news cache is not revalidated")); }
        Ok(events)
    }

    /// A scoped revalidated feed. The caller owns its bounded freshness;
    /// a cache hit cannot keep renewing it.
    pub async fn events_snapshot(&self, owner: u64, app: AppId, count: u32) -> Result<EventRead> {
        let count = count.min(MAX_EVENTS_COUNT);
        if app == 0 || count == 0 {
            return Ok(EventRead { verified: true, ..Default::default() });
        }
        let (index, req) = self.events_request(app, count)?;
        let namespace = format!("events-v4|{owner}|{}", self.language);
        let (mut read, verified) = self.cached_json_checked_observed(req, None, &namespace,
            |resp| parse_event_read(resp, index, event_unix_now(), true)).await?;
        read.verified = verified;
        Ok(read)
    }

    /// Titles, previews and sizes for workshop items.
    pub async fn workshop_details(&self, ids: &[u64]) -> Result<Vec<WorkshopItem>> {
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
        // The legacy GetPublishedFileDetails API accepts itemcount/publishedfileids;
        // the returned Workshop title is as authored, not a locale-selectable Store field.
        let mut form: Vec<(String, String)> = vec![("itemcount".into(), unique.len().to_string())];
        for (i, id) in unique.iter().enumerate() {
            form.push((format!("publishedfileids[{i}]"), id.to_string()));
        }
        let resp: RawFileEnvelope = self
            .http()?
            .post("https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/")
            .form(&form)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        Ok(resp
            .response
            .publishedfiledetails
            .into_iter()
            .filter(|f| f.result == 1)
            .map(|f| WorkshopItem {
                id: f.publishedfileid.parse().unwrap_or(0),
                title: f.title,
                preview: f.preview_url.and_then(|p| crate::html::valid_http_url(&p)),
                size: f.file_size.parse().unwrap_or(0),
                time_updated: f.time_updated,
                subscriptions: f.subscriptions,
            })
            .collect())
    }
}

fn event_payload_error(reason: &'static str) -> crate::Error {
    crate::Error::Json(<serde_json::Error as serde::de::Error>::custom(reason))
}

fn event_unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs()).unwrap_or(0)
}

// Proto bool/uint32; legacy JSON also sends number/string flags. Missing
// optional public fields are compatible; explicit invalid flags are not.
fn event_flag(raw: &serde_json::Value, key: &str, default: bool) -> Option<bool> {
    let Some(value) = raw.get(key) else { return Some(default) };
    if let Some(flag) = value.as_bool() { return Some(flag); }
    match value.as_u64().or_else(|| value.as_str().and_then(|s| s.trim().parse().ok())) {
        Some(0) => Some(false),
        Some(1) => Some(true),
        _ => match value.as_str().map(str::trim) {
            Some("true") => Some(true),
            Some("false") => Some(false),
            _ => None,
        },
    }
}

fn event_boundary(raw: &serde_json::Value, key: &str) -> Option<u64> {
    let Some(value) = raw.get(key) else { return Some(0) };
    let n = value.as_u64().or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))?;
    u32::try_from(n).ok().map(u64::from)
}

// Both the enclosing event and the announcement have their own visibility.
// A missing optional announcement (including legacy null) is compatible;
// an explicit hidden/banned flag vetoes the entire card, not just its body.
// The announcement's own gid is a different identity from its event_gid.
fn numeric_gid(value: &serde_json::Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.trim().parse().ok()).filter(|n| *n != 0)
}

fn announcement_allowed(raw: &serde_json::Value, gid: u64) -> Option<bool> {
    let Some(body) = raw.get("announcement_body").filter(|value| !value.is_null()) else {
        return Some(true);
    };
    if !body.is_object() { return None; }
    let hidden = event_flag(body, "hidden", false);
    let banned = event_flag(body, "banned", false);
    // A definitive veto remains a withdrawal even if other fields are missing.
    if hidden == Some(true) || banned == Some(true) { return Some(false); }
    hidden?;
    banned?;
    if let Some(link) = body.get("event_gid").filter(|value| !value.is_null()) {
        if numeric_gid(link) != Some(gid) { return None; }
    }
    Some(true)
}

fn parse_events(resp: &serde_json::Value, language: usize) -> Result<Vec<GameEvent>> {
    parse_event_read(resp, language, event_unix_now(), false).map(|read| read.events)
}

fn parse_event_read(resp: &serde_json::Value, language: usize, now: u64, strict: bool) -> Result<EventRead> {
    let events = resp.get("events").and_then(|e| e.as_array())
        .ok_or_else(|| event_payload_error("invalid or missing events array"))?;
    let mut read = EventRead::default();
    let mut invalid = 0usize;
    // Do not make duplicate identities order-dependent, including on the
    // legacy partial decoder: a visible sibling must not bypass a withdrawal.
    let mut gids = std::collections::HashMap::new();
    for raw in events {
        if let Some(gid) = raw.get("gid").and_then(numeric_gid) {
            *gids.entry(gid).or_insert(0usize) += 1;
        }
    }
    for raw in events {
        let Some(gid) = raw.get("gid").and_then(numeric_gid) else { invalid += 1; continue };
        if gids.get(&gid) != Some(&1) { invalid += 1; continue; }
        let published = event_flag(raw, "published", true);
        let hidden = event_flag(raw, "hidden", false);
        let banned = event_flag(raw, "banned", false);
        // A known withdrawal does not require decodable body/images or dates.
        if published == Some(false) || hidden == Some(true) || banned == Some(true) {
            continue;
        }
        let announcement = announcement_allowed(raw, gid);
        if announcement == Some(false) { continue; }
        let (Some(true), Some(false), Some(false), Some(true), Some(start), Some(end)) = (
            published, hidden, banned, announcement,
            event_boundary(raw, "rtime32_visibility_start"),
            event_boundary(raw, "rtime32_visibility_end"),
        ) else { invalid += 1; continue };
        if end != 0 && start >= end { invalid += 1; continue; }
        if end != 0 && end <= now { continue; }
        if start > now {
            read.next_boundary = Some(read.next_boundary.map_or(start, |v| v.min(start)));
            continue;
        }
        // No content deserialization, localization or artwork until both
        // visibility scopes and the linked event identity have been checked.
        let Ok(mut event) = serde_json::from_value::<RawEvent>(raw.clone()) else {
            invalid += 1;
            continue;
        };
        event.gid = gid.to_string();
        let content = !event.event_name.trim().is_empty()
            || !event.announcement_body.headline.trim().is_empty()
            || !event.announcement_body.body.trim().is_empty();
        if !content { invalid += 1; continue; }
        if end > now {
            read.next_boundary = Some(read.next_boundary.map_or(end, |v| v.min(end)));
            read.visibility_ends.push((event.gid.clone(), end));
        }
        read.events.push(GameEvent::localized(event, language));
    }
    // A live replacement must be complete: malformed siblings cannot erase
    // a GID or renew a last trusted snapshot. Legacy callers keep partials.
    if invalid > 0 && (strict || read.events.is_empty()) {
        return Err(event_payload_error("incomplete or malformed events response"));
    }
    Ok(read)
}


impl GameEvent {
    fn localized(e: RawEvent, language: usize) -> Self {
        let clan = if e.announcement_body.clanid != 0 { e.announcement_body.clanid } else { e.clanid };
        let json: RawEventJson = serde_json::from_str(&e.jsondata).unwrap_or_default();
        let image = |list: &[Option<String>]| {
            if clan == 0 {
                return None;
            }
            let file = event_image(list, language)?.trim().trim_start_matches('/');
            (!file.is_empty()).then(|| format!("{CLAN_IMAGES}/{clan}/{file}"))
        };
        let body = parse_bbcode(&e.announcement_body.body);
        let join_runs = |runs: &[(String, bool)]| runs.iter().map(|r| r.0.as_str()).collect::<Vec<_>>().join(" ");
        let join_linked = |runs: &[crate::html::ArticleRun]| runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>().join(" ");
        // Prefer authored text in the reader's language, including a local
        // subtitle ahead of a fallback-language summary. Ignore blank slots.
        let summary_at = |i: usize| [&json.localized_summary, &json.localized_subtitle]
            .into_iter().find_map(|values| values.get(i)?.as_deref().map(str::trim).filter(|text| !text.is_empty()));
        let summary = summary_at(language).or_else(|| summary_at(0))
            .or_else(|| event_image(&json.localized_summary, language))
            .or_else(|| event_image(&json.localized_subtitle, language))
            .map(|text| text.trim().to_owned())
            .or_else(|| body.iter().find_map(|b| match b {
                Block::Paragraph(runs) => Some(join_runs(runs)),
                Block::Linked { kind: crate::html::ArticleTextKind::Paragraph, runs } => Some(join_linked(runs)),
                _ => None,
            }))
            .or_else(|| body.iter().find_map(|b| match b {
                Block::Bullet(runs) => Some(join_runs(runs)),
                Block::Heading(h) => Some(h.clone()),
                Block::Linked { runs, .. } => Some(join_linked(runs)),
                _ => None,
            }))
            .unwrap_or_default();
        let headline = e.announcement_body.headline.trim();
        GameEvent {
            gid: e.gid,
            title: if headline.is_empty() { e.event_name.trim().to_string() } else { headline.to_string() },
            kind: EventKind::from_id(e.event_type),
            time: e.rtime32_start_time,
            capsule: image(&json.localized_capsule_image),
            header: image(&json.localized_title_image),
            body,
            summary,
            votes_up: e.votes_up.min(u32::MAX as u64) as u32,
            comments: e.comment_count.min(u32::MAX as u64) as u32,
        }
    }
}

/// Steam BBCode → layout blocks. Handles the tags Steam posts use.
pub fn parse_bbcode(src: &str) -> Vec<Block> {
    use crate::html::{ArticleLink, ArticleRun, ArticleTextKind, flush_article_runs, push_article_run};
    let mut blocks = Vec::new();
    let mut runs: Vec<ArticleRun> = Vec::new();
    let mut link: Option<ArticleLink> = None;
    let mut url_depth = 0usize;
    let mut bold = 0i32;
    let mut heading = false;
    let mut in_item = false;
    let mut buf = String::new();

    fn push(runs: &mut Vec<ArticleRun>, buf: &mut String, bold: bool, link: Option<&ArticleLink>) {
        let t = crate::html::text(buf);
        buf.clear();
        push_article_run(runs, t, bold, link);
    }
    fn flush(blocks: &mut Vec<Block>, runs: &mut Vec<ArticleRun>, item: bool) {
        flush_article_runs(blocks, runs, if item { ArticleTextKind::Bullet } else { ArticleTextKind::Paragraph });
    }

    // The address must be a literal opening-tag attribute followed by a
    // definite close in the same inline scope, with no nested URL or block.
    fn explicit_pair(tag: &str, rest: &str) -> Option<ArticleLink> {
        let raw = tag.get(3..)?.strip_prefix('=')?;
        let raw = if let Some(quoted) = raw.strip_prefix('"') {
            quoted.strip_suffix('"')?
        } else if let Some(quoted) = raw.strip_prefix('\'') {
            quoted.strip_suffix('\'')?
        } else { raw };
        if raw.contains(['"', '\'', '[', ']']) { return None; }
        let lower = rest.to_ascii_lowercase();
        let close = lower.find("[/url]")?;
        let contents = &lower[..close];
        if ["[url", "[p", "[/p", "[list", "[/list", "[olist", "[/olist",
            "[h1", "[h2", "[h3", "[/h1", "[/h2", "[/h3", "[*", "[img", "[previewyoutube",
            "[quote", "[/quote", "[table", "[/table", "[tr", "[/tr", "[hr"]
            .iter().any(|tag| contents.contains(*tag))
        { return None; }
        ArticleLink::from_explicit(raw)
    }

    let mut rest = src;
    while let Some(start) = rest.find('[') {
        buf.push_str(&rest[..start]);
        let Some(end) = rest[start..].find(']') else {
            buf.push_str(&rest[start..]);
            rest = "";
            break;
        };
        let tag = &rest[start + 1..start + end];
        let after = &rest[start + end + 1..];
        let lower = tag.to_ascii_lowercase();
        let closing = lower.starts_with('/');
        let name: String = lower.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '*').collect();
        rest = after;
        match name.as_str() {
            "b" | "u" => {
                push(&mut runs, &mut buf, bold > 0, link.as_ref());
                bold = (bold + if closing { -1 } else { 1 }).max(0);
            }
            "h1" | "h2" | "h3" => {
                if closing {
                    push(&mut runs, &mut buf, bold > 0, link.as_ref());
                    flush_article_runs(&mut blocks, &mut runs, ArticleTextKind::Heading);
                    heading = false;
                } else {
                    push(&mut runs, &mut buf, bold > 0, link.as_ref());
                    flush(&mut blocks, &mut runs, in_item);
                    heading = true;
                }
                link = None;
                url_depth = 0;
            }
            "p" | "list" | "olist" | "hr" | "quote" | "table" | "tr" if !heading => {
                push(&mut runs, &mut buf, bold > 0, link.as_ref());
                flush(&mut blocks, &mut runs, in_item);
                link = None;
                url_depth = 0;
                if name == "list" || name == "olist" {
                    in_item = false;
                }
            }
            "*" => {
                push(&mut runs, &mut buf, bold > 0, link.as_ref());
                flush(&mut blocks, &mut runs, in_item);
                link = None;
                url_depth = 0;
                in_item = true;
            }
            "img" if !closing => {
                push(&mut runs, &mut buf, bold > 0, link.as_ref());
                flush(&mut blocks, &mut runs, in_item);
                link = None;
                url_depth = 0;
                // [img src="..."][/img] or [img]url[/img]
                let url = attr(tag, "src").or_else(|| {
                    let close = rest.to_ascii_lowercase().find("[/img]")?;
                    let u = rest[..close].trim().to_string();
                    rest = &rest[close + 6..];
                    Some(u)
                });
                if let Some(u) = url.and_then(|u| crate::html::valid_http_url(&u
                    .replace("{STEAM_CLAN_LOC_IMAGE}", CLAN_IMAGES)
                    .replace("{STEAM_CLAN_IMAGE}", CLAN_IMAGES))) {
                    blocks.push(Block::Image(u));
                }
            }
            "previewyoutube" if !closing => {
                push(&mut runs, &mut buf, bold > 0, link.as_ref());
                flush(&mut blocks, &mut runs, in_item);
                link = None;
                url_depth = 0;
                if let Some(v) = tag.split('=').nth(1) {
                    let id = v.trim_matches('"').split(';').next().unwrap_or_default();
                    if let Some(id) = crate::html::valid_youtube_id(id) {
                        blocks.push(Block::Video(id.to_string()));
                    }
                }
            }
            "url" if !closing => {
                if url_depth == 0 && let Some(target) = explicit_pair(tag, rest) {
                    push(&mut runs, &mut buf, bold > 0, None);
                    link = Some(target);
                }
                url_depth = url_depth.saturating_add(1);
            }
            "url" if closing && tag.eq_ignore_ascii_case("/url") => {
                if link.is_some() {
                    push(&mut runs, &mut buf, bold > 0, link.as_ref());
                    link = None;
                }
                url_depth = url_depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    buf.push_str(rest);
    push(&mut runs, &mut buf, bold > 0, link.as_ref());
    if heading {
        flush_article_runs(&mut blocks, &mut runs, ArticleTextKind::Heading);
    } else {
        flush(&mut blocks, &mut runs, in_item);
    }
    blocks
}

fn attr(tag: &str, name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = name.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(&needle) {
        let start = offset + pos;
        let boundary_ok = start == 0 || lower.as_bytes()[start - 1].is_ascii_whitespace();
        let after = start + needle.len();
        if boundary_ok && let Some(rest) = tag[after..].strip_prefix('=') {
            if let Some(inner) = rest.strip_prefix('"') {
                return Some(inner[..inner.find('"')?].to_string());
            }
            if let Some(inner) = rest.strip_prefix('\'') {
                return Some(inner[..inner.find('\'')?].to_string());
            }
        }
        offset = after;
    }
    None
}

fn event_gid_string<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    let value = serde_json::Value::deserialize(d)?;
    Ok(numeric_gid(&value).map(|gid| gid.to_string()).unwrap_or_default())
}

fn int_or_str<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u64, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse().ok())).unwrap_or(0))
}

fn u32_or_str<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<u32, D::Error> {
    Ok(u32::try_from(int_or_str(d)?).unwrap_or(0))
}

fn null_default<'de, D: serde::Deserializer<'de>, T: Default + Deserialize<'de>>(d: D) -> std::result::Result<T, D::Error> {
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize)]
struct RawEvent {
    #[serde(default, deserialize_with = "event_gid_string")]
    gid: String,
    #[serde(default, deserialize_with = "null_default")]
    event_name: String,
    #[serde(default, deserialize_with = "u32_or_str")]
    event_type: u32,
    #[serde(default, deserialize_with = "int_or_str")]
    rtime32_start_time: u64,
    #[serde(default, deserialize_with = "null_default")]
    jsondata: String,
    #[serde(default, deserialize_with = "int_or_str")]
    clanid: u64,
    #[serde(default, deserialize_with = "int_or_str")]
    votes_up: u64,
    #[serde(default, deserialize_with = "int_or_str")]
    comment_count: u64,
    #[serde(default, deserialize_with = "null_default")]
    announcement_body: RawBody,
}

#[derive(Deserialize, Default)]
struct RawBody {
    /// Steam sends this as a number or a string.
    #[serde(default, deserialize_with = "int_or_str")]
    clanid: u64,
    #[serde(default, deserialize_with = "null_default")]
    headline: String,
    #[serde(default, deserialize_with = "null_default")]
    body: String,
}

#[derive(Deserialize, Default)]
struct RawEventJson {
    #[serde(default, deserialize_with = "null_default")]
    localized_capsule_image: Vec<Option<String>>,
    #[serde(default, deserialize_with = "null_default")]
    localized_title_image: Vec<Option<String>>,
    #[serde(default, deserialize_with = "null_default")]
    localized_summary: Vec<Option<String>>,
    #[serde(default, deserialize_with = "null_default")]
    localized_subtitle: Vec<Option<String>>,
}

#[derive(Deserialize)]
struct RawFileEnvelope {
    response: RawFiles,
}

#[derive(Deserialize)]
struct RawFiles {
    #[serde(default)]
    publishedfiledetails: Vec<RawFile>,
}

#[derive(Deserialize)]
struct RawFile {
    #[serde(default)]
    publishedfileid: String,
    #[serde(default)]
    result: i32,
    #[serde(default)]
    title: String,
    preview_url: Option<String>,
    #[serde(default, deserialize_with = "num_or_str")]
    file_size: String,
    #[serde(default)]
    time_updated: u64,
    #[serde(default)]
    subscriptions: u64,
}

fn num_or_str<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    let v = serde_json::Value::deserialize(d)?;
    Ok(match v {
        serde_json::Value::String(s) => s,
        other => other.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_steam_bbcode() {
        let b = parse_bbcode(r#"[h2]BLUEPRINTS[/h2][p]Workbenches are [b]free[/b] now.[/p][list][*]One[*]Two[/list][img src="{STEAM_CLAN_IMAGE}/1/a.png"][/img][previewyoutube="ZF09w_v7Shw;full"][/previewyoutube]"#);
        assert_eq!(b[0], Block::Heading("BLUEPRINTS".into()));
        assert_eq!(b[1], Block::Paragraph(vec![("Workbenches are".into(), false), ("free".into(), true), ("now.".into(), false)]));
        assert_eq!(b[2], Block::Bullet(vec![("One".into(), false)]));
        assert_eq!(b[3], Block::Bullet(vec![("Two".into(), false)]));
        assert_eq!(b[4], Block::Image("https://clan.akamai.steamstatic.com/images/1/a.png".into()));
        assert_eq!(b[5], Block::Video("ZF09w_v7Shw".into()));
    }

    #[test]
    fn rejects_non_http_bbcode_images_and_bad_youtube_ids() {
        let b = parse_bbcode(r#"[img]file://attacker/share/pwn.png[/img][img src="file:///etc/passwd"][/img][img]https://ok.example/a.png[/img][previewyoutube="bad&list=evil"][/previewyoutube]"#);
        assert_eq!(b, vec![Block::Image("https://ok.example/a.png".into())]);
    }

    #[test]
    fn w53_authored_summary_then_subtitle_then_body() {
        for (summary, subtitle, expected) in [
            (" summary ", "subtitle", "summary"), ("  ", " subtitle ", "subtitle"),
            ("", "", "first paragraph"),
        ] {
            let metadata = serde_json::json!({
                "localized_summary": [null, null, summary],
                "localized_subtitle": [null, null, subtitle],
            });
            let response = serde_json::json!({"events":[{"gid":"42","event_name":"News",
                "jsondata":metadata.to_string(),"announcement_body":{"body":"[p]first paragraph[/p]"}}]});
            assert_eq!(parse_events(&response, event_locale("french").0).unwrap()[0].summary, expected);
        }
    }

    #[test]
    fn partial_and_localized_events_keep_images_titles_and_summaries() {
        let payload = serde_json::json!({
            "events": [
                {
                    "gid": "101",
                    "event_name": " 春季更新 ",
                    "event_type": 14,
                    "rtime32_start_time": 1700000000u64,
                    "clanid": "99",
                    "jsondata": r#"{"localized_capsule_image":null,"localized_title_image":["en.png",null,null,null,null,null,"/zh.png"],"localized_summary":["EN",null,null,null,null,null," 简体摘要 "]}"#,
                    "announcement_body": { "clanid": 0, "headline": "   ", "body": "[list][*]修复崩溃[/list]" }
                },
                {
                    "gid": "102",
                    "event_name": "Live Event",
                    "event_type": 20,
                    "jsondata": r#"{"localized_capsule_image":["cap.png"]}"#,
                    "announcement_body": null
                },
                { "gid": "103", "hidden": 1, "event_name": "Hidden" }
            ]
        });
        let list = parse_events(&payload, event_locale("schinese").0).unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].title, "春季更新");
        assert_eq!(list[0].capsule, None);
        assert_eq!(list[0].header.as_deref(), Some("https://clan.akamai.steamstatic.com/images/99/zh.png"));
        assert_eq!(list[0].summary, "简体摘要");
        assert_eq!(list[1].title, "Live Event");
        assert_eq!(list[1].capsule, None);
    }

    #[test]
    fn w29_announcement_permissions_are_checked_before_card_or_body_decode() {
        use serde_json::json;
        let payload = json!({"events":[
            {"gid":"7","published":true,"event_name":"top public","announcement_body":
                {"hidden":true,"headline":"must not leak","body":"synthetic private"}},
            {"gid":"8","event_name":"hidden","hidden":"1","announcement_body":{"body":17}},
            {"gid":"9","event_name":"banned body","announcement_body":{"banned":1,"body":17}},
            {"gid":"10","event_name":"legacy banned","banned":true},
            {"gid":"11","event_name":"no optional announcement"},
            {"gid":"12","event_name":"compatible null","announcement_body":null},
            {"gid":"0013","event_name":"visible","announcement_body":
                {"gid":991,"event_gid":"13","hidden":false,"banned":"0","headline":"public"}},
            {"gid":14,"event_name":"numerical fixed64","announcement_body":{"event_gid":14}}
        ]});
        // All cache and live bytes go through the same checked decoder.
        let bytes = serde_json::to_vec(&payload).unwrap();
        let cached: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        for strict in [false,true] {
            let read = parse_event_read(&cached,0,100,strict).unwrap();
            assert_eq!(read.events.iter().map(|e| e.gid.as_str()).collect::<Vec<_>>(),
                ["11","12","13","14"]);
            assert_eq!(read.events[2].title,"public");
        }
        assert!(parse_events(&json!({"events":[payload["events"][0].clone()]}),0).unwrap().is_empty());
    }

    #[test]
    fn w41_explicit_article_targets_keep_styled_text_and_do_not_infer_addresses() {
        use crate::html::{ArticleTextKind, ArticleLink};
        let target = "https://example.invalid/guide?q=1&part=2";
        let long = "中文章节".repeat(90);
        let blocks = parse_bbcode(&format!("[p]前文 [URL='{target}'][b]{long}[/b] 尾部[/URL] 后文[/p]"));
        let [Block::Linked { kind, runs }] = blocks.as_slice() else { panic!("expected linked paragraph") };
        assert_eq!(*kind, ArticleTextKind::Paragraph);
        assert_eq!(runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>(),
            ["前文", long.as_str(), "尾部", "后文"]);
        assert_eq!(runs.iter().map(|r| r.bold).collect::<Vec<_>>(), [false, true, false, false]);
        assert!(runs[0].link.is_none() && runs[3].link.is_none());
        assert_eq!(runs[1].link.as_ref().map(ArticleLink::as_str), Some(target));
        assert_eq!(runs[2].link.as_ref().map(ArticleLink::as_str), Some(target));

        for source in [
            "[url]https://example.invalid/not-an-explicit-target[/url]",
            "[url=file:///fixture]caption[/url]",
            "[url=https://user@example.invalid]caption[/url]",
            "[url=https://example.invalid]unclosed",
            "[url=https://example.invalid]outer[url=https://other.invalid]inner[/url][/url]",
            "[url={STEAM_CLAN_IMAGE}/1/a.png]caption[/url]",
            "[url=https://example.invalid][p]cross-block[/p][/url]",
        ] {
            let blocks = parse_bbcode(source);
            assert!(!blocks.iter().any(|b| matches!(b, Block::Linked { .. })), "{source}");
            assert!(!blocks.is_empty(), "{source}");
        }
        let h = parse_bbcode("[h2][url=\"https://example.invalid/h\"][b]标题[/b][/url][/h2][list][*][url=https://example.invalid/b]项目[/url][/list]");
        assert!(matches!(&h[0], Block::Linked { kind: ArticleTextKind::Heading, runs } if runs[0].text == "标题"));
        assert!(matches!(&h[1], Block::Linked { kind: ArticleTextKind::Bullet, runs } if runs[0].text == "项目"));
    }

    #[test]
    fn w29_mismatched_link_and_ambiguous_duplicate_cannot_publish_in_any_order() {
        use serde_json::json;
        let visible = json!({"gid":"7","event_name":"safe event"});
        let withdrawn = json!({"gid":"0007","announcement_body":{"event_gid":7,"hidden":true}});
        let sibling = json!({"gid":"8","event_name":"independent"});
        for rows in [vec![visible.clone(),withdrawn.clone(),sibling.clone()],
                     vec![withdrawn.clone(),sibling.clone(),visible.clone()]] {
            let response = json!({"events":rows});
            assert!(parse_event_read(&response,0,100,true).is_err());
            let old = parse_events(&response,0).unwrap();
            assert_eq!(old.iter().map(|e| e.gid.as_str()).collect::<Vec<_>>(), ["8"]);
        }
        for bad in [
            json!({"gid":"7","event_name":"wrong link","announcement_body":{"event_gid":8,"headline":"other post"}}),
            json!({"gid":"7","event_name":"invalid link","announcement_body":{"event_gid":"oops"}}),
            json!({"gid":"7","event_name":"invalid flag","announcement_body":{"hidden":"oops"}}),
            json!({"gid":"7","event_name":"invalid flag","announcement_body":{"banned":3}}),
        ] {
            let response = json!({"events":[bad,sibling.clone()]});
            assert!(parse_event_read(&response,0,100,true).is_err());
            let old = parse_events(&response,0).unwrap();
            assert_eq!(old.iter().map(|e| e.gid.as_str()).collect::<Vec<_>>(), ["8"]);
        }
    }

    #[test]
    fn w27_event_visibility_uses_publication_window_not_event_time() {
        use serde_json::json;
        let payload = json!({"events":[
            {"gid":"1","event_name":"future activity already public","published":true,"hidden":false,
                "rtime32_start_time":90000,"rtime32_visibility_start":"80","rtime32_visibility_end":130},
            {"gid":"2","event_name":"scheduled publication","published":"1","rtime32_visibility_start":110},
            {"gid":"3","published":false},
            {"gid":"4","hidden":true},
            {"gid":"5","event_name":"already expired","rtime32_visibility_end":100},
            {"gid":"6","event_name":"still public after activity end","rtime32_start_time":1,"rtime32_end_time":5}
        ]});
        let read = parse_event_read(&payload, 0, 100, true).unwrap();
        assert_eq!(read.events.iter().map(|e| e.gid.as_str()).collect::<Vec<_>>(), vec!["1","6"]);
        assert_eq!(read.events[0].time, 90000);
        assert_eq!(read.next_boundary, Some(110));
        assert_eq!(read.visibility_ends, vec![("1".into(), 130)]);
        let at_start = parse_event_read(&payload, 0, 110, true).unwrap();
        assert_eq!(at_start.events.iter().map(|e| e.gid.as_str()).collect::<Vec<_>>(), vec!["1","2","6"]);
        assert_eq!(at_start.next_boundary, Some(130));
        let at_end = parse_event_read(&payload, 0, 130, true).unwrap();
        assert_eq!(at_end.events.iter().map(|e| e.gid.as_str()).collect::<Vec<_>>(), vec!["2","6"]);
    }

    #[test]
    fn w27_event_strict_snapshot_does_not_certify_invalid_siblings_or_flags() {
        use serde_json::json;
        for bad in [
            json!({"gid":"8","published":"unknown"}),
            json!({"gid":"8","hidden":2}),
            json!({"gid":"8","event_name":"bad","rtime32_visibility_start":"oops"}),
            json!({"gid":"8","event_name":"bad","rtime32_visibility_start":120,"rtime32_visibility_end":110}),
            json!({"gid":"0007","hidden":true}),
        ] {
            let payload = json!({"events":[{"gid":"7","event_name":"valid"},bad]});
            assert!(parse_event_read(&payload, 0, 100, true).is_err());
        }
        assert!(parse_event_read(&json!({"events":[{"gid":"7","published":false}]}), 0, 100, true)
            .unwrap().events.is_empty());
        assert!(parse_event_read(&json!({"events":[]}), 0, 100, true).unwrap().events.is_empty());
    }

    #[test]
    fn w10_events_payload_distinguishes_empty_hidden_malformed_and_partial() {
        use serde_json::json;
        for bad in [json!({}), json!({"events":null}), json!({"events":{}}),
            json!({"events":[{}, "bad", {"gid":"0","event_name":"x"}]}),
            json!({"events":[{"gid":"3","hidden":1}, {}]})] {
            assert!(parse_events(&bad, 0).is_err());
        }
        assert!(parse_events(&json!({"events":[]}), 0).unwrap().is_empty());
        assert!(parse_events(&json!({"events":[{"gid":"3","hidden":1}]}), 0).unwrap().is_empty());
        let valid = parse_events(&json!({"events":[{}, {"gid":"4","hidden":"oops","event_name":"Hidden?"},
            {"gid":"5","event_name":"Real update","rtime32_start_time":"1700000000"}]}), 0).unwrap();
        assert_eq!(valid.len(), 1);
        assert_eq!(valid[0].gid, "5");
    }

    #[test]
    fn w11_news_payload_empty_is_not_missing_or_all_corrupt_and_partial_survives() {
        use serde_json::json;
        // Same W10 malformed/hidden/partial contract applies, now with
        // numeric nonzero raw GID validation rather than merely nonempty.
        for gid in ["bad", "000", "-2", "18446744073709551616"] {
            let malformed = json!({"events":[{"gid":gid,"event_name":"Not authoritative"}]});
            assert!(parse_events(&malformed, 0).is_err(), "invalid gid {gid}");
        }
        assert!(parse_events(&json!({"events":[]}), 0).unwrap().is_empty());
        let visible = parse_events(&json!({"events":[
            {"gid":"not-numeric","event_name":"Malformed"},
            {"gid":"5","event_name":"Real update","rtime32_start_time":"1700000000"},
            {"gid":"3","hidden":1}
        ]}), 0).unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].gid, "5");
    }

    #[test]
    fn bbcode_handles_unclosed_headings_case_insensitive_src_and_string_event_fields() {
        let blocks = parse_bbcode(r#"[IMG DATA-SRC="https://bad.example/x.png" SRC='https://ok.example/a.png'][/IMG][h2]Unclosed Title"#);
        assert_eq!(
            blocks,
            vec![
                Block::Image("https://ok.example/a.png".into()),
                Block::Heading("Unclosed Title".into()),
            ]
        );

        let payload = serde_json::json!({
            "events": [
                {
                    "gid": "201",
                    "event_name": "String Fields",
                    "event_type": "14",
                    "rtime32_start_time": "1700000000"
                },
                "not-an-object"
            ]
        });
        let list = parse_events(&payload, 0).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].kind, EventKind::MajorUpdate);
        assert_eq!(list[0].time, 1_700_000_000);
    }
}
