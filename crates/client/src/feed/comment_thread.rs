//! CM comments for a currently authorized, visible Friend Status.
//! Explicit mutation lives in the separate two-step action module.
//!
//! Local SteamUI protocol: UserNews UserStatus's eventtime is the same
//! Player.GetPostedStatus postid and UserStatusPublished gidfeature. The
//! author is the UserNews actor; a count, profile, or linked URL is not a grant.

use model::{
    AppId, SteamId,
    detail_social::{AppUserNewsEvent, AppUserNewsKind},
};
use net::{Connection, Packet, emsg, eresult};
use prost::Message;
use proto::{CMsgProtoBufHeader, CPlayerGetPostedStatusRequest, CPlayerGetPostedStatusResponse};
use std::{collections::HashSet, future::Future, time::Duration};

mod actions;
pub use actions::{FriendThreadActionEffect, FriendThreadActionError, FriendThreadIntent, FriendThreadRating};
pub(crate) use actions::{ActionPhase, ActionResult, PreparedAction, perform_friend_thread_action};

const STATUS_THREAD: u32 = 15; // ECommentThreadTypeUserStatusPublished
const THREAD_METHOD: &str = "Community.GetCommentThread#1";
const POST_METHOD: &str = "Player.GetPostedStatus#1";
const PAGE_SIZE: i32 = 16;
const READ_TIMEOUT: Duration = Duration::from_secs(4);
const MAX_REPLY_BYTES: usize = 1024 * 1024;
const MAX_TEXT_CHARS: usize = 4000;

/// Captured by the authorized reader owner. Rotate the access generation on
/// loss of any required friendship/parental/privacy permission, the link
/// generation on reconnection, and the visit on close/reopen or selection.
#[derive(Clone, PartialEq, Eq)]
pub struct FriendThreadView {
    pub viewer: SteamId,
    pub login_generation: u64,
    pub link_generation: u64,
    pub access_generation: u64,
    pub reader_visit: u64,
    pub language: String,
}

/// Same-account, same-visit status identity. Contains no post or comment text.
#[derive(Clone, PartialEq, Eq)]
pub struct FriendStatusThread {
    view: FriendThreadView,
    actor: SteamId,
    post_id: u32,
    app: AppId,
}

fn individual(id: SteamId) -> bool {
    let account = model::steam_id_to_account(id);
    account != 0 && model::account_to_steam_id(account) == id
}

/// A source-control identity is only a locator, not permission to read.
/// Raw parsed fixtures have no authenticated feed owner/language binding.
#[derive(Clone)]
pub struct StatusThreadSource {
    actor: SteamId,
    post_id: u32,
    app: AppId,
    feed: Option<(SteamId, String)>,
}

impl std::fmt::Debug for StatusThreadSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StatusThreadSource(..)")
    }
}

impl StatusThreadSource {
    pub(super) fn from_control(actor: SteamId, app: AppId, link: &str) -> Option<Self> {
        // Verified numeric Steam Community status shape only, no URL fetch.
        let path = link.strip_prefix("https://steamcommunity.com/profiles/")?;
        let (owner, id) = path.split_once("/status/")?;
        let id = id.strip_suffix('/').unwrap_or(id);
        let post_id = u32::try_from(super::positive_id(id)?).ok()?;
        if !individual(actor) || super::positive_id(owner)? != actor {
            return None;
        }
        Some(Self { actor, post_id, app, feed: None })
    }

    pub(super) fn bind_feed(&mut self, viewer: SteamId, language: &str) {
        if individual(viewer) && !language.is_empty() && language.len() <= 32 {
            self.feed = Some((viewer, language.to_owned()));
        }
    }
}

fn accepted_friend(state: &crate::State, viewer: SteamId, actor: SteamId) -> bool {
    state.phase == crate::state::Phase::LoggedIn && state.steam_id == viewer
        && state.friends.get(&actor) == Some(&model::Relationship::Friend)
}
impl FriendStatusThread {
    /// Only pass a currently visible native status from the authenticated
    /// UserNews/readback path and the current logged-in State. Its accepted
    /// friendship must match the author. The reader actor still owns visible
    /// selection and current parental/privacy policy and must retire it.
    pub fn from_native_post(
        view: FriendThreadView,
        state: &crate::State,
        post: &AppUserNewsEvent,
    ) -> Option<Self> {
        if !matches!(&post.kind, AppUserNewsKind::UserStatus(text) if !text.trim().is_empty())
            || post.app_id == 0
            || !accepted_friend(state, view.viewer, post.actor)
        {
            return None;
        }
        Self::for_status(view, post.actor, post.time, post.app_id)
    }

    /// Alternative entry for an authenticated Friends Activity row with its
    /// original unique status control and exact feed owner/language binding.
    pub fn from_activity_post(
        view: FriendThreadView,
        state: &crate::State,
        post: &super::Post,
    ) -> Option<Self> {
        if post.kind != super::PostKind::Status || !accepted_friend(state, view.viewer, post.author) {
            return None;
        }
        let source = post.status_thread_source.as_ref()?;
        let (viewer, language) = source.feed.as_ref()?;
        if *viewer != view.viewer || language != &view.language
            || post.author != source.actor || post.app_id != source.app
            || StatusThreadSource::from_control(post.author, post.app_id, &post.url)?.post_id != source.post_id
        {
            return None;
        }
        Self::for_status(view, source.actor, u64::from(source.post_id), source.app)
    }

    /// Bind the actual selected row, not a copy from a preview or an
    /// unscoped cache. The Home feed must still be current and contain
    /// exactly one signed control for this author/status.
    ///
    /// This is a presentation-source check only. The current visit,
    /// privacy/access policy and authenticated CM actor must still admit
    /// the resulting owner before any read.
    pub fn from_current_home_activity(
        view: FriendThreadView,
        state: &crate::State,
        selected: &super::Post,
    ) -> Option<Self> {
        if !state.online() || state.account == "demo" || state.launch_epoch != view.login_generation {
            return None;
        }
        let target = Self::from_activity_post(view, state, selected)?;
        let feed = state.hub.home_activity(target.view.viewer, &target.view.language)?.as_ref().ok()?;
        let mut candidates = feed.posts.iter().filter(|post| {
            post.kind == super::PostKind::Status && post.author == target.actor
                && post.status_thread_source.as_ref().is_some_and(|source| {
                    source.actor == target.actor && source.post_id == target.post_id
                        && matches!(&source.feed, Some((viewer, language))
                            if *viewer == target.view.viewer && language == &target.view.language)
                })
        });
        // A forged/replayed input may carry the same values, but only the
        // exact row from the current authenticated projection is eligible.
        let current = candidates.next()?;
        (std::ptr::eq(selected, current) && candidates.next().is_none()).then_some(target)
    }

    /// Native Detail UserNews is an independent source. It must be the exact
    /// row in the current successful authenticated snapshot, not an invented
    /// Home Post or a copied/stale event with the same title.
    pub(crate) fn from_current_detail_activity(
        view: FriendThreadView, state: &crate::State, selected: &AppUserNewsEvent,
    ) -> Option<Self> {
        if view.login_generation != state.launch_epoch || view.link_generation != state.launch_epoch {
            return None;
        }
        state.detail_news_snapshot(selected.app_id, &view.language)?;
        let target = Self::from_native_post(view, state, selected)?;
        let rows = state.app_user_news.get(&(target.app, target.view.language.clone()))?
            .as_ref()?.as_ref().ok()?;
        // UserNews eventtime is the wire post ID. Even nonidentical payloads
        // sharing this actor/post locator are ambiguous, not extra targets.
        let mut candidates = rows.iter().filter(|row| row.actor == target.actor
            && row.time == u64::from(target.post_id)
            && matches!(&row.kind, AppUserNewsKind::UserStatus(_)));
        let current = candidates.next()?;
        (std::ptr::eq(selected, current) && candidates.next().is_none()).then_some(target)
    }

    pub(crate) fn still_current_detail_activity(
        &self, state: &crate::State, post: &AppUserNewsEvent, language: &str,
    ) -> bool {
        self.view.language == language
            && Self::from_current_detail_activity(self.view.clone(), state, post).as_ref() == Some(self)
    }

    pub(crate) fn still_current_home_activity(
        &self, state: &crate::State, post: &super::Post, language: &str,
    ) -> bool {
        self.view.language == language
            && Self::from_current_home_activity(self.view.clone(), state, post).as_ref() == Some(self)
    }

    pub(crate) fn home_transport(&self, viewer: SteamId, epoch: u64) -> Option<SteamId> {
        (self.view.viewer == viewer && self.view.login_generation == epoch
            && self.view.link_generation == epoch && epoch != 0).then_some(self.actor)
    }

    fn for_status(
        view: FriendThreadView, actor: SteamId, id: u64, app: AppId,
    ) -> Option<Self> {
        let post_id = u32::try_from(id).ok().filter(|id| *id != 0)?;
        if !individual(view.viewer) || !individual(actor) || view.viewer == actor
            || view.login_generation == 0 || view.link_generation == 0
            || view.access_generation == 0 || view.reader_visit == 0 || view.language.is_empty()
            || view.language.len() > 32
            || !view.language.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
        {
            return None;
        }
        Some(Self { view, actor, post_id, app })
    }
}

/// Only a same-thread, validated page can mint an older-page cursor. The
/// one-row overlap checks that the previous end did not shift under us.
#[derive(Clone)]
pub struct FriendThreadCursor {
    owner: FriendStatusThread,
    thread_id: u64,
    total: i32,
    start: i32,
    overlap: u64,
    // Only an already published boundary may carry a content witness.
    // Hidden/deleted rows use their raw ID for paging, never their text.
    overlap_comment: Option<FriendThreadComment>,
}

#[derive(Clone, PartialEq, Eq)]
pub struct FriendThreadComment {
    pub id: u64,
    pub author: SteamId,
    pub timestamp: u32,
    /// Untrusted text. Display literally (not as HTML, a URL, or a media action).
    pub text: String,
}

pub struct FriendThreadPage {
    pub comments: Vec<FriendThreadComment>,
    /// True only for an exact, successful first page with explicit total zero.
    /// A filtered page may have no rows but is not proof of an empty thread.
    pub confirmed_empty: bool,
    pub next: Option<FriendThreadCursor>,
    action_state: (Option<bool>, Option<FriendThreadRating>),
}

impl FriendThreadPage {
    /// Optional same-thread server readback, never an action grant.
    pub fn action_state(&self) -> (Option<bool>, Option<FriendThreadRating>) {
        self.action_state
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FriendThreadReadError {
    /// No longer authorized, unavailable, or removed. Includes no server text.
    Unavailable,
    /// No exact successful receipt. Never treat as empty or automatically retry.
    Unverified,
    /// Only a timed-out older-page RPC after re-verifying its visible parent.
    /// Not a successful page, not a fresh action witness.
    OlderPageTimeout,
    /// Paging window or cursor changed; the old page must not be appended.
    PageChanged,
    /// Retired account/transport/reader. This outcome is never delivered.
    Retired,
}

pub struct FriendThreadReceipt {
    owner: FriendStatusThread,
    attempt: u64,
    result: Result<FriendThreadPage, FriendThreadReadError>,
    // Proven only by the exact successful parent status response, not by
    // request failure or any comment/permission result. Never a write grant.
    confirmed_withdrawal: bool,
}

impl FriendThreadReceipt {
    /// Apply only to the reader's newly sampled exact scope. No result or
    /// error from a retired scope can be installed in the current reader.
    pub fn into_current(
        self,
        current: Option<(&FriendStatusThread, u64)>,
    ) -> Option<Result<FriendThreadPage, FriendThreadReadError>> {
        if current != Some((&self.owner, self.attempt)) || matches!(&self.result, Err(FriendThreadReadError::Retired)) {
            return None;
        }
        Some(self.result)
    }

    /// A semantic negative receipt, deliberately separate from Unavailable
    /// (which remains the same reader-facing error for all other consumers).
    /// Only the signed Home cache can apply it to a currently verified row.
    pub(crate) fn matches_current_home_withdrawal(&self, current:&FriendStatusThread,
        attempt:u64, viewer:SteamId, login:u64, language:&str, post:&super::Post) -> bool {
        let target=&self.owner;
        self.confirmed_withdrawal && matches!(&self.result,Err(FriendThreadReadError::Unavailable))
            && attempt!=0 && self.attempt==attempt && target==current
            && target.view.viewer==viewer && target.view.login_generation==login
            && target.view.link_generation==login && target.view.language==language
            && post.kind==super::PostKind::Status && post.author==target.actor && post.app_id==target.app
            && post.status_thread_source.as_ref().is_some_and(|source| source.actor==target.actor
                && source.app==target.app && source.post_id==target.post_id
                && matches!(&source.feed,Some((owner,lang)) if *owner==viewer && lang==language))
            && StatusThreadSource::from_control(post.author,post.app_id,&post.url)
                .is_some_and(|source|source.post_id==target.post_id)
    }
}

// Subset of the locally verified SteamUI protobuf. Do not decode deleted
// lists, IP/user reaction metadata, or voter metadata. Optional action witnesses are used only by the separate
// explicit action path.
#[derive(Clone, PartialEq, Message)]
struct GetThread {
    #[prost(fixed64, optional, tag = "1")]
    steamid: Option<u64>,
    #[prost(int32, optional, tag = "2")]
    kind: Option<i32>,
    #[prost(fixed64, optional, tag = "3")]
    feature: Option<u64>,
    #[prost(int32, optional, tag = "6")]
    start: Option<i32>,
    #[prost(int32, optional, tag = "7")]
    count: Option<i32>,
    #[prost(bool, optional, tag = "9")]
    include_deleted: Option<bool>,
    #[prost(bool, optional, tag = "12")]
    oldest_first: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct WireComment {
    #[prost(fixed64, optional, tag = "1")]
    id: Option<u64>,
    #[prost(fixed64, optional, tag = "2")]
    author: Option<u64>,
    #[prost(uint32, optional, tag = "3")]
    timestamp: Option<u32>,
    #[prost(string, optional, tag = "4")]
    text: Option<String>,
    #[prost(bool, optional, tag = "6")]
    hidden: Option<bool>,
    #[prost(bool, optional, tag = "7")]
    hidden_by_user: Option<bool>,
    #[prost(bool, optional, tag = "8")]
    deleted: Option<bool>,
}

#[derive(Clone, PartialEq, Message)]
struct WirePage {
    #[prost(message, repeated, tag = "1")]
    comments: Vec<WireComment>,
    #[prost(fixed64, optional, tag = "3")]
    actor: Option<u64>,
    #[prost(fixed64, optional, tag = "4")]
    thread_id: Option<u64>,
    #[prost(int32, optional, tag = "5")]
    start: Option<i32>,
    #[prost(int32, optional, tag = "6")]
    count: Option<i32>,
    #[prost(int32, optional, tag = "7")]
    total: Option<i32>,
    #[prost(int32, optional, tag = "8")]
    upvotes: Option<i32>,
    #[prost(bool, optional, tag = "11")]
    user_upvoted: Option<bool>,
    #[prost(bool, optional, tag = "15")]
    can_post: Option<bool>,
    #[prost(uint32, optional, tag = "16")]
    kind: Option<u32>,
    #[prost(fixed64, optional, tag = "17")]
    feature: Option<u64>,
    #[prost(fixed64, optional, tag = "18")]
    feature2: Option<u64>,
}

type Failure = FriendThreadReadError;

fn thread_request(target: &FriendStatusThread, start: i32) -> GetThread {
    GetThread {
        steamid: Some(target.actor),
        kind: Some(STATUS_THREAD as i32),
        feature: Some(u64::from(target.post_id)),
        start: Some(start),
        count: Some(PAGE_SIZE),
        include_deleted: Some(false),
        oldest_first: Some(false),
    }
}

fn exact_withdrawn_status(post:&CPlayerGetPostedStatusResponse,target:&FriendStatusThread)->bool {
    post.deleted==Some(true)
        && post.accountid==Some(model::steam_id_to_account(target.actor))
        && post.postid==Some(u64::from(target.post_id))
        // Unlike an ordinary zero-app locator, absence is not deletion proof.
        && post.appid==Some(target.app)
}

fn verify_visible_status(
    post: CPlayerGetPostedStatusResponse, target: &FriendStatusThread,
) -> Result<(), Failure> {
    if post.accountid != Some(model::steam_id_to_account(target.actor))
        || post.postid != Some(u64::from(target.post_id))
        || post.appid.unwrap_or(0) != target.app
    {
        return Err(Failure::Unverified);
    }
    if post.deleted == Some(true) {
        return Err(Failure::Unavailable);
    }
    if post.status_text.is_none_or(|text| text.trim().is_empty()) {
        return Err(Failure::Unverified);
    }
    Ok(())
}

fn result_error(code: i32) -> Failure {
    match code {
        // FileNotFound, AccessDenied, NotLoggedOn, Access/Session revocation, NoMatch.
        9 | eresult::ACCESS_DENIED | 21 | eresult::EXPIRED | eresult::LOGGED_IN_ELSEWHERE
        | eresult::LOGON_SESSION_REPLACED | 42 => Failure::Unavailable,
        _ => Failure::Unverified,
    }
}

fn decode_reply<T: Message + Default>(packet: Packet) -> Result<T, Failure> {
    if packet.emsg != emsg::SERVICE_METHOD_RESPONSE {
        return Err(Failure::Unverified);
    }
    let result = packet.header.eresult.ok_or(Failure::Unverified)?;
    if result != eresult::OK {
        return Err(result_error(result));
    }
    if packet.body.len() > MAX_REPLY_BYTES {
        return Err(Failure::Unverified);
    }
    packet.body().map_err(|_| Failure::Unverified)
}


async fn cm_read<Req: Message, Resp: Message + Default>(
    conn: &Connection,
    viewer: SteamId,
    method: &'static str,
    req: &Req,
) -> Result<Resp, Failure> {
    cm_read_with_timeout(conn, viewer, method, req, Failure::Unverified).await
}

async fn cm_read_with_timeout<Req: Message, Resp: Message + Default>(
    conn: &Connection,
    viewer: SteamId,
    method: &'static str,
    req: &Req,
    on_timeout: Failure,
) -> Result<Resp, Failure> {
    // This primitive never asks Connection::call to choose its anonymous
    // mode. The same authenticated CM connection supplies the session header.
    if !conn.is_logged_on() || conn.is_closed() || conn.steam_id() != viewer {
        return Err(Failure::Retired);
    }
    let header = CMsgProtoBufHeader { target_job_name: Some(method.into()), ..Default::default() };
    let packet = tokio::time::timeout(READ_TIMEOUT, conn.request_with(
        emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, req,
    )).await.map_err(|_| on_timeout)?.map_err(|_| Failure::Unverified)?;
    decode_reply(packet)
}

fn checked_visible_comment(id: u64, row: WireComment) -> Result<FriendThreadComment, Failure> {
    let text: String = row.text.ok_or(Failure::Unverified)?.chars()
        .filter(|c| !c.is_control() || matches!(c, '\n' | '\t'))
        .take(MAX_TEXT_CHARS).collect();
    if text.trim().is_empty() {
        return Err(Failure::Unverified);
    }
    Ok(FriendThreadComment {
        id,
        author: row.author.filter(|id| individual(*id)).ok_or(Failure::Unverified)?,
        timestamp: row.timestamp.filter(|t| *t != 0).ok_or(Failure::Unverified)?,
        text,
    })
}

fn checked_page(
    target: &FriendStatusThread, cursor: Option<&FriendThreadCursor>, body: WirePage,
) -> Result<FriendThreadPage, Failure> {
    if body.actor != Some(target.actor)
        || body.kind != Some(STATUS_THREAD)
        || body.feature != Some(u64::from(target.post_id))
        || !matches!(body.feature2, None | Some(0))
    {
        return Err(Failure::Unverified);
    }
    let thread_id = body.thread_id.filter(|id| *id != 0).ok_or(Failure::Unverified)?;
    let actual_start = cursor.map_or(0, |page| page.start);
    let total = body.total.filter(|total| *total >= 0).ok_or(Failure::Unverified)?;
    if let Some(prior) = cursor {
        if prior.owner != *target || thread_id != prior.thread_id || total != prior.total {
            return Err(Failure::PageChanged);
        }
    }

    let raw_len = i32::try_from(body.comments.len()).map_err(|_| Failure::Unverified)?;
    let end = actual_start.checked_add(raw_len).ok_or(Failure::Unverified)?;
    let count = body.count.ok_or(Failure::Unverified)?;
    if body.start != Some(actual_start)
        || actual_start < 0 || end > total || raw_len > PAGE_SIZE
        || (count != raw_len && count != PAGE_SIZE)
        || (count == PAGE_SIZE && raw_len != (total - actual_start).min(PAGE_SIZE))
        || (raw_len == 0 && end < total && cursor.is_none())
    {
        return Err(Failure::Unverified);
    }

    let rating = body.user_upvoted.zip(body.upvotes.and_then(|value| u32::try_from(value).ok()))
        .filter(|(upvoted, upvotes)| !upvoted || *upvotes > 0)
        .map(|(upvoted, upvotes)| FriendThreadRating { upvoted, upvotes });
    let action_state = (body.can_post, rating);
    if cursor.is_some() && raw_len <= 1 {
        return Err(Failure::PageChanged);
    }
    let mut keys = HashSet::with_capacity(body.comments.len());
    let mut comments = Vec::with_capacity(body.comments.len());
    let mut last = None;
    for (index, row) in body.comments.into_iter().enumerate() {
        let prior = cursor.filter(|_| index == 0);
        let id = row.id.filter(|id| *id != 0 && keys.insert(*id)).ok_or(
            if prior.is_some() { Failure::PageChanged } else { Failure::Unverified },
        )?;
        let visible = ![row.hidden, row.hidden_by_user, row.deleted].contains(&Some(true));
        last = Some(id);
        if let Some(prior) = prior {
            if id != prior.overlap {
                return Err(Failure::PageChanged);
            }
            // A previously published row stays valid only with the same
            // visible, normalized content. PageChanged clears stale rows and
            // links and lets the reader request a new first page.
            if let Some(old) = &prior.overlap_comment {
                if !visible || checked_visible_comment(id, row).as_ref().ok() != Some(old) {
                    return Err(Failure::PageChanged);
                }
            }
            // An overlap filtered before stays excluded, even if now visible.
            continue;
        }
        // Do not decode a privileged projection back into the renderer.
        if visible {
            comments.push(checked_visible_comment(id, row)?);
        }
    }
    let next = if end < total {
        let start = end.checked_sub(1).ok_or(Failure::Unverified)?;
        if cursor.is_some_and(|prior| start <= prior.start) {
            return Err(Failure::PageChanged);
        }
        let overlap = last.ok_or(Failure::Unverified)?;
        let overlap_comment = comments.last().filter(|comment| comment.id == overlap).cloned();
        Some(FriendThreadCursor {
            owner: target.clone(), thread_id, total, start, overlap, overlap_comment,
        })
    } else {
        None
    };
    Ok(FriendThreadPage { comments, confirmed_empty: cursor.is_none() && total == 0, next, action_state })
}

async fn read_scoped_with_withdrawal<Check, Status, StatusFut, Thread, ThreadFut>(
    target: &FriendStatusThread,
    cursor: Option<&FriendThreadCursor>,
    live: Check,
    read_status: Status,
    read_thread: Thread,
    withdrawn: impl FnOnce(),
) -> Result<FriendThreadPage, Failure>
where
    Check: Fn() -> bool,
    Status: FnOnce(CPlayerGetPostedStatusRequest) -> StatusFut,
    StatusFut: Future<Output = Result<CPlayerGetPostedStatusResponse, Failure>>,
    Thread: FnOnce(GetThread) -> ThreadFut,
    ThreadFut: Future<Output = Result<WirePage, Failure>>,
{
    if !live() {
        return Err(Failure::Retired);
    }
    if cursor.is_some_and(|page| page.owner != *target) {
        return Err(Failure::PageChanged);
    }

    // Access may have changed since the feed row was shown. Reuse the
    // established readback for the exact actor/status before requesting text.
    let post = read_status(CPlayerGetPostedStatusRequest {
        steamid: Some(target.actor), postid: Some(u64::from(target.post_id)),
    }).await;
    if !live() {
        return Err(Failure::Retired);
    }
    let post=post?;
    if exact_withdrawn_status(&post,target) {
        withdrawn();
    }
    verify_visible_status(post, target)?;
    let start = cursor.map_or(0, |page| page.start);
    if !live() {
        return Err(Failure::Retired);
    }
    let body = read_thread(thread_request(target, start)).await;
    if !live() {
        return Err(Failure::Retired);
    }
    let result = match body {
        // A first-page attempt has no previously verified rows to retain.
        Err(Failure::OlderPageTimeout) if cursor.is_none() => Err(Failure::Unverified),
        Ok(body) => checked_page(target, cursor, body),
        Err(error) => Err(error),
    };
    if !live() {
        return Err(Failure::Retired);
    }
    result
}

#[cfg(test)]
async fn read_scoped<Check, Status, StatusFut, Thread, ThreadFut>(
    target:&FriendStatusThread,cursor:Option<&FriendThreadCursor>,live:Check,
    read_status:Status,read_thread:Thread,
)->Result<FriendThreadPage,Failure>
where Check:Fn()->bool, Status:FnOnce(CPlayerGetPostedStatusRequest)->StatusFut,
    StatusFut:Future<Output=Result<CPlayerGetPostedStatusResponse,Failure>>,
    Thread:FnOnce(GetThread)->ThreadFut,ThreadFut:Future<Output=Result<WirePage,Failure>>,
{
    read_scoped_with_withdrawal(target,cursor,live,read_status,read_thread,||{}).await
}

/// Read one page over the actor's existing connection, off the paint path.
/// The callback samples the current visible/authorized target and the active
/// page attempt. Rotate the attempt for each new load. No retry or caching.
pub async fn read_friend_status_thread(
    conn: &Connection,
    target: &FriendStatusThread,
    cursor: Option<&FriendThreadCursor>,
    attempt: u64,
    current: impl Fn() -> Option<(FriendStatusThread, u64)>,
) -> FriendThreadReceipt {
    let viewer = target.view.viewer;
    let live = || attempt != 0 && !conn.is_closed() && conn.is_logged_on() && conn.steam_id() == viewer
        && current().is_some_and(|(owner, id)| owner == *target && id == attempt);
    let mut confirmed_withdrawal=false;
    let result = read_scoped_with_withdrawal(target, cursor, live,
        |req| async move { cm_read(conn, viewer, POST_METHOD, &req).await },
        |req| async move {
            let on_timeout = if cursor.is_some() { Failure::OlderPageTimeout } else { Failure::Unverified };
            cm_read_with_timeout(conn, viewer, THREAD_METHOD, &req, on_timeout).await
        }, || confirmed_withdrawal=true,
    ).await;
    FriendThreadReceipt { owner: target.clone(), attempt, result, confirmed_withdrawal }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::Cell, future::ready};

    fn viewer() -> SteamId { model::account_to_steam_id(21) }
    fn actor() -> SteamId { model::account_to_steam_id(22) }
    fn view() -> FriendThreadView {
        FriendThreadView {
            viewer: viewer(), login_generation: 2, link_generation: 3,
            access_generation: 4, reader_visit: 5, language: "english".into(),
        }
    }

    fn post() -> AppUserNewsEvent {
        AppUserNewsEvent {
            app_id: 42, actor: actor(), time: 101, kind: AppUserNewsKind::UserStatus("fixture".into()),
        }
    }

    fn signed_in() -> crate::State {
        let mut state = crate::State::default();
        state.phase = crate::state::Phase::LoggedIn;
        state.steam_id = viewer();
        state.friends.insert(actor(), model::Relationship::Friend);
        state
    }
    fn target() -> FriendStatusThread {
        FriendStatusThread::from_native_post(view(), &signed_in(), &post()).unwrap()
    }

    fn status() -> CPlayerGetPostedStatusResponse {
        CPlayerGetPostedStatusResponse {
            accountid: Some(model::steam_id_to_account(actor())), postid: Some(101),
            status_text: Some("fixture post".into()), deleted: None, appid: Some(42),
        }
    }

    fn row(id: u64) -> WireComment {
        WireComment {
            id: Some(id), author: Some(actor()), timestamp: Some(10),
            text: Some("fixture reply".into()), ..Default::default()
        }
    }

    fn page(start: i32, total: i32, rows: Vec<WireComment>) -> WirePage {
        WirePage {
            count: Some(rows.len() as i32), comments: rows, actor: Some(actor()), thread_id: Some(55),
            start: Some(start), total: Some(total), kind: Some(STATUS_THREAD),
            feature: Some(101), feature2: None,
            upvotes: None, user_upvoted: None, can_post: None,
        }
    }

    #[test]
    fn w52_friend_thread_page_action_snapshot_is_optional_and_same_thread() {
        let mut wire=page(0,0,vec![]);
        assert_eq!(checked_page(&target(),None,wire.clone()).unwrap().action_state(),(None,None));
        wire.can_post=Some(false);
        wire.user_upvoted=Some(false);
        wire.upvotes=Some(0);
        assert_eq!(checked_page(&target(),None,wire.clone()).unwrap().action_state(),
            (Some(false),Some(FriendThreadRating{upvoted:false,upvotes:0})));
        wire.user_upvoted=Some(true);
        assert_eq!(checked_page(&target(),None,wire.clone()).unwrap().action_state(),(Some(false),None));
        wire.upvotes=Some(1);
        wire.actor=Some(viewer());
        assert!(checked_page(&target(),None,wire).is_err());
    }

    #[test]
    fn w52_friend_thread_needs_exact_visible_post_and_accepted_friend() {
        assert!(FriendStatusThread::from_native_post(view(), &signed_in(), &post()).is_some());
        let mut not_friend = signed_in();
        not_friend.friends.clear();
        assert!(FriendStatusThread::from_native_post(view(), &not_friend, &post()).is_none());
        let mut logged_out = signed_in();
        logged_out.phase = crate::state::Phase::LoggedOut;
        assert!(FriendStatusThread::from_native_post(view(), &logged_out, &post()).is_none());
        let mut wrong_account = signed_in();
        wrong_account.steam_id = actor();
        assert!(FriendStatusThread::from_native_post(view(), &wrong_account, &post()).is_none());
        for disallowed in [
            AppUserNewsEvent { actor: viewer(), ..post() },
            AppUserNewsEvent { time: 0, ..post() },
            AppUserNewsEvent { time: u64::from(u32::MAX) + 1, ..post() },
            AppUserNewsEvent { kind: AppUserNewsKind::PostedAnnouncement, ..post() },
        ] {
            assert!(FriendStatusThread::from_native_post(view(), &signed_in(), &disallowed).is_none());
        }
        let mut v = view();
        v.access_generation = 0;
        assert!(FriendStatusThread::from_native_post(v, &signed_in(), &post()).is_none());

        let mut web = super::super::Post {
            kind: super::super::PostKind::Status, author: actor(), app_id: 42, comments: 11,
            url: format!("https://steamcommunity.com/profiles/{}/status/101", actor()),
            ..Default::default()
        };
        assert!(FriendStatusThread::from_activity_post(view(), &signed_in(), &web).is_none());
        let mut s = StatusThreadSource::from_control(actor(), web.app_id, &web.url).unwrap();
        web.status_thread_source = Some(s.clone());
        assert!(FriendStatusThread::from_activity_post(view(), &signed_in(), &web).is_none());
        s.bind_feed(viewer(), "english");
        web.status_thread_source = Some(s);
        assert!(FriendStatusThread::from_activity_post(view(), &signed_in(), &web).is_some());
        let mut other = view();
        other.language = "french".into();
        assert!(FriendStatusThread::from_activity_post(other, &signed_in(), &web).is_none());
        web.url = format!("https://steamcommunity.com/profiles/{}/status/102", actor());
        assert!(FriendStatusThread::from_activity_post(view(), &signed_in(), &web).is_none());
    }

    fn current_home_with(posts: Vec<super::super::Post>) -> crate::State {
        current_home_feed_with_friends(super::super::Feed { posts, next: 0 }, &[actor()])
    }

    fn current_home_feed_with_friends(feed: super::super::Feed, friends: &[SteamId]) -> crate::State {
        let mut state = crate::State::default();
        state.apply(&crate::Event::LoggedIn { steam_id: viewer(), account: "fixture".into() });
        state.apply(&crate::Event::Link(crate::Link::Online));
        state.apply(&crate::Event::LaunchEpoch { owner: viewer(), epoch: view().login_generation });
        state.apply(&crate::Event::Friends(friends.iter().map(|&id| (id, model::Relationship::Friend)).collect()));
        let crate::hub::Request::ScopedHomeActivity(ticket) = state.hub
            .begin_home_activity(viewer(), view().login_generation, "english", false)
            .expect("signed Home fixture scope") else { panic!("wrong request kind") };
        state.apply(&crate::Event::Hub(crate::hub::Response::ScopedHomeActivity {
            ticket, result: Ok(feed),
        }));
        state
    }

    fn home_status(id: u32, text: &str) -> super::super::Post {
        let url = format!("https://steamcommunity.com/profiles/{}/status/{id}", actor());
        let mut source = StatusThreadSource::from_control(actor(), 42, &url).unwrap();
        source.bind_feed(viewer(), "english");
        super::super::Post {
            kind: super::super::PostKind::Status, author: actor(), app_id: 42, url,
            text: text.into(), status_thread_source: Some(source), ..Default::default()
        }
    }

    #[test]
    fn w52_home_thread_rejects_copies_duplicate_controls_and_retired_home() {
        let current_row = |state: &crate::State| {
            state.hub.home_activity(viewer(), "english").unwrap().as_ref().unwrap().posts[0].clone()
        };
        let check = |state: &crate::State, supplied: FriendThreadView| {
            let row = &state.hub.home_activity(viewer(), "english")
                .unwrap().as_ref().unwrap().posts[0];
            FriendStatusThread::from_current_home_activity(supplied, state, row)
        };
        let mut current = current_home_with(vec![home_status(101, "fixture"), home_status(102, "other")]);
        let copy = current_row(&current);
        assert!(check(&current, view()).is_some());
        assert!(FriendStatusThread::from_current_home_activity(view(), &current, &copy).is_none());
        assert!(check(&current, FriendThreadView { login_generation: 3, ..view() }).is_none());
        assert!(check(&current, FriendThreadView { language: "french".into(), ..view() }).is_none());
        let ambiguous = current_home_with(vec![home_status(101, "first"), home_status(101, "second")]);
        assert!(check(&ambiguous, view()).is_none());
        current.apply(&crate::Event::Link(crate::Link::Offline));
        assert!(FriendStatusThread::from_current_home_activity(view(), &current, &copy).is_none());
    }

    #[test]
    fn w52_friend_thread_exact_wire_and_explicit_cm_result() {
        let req = thread_request(&target(), 0);
        let mut expected = vec![0x09];
        expected.extend(actor().to_le_bytes());
        expected.extend([0x10, 15, 0x19]);
        expected.extend(101u64.to_le_bytes());
        expected.extend([0x30, 0, 0x38, 16, 0x48, 0, 0x60, 0]);
        assert_eq!(req.encode_to_vec(), expected);
        let reply = |emsg, result| Packet {
            emsg, header: CMsgProtoBufHeader { eresult: result, ..Default::default() },
            body: page(0, 0, vec![]).encode_to_vec(),
        };
        assert!(decode_reply::<WirePage>(reply(emsg::SERVICE_METHOD_RESPONSE, Some(eresult::OK))).is_ok());
        assert!(matches!(decode_reply::<WirePage>(reply(emsg::SERVICE_METHOD_RESPONSE, None)), Err(Failure::Unverified)));
        assert!(matches!(decode_reply::<WirePage>(reply(emsg::SERVICE_METHOD_RESPONSE, Some(eresult::ACCESS_DENIED))), Err(Failure::Unavailable)));
        assert!(matches!(decode_reply::<WirePage>(reply(emsg::SERVICE_METHOD, Some(eresult::OK))), Err(Failure::Unverified)));
    }

    #[test]
    fn w52_friend_thread_confirmed_zero_is_not_filtered_or_unknown() {
        let exact = target();
        assert!(checked_page(&exact, None, page(0, 0, vec![])).unwrap().confirmed_empty);
        let stripped = checked_page(&exact, None, page(0, 3, vec![
            WireComment { hidden: Some(true), ..row(1) },
            WireComment { hidden_by_user: Some(true), ..row(2) },
            WireComment { deleted: Some(true), ..row(3) },
        ])).unwrap();
        assert!(stripped.comments.is_empty());
        assert!(!stripped.confirmed_empty);
        for body in [
            WirePage { total: None, ..page(0, 0, vec![]) },
            WirePage { feature: Some(102), ..page(0, 0, vec![]) },
            WirePage { feature2: Some(5), ..page(0, 0, vec![]) },
            WirePage { thread_id: None, ..page(0, 0, vec![]) },
            WirePage { kind: Some(10), ..page(0, 0, vec![]) },
            WirePage { actor: Some(viewer()), ..page(0, 0, vec![]) },
            page(0, 1, vec![]),
            page(0, 2, vec![row(1), row(1)]),
        ] {
            assert!(matches!(checked_page(&exact, None, body), Err(Failure::Unverified)));
        }
    }

    #[test]
    fn w52_friend_thread_older_page_uses_raw_overlap_and_rejects_changed_thread() {
        let exact = target();
        let first = checked_page(&exact, None, page(0, 18, (1..=16).map(|id| {
            WireComment { hidden: (id == 16).then_some(true), ..row(id) }
        }).collect())).unwrap();
        assert_eq!(first.comments.len(), 15);
        let next = first.next.unwrap();
        assert_eq!((next.start, next.overlap), (15, 16));
        let later = checked_page(&exact, Some(&next), page(15, 18, vec![row(16), row(17), row(18)])).unwrap();
        assert_eq!(later.comments.iter().map(|row| row.id).collect::<Vec<_>>(), vec![17, 18]);
        assert!(later.next.is_none());
        // A previously filtered boundary contributes only a raw ID: no
        // parse, promotion or rejection based on its unpublished payload.
        let unproven = WireComment { text: None, author: None, timestamp: None, ..row(16) };
        let later = checked_page(&exact, Some(&next), page(15, 18, vec![unproven, row(17), row(18)])).unwrap();
        assert_eq!(later.comments.iter().map(|row| row.id).collect::<Vec<_>>(), vec![17, 18]);
        for changed in [
            page(15, 18, vec![]),
            page(15, 18, vec![row(99), row(17), row(18)]),
            page(15, 19, vec![row(16), row(17), row(18), row(19)]),
            WirePage { thread_id: Some(56), ..page(15, 18, vec![row(16), row(17), row(18)]) },
        ] {
            assert!(matches!(checked_page(&exact, Some(&next), changed), Err(Failure::PageChanged)));
        }
    }

    #[test]
    fn w52_friend_thread_revoked_overlap_cannot_leave_old_text_on_accepted_append() {
        let exact = target();
        let first = checked_page(&exact, None, page(0, 18, (1..=16).map(row).collect())).unwrap();
        assert_eq!(first.comments.last().map(|comment| comment.id), Some(16));
        let cursor = first.next.unwrap();
        for revoked in [
            WireComment { hidden: Some(true), ..row(16) },
            WireComment { hidden_by_user: Some(true), ..row(16) },
            WireComment { deleted: Some(true), ..row(16) },
            WireComment { id: None, ..row(16) },
        ] {
            let res = checked_page(&exact, Some(&cursor), page(15, 18, vec![revoked, row(17), row(18)]));
            assert!(matches!(res, Err(Failure::PageChanged)));
        }
        assert!(checked_page(&exact, Some(&cursor), page(15, 18, vec![row(16), row(17), row(18)])).is_ok());
    }

    #[test]
    fn w53_friend_thread_older_page_rejects_edited_boundary_content() {
        let exact = target();
        let link = "https://steamcommunity.com/profiles/76561197960265750/status/102";
        let original = WireComment { text: Some(format!("original {link}")), ..row(16) };
        let first = checked_page(&exact, None, page(0, 18, (1..16).map(row)
            .chain(std::iter::once(original.clone())).collect())).unwrap();
        assert!(first.comments.last().unwrap().text.contains(link));
        let cursor = first.next.unwrap();
        let read = |boundary| checked_page(&exact, Some(&cursor), page(15, 18, vec![boundary, row(17), row(18)]));
        for changed in [
            WireComment { text: Some(format!("edited {link}")), ..original.clone() },
            WireComment { text: Some(format!("original {link}3")), ..original.clone() },
            WireComment { text: Some("original without link".into()), ..original.clone() },
            WireComment { text: Some("\n\t".into()), ..original.clone() },
            WireComment { text: None, ..original.clone() },
            WireComment { author: Some(viewer()), ..original.clone() },
            WireComment { author: None, ..original.clone() },
            WireComment { timestamp: Some(11), ..original.clone() },
            WireComment { timestamp: Some(0), ..original.clone() },
        ] {
            assert!(matches!(read(changed), Err(Failure::PageChanged)));
        }
        let equivalent = WireComment { text: Some(format!("original\u{7} {link}")), ..original.clone() };
        for same in [original, equivalent] {
            let page = read(same).unwrap();
            assert_eq!(page.comments.iter().map(|row| row.id).collect::<Vec<_>>(), vec![17, 18]);
        }
    }

    #[tokio::test]
    async fn w52_friend_thread_scope_cuts_dispatch_and_late_body() {
        let exact = target();
        let live = Cell::new(false);
        let calls = Cell::new((0, 0));
        let status_rpc = |_: CPlayerGetPostedStatusRequest| {
            calls.set((calls.get().0 + 1, calls.get().1)); ready(Ok(status()))
        };
        let thread_rpc = |_: GetThread| {
            calls.set((calls.get().0, calls.get().1 + 1));
            live.set(false); ready(Ok(page(0, 1, vec![row(1)])))
        };
        assert!(matches!(read_scoped(&exact, None, || live.get(), &status_rpc, &thread_rpc).await, Err(Failure::Retired)));
        assert_eq!(calls.get(), (0, 0));

        live.set(true);
        let expires = |_: CPlayerGetPostedStatusRequest| {
            calls.set((calls.get().0 + 1, calls.get().1));
            live.set(false);
            ready(Ok(status()))
        };
        assert!(matches!(read_scoped(&exact, None, || live.get(), expires, &thread_rpc).await, Err(Failure::Retired)));
        assert_eq!(calls.get(), (1, 0));
        live.set(true);
        assert!(matches!(read_scoped(&exact, None, || live.get(), &status_rpc, &thread_rpc).await, Err(Failure::Retired)));
        assert_eq!(calls.get(), (2, 1));
    }

    #[tokio::test]
    async fn w53_history_timeout_requires_exact_visible_parent_and_live_attempt() {
        let exact = target();
        let cursor = checked_page(&exact, None, page(0, 18, (1..=16).map(row).collect()))
            .unwrap().next.unwrap();
        let live = Cell::new(true);
        let calls = Cell::new(0);
        let status_rpc = |_: CPlayerGetPostedStatusRequest| ready(Ok(status()));
        let thread = |req: GetThread| {
            assert_eq!(req.start, Some(cursor.start));
            calls.set(calls.get() + 1);
            ready(Err(Failure::OlderPageTimeout))
        };
        assert!(matches!(read_scoped(&exact, Some(&cursor), || live.get(), &status_rpc, &thread)
            .await, Err(Failure::OlderPageTimeout)));
        let deleted = |_: CPlayerGetPostedStatusRequest|
            ready(Ok(CPlayerGetPostedStatusResponse { deleted: Some(true), ..status() }));
        assert!(matches!(read_scoped(&exact, Some(&cursor), || live.get(), deleted, &thread)
            .await, Err(Failure::Unavailable)));
        let unknown_parent = |_: CPlayerGetPostedStatusRequest| ready(Err(Failure::Unverified));
        assert!(matches!(read_scoped(&exact, Some(&cursor), || live.get(), unknown_parent, &thread)
            .await, Err(Failure::Unverified)));
        assert_eq!(calls.get(), 1);
        let unavailable = |_: GetThread| ready(Err(Failure::Unavailable));
        assert!(matches!(read_scoped(&exact, Some(&cursor), || live.get(), &status_rpc, unavailable)
            .await, Err(Failure::Unavailable)));
        let retired = |_: GetThread| {
            live.set(false);
            ready(Err(Failure::OlderPageTimeout))
        };
        assert!(matches!(read_scoped(&exact, Some(&cursor), || live.get(), &status_rpc, retired)
            .await, Err(Failure::Retired)));
        let first = |_: GetThread| ready(Err(Failure::OlderPageTimeout));
        assert!(matches!(read_scoped(&exact, None, || true, status_rpc, first)
            .await, Err(Failure::Unverified)));
    }

    #[tokio::test]
    async fn w52_friend_thread_revoked_post_or_wrong_cursor_sends_no_thread() {
        let exact = target();
        let count = Cell::new(0);
        let thread = |_: GetThread| { count.set(count.get() + 1); ready(Ok(page(0, 0, vec![]))) };
        let deleted = |_: CPlayerGetPostedStatusRequest| ready(Ok(CPlayerGetPostedStatusResponse { deleted: Some(true), ..status() }));
        assert!(matches!(read_scoped(&exact, None, || true, deleted, &thread).await, Err(Failure::Unavailable)));
        let wrong_post = |_: CPlayerGetPostedStatusRequest| ready(Ok(CPlayerGetPostedStatusResponse { postid: Some(102), ..status() }));
        assert!(matches!(read_scoped(&exact, None, || true, wrong_post, &thread).await, Err(Failure::Unverified)));
        let mut other = exact.clone();
        other.view.reader_visit += 1;
        let cursor = FriendThreadCursor { owner: other, thread_id: 55, start: 15, total: 18, overlap: 16, overlap_comment: None };
        let precluded = |_: CPlayerGetPostedStatusRequest| -> std::future::Ready<Result<CPlayerGetPostedStatusResponse, Failure>> {
            panic!("retired cursor must not send a status request")
        };
        assert!(matches!(read_scoped(&exact, Some(&cursor), || true, precluded, &thread).await, Err(Failure::PageChanged)));
        assert_eq!(count.get(), 0);
    }


    async fn scoped_withdrawal_fixture(exact:&FriendStatusThread, attempt:u64,
        status_reply:Result<CPlayerGetPostedStatusResponse,Failure>,
        comment_reply:Result<WirePage,Failure>,
    )->FriendThreadReceipt {
        let mut confirmed_withdrawal=false;
        let result=read_scoped_with_withdrawal(exact,None,||true,|_|ready(status_reply),
            |_|ready(comment_reply),||confirmed_withdrawal=true).await;
        FriendThreadReceipt{owner:exact.clone(),attempt,result,confirmed_withdrawal}
    }

    #[test]
    fn w53_m36t_home_feed_does_not_admit_an_unlisted_peer() {
        let unlisted = super::super::Post {
            author: model::account_to_steam_id(24), kind: super::super::PostKind::Status,
            text: "synthetic peer".into(), ..Default::default()
        };
        let state = current_home_with(vec![
            home_status(101, "synthetic target"), unlisted, home_status(102, "synthetic same friend"),
        ]);
        let visible = state.hub.home_activity(viewer(), "english").unwrap().as_ref().unwrap();
        assert_eq!(visible.posts.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            ["synthetic target", "synthetic same friend"]);
    }

    #[tokio::test]
    async fn w53_m35k_exact_parent_withdrawal_retires_only_current_home_row(){
        let other_friend=model::account_to_steam_id(24);
        let selected=home_status(101,"synthetic target");
        let other=home_status(102,"synthetic same friend");
        let peer=super::super::Post{author:other_friend,kind:super::super::PostKind::Status,
            text:"synthetic peer".into(),..Default::default()};
        let original=super::super::Feed {posts:vec![selected.clone(),other.clone(),peer.clone()],next:17};
        let mut state=current_home_feed_with_friends(original.clone(), &[actor(),other_friend]);
        // The live Home reader binds both login and link to the launch epoch.
        let login=state.launch_epoch;
        let home_view=FriendThreadView{login_generation:login,link_generation:login,..view()};
        let exact=FriendStatusThread::from_current_home_activity(home_view.clone(),&state,
            &state.hub.home_activity(viewer(),"english").unwrap().as_ref().unwrap().posts[0]).unwrap();
        let attempt=71;
        let snapshot=state.hub.home_status_snapshot(viewer(),login,"english",&exact,attempt).unwrap();
        assert!(state.hub.home_status_snapshot(viewer(),login,"french",&exact,attempt).is_none());
        assert!(state.hub.home_status_snapshot(actor(),login,"english",&exact,attempt).is_none());
        assert!(state.hub.home_status_snapshot(viewer(),login+1,"english",&exact,attempt).is_none());
        // Identical generic reader-facing Unavailable or malformed parent
        // cannot be reinterpreted as withdrawal across the cache boundary.
        for status_reply in [
            Err(Failure::Unavailable),
            Err(Failure::Unverified),
            Ok(status()), // comment-only unavailable
            Ok(CPlayerGetPostedStatusResponse{deleted:Some(true),postid:Some(102),..status()}),
            Ok(CPlayerGetPostedStatusResponse{deleted:Some(true),appid:Some(43),..status()}),
            Ok(CPlayerGetPostedStatusResponse{deleted:Some(true),appid:None,..status()}),
            Ok(CPlayerGetPostedStatusResponse{deleted:Some(true),accountid:Some(0),..status()}),
        ] {
            let receipt=scoped_withdrawal_fixture(&exact,attempt,status_reply,Err(Failure::Unavailable)).await;
            assert!(!receipt.confirmed_withdrawal);
            assert!(!state.hub.retire_home_status(&snapshot,&receipt,&exact,attempt));
            assert_eq!(state.hub.home_activity(viewer(),"english").unwrap().as_ref().unwrap().posts.len(),3);
        }
        let live=Cell::new(true);
        let mut late=false;
        let retired=read_scoped_with_withdrawal(&exact,None,||live.get(),|_|{
            live.set(false);ready(Ok(CPlayerGetPostedStatusResponse{deleted:Some(true),..status()}))
        },|_|ready(Err(Failure::Unavailable)),||late=true).await;
        assert!(matches!(retired,Err(Failure::Retired)) && !late);

        // A valid withdrawal for the same parent on another link cannot remove this row.
        let old_link=FriendStatusThread{view:FriendThreadView{link_generation:login+1,..home_view.clone()},..exact.clone()};
        let old_snapshot=state.hub.home_status_snapshot(viewer(),login,"english",&old_link,attempt).unwrap();
        let old_receipt=scoped_withdrawal_fixture(&old_link,attempt,
            Ok(CPlayerGetPostedStatusResponse{deleted:Some(true),..status()}),Err(Failure::Unavailable)).await;
        assert!(old_receipt.confirmed_withdrawal);
        assert!(!state.hub.retire_home_status(&old_snapshot,&old_receipt,&old_link,attempt));
        let mut confirmed_withdrawal=false;
        let result=read_scoped_with_withdrawal(&exact,None,||true,
            |_|ready(Ok(CPlayerGetPostedStatusResponse{deleted:Some(true),..status()})),
            |_| -> std::future::Ready<Result<WirePage,Failure>>{panic!("a withdrawn parent must not read comments")},
            ||confirmed_withdrawal=true).await;
        let receipt=FriendThreadReceipt{owner:exact.clone(),attempt,result,confirmed_withdrawal};
        assert!(confirmed_withdrawal && matches!(&receipt.result,Err(Failure::Unavailable)));
        assert!(!state.hub.retire_home_status(&snapshot,&receipt,&exact,attempt+1));
        let mut wrong=exact.clone();wrong.view.reader_visit+=1;
        assert!(!state.hub.retire_home_status(&snapshot,&receipt,&wrong,attempt));
        // The already-admitted old refresh must not revive the withdrawn
        // item after this negative proof. Synthetic time avoids waiting.
        let t=std::time::Instant::now();
        let crate::hub::Request::ScopedHomeActivity(old_refresh)=state.hub
            .begin_home_activity_fixture_at(viewer(),login,"english",t+Duration::from_secs(6)).unwrap()
            else{panic!("expected exact synthetic refresh")};
        assert!(state.hub.retire_home_status(&snapshot,&receipt,&exact,attempt));
        let feed=state.hub.home_activity(viewer(),"english").unwrap().as_ref().unwrap();
        assert_eq!(feed.posts.iter().map(|post|post.text.as_str()).collect::<Vec<_>>(),
            vec!["synthetic same friend","synthetic peer"]);
        assert_eq!(feed.next,original.next);
        assert!(FriendStatusThread::from_current_home_activity(home_view,&state,&selected).is_none());
        assert!(!state.hub.retire_home_status(&snapshot,&receipt,&exact,attempt));
        state.apply(&crate::Event::Hub(crate::hub::Response::ScopedHomeActivity{
            ticket:old_refresh,result:Ok(original.clone())}));
        assert_eq!(state.hub.home_activity(viewer(),"english").unwrap().as_ref().unwrap().posts.len(),2);
        // Only a later actually admitted same-owner/language feed can restore.
        let crate::hub::Request::ScopedHomeActivity(new_refresh)=state.hub
            .begin_home_activity_fixture_at(viewer(),login,"english",t+Duration::from_secs(12)).unwrap()
            else{panic!("expected later synthetic refresh")};
        state.apply(&crate::Event::Hub(crate::hub::Response::ScopedHomeActivity{
            ticket:new_refresh,result:Ok(original)}));
        assert_eq!(state.hub.home_activity(viewer(),"english").unwrap().as_ref().unwrap().posts.len(),3);
        assert!(!state.hub.retire_home_status(&snapshot,&receipt,&exact,attempt),
            "an older verified deletion cannot overwrite a newer validated answer");
    }

    #[test]
    fn w52_home_thread_receipt_matches_actual_viewer_friend_post_language_and_link() {
        let exact = target();
        let receipt = || FriendThreadReceipt {
            owner: exact.clone(), attempt: 13, result: checked_page(&exact, None, page(0, 0, vec![])),
            confirmed_withdrawal:false,
        };
        for altered in [
            FriendStatusThread { view: FriendThreadView { viewer: actor(), ..exact.view.clone() }, ..exact.clone() },
            FriendStatusThread { actor: viewer(), ..exact.clone() },
            FriendStatusThread { post_id: 102, ..exact.clone() },
            FriendStatusThread { view: FriendThreadView { language: "french".into(), ..exact.view.clone() }, ..exact.clone() },
            FriendStatusThread { view: FriendThreadView { link_generation: 99, ..exact.view.clone() }, ..exact.clone() },
        ] {
            assert!(receipt().into_current(Some((&altered, 13))).is_none());
        }
        assert!(receipt().into_current(Some((&exact, 13))).unwrap().unwrap().confirmed_empty);
    }

    #[test]
    fn w52_friend_thread_receipt_disallows_reopen_and_old_attempt() {
        let exact = target();
        let receipt = || FriendThreadReceipt {
            owner: exact.clone(), attempt: 7,
            result: checked_page(&exact, None, page(0, 1, vec![row(1)])),confirmed_withdrawal:false,
        };
        let mut other = exact.clone();
        other.view.reader_visit += 1;
        assert!(receipt().into_current(Some((&other, 7))).is_none());
        assert!(receipt().into_current(Some((&exact, 8))).is_none());
        other = exact.clone();
        other.view.login_generation += 1;
        assert!(receipt().into_current(Some((&other, 7))).is_none());
        other = exact.clone();
        other.view.access_generation += 1;
        assert!(receipt().into_current(Some((&other, 7))).is_none());
        assert_eq!(receipt().into_current(Some((&exact, 7))).unwrap().unwrap().comments[0].id, 1);
    }
}
