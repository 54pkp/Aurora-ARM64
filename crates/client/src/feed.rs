//! Social feeds for the Community home: your friends' activity (Steam's
//! activity feed, which the official client no longer links to but still
//! serves at `/my/ajaxgetusernews/`) and Steam's community-wide feed of
//! popular and recent posts (`/apps/allcontenthome`), plus posting a status.
//!
//! Ported from upstream SteamInRust (PR #101 & PR #107 by madonchik123).

use crate::market::Web;
pub use parse::{parse_activity, parse_explore};

mod comment_thread;
pub use comment_thread::{
    FriendStatusThread, FriendThreadComment, FriendThreadCursor, FriendThreadPage,
    FriendThreadReadError, FriendThreadReceipt, FriendThreadView, StatusThreadSource,
    read_friend_status_thread, FriendThreadActionEffect, FriendThreadActionError, FriendThreadIntent,
    FriendThreadRating,
};
pub(crate) use comment_thread::{ActionPhase, ActionResult, PreparedAction, perform_friend_thread_action};
mod parse;
use model::SteamId;

const COMMUNITY: &str = "https://steamcommunity.com";

/// A page of posts.
#[derive(Debug, Clone, Default)]
pub struct Feed {
    pub posts: Vec<Post>,
    /// Start time of the next (older) page; 0 = no more.
    pub next: u64,
}

/// What a post is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PostKind {
    #[default]
    Other,
    Screenshot,
    Artwork,
    Video,
    Broadcast,
    Workshop,
    Guide,
    Review,
    Achievement,
    /// Bought or got a game.
    Purchase,
    /// Became friends, joined a group, a status post…
    Status,
    /// A game's announcement (from games you follow, or on its hub).
    Announcement,
    /// A topic in a game's discussions.
    Discussion,
}

#[derive(Debug, Clone, Default)]
pub struct Post {
    pub kind: PostKind,
    pub author: SteamId,
    pub author_name: String,
    pub avatar: Option<String>,
    pub app_id: model::AppId,
    pub game: String,
    /// What they did, for your friends' activity ("posted a screenshot of
    /// …", or a whole line like "X and Y are now friends.").
    pub action: String,
    /// The post's own title or caption (a screenshot's caption, a guide's
    /// or an announcement's title).
    pub title: String,
    /// Caption, review text or description.
    pub text: String,
    /// Pictures (a screenshot, artwork, achievement icons…).
    pub images: Vec<String>,
    /// Steam link to the post.
    pub url: String,
    /// When, as Steam wrote it ("12 Sep", "Posted: November 12").
    pub when: String,
    /// When, as a Unix time, if known (shared files).
    pub time: u64,
    /// Recommended (true) or not (false), for reviews.
    pub recommended: Option<bool>,
    /// Hours on record, for reviews.
    pub hours: String,
    /// Legacy positive-vote count; default zero alone is not a count receipt.
    pub votes_up: u32,
    /// True when this source reported an exact count, including zero.
    pub votes_up_reported: bool,
    pub funny: u32,
    /// Legacy count. Zero also represents unavailable or unparseable data.
    pub comments: u32,
    /// True when the source explicitly reported an exact count (including zero).
    pub comments_reported: bool,
    /// Original activity status control; a candidate locator, never a grant.
    pub status_thread_source: Option<StatusThreadSource>,
    pub views: u32,
    pub live: bool,
    /// The Workshop / screenshot id, when it's a shared file.
    pub file_id: u64,
    /// How many more there are than listed (achievements: Steam lists a
    /// few icons, then "+18").
    pub more: u32,
}

/// Identity of an observed feed record, not its mutable title, text or counters.
/// Activity keys include observed event context; community cards identify the
/// actual linked resource. Unknown/ambiguous identities deliberately have no key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RecordIdentity {
    resource: String,
    app: model::AppId,
    actor: SteamId,
    when: String,
    action: String,
}

fn decimal_id(value: &str) -> Option<u64> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) { return None; }
    value.parse::<u64>().ok()
}

fn positive_id(value: &str) -> Option<u64> {
    decimal_id(value).filter(|id| *id != 0)
}

impl Post {
    // Only resource-shaped links emitted by the parsed source. Generic app
    // links and arbitrary images are not record identities.
    fn record_resource(&self) -> Option<(String, model::AppId)> {
        let url = reqwest::Url::parse(&self.url).ok()?;
        if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some()
            || url.port().is_some() {
            return None;
        }
        let parts: Vec<_> = url.path().trim_end_matches('/').split('/').skip(1).collect();
        // Numeric URL IDs identify resources, not their textual spelling.
        // Resolve an explicit AppID even when a page omitted its metadata.
        // A contradictory or overflowing AppID cannot witness an identity.
        let linked_app = |part: &str| positive_id(part)
            .and_then(|id| model::AppId::try_from(id).ok())
            .filter(|&id| self.app_id == 0 || id == self.app_id);
        let community = url.host_str() == Some("steamcommunity.com");
        let store = url.host_str() == Some("store.steampowered.com");
        let resource = match (self.kind, parts.as_slice()) {
            (PostKind::Status, ["profiles", owner, "status", id]) if community => {
                let owner = positive_id(owner).filter(|&n| self.author == 0 || self.author == n)?;
                (format!("status/profile/{owner}/{}", positive_id(id)?), self.app_id)
            }
            (PostKind::Status, ["id", owner, "status", id]) if community && !owner.is_empty() =>
                (format!("status/id/{owner}/{}", positive_id(id)?), self.app_id),
            (PostKind::Review, ["profiles", owner, "recommended", app]) if community => {
                let owner = positive_id(owner).filter(|&n| self.author == 0 || self.author == n)?;
                let app = linked_app(app)?;
                (format!("review/profile/{owner}/{app}"), app)
            }
            (PostKind::Review, ["id", owner, "recommended", app]) if community && !owner.is_empty() => {
                let app = linked_app(app)?;
                (format!("review/id/{owner}/{app}"), app)
            }
            (PostKind::Announcement, ["news", "app", app, "view", id]) if store => {
                let app = linked_app(app)?;
                (format!("news/{app}/{}", positive_id(id)?), app)
            }
            (PostKind::Announcement, ["ogg", app, "announcements", "detail", id]) if community => {
                let app = linked_app(app)?;
                (format!("announcement/ogg/{app}/{}", positive_id(id)?), app)
            }
            (PostKind::Announcement, ["games", group, "announcements", "detail", id])
                if community && !group.is_empty() =>
                (format!("announcement/games/{group}/{}", positive_id(id)?), self.app_id),
            (PostKind::Discussion, ["app", app, "discussions", forum, id]) if community => {
                let app = linked_app(app)?;
                (format!("discussion/{app}/{}/{}", decimal_id(forum)?, positive_id(id)?), app)
            }
            (PostKind::Screenshot | PostKind::Artwork | PostKind::Video | PostKind::Workshop | PostKind::Guide,
                ["sharedfiles", "filedetails"]) if community => {
                let mut ids = url.query_pairs().filter(|(key, _)| key == "id");
                let (_, value) = ids.next()?;
                let id = positive_id(&value)?;
                if ids.next().is_some() || (self.file_id != 0 && self.file_id != id) {
                    return None;
                }
                (format!("sharedfile/{id}"), 0)
            }
            _ => return None,
        };
        Some(resource)
    }

    /// Stable dedup witness for a page or older pages from the same authorized
    /// activity scope. The date is source text, never interpreted as a guessed
    /// Unix timestamp. A resource alone is not proof of the same friend event.
    pub fn activity_record_identity(&self) -> Option<RecordIdentity> {
        // A shared file/review/discussion identifies the linked resource,
        // not necessarily the friend event. The source has no separate event
        // ID for those; two same-day actions can be genuine distinct records.
        if !matches!(self.kind, PostKind::Status | PostKind::Announcement) {
            return None;
        }
        let (resource, app) = self.record_resource()?;
        Some(RecordIdentity {
            resource, app,
            actor: self.author, when: self.when.clone(), action: self.action.clone(),
        })
    }

    /// Stable resource witness for community cards. No title or image-only
    /// fallback, and no claim that unrelated feed scopes represent one visit.
    pub fn community_record_identity(&self) -> Option<RecordIdentity> {
        let (resource, app) = self.record_resource()?;
        Some(RecordIdentity {
            resource, app, actor: 0,
            when: String::new(), action: String::new(),
        })
    }

    /// Exact comment count when available. Legacy producers with a nonzero
    /// count remain readable; their default zero is not proof of no comments.
    pub fn comment_count(&self) -> Option<u32> {
        (self.comments_reported || self.comments != 0).then_some(self.comments)
    }

    /// Current exact positive-vote count. For reviews this is the helpful
    /// count, not a separate social reaction. Legacy positive values remain
    /// readable, while an omitted/default zero is not evidence of no votes.
    pub fn like_count(&self) -> Option<u32> {
        (self.votes_up_reported || self.votes_up != 0).then_some(self.votes_up)
    }

    fn set_like_count(&mut self, count: Option<u32>) {
        self.votes_up = count.unwrap_or_default();
        self.votes_up_reported = count.is_some();
    }

    fn set_comment_count(&mut self, count: Option<u32>) {
        self.comments = count.unwrap_or_default();
        self.comments_reported = count.is_some();
    }
}

#[cfg(test)]
mod tests;

#[test]
fn w52_feed_numeric_links_dedup_only_proven_same_resource_across_pages() {
    let item = |app, url: &str| Post { kind: PostKind::Announcement, app_id: app,
        title: "same title".into(), when: "same source day".into(), action: "posted".into(),
        url: url.into(), ..Default::default() };
    let first = item(42, "https://store.steampowered.com/news/app/42/view/101");
    let pinned = item(0, "https://store.steampowered.com/news/app/00042/view/000101/?l=french");
    let other = item(42, "https://store.steampowered.com/news/app/42/view/102");
    let mismatch = item(43, "https://store.steampowered.com/news/app/42/view/101");
    let overflow = item(0, "https://store.steampowered.com/news/app/4294967296/view/101");
    let announcement = item(42, "https://steamcommunity.com/ogg/42/announcements/detail/101");
    assert_eq!(first.community_record_identity(), pinned.community_record_identity());
    assert_eq!(first.activity_record_identity(), pinned.activity_record_identity());
    assert_ne!(first.community_record_identity(), other.community_record_identity());
    assert_ne!(first.community_record_identity(), announcement.community_record_identity(),
        "event and announcement namespaces need explicit source linkage");
    assert!(mismatch.community_record_identity().is_none());
    assert!(overflow.community_record_identity().is_none());
    let mut later_day = pinned;
    later_day.when = "another day".into();
    assert_ne!(first.activity_record_identity(), later_day.activity_record_identity());

    let file = |app| Post { kind: PostKind::Screenshot, app_id: app, file_id: 7,
        url: "https://steamcommunity.com/sharedfiles/filedetails/?id=7".into(),
        ..Default::default() };
    assert_eq!(file(42).community_record_identity(), file(0).community_record_identity());
    assert!(file(42).activity_record_identity().is_none());
}

#[test]
fn w52_feed_review_offsets_and_details_timestamp_do_not_wrap_or_replace_localized_titles() {
    assert_eq!(review_page_offset(0), Ok(0));
    assert_eq!(review_page_offset(1), Ok(0));
    assert_eq!(review_page_offset(2), Ok(3));
    assert_eq!(review_page_offset(u32::MAX / 3 + 1), Ok(u32::MAX));
    assert!(review_page_offset(u32::MAX / 3 + 2).is_err());
    assert!(review_page_offset(u32::MAX).is_err());
    let mut post = Post { title: "Current locale".into(), ..Default::default() };
    fill_from_details(&mut post, 42, 5, "Old locale", u64::MAX);
    assert_eq!(post.title, "Current locale");
    assert_eq!(post.time, 0);
    fill_from_details(&mut post, 42, 5, "Other title", u64::from(u32::MAX));
    assert_eq!(post.time, u64::from(u32::MAX));
    assert_eq!(post.title, "Current locale");
    post.title = "  ".into();
    fill_from_details(&mut post, 42, 5, "Current fallback", 101);
    assert_eq!(post.title, "Current fallback");
    assert_eq!(post.time, u64::from(u32::MAX), "do not replace known source time");
}

/// Sections of the community-wide feed, as on Steam's community home.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Section {
    #[default]
    All,
    Screenshots,
    Artwork,
    Broadcasts,
    Videos,
    Workshop,
    Guides,
    Reviews,
}

impl Section {
    pub const ALL: [Section; 8] = [Section::All, Section::Screenshots, Section::Artwork, Section::Broadcasts, Section::Videos, Section::Workshop, Section::Guides, Section::Reviews];

    /// Steam's `appHubSubSection` number (a game's hub calls "all" 1).
    fn number(self, app: bool) -> u32 {
        match self {
            Section::All if app => 1,
            Section::All => 11,
            Section::Screenshots => 2,
            Section::Artwork => 4,
            Section::Broadcasts => 13,
            Section::Videos => 3,
            Section::Workshop => 6,
            Section::Guides => 9,
            Section::Reviews => 10,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default)]
pub struct ExploreQuery {
    pub section: Section,
    /// Most recent instead of most popular.
    pub recent: bool,
    pub page: u32,
    pub language: String,
    /// One game's hub instead of the whole community (0 = everyone's).
    pub app: model::AppId,
    /// Search words (a game's hub only).
    pub search: String,
}

impl ExploreQuery {
    pub fn key(&self) -> String {
        format!("{self:?}")
    }
}


// This endpoint pages backwards using Unix timestamps.
fn older_cursor(start: u64, next: u64) -> u64 {
    if start != 0 && next >= start { 0 } else { next }
}

/// A page of your friends' activity.
pub async fn activity(web: &Web, me: SteamId, start: u64, language: &str) -> Result<Feed, String> {
    let mut url = reqwest::Url::parse(&format!("{COMMUNITY}/profiles/{me}/ajaxgetusernews/")).map_err(|e| e.to_string())?;
    if start > 0 {
        url.query_pairs_mut().append_pair("start", &start.to_string());
    }
    url.query_pairs_mut().append_pair("l", language);
    let body = crate::market::page(web, url.as_str()).await?;
    let mut feed = parse_activity(&body)?;
    // Retain the locator only for this authenticated activity owner.
    if me != 0 && web.me == me && !web.session_id.is_empty() {
        for post in &mut feed.posts {
            if let Some(source) = &mut post.status_thread_source {
                source.bind_feed(me, language);
            }
        }
    }
    feed.next = older_cursor(start, feed.next);
    Ok(feed)
}

fn review_page_offset(page: u32) -> Result<u32, String> {
    (page.max(1) - 1).checked_mul(3).ok_or_else(|| "Invalid review page".into())
}

/// A page of Steam's community-wide feed, or of one game's hub.
pub async fn explore(web: &Web, q: &ExploreQuery) -> Result<Feed, String> {
    let page = q.page.max(1).to_string();
    let mut url = if q.app != 0 {
        reqwest::Url::parse(&format!("{COMMUNITY}/app/{}/homecontent/", q.app)).map_err(|e| e.to_string())?
    } else {
        reqwest::Url::parse(&format!("{COMMUNITY}/apps/allcontenthome")).map_err(|e| e.to_string())?
    };
    url.query_pairs_mut()
        .append_pair("l", &q.language)
        .append_pair("browsefilter", if q.recent { "mostrecent" } else { "trend" })
        .append_pair("appHubSubSection", &q.section.number(q.app != 0).to_string())
        .append_pair("forceanon", "1")
        .append_pair("p", &page);
    if q.app != 0 {
        // A game's hub pages each kind of content on its own counter.
        url.query_pairs_mut().append_pair("numperpage", "10").append_pair("filterLanguage", "default").append_pair("searchText", q.search.trim());
        for counter in ["screenshotspage", "videospage", "artpage", "allguidepage", "webguidepage", "integratedguidepage", "discussionspage", "workshopitemspage", "readytouseitemspage", "mtxitemspage", "itemspage"] {
            url.query_pairs_mut().append_pair(counter, &page);
        }
        url.query_pairs_mut().append_pair("userreviewsoffset", &review_page_offset(q.page)?.to_string());
    }
    let body = crate::market::page(web, url.as_str()).await?;
    Ok(Feed { posts: parse_explore(&body), next: 0 })
}

/// Fill in a shared file's post from Steam's details of it: the author
/// and title when the page left them out, when it was made, and what it
/// is (Steam's `EWorkshopFileType`; the page only says it in words, in the
/// reader's language).
pub fn fill_from_details(p: &mut Post, creator: SteamId, file_type: u32, title: &str, created: u64) {
    if p.author == 0 {
        p.author = creator;
    }
    // Details may fill missing display fields, never replace a nonblank
    // title on a page already localized to the current request.
    if p.title.trim().is_empty() && !title.trim().is_empty() {
        p.title = title.to_string();
    }
    // PublishedFileDetails time_created is uint32; an out-of-range
    // synthetic/malformed value is not a timestamp witness.
    if p.time == 0 && u32::try_from(created).is_ok() {
        p.time = created;
    }
    let kind = match file_type {
        3 => Some(PostKind::Artwork),
        4 => Some(PostKind::Video),
        5 => Some(PostKind::Screenshot),
        9 | 10 => Some(PostKind::Guide),
        0..=2 => Some(PostKind::Workshop),
        _ => None,
    };
    // A guide card keeps its own layout; pictures get their true kind.
    if let Some(k) = kind.filter(|_| matches!(p.kind, PostKind::Screenshot | PostKind::Artwork | PostKind::Workshop | PostKind::Video | PostKind::Other)) {
        p.kind = k;
    }
}

/// What [`post_status`] sends: Steam's activity page posts this form to
/// `/profiles/<you>/ajaxpostuserstatus/` (`Blotter_PostStatus`). `app` 0 =
/// not tagged with a game.
pub fn status_request(me: SteamId, session_id: &str, text: &str, app: model::AppId) -> Result<(String, Vec<(&'static str, String)>), String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("The status is empty".into());
    }
    if me == 0 || session_id.trim().is_empty() {
        return Err("Sign in to post a status".into());
    }
    let url = format!("{COMMUNITY}/profiles/{me}/ajaxpostuserstatus/");
    Ok((url, vec![("sessionid", session_id.to_string()), ("status_text", text.to_string()), ("appid", app.to_string())]))
}

/// Result of one explicit status submission, shared by CM and Web.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StatusPostReceipt {
    Confirmed,
    Rejected { reason: String },
    Unknown { reason: String },
}

const STATUS_UNKNOWN: &str = "Steam did not confirm whether the status was posted. Check your activity before trying again.";
const STATUS_SESSION: &str = "The posting session is no longer available. Sign in again.";

impl StatusPostReceipt {
    pub fn confirmed(&self) -> bool { matches!(self, Self::Confirmed) }
    pub(crate) fn rejected(reason: impl Into<String>) -> Self { Self::Rejected { reason: reason.into() } }
    pub(crate) fn unknown() -> Self { Self::Unknown { reason: STATUS_UNKNOWN.into() } }
    pub(crate) fn session_changed() -> Self { Self::rejected(STATUS_SESSION) }

    /// Existing event ABI remains intact until the actor/draft owns a
    /// typed submission ticket. Unknown is NEVER converted into success.
    pub fn into_legacy(self) -> Result<(), String> {
        match self {
            Self::Confirmed => Ok(()),
            Self::Rejected { reason } | Self::Unknown { reason } => Err(reason),
        }
    }
}

#[derive(serde::Deserialize)]
struct WebStatusAnswer {
    success: bool,
    #[serde(default)]
    message: Option<serde_json::Value>,
}

/// The exact POST endpoint and HTTP status are part of the receipt.
/// A 503/redirect body with success:true cannot prove a write. A restart
/// or malformed reply may happen after the side effect, so retain Unknown.
pub fn status_http_receipt(status: u16, same_endpoint: bool, body: &str) -> StatusPostReceipt {
    use StatusPostReceipt as R;
    if !same_endpoint { return R::unknown(); }
    if matches!(status, 401 | 403) { return R::session_changed(); }
    let successful_http = (200..300).contains(&status);
    let explicit_client_failure = (400..500).contains(&status) && !matches!(status, 408 | 425);
    if !successful_http && !explicit_client_failure { return R::unknown(); }
    let Ok(answer) = serde_json::from_str::<WebStatusAnswer>(body) else { return R::unknown(); };
    if answer.success {
        return if successful_http { R::Confirmed } else { R::unknown() };
    }
    let message = answer.message.as_ref().and_then(|m| m.as_str()).map(crate::hub::strip_tags)
        .map(|m| m.chars().filter(|c| !c.is_control()).take(256).collect::<String>())
        .filter(|m| !m.trim().is_empty());
    R::rejected(message.unwrap_or_else(|| "Steam rejected the status update.".into()))
}

/// Compatibility body-only parser; production submission must additionally
/// verify the actual HTTP status and response endpoint.
pub fn status_answer(body: &str) -> Result<(), String> {
    status_http_receipt(200, true, body).into_legacy()
}

type StatusForm = Vec<(&'static str, String)>;

// Admit the exact owner and current authority before constructing a request
// or invoking its only transport. Tests inject a fake sender, not a server.
async fn one_web_status<A, S, F>(web_owner: SteamId, owner: SteamId, session_id: &str,
    text: &str, app: model::AppId, authority: A, send: S) -> StatusPostReceipt
where A: Fn() -> bool,
    S: FnOnce(String, StatusForm) -> F,
    F: std::future::Future<Output = StatusPostReceipt>,
{
    use StatusPostReceipt as R;
    if owner == 0 || web_owner != owner || !authority() { return R::session_changed(); }
    let (url, form) = match status_request(owner, session_id, text, app) {
        Ok(post) => post,
        Err(reason) => return R::rejected(reason),
    };
    if !authority() { return R::session_changed(); }
    let receipt = send(url, form).await;
    // Never publish an old session's success into a newly authorized view.
    if !authority() { R::unknown() } else { receipt }
}

/// One Web attempt, with the current actual login's authority supplied by
/// the calling actor. No re-send, no CM fallback on any return path.
pub async fn post_status_receipt_with<A: Fn() -> bool>(
    web: &Web, me: SteamId, text: &str, app: model::AppId, authority: A,
) -> StatusPostReceipt {
    one_web_status(web.me, me, &web.session_id, text, app, authority, |url, form| async move {
        let Ok(response) = web.http.post(&url)
            .header("Referer", format!("{COMMUNITY}/profiles/{me}/home/"))
            .form(&form).send().await else { return StatusPostReceipt::unknown(); };
        let status = response.status().as_u16();
        let same_endpoint = response.url().as_str() == url;
        if !same_endpoint { return StatusPostReceipt::unknown(); }
        if matches!(status, 401 | 403) { return StatusPostReceipt::session_changed(); }
        if !(200..500).contains(&status) || (300..400).contains(&status)
            || matches!(status, 408 | 425) { return StatusPostReceipt::unknown(); }
        let Ok(body) = response.text().await else { return StatusPostReceipt::unknown(); };
        status_http_receipt(status, same_endpoint, &body)
    }).await
}

/// Typed receipt for the existing Community feed owner. The W30 actor
/// should call post_status_receipt_with using its revocable posting ticket.
pub async fn post_status_receipt(web: &Web, me: SteamId, text: &str, app: model::AppId) -> StatusPostReceipt {
    post_status_receipt_with(web, me, text, app, || true).await
}

/// Legacy Hub response remains binary-compatible, but only Confirmed
/// returns Ok and permits the existing cache and UI refresh.
pub async fn post_status(web: &Web, me: SteamId, text: &str, app: model::AppId) -> Result<(), String> {
    post_status_receipt(web, me, text, app).await.into_legacy()
}

#[cfg(test)]
mod status_tests {
    use super::*;

    #[test]
    fn w53_m45g_status_display_uses_its_own_thread_across_refresh() {
        let owner = model::account_to_steam_id(12);
        let control = |status, count| format!(
            r#"<div class="blotter_comment_thread"><div class="blotter_viewallcomments_container">
                <a href="https://steamcommunity.com/profiles/{owner}/status/{status}">View all {count} comments</a>
            </div></div>"#
        );
        let post = |app, action, body: &str, own: &str| format!(
            r#"<div class="blotter_block" data-appid="{app}"><div class="blotter_userstatus">
                <div class="blotter_author_block"><a data-miniprofile="12">Fixture</a> {action}</div>
                <div class="blotter_userstatus_content">{body}</div>{own}
            </div></div>"#
        );
        let parse = |blocks: &str| parse_activity(&serde_json::json!({
            "success": true,
            "blotter_html": format!(
                r#"<div class="blotter_day"><div class="blotter_day_header_date">Same source day</div>{blocks}</div>"#
            )
        }).to_string()).unwrap();
        let quoted = control(99, 81);
        let earlier = post(42, "posted", "Earlier body", &control(101, 7));
        let refreshed = post(42, "posted", &format!("Edited body{quoted}"), &control(101, 0));
        let different_action = post(42, "shared", "Different action", &control(101, 3));
        let different_app = post(43, "posted", "Different app", &control(101, 4));
        let before = parse(&earlier);
        let after = parse(&format!("{refreshed}{different_action}{different_app}"));
        assert_eq!(after.posts.len(), 3);
        assert_eq!(before.posts[0].comment_count(), Some(7));
        let row = &after.posts[0];
        assert!(row.text.contains("Edited body"));
        assert_eq!(row.comment_count(), Some(0), "not the quoted activity count");
        assert!(row.url.ends_with("/status/101"), "not the quoted activity link");
        let key = row.activity_record_identity().expect("actual status identity");
        assert_eq!(before.posts[0].activity_record_identity().as_ref(), Some(&key));
        assert_ne!(after.posts[1].activity_record_identity().as_ref(), Some(&key));
        assert_ne!(after.posts[2].activity_record_identity().as_ref(), Some(&key));
        // A displayed count/location is still never thread authorization.
        assert!(row.status_thread_source.is_none(), "preserve the stricter locator guard");

        let withdrawn = post(42, "posted", &format!("No verified thread{quoted}"), "");
        let sibling = control(88, 29);
        let after = parse(&format!("{withdrawn}{sibling}"));
        assert_eq!(after.posts.len(), 1);
        assert_eq!(after.posts[0].comment_count(), None, "do not inherit quote or sibling count");
        assert!(after.posts[0].activity_record_identity().is_none());
        assert!(after.posts[0].status_thread_source.is_none());

        let outside_only = format!("{}{}", post(42, "posted", "Own body", ""), control(88, 29));
        let after = parse(&outside_only);
        assert_eq!(after.posts[0].comment_count(), None, "no sibling count without a quote either");
        assert!(after.posts[0].url.is_empty());

        let missing_body = format!(
            r#"<div class="blotter_block"><div class="blotter_userstatus">
            <div class="blotter_author_block"><a data-miniprofile="12">Fixture</a> posted</div>
            {}</div></div>"#, control(101, 9)
        );
        let after = parse(&missing_body);
        assert_eq!(after.posts[0].comment_count(), None, "no count without an evidenced body boundary");
        assert!(after.posts[0].status_thread_source.is_none());

        let duplicate_controls = format!("{}{}", control(101, 0), control(98, 99));
        let after = parse(&post(42, "posted", "Ambiguous controls", &duplicate_controls));
        assert_eq!(after.posts[0].comment_count(), None);
        assert!(after.posts[0].activity_record_identity().is_none());
        assert!(after.posts[0].status_thread_source.is_none());
    }

    #[test]
    fn m52v_friends_pinned_duplicate_empty_page_and_same_second_records_keep_own_counts() {
        fn status(account: u32, id: u32, comments: u32, votes: u32) -> String {
            let actor = model::account_to_steam_id(account);
            format!(r#"<div class="blotter_block" data-appid="42">
            <div class="blotter_userstatus">
              <div class="blotter_author_block"><a data-miniprofile="{account}">Same name</a> posted a status</div>
              <div class="blotter_userstatus_content">Same text at the same second</div>
              <div class="blotter_comment_thread"><div class="blotter_viewallcomments_container">
                <a href="https://steamcommunity.com/profiles/{actor}/status/{id}">View all {comments} comments</a>
              </div></div>
              <div class="blotter_control_container"><span class="blotter_voters_names">{votes} people rated this up</span></div>
            </div></div>"#)
        }
        fn body(html: &str, cursor: &str) -> String {
            serde_json::json!({
                "success": true, "next_request": cursor,
                "blotter_html": if html.is_empty() { String::new() } else {
                    format!(r#"<div class="blotter_day" id="blotter_day_1700000100">
                    <div class="blotter_day_header_date">Same source day</div>{html}</div>"#)
                }
            }).to_string()
        }
        let pinned = status(12, 1_700_000_100, 0, 2);
        let same_second_other_actor = status(22, 1_700_000_100, 4, 0);
        let replay = status(12, 1_700_000_100, 99, 88);
        let same_actor_other_entity = status(12, 1_700_000_099, 5, 7);
        let final_entity = status(22, 1_700_000_099, 6, 8);
        let pages = [
            body(&format!("{pinned}{same_second_other_actor}{replay}"), "?timestart=1&amp;start=1700000099"),
            body(&replay, "?start=1700000098"),
            body("", "?start=1700000097"),
            body(&format!("{replay}{same_actor_other_entity}"), "?start=1700000096"),
            body(&final_entity, "?start=1700000096"),
        ];
        let mut seen = std::collections::HashSet::new();
        let mut kept = Vec::new();
        let mut start = 0;
        let mut cursors = Vec::new();
        for (index, json) in pages.iter().enumerate() {
            let page = parse_activity(json).unwrap();
            assert_eq!(page.posts.len(), [2, 1, 0, 2, 1][index]);
            // Same occurrence test as the real Friends Activity history
            // consumer: first source wins, with no guessed timestamp key.
            for post in page.posts {
                if post.activity_record_identity().is_none_or(|identity| seen.insert(identity)) {
                    kept.push(post);
                }
            }
            let next = older_cursor(start, page.next);
            cursors.push(next);
            if next == 0 { break; }
            start = next;
        }
        assert_eq!(cursors, [1_700_000_099, 1_700_000_098, 1_700_000_097, 1_700_000_096, 0],
            "duplicate-only and empty pages advance; equal cursor stops after accepting its records");
        assert_eq!(kept.len(), 4);
        let expected = [
            (12, 1_700_000_100, 0, 2),
            (22, 1_700_000_100, 4, 0),
            (12, 1_700_000_099, 5, 7),
            (22, 1_700_000_099, 6, 8),
        ];
        for (post, (account, id, comments, votes)) in kept.iter().zip(expected) {
            assert_eq!(post.author, model::account_to_steam_id(account));
            assert_eq!(post.url, format!("https://steamcommunity.com/profiles/{}/status/{id}", post.author));
            assert_eq!(post.comment_count(), Some(comments));
            assert_eq!(post.like_count(), Some(votes));
            assert_eq!(post.when, "Same source day");
            assert_eq!(post.time, 0, "a date or page cursor is not an event timestamp");
            assert_eq!(post.text, "Same text at the same second");
            assert!(post.status_thread_source.is_some(), "display locator is not an authenticated grant");
        }
        assert_eq!(seen.len(), 4);
        let end = parse_activity(&body("", "")).unwrap();
        assert!(end.posts.is_empty());
        assert_eq!(older_cursor(start, end.next), 0);
        let ambiguous = parse_activity(&body("", "?start=1700000095&start=1700000094")).unwrap();
        assert_eq!(older_cursor(start, ambiguous.next), 0);
    }

    #[test]
    fn stops_non_advancing_activity_cursor() {
        assert_eq!(older_cursor(0, 80), 80);
        assert_eq!(older_cursor(80, 79), 79);
        assert_eq!(older_cursor(80, 80), 0);
        assert_eq!(older_cursor(80, 81), 0);
    }

    #[test]
    fn builds_the_status_post() {
        let (url, form) = status_request(76561197960265729, "abc123", "  gg, one more?  ", 570).unwrap();
        assert_eq!(url, "https://steamcommunity.com/profiles/76561197960265729/ajaxpostuserstatus/");
        assert_eq!(form, vec![("sessionid", "abc123".to_string()), ("status_text", "gg, one more?".to_string()), ("appid", "570".to_string())]);
        // Not tagged with a game: appid 0, like Steam's page.
        let (_, form) = status_request(76561197960265729, "s", "hi", 0).unwrap();
        assert_eq!(form[2], ("appid", "0".to_string()));
        assert!(status_request(76561197960265729, "s", "   ", 0).is_err());
        assert!(status_request(0, "s", "hi", 0).is_err());
        assert!(status_request(7, " ", "hi", 0).is_err());
    }

    #[test]
    fn w29_web_status_requires_same_endpoint_success_status_and_boolean_receipt() {
        use StatusPostReceipt as R;
        let yes = r#"{"success":true}"#;
        let no = r#"{"success":false,"message":"Rejected fixture"}"#;
        for status in [200, 201, 299] {
            assert_eq!(status_http_receipt(status, true, yes), R::Confirmed);
            assert_eq!(status_http_receipt(status, true, no), R::Rejected { reason: "Rejected fixture".into() });
        }
        for status in [300, 307, 408, 429, 500, 503] {
            assert!(matches!(status_http_receipt(status, true, yes), R::Unknown { .. }));
        }
        assert!(matches!(status_http_receipt(403, true, yes), R::Rejected { .. }));
        assert!(matches!(status_http_receipt(400, true, no), R::Rejected { .. }));
        assert!(matches!(status_http_receipt(400, true, yes), R::Unknown { .. }));
        assert!(matches!(status_http_receipt(503, true, no), R::Unknown { .. }));
        assert!(matches!(status_http_receipt(200, false, yes), R::Unknown { .. }));
        for malformed in ["<html>login</html>", "{}", r#"{"success":"true"}"#,
            r#"{"success":1}"#, r#"{"success":true,"success":false}"#, r#"{"success":true"#]
        {
            assert!(matches!(status_http_receipt(200, true, malformed), R::Unknown { .. }));
        }
        assert!(status_http_receipt(503, true, yes).into_legacy().is_err());
        assert!(status_http_receipt(200, true, no).into_legacy().is_err());
        assert_eq!(status_http_receipt(200, true, yes).into_legacy(), Ok(()));
    }

    #[tokio::test]
    async fn w29_web_status_wrong_owner_retired_ticket_and_lost_authority_send_zero() {
        use StatusPostReceipt as R;
        use std::{cell::Cell, future::ready};
        let sends = Cell::new(0usize);
        let current = Cell::new(true);
        let fake = |_: String, _: StatusForm| {
            sends.set(sends.get()+1);
            ready(R::Confirmed)
        };
        let receipt = one_web_status(8, 7, "synthetic", "fixture", 42, || current.get(), &fake).await;
        assert!(matches!(receipt, R::Rejected { .. }));
        assert_eq!(sends.get(), 0);
        current.set(false);
        let receipt = one_web_status(7, 7, "synthetic", "fixture", 42, || current.get(), &fake).await;
        assert!(matches!(receipt, R::Rejected { .. }));
        assert_eq!(sends.get(), 0);
        let checks = Cell::new(0usize);
        let receipt = one_web_status(7, 7, "synthetic", "fixture", 42, || {
            checks.set(checks.get()+1); checks.get() == 1
        }, &fake).await;
        assert!(matches!(receipt, R::Rejected { .. }));
        assert_eq!(sends.get(), 0, "authority lost before actual dispatch");
        current.set(true);
        let receipt = one_web_status(7, 7, "", "fixture", 42, || current.get(), &fake).await;
        assert!(matches!(receipt, R::Rejected { .. }));
        assert_eq!(sends.get(), 0);
        let receipt = one_web_status(7, 7, "synthetic", "fixture", 42, || current.get(), &fake).await;
        assert_eq!(receipt, R::Confirmed);
        assert_eq!(sends.get(), 1);
        let receipt = one_web_status(7, 7, "synthetic", "fixture", 42, || current.get(), |_, _| {
            sends.set(sends.get()+1); current.set(false); ready(R::Confirmed)
        }).await;
        assert!(matches!(receipt, R::Unknown { .. }));
        let receipt = one_web_status(7, 7, "synthetic", "fixture", 42, || current.get(), &fake).await;
        assert!(matches!(receipt, R::Rejected { .. }));
        assert_eq!(sends.get(), 2, "no replay of retired in-flight post");
    }

    #[test]
    fn reads_the_answer() {
        assert_eq!(status_answer(r#"{"success":true,"timestart":1,"blotter_html":"<div></div>"}"#), Ok(()));
        assert_eq!(status_answer(r#"{"success":false,"message":"You've been posting too frequently"}"#), Err("You've been posting too frequently".into()));
        assert!(status_answer("<html>sign in</html>").is_err());
    }
}
