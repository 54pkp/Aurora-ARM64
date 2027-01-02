//! Production CM-backed game social requests. Only transport-bound session
//! dispatch calls these; result delivery is scoped to the same login/connection.
use crate::{Event, Sink};
use model::{AppId, SteamId, detail_social::{AppUserNewsEvent, AppUserNewsKind, FriendGameplay, FriendsGameplayInfo}};
use net::Connection;
use proto::{CPlayerGetFriendsGameplayInfoRequest, CPlayerGetFriendsGameplayInfoResponse,
    CPlayerPostStatusToFriendsRequest, CPlayerPostStatusToFriendsResponse,
    CPlayerGetPostedStatusRequest, CPlayerGetPostedStatusResponse};
use proto::user_news::{GetUserNewsRequest, GetUserNewsResponse, UserNewsEvent};

const MAX_FRIENDS: usize = 256;
const NEWS_COUNT: u32 = 20;
const MAX_NEWS_SCAN: usize = 256;
// SteamUI UserNews.GetUserNews#1, official filter bit flags (not wire eventtype IDs).
const NEWS_FILTER_FLAGS: u32 = 2 | 4 | 128 | 256 | 512 | 1024 | 4096 | 131072;
const MAX_STATUS_CHARS: usize = 1000;
// Bound the hydration tail independently of the initial (already timed) CM
// news call. A stuck status cannot spend the entire tail or multiply the
// usual 30s request timeout by every row in the first packet.
const NEWS_HYDRATION_BUDGET: std::time::Duration = std::time::Duration::from_secs(12);
const NEWS_STATUS_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
const NEWS_HYDRATION_FAILED: &str = "Could not load activity.";

pub(crate) fn active_language() -> String {
    crate::ipc::preferred_steam_ui_language().unwrap_or_else(|| i18n::language().steam_name()).to_owned()
}

fn language_or(raw: &str, fallback: impl FnOnce() -> String) -> String {
    let raw = raw.trim();
    // Steam's account/UI language catalogue is larger than Aurora's translated
    // shell. A canonical key captured by the request must survive a later
    // preferences change, through the CM request and its exact cache receipt.
    crate::game_language::PLATFORM.iter().copied()
        .find(|key| raw.eq_ignore_ascii_case(key))
        .or_else(|| i18n::Lang::from_code(raw).map(|lang| lang.steam_name()))
        .map(str::to_owned)
        .unwrap_or_else(fallback)
}

pub(crate) fn language(raw: &str) -> String {
    language_or(raw, active_language)
}

fn authenticated(conn: &Connection, owner: SteamId) -> bool {
    owner != 0 && conn.steam_id() == owner && conn.is_logged_on() && !conn.is_closed()
}

fn clean_friends(rows: Vec<proto::c_player_get_friends_gameplay_info_response::FriendsGameplayInfo>) -> Vec<FriendGameplay> {
    let mut seen = std::collections::HashSet::new();
    rows.into_iter().filter_map(|r| {
        // Apply the existing persona lower-bound before charging the row
        // budget too; malformed nonzero account placeholders must not hide
        // a subsequent real friend in a capped gameplay group.
        let steam_id = r.steamid.filter(|id| *id > model::account_to_steam_id(0) && seen.insert(*id))?;
        Some(FriendGameplay { steam_id, minutes_played:r.minutes_played.unwrap_or(0), minutes_played_forever:r.minutes_played_forever.unwrap_or(0) })
    }).take(MAX_FRIENDS).collect()
}

fn friends_response(r: CPlayerGetFriendsGameplayInfoResponse) -> FriendsGameplayInfo {
    FriendsGameplayInfo { in_game:clean_friends(r.in_game), played_recently:clean_friends(r.played_recently),
        played_ever:clean_friends(r.played_ever), owns:clean_friends(r.owns), in_wishlist:clean_friends(r.in_wishlist) }
}

fn gameplay_persona_candidates(info: &FriendsGameplayInfo) -> impl Iterator<Item = SteamId> + '_ {
    // Keep the request budget in the detail surface's group order. An
    // ownership-only row does not request a persona on this surface.
    [
        &info.in_game,
        &info.played_recently,
        &info.played_ever,
        &info.in_wishlist,
    ]
    .into_iter()
    .flatten()
    .map(|friend| friend.steam_id)
}

fn prioritized_persona_ids(ids: impl IntoIterator<Item = SteamId>) -> Vec<SteamId> {
    let minimum = model::account_to_steam_id(0);
    let mut seen = std::collections::HashSet::new();
    // Spend the capped budget on first occurrences in the caller's order,
    // then keep the wire payload's deterministic numeric order.
    let mut chosen: Vec<_> = ids
        .into_iter()
        .filter(|id| *id > minimum && seen.insert(*id))
        .take(MAX_FRIENDS)
        .collect();
    chosen.sort_unstable();
    chosen
}

fn request_personas(conn:&Connection, ids:impl IntoIterator<Item=SteamId>) {
    let ids = prioritized_persona_ids(ids);
    if !ids.is_empty() { let _=conn.send(net::emsg::CLIENT_REQUEST_FRIEND_DATA,&proto::CMsgClientRequestFriendData { persona_state_requested:Some(0x1fff), friends:ids }); }
}

// The exact request AppID belongs to this completion, not the currently
// visible page. Both the read and persona tail share the same live authority.
async fn friends_job<A, F, R, P, S>(owner: SteamId, app_id: AppId,
    authority: A, fetch: F, personas: P, emit: S)
where A: Fn() -> bool,
    F: FnOnce(CPlayerGetFriendsGameplayInfoRequest) -> R,
    R: std::future::Future<Output = Result<CPlayerGetFriendsGameplayInfoResponse, net::Error>>,
    P: FnOnce(&FriendsGameplayInfo), S: FnOnce(Event),
{
    let result = if app_id == 0 || !authority() { Err("Detail session unavailable".into()) } else {
        fetch(CPlayerGetFriendsGameplayInfoRequest { appid: Some(app_id), ..Default::default() })
            .await.map(friends_response).map_err(|e| e.to_string())
    };
    if !authority() { return; }
    if let Ok(r) = &result { personas(r); }
    // The synchronous persona-send tail can observe a closed transport.
    // Do not publish the gameplay result after that authority was retired.
    if !authority() { return; }
    emit(Event::DetailFriendsGameplay { owner, app_id, result });
}

pub(crate) async fn load_friends(conn:Connection, owner:SteamId, app_id:AppId, sink:Sink) {
    friends_job(owner, app_id, || authenticated(&conn,owner),
        |request| {
            let conn = &conn;
            async move { conn.call::<_, CPlayerGetFriendsGameplayInfoResponse>(
                "Player.GetFriendsGameplayInfo#1", &request).await }
        },
        |r| request_personas(&conn, gameplay_persona_candidates(r)),
        |e| sink(e),
    ).await;
}

fn event_app(event:&UserNewsEvent, app_id:AppId) -> bool {
    // GameID's low 24 bits are the native AppID; reject mod/shortcut types.
    event.gameid.is_some_and(|g| g == u64::from(app_id)) || event.appids.contains(&app_id)
}

// Shared by every news kind, before resolving any kind-specific data.
fn event_identity(event: &UserNewsEvent, app_id: AppId) -> Option<(SteamId, u64)> {
    if !event_app(event, app_id) { return None; }
    let actor = event.steamid_actor.filter(|id| *id != 0)?;
    let time = event.eventtime.filter(|time| *time != 0)?;
    Some((actor, u64::from(time)))
}

fn status_receipt(r:CPlayerGetPostedStatusResponse, app_id:AppId, actor:SteamId, post:u64) -> Option<String> {
    if r.deleted == Some(true) { return None; }
    if r.appid != Some(app_id) || r.accountid != Some(model::steam_id_to_account(actor)) || r.postid != Some(post) { return None; }
    let text = r.status_text?.trim().chars().take(MAX_STATUS_CHARS).collect::<String>();
    (!text.is_empty()).then_some(text)
}

// Wire keys identify achievements; localized/truncated display titles do not.
fn achievement_keys(event: &UserNewsEvent) -> Vec<&str> {
    let mut keys: Vec<_> = event.achievement_names.iter().map(String::as_str)
        .filter(|key| !key.is_empty()).collect();
    keys.sort_unstable();
    keys.dedup();
    keys
}

fn basic_kind(event:&UserNewsEvent, names:&std::collections::HashMap<String,String>) -> Option<AppUserNewsKind> {
    use AppUserNewsKind::*;
    match event.eventtype? {
        2 => Some(AchievementUnlocked(achievement_keys(event).into_iter().filter_map(|key| names.get(key)).take(12).cloned().collect())),
        3 => Some(ReceivedNewGame), 9 => Some(AddedGameToWishlist), 10 => Some(RecommendedGame),
        11 | 13 | 21 => Some(PostedScreenshot),
        12 | 14 => Some(PostedVideo),
        30 => Some(PlayedGameFirstTime),
        1002 => Some(PostedAnnouncement),
        _ => None,
    }
}

fn user_news_request(app_id:AppId, language:&str) -> GetUserNewsRequest {
    GetUserNewsRequest { count:Some(NEWS_COUNT), starttime:Some(0), endtime:Some(0), language:Some(language.to_owned()), filterflags:Some(NEWS_FILTER_FLAGS), filterappid:Some(app_id) }
}

#[derive(Debug, PartialEq, Eq)]
enum StatusHydration {
    Visible(String),
    NotVisible,
    Unresolved,
}

fn status_hydration(
    result: Result<CPlayerGetPostedStatusResponse, net::Error>,
    app_id: AppId,
    actor: SteamId,
    post: u64,
) -> StatusHydration {
    match result {
        Ok(reply) => status_receipt(reply, app_id, actor, post)
            .map_or(StatusHydration::NotVisible, StatusHydration::Visible),
        // Explicit inaccessible / missing post (EResult AccessDenied,
        // FileNotFound=9, NoMatch=42) is not evidence of a visible row.
        // Generic server failures, timeouts, and malformed transport replies
        // cannot establish an empty feed. Never echo the server's detail.
        Err(net::Error::EResult(net::eresult::ACCESS_DENIED | 9 | 42, _)) => {
            StatusHydration::NotVisible
        }
        Err(_) => StatusHydration::Unresolved,
    }
}

fn status_deadline(
    now: tokio::time::Instant,
    total_deadline: tokio::time::Instant,
) -> Option<tokio::time::Instant> {
    (now < total_deadline).then(|| (now + NEWS_STATUS_WAIT).min(total_deadline))
}

#[derive(Hash, PartialEq, Eq)]
enum NewsDedupKey {
    Achievement(SteamId, u64, Vec<String>),
    Other(SteamId, u64, std::mem::Discriminant<AppUserNewsKind>),
}

fn news_dedup_key(event: &UserNewsEvent, actor: SteamId, time: u64, kind: &AppUserNewsKind) -> NewsDedupKey {
    match kind {
        AppUserNewsKind::AchievementUnlocked(_) => NewsDedupKey::Achievement(
            actor, time, achievement_keys(event).into_iter().map(str::to_owned).collect(),
        ),
        _ => NewsDedupKey::Other(actor, time, std::mem::discriminant(kind)),
    }
}

async fn hydrate_news<A, F, R>(
    events: impl IntoIterator<Item = UserNewsEvent>,
    names: &std::collections::HashMap<String, String>,
    app_id: AppId,
    authority: A,
    mut fetch: F,
    deadline: tokio::time::Instant,
) -> Result<Vec<AppUserNewsEvent>, String>
where
    A: Fn() -> bool,
    F: FnMut(SteamId, u64) -> R,
    R: std::future::Future<Output = Result<CPlayerGetPostedStatusResponse, net::Error>>,
{
    let mut news = Vec::new();
    let mut seen_status = std::collections::HashSet::new();
    let mut seen_kinds = std::collections::HashSet::new();
    let mut status_fetches = 0usize;
    let mut unresolved = false;
    for event in events.into_iter().take(MAX_NEWS_SCAN) {
        if !authority() {
            return Err("Detail session unavailable".into());
        }
        let Some((actor, time)) = event_identity(&event, app_id) else { continue; };
        let kind = if event.eventtype == Some(16) {
            // Deduplicate the status identity before any secondary RPC, including
            // a row whose first hydration failed. No accidental retry of that post.
            if !seen_status.insert((actor, time)) {
                continue;
            }
            if status_fetches >= NEWS_COUNT as usize {
                // No visibility receipt exists for this eligible status.
                // Keep the RPC cap, but do not turn an unhydrated tail
                // into an authoritative empty feed.
                unresolved = true;
                continue;
            }
            // SteamUI sp.js uses eventtime as GetPostedStatus postid.
            let receipt = match status_deadline(tokio::time::Instant::now(), deadline) {
                Some(until) => {
                    status_fetches += 1;
                    tokio::time::timeout_at(until, fetch(actor, time))
                        .await
                        .unwrap_or(Err(net::Error::Timeout))
                }
                None => Err(net::Error::Timeout),
            };
            if !authority() {
                return Err("Detail session unavailable".into());
            }
            match status_hydration(receipt, app_id, actor, time) {
                StatusHydration::Visible(text) => Some(AppUserNewsKind::UserStatus(text)),
                StatusHydration::NotVisible => None,
                StatusHydration::Unresolved => {
                    unresolved = true;
                    None
                }
            }
        } else {
            // Preserve ordinary rows even after the status budget expires.
            let Some(kind) = basic_kind(&event, names) else { continue; };
            if !seen_kinds.insert(news_dedup_key(&event, actor, time, &kind)) {
                continue;
            }
            Some(kind)
        };
        if let Some(kind) = kind {
            news.push(AppUserNewsEvent { app_id, actor, time, kind });
            if news.len() >= NEWS_COUNT as usize {
                break;
            }
        }
    }
    if !authority() {
        return Err("Detail session unavailable".into());
    }
    // Empty is authoritative only when every eligible row was resolved or
    // ruled invisible. A genuine mixed feed must not lose its valid rows.
    if news.is_empty() && unresolved {
        return Err(NEWS_HYDRATION_FAILED.into());
    }
    news.sort_by_key(|r| std::cmp::Reverse(r.time));
    Ok(news)
}

async fn user_news(conn:&Connection, owner:SteamId, app_id:AppId, language:&str) -> Result<Vec<AppUserNewsEvent>,String> {
    if app_id == 0 || !authenticated(conn,owner) { return Err("Detail session unavailable".into()); }
    let req=user_news_request(app_id,language);
    let response=conn.call::<_,GetUserNewsResponse>("UserNews.GetUserNews#1", &req).await.map_err(|e|e.to_string())?;
    let names:std::collections::HashMap<_,_> = response.achievement_display_data.into_iter().filter(|r|r.appid==Some(app_id)).flat_map(|r|r.achievements).take(512).filter_map(|r|Some((r.name?,r.display_name?.chars().take(160).collect()))).collect();
    hydrate_news(
        response.news,
        &names,
        app_id,
        || authenticated(conn, owner),
        |actor, time| async move {
            conn.call::<_, CPlayerGetPostedStatusResponse>(
                "Player.GetPostedStatus#1",
                &CPlayerGetPostedStatusRequest { steamid: Some(actor), postid: Some(time) },
            ).await
        },
        tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
    ).await
}

/// One immutable local read generation. Both the actor launch epoch (which
/// rotates on login and CM reconnect) and the exact cache key survive hydration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetailNewsRead {
    pub(crate) owner: SteamId,
    pub(crate) epoch: u64,
    pub(crate) app_id: AppId,
    pub(crate) language: String,
    generation: u64,
}

impl DetailNewsRead {
    pub(crate) fn issue(owner: SteamId, epoch: u64, app_id: AppId, language: String) -> Option<Self> {
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if owner == 0 || epoch == 0 || app_id == 0 || language.is_empty() { return None; }
        // Never reuse a number even if a State is replaced, or on wraparound.
        let generation = NEXT.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).ok()?;
        Some(Self { owner, epoch, app_id, language, generation })
    }

    pub(crate) fn matches(&self, owner: SteamId, epoch: u64, app_id: AppId, language: &str) -> bool {
        self.generation != 0 && self.owner != 0 && self.epoch != 0 && self.app_id != 0
            && self.owner == owner && self.epoch == epoch && self.app_id == app_id
            && self.language == language
    }
}

pub(crate) async fn load_news(conn:Connection, read:DetailNewsRead, sink:Sink) {
    // The canonical language captured at admission must not be re-read from
    // preferences after the worker has been scheduled.
    let result=user_news(&conn,read.owner,read.app_id,&read.language).await;
    if !authenticated(&conn,read.owner) {return;}
    if let Ok(r)=&result {request_personas(&conn,r.iter().map(|n|n.actor));}
    sink(Event::DetailUserNews { read, result });
}

use crate::feed::StatusPostReceipt;

fn fallback_allowed(error: &net::Error) -> bool {
    // Only a proven unsupported method can choose the Web route. Access
    // denied, lost session, generic failure, timeout and transport errors
    // never become permission to post through another channel.
    matches!(error, net::Error::EResult(code, detail)
        if *code == net::eresult::FAIL
            && ["unsupported", "not implemented", "method not found", "unknown method"]
                .iter().any(|s| detail.trim().eq_ignore_ascii_case(s)))
}

#[derive(Debug, PartialEq, Eq)]
enum NativePostReceipt {
    Terminal(StatusPostReceipt),
    MethodUnavailable,
}

fn native_post_receipt(result: Result<net::Packet, net::Error>) -> NativePostReceipt {
    use NativePostReceipt as N;
    use StatusPostReceipt as R;
    let Ok(packet) = result else { return N::Terminal(R::unknown()); };
    if packet.emsg != net::emsg::SERVICE_METHOD_RESPONSE {
        return N::Terminal(R::unknown());
    }
    // PostStatusToFriends has an empty protobuf response. Its actual
    // correlated CM job reply must contain an explicit EResult OK and
    // successfully decode; a missing header default is not a receipt.
    let Some(code) = packet.header.eresult else { return N::Terminal(R::unknown()); };
    if code == net::eresult::OK {
        return N::Terminal(if packet.body::<CPlayerPostStatusToFriendsResponse>().is_ok() {
            R::Confirmed
        } else { R::unknown() });
    }
    if fallback_allowed(&net::Error::EResult(code, packet.header.error_message().to_owned())) {
        return N::MethodUnavailable;
    }
    match code {
        net::eresult::ACCESS_DENIED | net::eresult::INVALID_PASSWORD | net::eresult::EXPIRED
        | net::eresult::LOGGED_IN_ELSEWHERE | net::eresult::LOGON_SESSION_REPLACED
        | net::eresult::ACCOUNT_LOGON_DENIED | net::eresult::INVALID_LOGIN_AUTH_CODE
        | net::eresult::NEED_TWO_FACTOR | net::eresult::TWO_FACTOR_MISMATCH | 21 | 24 | 26 =>
            N::Terminal(R::session_changed()),
        net::eresult::RATE_LIMIT_EXCEEDED | net::eresult::LOGIN_THROTTLED =>
            N::Terminal(R::rejected("Steam is limiting status updates.")),
        8 | 17 | 25 => N::Terminal(R::rejected("Steam rejected the status update.")),
        _ => N::Terminal(R::unknown()),
    }
}

// One CM attempt, one genuinely unavailable-method fallback, never
// re-submit an unknown or authority-rejected post.
async fn one_native_status<A, N, NF, W, WF>(authority: A, native: N, web: W) -> StatusPostReceipt
where A: Fn() -> bool, N: FnOnce() -> NF,
    NF: std::future::Future<Output = NativePostReceipt>,
    W: FnOnce() -> WF, WF: std::future::Future<Output = StatusPostReceipt>,
{
    use StatusPostReceipt as R;
    if !authority() { return R::session_changed(); }
    let result = native().await;
    match result {
        NativePostReceipt::Terminal(receipt) => {
            if authority() { receipt } else { R::unknown() }
        }
        NativePostReceipt::MethodUnavailable => {
            if !authority() { return R::session_changed(); }
            let receipt = web().await;
            if authority() { receipt } else { R::unknown() }
        }
    }
}

/// Typed result, available for the W30 actor/draft submission ticket.
/// No event emission or cache refresh in this primitive.
pub(crate) async fn post_status_receipt_with<A: Fn() -> bool>(
    conn: &Connection, owner: SteamId, app_id: AppId, status_text: &str, refresh: &str,
    web: &crate::market::WebCache, authority: A,
) -> StatusPostReceipt
{
    use StatusPostReceipt as R;
    let text = status_text.trim();
    if app_id == 0 || text.is_empty() || text.chars().count() > MAX_STATUS_CHARS {
        return R::rejected("Status is empty, too long, or the game is unavailable.");
    }
    let live = || authenticated(conn, owner) && authority();
    one_native_status(
        &live,
        || async {
            if !live() { return NativePostReceipt::Terminal(R::session_changed()); }
            let req = CPlayerPostStatusToFriendsRequest { appid: Some(app_id), status_text: Some(text.to_owned()) };
            let header = proto::CMsgProtoBufHeader {
                target_job_name: Some("Player.PostStatusToFriends#1".into()), ..Default::default()
            };
            // Use the authenticated service message explicitly, never the
            // NON_AUTHED route that call_packet can choose after logout.
            native_post_receipt(conn.request_with(net::emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, &req).await)
        },
        || async {
            if !live() { return R::session_changed(); }
            // Cache acquisition may await; re-check current actual login
            // and exact Web owner immediately before the sole POST.
            match crate::market::web(conn, owner, refresh, web).await {
                Ok(session) if live() && session.me == owner =>
                    crate::feed::post_status_receipt_with(&session, owner, text, app_id, &live).await,
                _ => R::session_changed(),
            }
        },
    ).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn persona_fixture(steam_ids: impl IntoIterator<Item = SteamId>) -> Vec<FriendGameplay> {
        steam_ids
            .into_iter()
            .map(|steam_id| FriendGameplay {
                steam_id,
                minutes_played: 0,
                minutes_played_forever: 0,
            })
            .collect()
    }

    #[test]
    fn w52_persona_budget_keeps_playing_and_recent_before_smaller_ids() {
        let id = model::account_to_steam_id;
        let playing = id(10_000);
        let recent = id(20_000);
        let friends = FriendsGameplayInfo {
            in_game: persona_fixture([playing]),
            played_recently: persona_fixture([recent]),
            played_ever: persona_fixture((1..=256).rev().map(id)),
            ..Default::default()
        };
        // Sorting all 258 first discards playing and recent. The selected
        // historical rows are the first 254 of the reversed source group.
        let expected: Vec<_> = (3..=256).map(id).chain([playing, recent]).collect();
        assert_eq!(expected.len(), MAX_FRIENDS);
        assert_eq!(
            prioritized_persona_ids(gameplay_persona_candidates(&friends)),
            expected,
        );
    }

    #[test]
    fn w52_persona_budget_dedups_across_groups_before_counting() {
        let id = model::account_to_steam_id;
        let friends = FriendsGameplayInfo {
            in_game: persona_fixture((1..=253).map(id)),
            played_recently: persona_fixture([id(1), id(800)]),
            played_ever: persona_fixture([id(800), id(2), id(700)]),
            owns: persona_fixture([id(999)]),
            in_wishlist: persona_fixture([id(700), id(3), id(900), id(254)]),
        };
        let expected: Vec<_> = (1..=253)
            .map(id)
            .chain([id(700), id(800), id(900)])
            .collect();
        assert_eq!(expected.len(), MAX_FRIENDS);
        assert_eq!(
            prioritized_persona_ids(gameplay_persona_candidates(&friends)),
            expected,
        );
    }

    #[test]
    fn w52_persona_budget_ignores_invalid_and_ownership_only_rows() {
        let id = model::account_to_steam_id;
        let minimum = id(0);
        let mut friends = FriendsGameplayInfo {
            in_game: persona_fixture([0, minimum - 1]),
            played_recently: persona_fixture([minimum]),
            owns: persona_fixture([id(999)]),
            ..Default::default()
        };
        assert!(prioritized_persona_ids(gameplay_persona_candidates(&friends)).is_empty());
        assert!(prioritized_persona_ids(std::iter::empty()).is_empty());

        friends.in_game.extend(persona_fixture([id(3)]));
        friends.in_wishlist = persona_fixture([minimum, id(1), id(3)]);
        assert_eq!(
            prioritized_persona_ids(gameplay_persona_candidates(&friends)),
            vec![id(1), id(3)],
        );
    }

    #[test]
    fn w52_persona_budget_does_not_consume_beyond_a_full_request() {
        let ids = (1..=MAX_FRIENDS as u32)
            .rev()
            .map(model::account_to_steam_id);
        let actual = prioritized_persona_ids(
            ids.chain(std::iter::once_with(|| panic!("full persona budget must stop consuming"))),
        );
        assert_eq!(
            actual,
            (1..=MAX_FRIENDS as u32)
                .map(model::account_to_steam_id)
                .collect::<Vec<_>>(),
        );
    }

    #[test] fn w103_post_fallback_is_only_explicit_rejection() {
        assert!(!fallback_allowed(&net::Error::EResult(15,String::new())));
        assert!(!fallback_allowed(&net::Error::EResult(24,String::new())));
        assert!(fallback_allowed(&net::Error::EResult(2,"unsupported".into())));
        assert!(!fallback_allowed(&net::Error::Timeout));
        assert!(!fallback_allowed(&net::Error::Disconnected));
        assert!(!fallback_allowed(&net::Error::EResult(2,"unknown outcome".into())));
    }
    fn w29_cm_packet(code: Option<i32>, detail: &str, body: Vec<u8>) -> net::Packet {
        net::Packet { emsg: net::emsg::SERVICE_METHOD_RESPONSE,
            header: proto::CMsgProtoBufHeader { eresult: code, error_message: Some(detail.into()), ..Default::default() },
            body }
    }

    #[test]
    fn w29_detail_status_native_requires_correlated_explicit_success_and_no_auth_fallback() {
        use NativePostReceipt as N;
        use StatusPostReceipt as R;
        assert_eq!(native_post_receipt(Ok(w29_cm_packet(Some(1), "", vec![]))), N::Terminal(R::Confirmed));
        assert!(matches!(native_post_receipt(Ok(w29_cm_packet(Some(1), "", vec![0x80]))), N::Terminal(R::Unknown { .. })));
        assert!(matches!(native_post_receipt(Ok(w29_cm_packet(None, "unsupported", vec![]))), N::Terminal(R::Unknown { .. })));
        assert_eq!(native_post_receipt(Ok(w29_cm_packet(Some(2), "unsupported", vec![]))), N::MethodUnavailable);
        for code in [15, 24, 27, 34, 84] {
            assert!(matches!(native_post_receipt(Ok(w29_cm_packet(Some(code), "unsupported", vec![]))),
                N::Terminal(R::Rejected { .. })));
        }
        for code in [2, 16, 20, 48] {
            assert!(matches!(native_post_receipt(Ok(w29_cm_packet(Some(code), "unknown outcome", vec![]))),
                N::Terminal(R::Unknown { .. })));
        }
        let mut alien = w29_cm_packet(Some(1), "", vec![]);
        alien.emsg = 0;
        assert!(matches!(native_post_receipt(Ok(alien)), N::Terminal(R::Unknown { .. })));
        for error in [net::Error::Timeout, net::Error::Disconnected] {
            assert!(matches!(native_post_receipt(Err(error)), N::Terminal(R::Unknown { .. })));
        }
    }

    #[tokio::test]
    async fn w29_detail_status_only_explicit_method_unavailability_may_send_web_once() {
        use NativePostReceipt as N;
        use StatusPostReceipt as R;
        use std::{cell::Cell, future::ready};
        for native_result in [N::Terminal(R::Confirmed), N::Terminal(R::unknown()),
            N::Terminal(R::session_changed()), N::MethodUnavailable]
        {
            let expected_web = if native_result == N::MethodUnavailable { 1 } else { 0 };
            let native_calls = Cell::new(0usize);
            let web_calls = Cell::new(0usize);
            let expected = match &native_result {
                N::Terminal(receipt) => receipt.clone(),
                N::MethodUnavailable => R::unknown(),
            };
            let result = one_native_status(|| true, || {
                native_calls.set(native_calls.get()+1); ready(native_result)
            }, || {
                web_calls.set(web_calls.get()+1); ready(R::unknown())
            }).await;
            assert_eq!(result, expected);
            assert_eq!((native_calls.get(), web_calls.get()), (1, expected_web));
        }

        let supported_web = Cell::new(0usize);
        assert_eq!(one_native_status(|| true, || ready(N::MethodUnavailable), || {
            supported_web.set(supported_web.get()+1); ready(R::Confirmed)
        }).await, R::Confirmed);
        assert_eq!(supported_web.get(), 1);

        let current = Cell::new(true);
        let native_calls = Cell::new(0usize);
        let web_calls = Cell::new(0usize);
        let result = one_native_status(|| current.get(), || {
            native_calls.set(native_calls.get()+1);
            current.set(false); // old ticket revoked while CM in flight
            ready(N::MethodUnavailable)
        }, || { web_calls.set(web_calls.get()+1); ready(R::Confirmed) }).await;
        assert!(matches!(result, R::Rejected { .. }));
        assert_eq!((native_calls.get(), web_calls.get()), (1, 0));
        let result = one_native_status(|| current.get(),
            || { native_calls.set(native_calls.get()+1); ready(N::Terminal(R::Confirmed)) },
            || { web_calls.set(web_calls.get()+1); ready(R::Confirmed) }).await;
        assert!(matches!(result, R::Rejected { .. }));
        assert_eq!((native_calls.get(), web_calls.get()), (1, 0), "retired ticket must not send again");

        current.set(true);
        let result = one_native_status(|| current.get(), || ready(N::MethodUnavailable), || {
            web_calls.set(web_calls.get()+1); current.set(false); ready(R::Confirmed)
        }).await;
        assert!(matches!(result, R::Unknown { .. }));
        assert_eq!(web_calls.get(), 1, "in-flight revocation cannot replay or confirm a new login");
    }

    #[test]
    fn w118_detail_social_news_language_keeps_platform_scope_across_dispatch() {
        use crate::{Command, Event, State};
        // No reads or writes of a real account or global preference. The
        // supplied fallback models a different setting at worker dispatch.
        for &tag in crate::game_language::PLATFORM {
            assert_eq!(language_or(tag, || panic!("valid Steam key must not read current preference")), tag);
        }
        for (alias, expected) in [(" zh-CN ", "schinese"), ("EN-us", "english"), ("German", "german")] {
            assert_eq!(language_or(alias, || panic!("known alias")), expected);
        }
        assert_eq!(language_or("../invalid", || "french".into()), "french");

        let mut state = State::default();
        state.apply(&Event::LoggedIn { steam_id: 100, account: "fixture-owner".into() });
        state.apply(&Event::LaunchEpoch { owner: 100, epoch: 1 });
        let commands = state.request_detail_social(42, "japanese");
        let [Command::LoadFriendsGameplayInfo { app_id: 42 },
            Command::LoadAppUserNews { app_id: 42, language: captured, read }] = commands.as_slice()
            else { panic!("detail must queue the exact platform language"); };
        assert_eq!(captured, "japanese");
        assert!(matches!(state.app_user_news.get(&(42, captured.clone())), Some(None)));
        let dispatched = language_or(captured, || "french".into());
        let wire = user_news_request(42, &dispatched);
        assert_eq!(wire.language.as_deref(), Some("japanese"));
        assert_eq!(wire.filterappid, Some(42));
        assert!(read.matches(100, 1, 42, &dispatched));
        state.apply(&Event::DetailUserNews { read: read.clone(), result: Ok(vec![]) });
        assert!(matches!(state.app_user_news.get(&(42, "japanese".into())), Some(Some(Ok(events))) if events.is_empty()));
        assert!(state.request_detail_social(42, "japanese").is_empty());

        let other = state.request_detail_social(42, "french");
        assert!(matches!(other.as_slice(), [Command::LoadAppUserNews { app_id: 42, language, .. }] if language == "french"));
        assert!(matches!(state.app_user_news.get(&(42, "french".into())), Some(None)));
        // A stale owner's receipt must not complete the new key.
        let Command::LoadAppUserNews { read, .. } = &other[0] else { panic!("missing read"); };
        state.apply(&Event::DetailUserNews {
            read: DetailNewsRead { owner: 101, ..read.clone() }, result: Ok(vec![]),
        });
        assert!(matches!(state.app_user_news.get(&(42, "french".into())), Some(None)));
    }

    fn news_read(command: crate::Command) -> DetailNewsRead {
        let crate::Command::LoadAppUserNews { app_id, language, read } = command
            else { panic!("expected a Detail read, not another operation"); };
        assert!(read.matches(read.owner, read.epoch, app_id, &language));
        read
    }

    fn fixture_news_state() -> crate::State {
        use crate::Event;
        let mut s = crate::State::default();
        s.apply(&Event::LoggedIn { steam_id: 100, account: "fixture-owner".into() });
        s.apply(&Event::LaunchEpoch { owner: 100, epoch: 8 });
        s
    }

    fn fixture_news(app_id: AppId, when: u64) -> Vec<AppUserNewsEvent> {
        vec![AppUserNewsEvent {
            app_id, actor: 100, time: when,
            kind: AppUserNewsKind::UserStatus("synthetic activity".into()),
        }]
    }

    #[test]
    fn w52_detail_status_refresh_retires_older_success_and_error_on_same_key() {
        use crate::{Command, Event};
        for old_fails in [false, true] {
            for old_first in [false, true] {
                for fresh_fails in [false, true] {
                    let mut s = fixture_news_state();
                    let key = (42, "english".to_owned());
                    let initial = s.request_detail_social(42, "english").into_iter()
                        .find(|c| matches!(c, Command::LoadAppUserNews { .. })).unwrap();
                    let r1 = news_read(initial);
                    // Same helper invoked by the actual confirmed-post branch
                    // and explicit failed-feed Retry; R1 is still pending.
                    let r2 = news_read(s.refresh_app_user_news(42, "english").unwrap());
                    assert_ne!(r1, r2);
                    assert!(r2.generation > r1.generation);
                    let old = Event::DetailUserNews { read: r1, result: if old_fails {
                        Err("old failure".into())
                    } else { Ok(fixture_news(42, 1)) }};
                    let expected = if fresh_fails { Err("current read failed".into()) } else { Ok(fixture_news(42, 2)) };
                    let fresh = Event::DetailUserNews { read: r2.clone(), result: expected.clone() };
                    assert!(s.request_detail_social(42, "english").is_empty());
                    if old_first {
                        s.apply(&old);
                        assert_eq!(s.app_user_news.get(&key), Some(&None));
                    }
                    s.apply(&fresh);
                    s.apply(&old);
                    // Even a duplicate current ticket cannot overwrite its
                    // already accepted terminal receipt with a different result.
                    s.apply(&Event::DetailUserNews { read: r2, result: Err("duplicate".into()) });
                    assert_eq!(s.app_user_news.get(&key), Some(&Some(expected)));
                    assert!(s.detail_news_pending.is_empty());
                    assert!(s.request_detail_social(42, "english").is_empty());
                    if fresh_fails {
                        let retry = news_read(s.refresh_app_user_news(42, "english").unwrap());
                        s.apply(&fresh);
                        assert_eq!(s.app_user_news.get(&key), Some(&None));
                        s.apply(&Event::DetailUserNews { read: retry, result: Ok(fixture_news(42, 3)) });
                        assert_eq!(s.app_user_news.get(&key), Some(&Some(Ok(fixture_news(42, 3)))));
                    }
                }
            }
        }
    }

    #[test]
    fn w52_confirmed_post_news_refresh_only_replaces_its_registered_app_and_language() {
        use crate::Event;
        // The actual confirmed-post UI calls this State API. Other cached
        // titles or language surfaces remain independent of its readback.
        let mut s = fixture_news_state();
        let old = news_read(s.refresh_app_user_news(42, "english").unwrap());
        let french = news_read(s.refresh_app_user_news(42, "french").unwrap());
        let other = news_read(s.refresh_app_user_news(43, "english").unwrap());
        s.apply(&Event::DetailUserNews { read: french, result: Ok(fixture_news(42, 4)) });
        s.apply(&Event::DetailUserNews { read: other, result: Ok(fixture_news(43, 5)) });
        let latest = news_read(s.refresh_app_user_news(42, "ENGLISH").unwrap());
        assert!(latest.matches(100, 8, 42, "english"));
        assert!(latest.generation > old.generation);
        assert_eq!(s.detail_news_pending.len(), 1);
        assert_eq!(s.detail_news_pending.get(&(42, "english".into())), Some(&latest));
        assert_eq!(s.app_user_news.get(&(42, "english".into())), Some(&None));
        assert_eq!(s.app_user_news.get(&(42, "french".into())), Some(&Some(Ok(fixture_news(42, 4)))));
        assert_eq!(s.app_user_news.get(&(43, "english".into())), Some(&Some(Ok(fixture_news(43, 5)))));
        s.apply(&Event::DetailUserNews { read: old, result: Ok(fixture_news(42, 1)) });
        assert_eq!(s.app_user_news.get(&(42, "english".into())), Some(&None));
        s.apply(&Event::DetailUserNews { read: latest, result: Ok(fixture_news(42, 2)) });
        assert_eq!(s.app_user_news.get(&(42, "english".into())), Some(&Some(Ok(fixture_news(42, 2)))));
        assert_eq!(s.app_user_news.get(&(42, "french".into())), Some(&Some(Ok(fixture_news(42, 4)))));
        assert_eq!(s.app_user_news.get(&(43, "english".into())), Some(&Some(Ok(fixture_news(43, 5)))));
        assert!(s.detail_news_pending.is_empty());
    }

    #[test]
    fn m49r_revisit_refresh_retires_only_the_replaced_activity_lease() {
        use crate::Event;
        let mut s = fixture_news_state();
        let a = news_read(s.refresh_app_user_news(42, "english").unwrap());
        let b = news_read(s.refresh_app_user_news(43, "english").unwrap());
        s.apply(&Event::DetailUserNews { read: a.clone(), result: Ok(fixture_news(42, 1)) });
        let retained_a = s.detail_news_snapshot(42, "english").unwrap().clone();
        assert!(retained_a.is_live());

        // B's response may arrive after the UI returns to A, but revoking A's
        // old evidence must not revoke B's independent in-flight read.
        let a2 = news_read(s.refresh_app_user_news(42, "english").unwrap());
        assert!(!retained_a.is_live());
        assert!(s.detail_news_snapshot(42, "english").is_none());
        s.apply(&Event::DetailUserNews { read: a.clone(), result: Ok(fixture_news(42, 9)) });
        assert!(s.detail_news_snapshot(42, "english").is_none());
        s.apply(&Event::DetailUserNews { read: b, result: Ok(fixture_news(43, 2)) });
        let retained_b = s.detail_news_snapshot(43, "english").unwrap().clone();

        s.apply(&Event::DetailUserNews { read: a2, result: Ok(fixture_news(42, 3)) });
        let next_a = s.detail_news_snapshot(42, "english").unwrap();
        assert!(next_a.is_live() && retained_b.is_live());
        assert_ne!(next_a.serial, retained_a.serial);
        assert_eq!(s.detail_news_snapshot(43, "english").unwrap().serial, retained_b.serial);
        s.apply(&Event::DetailUserNews { read: a, result: Err("late synthetic failure".into()) });
        assert_eq!(s.app_user_news.get(&(42, "english".into())), Some(&Some(Ok(fixture_news(42, 3)))));
        assert_eq!(s.app_user_news.get(&(43, "english".into())), Some(&Some(Ok(fixture_news(43, 2)))));
    }

    #[test]
    fn w52_detail_news_rejects_mismatched_key_and_transport_or_login_before_readback() {
        use crate::{Event, Link};
        let mut s = fixture_news_state();
        let key = (42, "english".to_owned());
        let r1 = news_read(s.refresh_app_user_news(42, "english").unwrap());
        let french = news_read(s.refresh_app_user_news(42, "french").unwrap());
        let other_app = news_read(s.refresh_app_user_news(43, "english").unwrap());
        for wrong in [
            DetailNewsRead { app_id: 43, ..r1.clone() },
            DetailNewsRead { language: "french".into(), ..r1.clone() },
            DetailNewsRead { owner: 101, ..r1.clone() },
            DetailNewsRead { epoch: 7, ..r1.clone() },
        ] {
            s.apply(&Event::DetailUserNews { read: wrong, result: Ok(vec![]) });
        }
        assert_eq!(s.app_user_news.get(&key), Some(&None));
        assert_eq!(s.app_user_news.get(&(42, "french".into())), Some(&None));
        assert_eq!(s.app_user_news.get(&(43, "english".into())), Some(&None));
        assert!(!r1.matches(100, 9, 42, "english"));
        assert!(!r1.matches(100, 8, 43, "english"));
        assert!(!r1.matches(100, 8, 42, "french"));
        s.apply(&Event::DetailUserNews { read: french, result: Ok(fixture_news(42, 4)) });
        s.apply(&Event::DetailUserNews { read: other_app, result: Ok(fixture_news(43, 5)) });
        assert_eq!(s.app_user_news.get(&(42, "french".into())), Some(&Some(Ok(fixture_news(42, 4)))));
        assert_eq!(s.app_user_news.get(&(43, "english".into())), Some(&Some(Ok(fixture_news(43, 5)))));
        assert_eq!(s.app_user_news.get(&key), Some(&None));

        s.apply(&Event::Link(Link::Reconnecting { attempt: 1, retry_in: 5 }));
        assert!(s.app_user_news.is_empty());
        assert!(s.refresh_app_user_news(42, "english").is_none());
        s.apply(&Event::Link(Link::Online)); // no newly published actor epoch yet
        assert!(s.refresh_app_user_news(42, "english").is_none());
        s.apply(&Event::DetailUserNews { read: r1.clone(), result: Ok(fixture_news(42, 1)) });
        assert!(s.app_user_news.is_empty());
        s.apply(&Event::LaunchEpoch { owner: 100, epoch: 9 });
        let r2 = news_read(s.refresh_app_user_news(42, "english").unwrap());
        s.apply(&Event::DetailUserNews { read: r1, result: Err("old transport".into()) });
        assert_eq!(s.app_user_news.get(&key), Some(&None));

        // The next login may be the same account, or a different one.
        s.apply(&Event::LoggedIn { steam_id: 100, account: "fixture-owner".into() });
        assert!(s.refresh_app_user_news(42, "english").is_none());
        s.apply(&Event::LaunchEpoch { owner: 100, epoch: 10 });
        let r3 = news_read(s.refresh_app_user_news(42, "english").unwrap());
        s.apply(&Event::DetailUserNews { read: r2, result: Ok(fixture_news(42, 2)) });
        assert_eq!(s.app_user_news.get(&key), Some(&None));
        s.apply(&Event::LoggedIn { steam_id: 101, account: "fixture-other".into() });
        s.apply(&Event::LaunchEpoch { owner: 101, epoch: 11 });
        let current = news_read(s.refresh_app_user_news(42, "english").unwrap());
        s.apply(&Event::DetailUserNews { read: r3, result: Err("old owner".into()) });
        assert_eq!(s.app_user_news.get(&key), Some(&None));
        s.apply(&Event::DetailUserNews { read: current, result: Ok(vec![]) });
        assert_eq!(s.app_user_news.get(&key), Some(&Some(Ok(vec![]))));
    }

    #[test]
    fn w52_detail_news_cache_eviction_does_not_restore_old_pending_generation() {
        use crate::Event;
        let mut s = fixture_news_state();
        let first = news_read(s.refresh_app_user_news(1, "english").unwrap());
        for app in 2..=33 {
            let _ = news_read(s.refresh_app_user_news(app, "english").unwrap());
        }
        assert_eq!(s.app_user_news.len(), 32);
        assert_eq!(s.detail_news_pending.len(), 32);
        let key = (1, "english".to_owned());
        assert!(!s.app_user_news.contains_key(&key));
        s.apply(&Event::DetailUserNews { read: first.clone(), result: Ok(fixture_news(1, 1)) });
        assert!(!s.app_user_news.contains_key(&key));
        let latest = news_read(s.refresh_app_user_news(1, "english").unwrap());
        s.apply(&Event::DetailUserNews { read: first, result: Err("evicted read".into()) });
        assert_eq!(s.app_user_news.get(&key), Some(&None));
        s.apply(&Event::DetailUserNews { read: latest, result: Ok(fixture_news(1, 2)) });
        assert_eq!(s.app_user_news.get(&key), Some(&Some(Ok(fixture_news(1, 2)))));
        assert_eq!(s.app_user_news.len(), 32);
        assert_eq!(s.detail_news_pending.len(), 31);
    }

    fn activity_fixture(kind: u32, app: AppId, actor: SteamId, time: u32) -> UserNewsEvent {
        UserNewsEvent {
            eventtype: Some(kind),
            gameid: Some(u64::from(app)),
            steamid_actor: Some(actor),
            eventtime: Some(time),
            ..Default::default()
        }
    }

    fn status_fixture(app: AppId, actor: SteamId, post: u64, text: &str) -> CPlayerGetPostedStatusResponse {
        CPlayerGetPostedStatusResponse {
            appid: Some(app),
            accountid: Some(model::steam_id_to_account(actor)),
            postid: Some(post),
            status_text: Some(text.into()),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn w52_activity_retry_empty_transient_dedup_and_scoped_failure_receipt() {
        use crate::{Command, State};
        use std::{cell::Cell, future::ready};
        let actor = model::account_to_steam_id(1);
        let event = activity_fixture(16, 42, actor, 10);
        for error in [
            net::Error::Timeout,
            net::Error::Disconnected,
            net::Error::EResult(net::eresult::SERVICE_UNAVAILABLE, "synthetic opaque detail".into()),
            net::Error::EResult(net::eresult::FAIL, "synthetic opaque detail".into()),
        ] {
            let calls = Cell::new(0);
            let mut failure = Some(error);
            let result = hydrate_news(
                [event.clone(), event.clone()],
                &Default::default(), 42, || true,
                |who, post| {
                    assert_eq!((who, post), (actor, 10));
                    calls.set(calls.get() + 1);
                    ready(Err(failure.take().expect("only one request for duplicate")))
                },
                tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
            ).await;
            assert_eq!(calls.get(), 1);
            assert_eq!(result, Err(NEWS_HYDRATION_FAILED.into()));

            let mut state = State::default();
            state.apply(&Event::LoggedIn { steam_id: 100, account: "fixture-owner".into() });
            state.apply(&Event::LaunchEpoch { owner: 100, epoch: 1 });
            let commands = state.request_detail_social(42, "english");
            let read = commands.iter().find_map(|command| match command {
                Command::LoadAppUserNews { app_id: 42, language, read } if language == "english" => Some(read.clone()),
                _ => None,
            }).expect("current read command");
            state.apply(&Event::DetailUserNews {
                read: DetailNewsRead { owner: 101, ..read.clone() }, result: result.clone(),
            });
            assert!(matches!(state.app_user_news.get(&(42, "english".into())), Some(None)));
            state.apply(&Event::DetailUserNews { read, result });
            assert!(matches!(state.app_user_news.get(&(42, "english".into())), Some(Some(Err(msg))) if msg == NEWS_HYDRATION_FAILED));
            assert!(state.app_user_news.get(&(42, "french".into())).is_none());
        }
    }

    #[tokio::test]
    async fn w52_activity_retry_empty_explicit_invisible_is_not_a_transient_error() {
        use std::{cell::Cell, future::ready};
        let actor = model::account_to_steam_id(1);
        let mut deleted = status_fixture(42, actor, 10, "synthetic deleted");
        deleted.deleted = Some(true);
        let cases = [
            Ok(deleted),
            Ok(status_fixture(99, actor, 10, "synthetic other game")),
            Ok(status_fixture(42, model::account_to_steam_id(2), 10, "synthetic other actor")),
            Ok(status_fixture(42, actor, 11, "synthetic other post")),
            Ok(status_fixture(42, actor, 10, "   ")),
            Ok(CPlayerGetPostedStatusResponse::default()),
            Err(net::Error::EResult(net::eresult::ACCESS_DENIED, "synthetic private".into())),
            Err(net::Error::EResult(9, "synthetic missing".into())),
            Err(net::Error::EResult(42, "synthetic no match".into())),
        ];
        for case in cases {
            let mut receipt = Some(case);
            let calls = Cell::new(0);
            let result = hydrate_news(
                [activity_fixture(16, 99, actor, 10), activity_fixture(16, 42, 0, 10),
                 activity_fixture(16, 42, actor, 0), activity_fixture(16, 42, actor, 10)],
                &Default::default(), 42, || true,
                |who, post| {
                    assert_eq!((who, post), (actor, 10));
                    calls.set(calls.get() + 1);
                    ready(receipt.take().expect("only the eligible row may hydrate"))
                },
                tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
            ).await;
            assert_eq!(calls.get(), 1);
            assert_eq!(result, Ok(vec![]));
        }
    }

    #[tokio::test]
    async fn w52_activity_retry_empty_mixed_keeps_only_proven_rows_and_order() {
        use std::{cell::RefCell, future::ready};
        let actor = model::account_to_steam_id(1);
        let events = [
            activity_fixture(16, 42, actor, 50),
            activity_fixture(16, 42, actor, 40),
            activity_fixture(16, 42, actor, 50), // failed duplicate
            activity_fixture(16, 42, actor, 30), // deleted
            activity_fixture(16, 42, actor, 40), // successful duplicate
            activity_fixture(30, 42, actor, 60), // ordinary valid row
            activity_fixture(16, 99, actor, 100), // wrong app, never fetched
        ];
        let calls = RefCell::new(vec![]);
        let rows = hydrate_news(events, &Default::default(), 42, || true,
            |who, post| {
                calls.borrow_mut().push((who, post));
                ready(match post {
                    50 => Err(net::Error::Timeout),
                    40 => Ok(status_fixture(42, actor, 40, "  visible fixture  ")),
                    30 => {
                        let mut row = status_fixture(42, actor, 30, "synthetic hidden");
                        row.deleted = Some(true);
                        Ok(row)
                    }
                    _ => panic!("unscoped or duplicate hydration"),
                })
            },
            tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
        ).await.unwrap();
        assert_eq!(calls.into_inner(), vec![(actor, 50), (actor, 40), (actor, 30)]);
        assert_eq!(rows, vec![
            AppUserNewsEvent { app_id: 42, actor, time: 60, kind: AppUserNewsKind::PlayedGameFirstTime },
            AppUserNewsEvent { app_id: 42, actor, time: 40, kind: AppUserNewsKind::UserStatus("visible fixture".into()) },
        ]);
    }

    #[tokio::test]
    async fn w52_activity_retry_empty_expired_budget_and_authority_fail_closed() {
        use std::{cell::Cell, future::{pending, ready}, time::Duration};
        use tokio::time::Instant;
        let actor = model::account_to_steam_id(1);
        let event = activity_fixture(16, 42, actor, 10);
        let ordinary = activity_fixture(30, 42, actor, 20);
        let t = Instant::now();
        let limit = t + NEWS_HYDRATION_BUDGET;
        assert_eq!(status_deadline(t, limit), Some(t + NEWS_STATUS_WAIT));
        let near = limit - Duration::from_millis(1);
        assert_eq!(status_deadline(near, limit), Some(limit));
        assert_eq!(status_deadline(limit, limit), None);

        let never_fetch = |_, _| -> std::future::Ready<Result<CPlayerGetPostedStatusResponse, net::Error>> {
            panic!("exhausted global deadline must not dispatch")
        };
        assert_eq!(hydrate_news([event.clone()], &Default::default(), 42, || true, never_fetch, t).await,
            Err(NEWS_HYDRATION_FAILED.into()));
        let rows = hydrate_news([event.clone(), ordinary.clone()], &Default::default(), 42, || true, never_fetch, t).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].kind, AppUserNewsKind::PlayedGameFirstTime);

        let calls = Cell::new(0);
        let result = hydrate_news([event.clone(), activity_fixture(16, 42, actor, 11), ordinary],
            &Default::default(), 42, || true,
            |_, _| {
                calls.set(calls.get() + 1);
                pending::<Result<CPlayerGetPostedStatusResponse, net::Error>>()
            },
            Instant::now() + Duration::from_millis(10),
        ).await.unwrap();
        assert!(calls.get() <= 1, "a stuck RPC cannot restart the total clock");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].kind, AppUserNewsKind::PlayedGameFirstTime);

        let live = Cell::new(true);
        let result = hydrate_news([event, activity_fixture(16, 42, actor, 11)], &Default::default(), 42,
            || live.get(),
            |who, post| {
                live.set(false);
                ready(Ok(status_fixture(42, who, post, "synthetic stale result")))
            },
            Instant::now() + NEWS_HYDRATION_BUDGET,
        ).await;
        assert_eq!(result, Err("Detail session unavailable".into()));
    }

    #[test] fn w105_detail_social_news_request_has_complete_official_filter() {
        let req=user_news_request(70300,"schinese");
        assert_eq!(req.filterflags,Some(0x21786));
        assert_eq!(req.filterappid,Some(70300));
        assert_eq!(req.language.as_deref(),Some("schinese"));
        assert_eq!(req.count,Some(NEWS_COUNT));
        assert_eq!((req.starttime,req.endtime),(Some(0),Some(0)));
    }
    #[test]
    fn w107_detail_social_decodes_scoped_media_and_announcement_ids() {
        use AppUserNewsKind::*;
        let names = Default::default();
        for (id, kind) in [(11, PostedScreenshot), (13, PostedScreenshot), (21, PostedScreenshot),
                           (12, PostedVideo), (14, PostedVideo), (1002, PostedAnnouncement)] {
            let mut event = UserNewsEvent { eventtype: Some(id), gameid: Some(70300),
                steamid_actor: Some(123), eventtime: Some(42), ..Default::default() };
            assert_eq!(event_identity(&event, 70300), Some((123, 42)));
            assert_eq!(basic_kind(&event, &names), Some(kind));
            assert_eq!(event_identity(&event, 999), None);
            for actor in [None, Some(0)] {
                event.steamid_actor = actor;
                assert_eq!(event_identity(&event, 70300), None);
            }
            event.steamid_actor = Some(123);
            event.eventtime = Some(0);
            assert_eq!(event_identity(&event, 70300), None);
        }
    }

    #[test] fn w103_typed_news_filters_app_and_rejects_unknown_kind() {
        let mut e=UserNewsEvent{gameid:Some(70300),eventtype:Some(30),..Default::default()};
        assert!(event_app(&e,70300)); assert!(!event_app(&e,42));
        assert_eq!(basic_kind(&e,&Default::default()),Some(AppUserNewsKind::PlayedGameFirstTime));
        e.eventtype=Some(8888); assert!(basic_kind(&e,&Default::default()).is_none());
    }

    #[tokio::test]
    async fn w53_hydrate_news_does_not_truncate_after_filtered_or_deleted_prefix_and_caps_rpcs() {
        use std::{cell::Cell, future::ready};
        let actor = model::account_to_steam_id(7);
        let mut events = Vec::new();
        // 12 non-matching / invalid / unknown / deleted prefix rows before valid rows.
        for t in 1..=4 {
            events.push(activity_fixture(30, 99, actor, t)); // wrong app
        }
        events.push(activity_fixture(30, 42, 0, 5)); // invalid actor
        events.push(activity_fixture(30, 42, actor, 0)); // invalid time
        events.push(activity_fixture(8888, 42, actor, 6)); // unknown kind
        for t in 10..=14 {
            events.push(activity_fixture(16, 42, actor, t)); // deleted statuses
        }
        // 22 valid ordinary rows after the prefix; output must cap at NEWS_COUNT (20).
        for t in 100..122 {
            events.push(activity_fixture(30, 42, actor, t));
        }

        let fetches = Cell::new(0usize);
        let rows = hydrate_news(
            events,
            &Default::default(),
            42,
            || true,
            |who, post| {
                fetches.set(fetches.get() + 1);
                let mut deleted = status_fixture(42, who, post, "deleted");
                deleted.deleted = Some(true);
                ready(Ok(deleted))
            },
            tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
        )
        .await
        .unwrap();

        assert_eq!(fetches.get(), 5);
        assert_eq!(rows.len(), NEWS_COUNT as usize);
        let times: Vec<u64> = rows.iter().map(|r| r.time).collect();
        let expected_times: Vec<u64> = (100..120).rev().collect();
        assert_eq!(times, expected_times);

        // Verify GetPostedStatus RPCs are capped at NEWS_COUNT even with >20 deleted statuses,
        // while subsequent ordinary rows are still preserved.
        let mut status_flood = Vec::new();
        for t in 1..=25 {
            status_flood.push(activity_fixture(16, 42, actor, t));
        }
        status_flood.push(activity_fixture(30, 42, actor, 500));
        let rpc_count = Cell::new(0usize);
        let flood_rows = hydrate_news(
            status_flood,
            &Default::default(),
            42,
            || true,
            |who, post| {
                rpc_count.set(rpc_count.get() + 1);
                let mut deleted = status_fixture(42, who, post, "deleted");
                deleted.deleted = Some(true);
                ready(Ok(deleted))
            },
            tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
        )
        .await
        .unwrap();
        assert_eq!(rpc_count.get(), NEWS_COUNT as usize);
        assert_eq!(flood_rows.len(), 1);
        assert_eq!(flood_rows[0].time, 500);
        assert_eq!(flood_rows[0].kind, AppUserNewsKind::PlayedGameFirstTime);

        // Verify raw scan cap protects against unbounded invalid prefixes.
        let mut dos_events: Vec<_> = (1..=(MAX_NEWS_SCAN as u32 + 5))
            .map(|t| activity_fixture(30, 99, actor, t))
            .collect();
        dos_events.push(activity_fixture(30, 42, actor, 999));
        let dos_rows = hydrate_news(
            dos_events,
            &Default::default(),
            42,
            || true,
            |_, _| ready(Ok(CPlayerGetPostedStatusResponse::default())),
            tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
        )
        .await
        .unwrap();
        assert!(dos_rows.is_empty());
    }


    #[tokio::test]
    async fn m48x_activity_budget_omission_cannot_confirm_an_empty_feed() {
        use std::{cell::RefCell, future::ready};
        let app = 42;
        let actor = model::account_to_steam_id(7);
        let cap = NEWS_COUNT;
        for (has_unhydrated, has_ordinary) in [(true, false), (false, false), (true, true)] {
            let mut events: Vec<_> = (1..=cap)
                .map(|time| activity_fixture(16, app, actor, time))
                .collect();
            events.push(activity_fixture(16, app, actor, cap)); // resolved duplicate
            events.push(activity_fixture(16, app + 1, actor, cap + 1)); // foreign app
            if has_unhydrated {
                events.push(activity_fixture(16, app, actor, cap + 1));
            }
            if has_ordinary {
                events.push(activity_fixture(30, app, actor, cap + 2));
            }
            let posts = RefCell::new(Vec::new());
            let rows = hydrate_news(
                events, &Default::default(), app, || true,
                |who, post| {
                    assert_eq!(who, actor);
                    posts.borrow_mut().push(post);
                    ready(Err(net::Error::EResult(net::eresult::ACCESS_DENIED, "private fixture".into())))
                },
                tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
            ).await;
            assert_eq!(posts.into_inner(), (1..=u64::from(cap)).collect::<Vec<_>>());
            let expected = if has_ordinary {
                Ok(vec![AppUserNewsEvent {
                    app_id: app, actor, time: u64::from(cap + 2),
                    kind: AppUserNewsKind::PlayedGameFirstTime,
                }])
            } else if has_unhydrated {
                Err(NEWS_HYDRATION_FAILED.into())
            } else {
                Ok(vec![])
            };
            assert_eq!(rows, expected);
        }

        // A fresh load with the previously omitted status inside its own
        // budget can resolve it normally; the prior failure is not sticky.
        let later = cap + 1;
        let rows = hydrate_news(
            [activity_fixture(16, app, actor, later)], &Default::default(), app, || true,
            |who, post| {
                assert_eq!((who, post), (actor, u64::from(later)));
                ready(Ok(status_fixture(app, who, post, "new fixture")))
            },
            tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
        ).await;
        assert_eq!(rows, Ok(vec![AppUserNewsEvent {
            app_id: app, actor, time: u64::from(later),
            kind: AppUserNewsKind::UserStatus("new fixture".into()),
        }]));
    }

    #[tokio::test]
    async fn w53_hydrate_news_same_second_achievements_and_media_alias_dedup() {
        use std::future::ready;
        let actor = model::account_to_steam_id(9);
        let names = std::collections::HashMap::from([
            ("ACH_A".to_owned(), "First Blood".to_owned()),
            ("ACH_B".to_owned(), "Boss Slayer".to_owned()),
            ("ACH_C".to_owned(), "Speedrun".to_owned()),
        ]);

        let ach = |time: u32, list: &[&str]| UserNewsEvent {
            eventtype: Some(2),
            gameid: Some(42),
            steamid_actor: Some(actor),
            eventtime: Some(time),
            achievement_names: list.iter().map(|s| (*s).to_owned()).collect(),
            ..Default::default()
        };

        let events = vec![
            ach(200, &["ACH_A"]),
            ach(200, &["ACH_B"]),                  // same second, different achievement -> keep
            ach(200, &["ACH_A"]),                  // exact duplicate payload -> drop
            ach(200, &["ACH_A", "ACH_C"]),         // multi-achievement -> keep
            ach(200, &["ACH_C", "ACH_A", "ACH_A"]), // reordered/repeated same normalized set -> drop
            activity_fixture(11, 42, actor, 200),  // PostedScreenshot
            activity_fixture(13, 42, actor, 200),  // PostedScreenshot alias -> merge
            activity_fixture(21, 42, actor, 200),  // PostedScreenshot alias -> merge
            activity_fixture(12, 42, actor, 200),  // PostedVideo
            activity_fixture(14, 42, actor, 200),  // PostedVideo alias -> merge
            activity_fixture(16, 42, actor, 200),  // UserStatus at same second -> keep
            activity_fixture(30, 42, actor, 300),  // newer event -> sorted first
        ];

        let rows = hydrate_news(
            events,
            &names,
            42,
            || true,
            |who, post| ready(Ok(status_fixture(42, who, post, "gg"))),
            tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
        )
        .await
        .unwrap();

        assert_eq!(
            rows,
            vec![
                AppUserNewsEvent {
                    app_id: 42,
                    actor,
                    time: 300,
                    kind: AppUserNewsKind::PlayedGameFirstTime,
                },
                AppUserNewsEvent {
                    app_id: 42,
                    actor,
                    time: 200,
                    kind: AppUserNewsKind::AchievementUnlocked(vec!["First Blood".into()]),
                },
                AppUserNewsEvent {
                    app_id: 42,
                    actor,
                    time: 200,
                    kind: AppUserNewsKind::AchievementUnlocked(vec!["Boss Slayer".into()]),
                },
                AppUserNewsEvent {
                    app_id: 42,
                    actor,
                    time: 200,
                    kind: AppUserNewsKind::AchievementUnlocked(vec![
                        "First Blood".into(),
                        "Speedrun".into(),
                    ]),
                },
                AppUserNewsEvent {
                    app_id: 42,
                    actor,
                    time: 200,
                    kind: AppUserNewsKind::PostedScreenshot,
                },
                AppUserNewsEvent {
                    app_id: 42,
                    actor,
                    time: 200,
                    kind: AppUserNewsKind::PostedVideo,
                },
                AppUserNewsEvent {
                    app_id: 42,
                    actor,
                    time: 200,
                    kind: AppUserNewsKind::UserStatus("gg".into()),
                },
            ]
        );
    }


    #[test]
    fn m46r_same_rollup_ignores_repeated_wire_keys_and_arrival_order() {
        let names = std::collections::HashMap::from([
            ("A".to_owned(), "First".to_owned()),
            ("B".to_owned(), "Second".to_owned()),
        ]);
        let event = |keys: &[&str]| UserNewsEvent {
            eventtype: Some(2),
            achievement_names: keys.iter().map(|key| (*key).to_owned()).collect(),
            ..Default::default()
        };
        let expected = Some(AppUserNewsKind::AchievementUnlocked(
            vec!["First".into(), "Second".into()],
        ));
        assert_eq!(basic_kind(&event(&["B", "A", "", "B"]), &names), expected);
        assert_eq!(basic_kind(&event(&["A", "B"]), &names), expected);
    }

    #[tokio::test]
    async fn m46r_news_same_second_achievement_rollups_use_wire_keys_not_titles() {
        use std::future::ready;
        let actor = model::account_to_steam_id(7);
        let ach = |app, actor, list: &[&str]| UserNewsEvent {
            eventtype: Some(2),
            gameid: Some(u64::from(app)),
            steamid_actor: Some(actor),
            eventtime: Some(200),
            achievement_names: list.iter().map(|s| (*s).to_owned()).collect(),
            ..Default::default()
        };
        let names = std::collections::HashMap::from([
            ("ACH_A".to_owned(), "Same title".to_owned()),
            ("ACH_B".to_owned(), "Same title".to_owned()),
            ("ACH_C".to_owned(), "Third title".to_owned()),
        ]);
        let collect = |events: Vec<UserNewsEvent>| hydrate_news(
            events, &names, 42, || true,
            |_, _| ready(Ok(CPlayerGetPostedStatusResponse::default())),
            tokio::time::Instant::now() + NEWS_HYDRATION_BUDGET,
        );
        let rows = collect(vec![
            ach(42u32, actor, &["ACH_A"]),
            ach(42u32, actor, &["ACH_B"]),
            ach(42u32, actor, &["ACH_C", "ACH_A", "ACH_A"]),
            ach(42u32, actor, &["ACH_A", "ACH_C"]),
            ach(99u32, actor, &["ACH_B"]),
            ach(42u32, 0, &["ACH_B"]),
            activity_fixture(30, 42, actor, 300),
        ]).await.unwrap();
        assert_eq!(rows.len(), 4, "two same-title wire identities survive transport");
        assert_eq!(rows[0].time, 300);
        assert!(rows.iter().all(|row| row.app_id == 42 && row.actor == actor));
        assert_eq!(rows[1].kind, AppUserNewsKind::AchievementUnlocked(vec!["Same title".into()]));
        assert_eq!(rows[2].kind, rows[1].kind);
        assert_eq!(rows[3].kind, AppUserNewsKind::AchievementUnlocked(vec!["Same title".into(), "Third title".into()]));
        let refresh = collect(vec![ach(42u32, actor, &["ACH_A", "ACH_C"])]).await.unwrap();
        assert_eq!(rows[3], refresh[0], "wire order and repeats cannot change the projected rollup");
        assert!(collect(vec![ach(99u32, actor, &["ACH_A"])]).await.unwrap().is_empty());
    }

    #[test]
    fn m57h_invalid_gameplay_rows_cannot_consume_the_real_friend_budget() {
        use proto::c_player_get_friends_gameplay_info_response::FriendsGameplayInfo as Wire;
        let id = model::account_to_steam_id;
        let mut invalid: Vec<_> = (1..=MAX_FRIENDS as u64)
            .map(|steamid| Wire { steamid: Some(steamid), ..Default::default() }).collect();
        invalid.push(Wire { steamid: Some(id(0)), ..Default::default() });
        invalid.push(Wire { steamid: None, ..Default::default() });
        invalid.extend([
            Wire { steamid: Some(id(7)), minutes_played: Some(12), minutes_played_forever: Some(123) },
            Wire { steamid: Some(id(7)), minutes_played: Some(999), ..Default::default() },
            Wire { steamid: Some(id(8)), minutes_played: Some(22), ..Default::default() },
        ]);
        let info = friends_response(CPlayerGetFriendsGameplayInfoResponse {
            in_game: invalid, ..Default::default()
        });
        assert_eq!(info.in_game, vec![
            FriendGameplay { steam_id: id(7), minutes_played: 12, minutes_played_forever: 123 },
            FriendGameplay { steam_id: id(8), minutes_played: 22, minutes_played_forever: 0 },
        ]);
        assert_eq!(prioritized_persona_ids(gameplay_persona_candidates(&info)), vec![id(7), id(8)]);
        assert!(info.owns.is_empty() && info.played_recently.is_empty());
    }

    #[tokio::test]
    async fn m57h_gameplay_receipt_is_bound_to_requested_app_and_live_authority() {
        use std::{cell::{Cell, RefCell}, future::ready};
        use proto::c_player_get_friends_gameplay_info_response::FriendsGameplayInfo as Wire;
        let owner = model::account_to_steam_id(999);
        let id = model::account_to_steam_id;
        let response = |friend, played| CPlayerGetFriendsGameplayInfoResponse {
            played_recently: vec![Wire { steamid: Some(friend), minutes_played: Some(played), ..Default::default() }],
            ..Default::default()
        };
        let seen = RefCell::new(Vec::new());
        let emit = |e| {
            let Event::DetailFriendsGameplay { owner, app_id, result } = e else { panic!("wrong event"); };
            seen.borrow_mut().push((owner, app_id, result.unwrap().played_recently[0].steam_id));
        };
        let (a_tx, a_rx) = tokio::sync::oneshot::channel();
        let active_a = Cell::new(true);
        let active_b = Cell::new(true);
        let a = friends_job(owner, 42, || active_a.get(), |r| {
            assert_eq!(r.appid, Some(42));
            async { Ok(a_rx.await.unwrap()) }
        }, |rows| assert_eq!(rows.played_recently[0].steam_id, id(7)), emit);
        let b = async {
            friends_job(owner, 43, || active_b.get(), |r| {
                assert_eq!(r.appid, Some(43));
                ready(Ok(response(id(8), 9)))
            }, |rows| assert_eq!(rows.played_recently[0].steam_id, id(8)), emit).await;
            a_tx.send(response(id(7), 8)).unwrap();
        };
        tokio::join!(a, b);
        assert_eq!(*seen.borrow(), [(owner, 43, id(8)), (owner, 42, id(7))]);

        // Offline while awaiting a correlated response: no persona/ticket.
        let live = Cell::new(true);
        friends_job(owner, 42, || live.get(), |r| {
            assert_eq!(r.appid, Some(42));
            live.set(false);
            ready(Ok(response(id(7), 100)))
        }, |_| panic!("retired transport must not hydrate personas"), |_| panic!("retired transport receipt")).await;
        // Transport closes during the locally admitted persona tail. This
        // must not leak a positive terminal event after authority is gone.
        live.set(true);
        friends_job(owner, 43, || live.get(), |r| {
            assert_eq!(r.appid, Some(43));
            ready(Ok(response(id(8), 101)))
        }, |_| live.set(false), |_| panic!("persona-tail retirement must suppress receipt")).await;
        assert_eq!(seen.borrow().len(), 2);
        // Never contact a worker that is already offline.
        friends_job(owner, 43, || false, |_| -> std::future::Ready<Result<CPlayerGetFriendsGameplayInfoResponse, net::Error>> {
            panic!("offline dispatch")
        }, |_| panic!("offline personas"), |_| panic!("offline receipt")).await;
    }


}
