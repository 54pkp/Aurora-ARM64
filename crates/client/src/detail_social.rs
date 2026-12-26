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
// SteamUI UserNews.GetUserNews#1, official filter bit flags (not wire eventtype IDs).
const NEWS_FILTER_FLAGS: u32 = 2 | 4 | 128 | 256 | 512 | 1024 | 4096 | 131072;
const MAX_STATUS_CHARS: usize = 1000;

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
        let steam_id = r.steamid.filter(|id| *id != 0 && seen.insert(*id))?;
        Some(FriendGameplay { steam_id, minutes_played:r.minutes_played.unwrap_or(0), minutes_played_forever:r.minutes_played_forever.unwrap_or(0) })
    }).take(MAX_FRIENDS).collect()
}

fn friends_response(r: CPlayerGetFriendsGameplayInfoResponse) -> FriendsGameplayInfo {
    FriendsGameplayInfo { in_game:clean_friends(r.in_game), played_recently:clean_friends(r.played_recently),
        played_ever:clean_friends(r.played_ever), owns:clean_friends(r.owns), in_wishlist:clean_friends(r.in_wishlist) }
}

fn request_personas(conn:&Connection, ids:impl IntoIterator<Item=SteamId>) {
    let mut ids: Vec<_> = ids.into_iter().filter(|i| *i > model::account_to_steam_id(0)).collect();
    ids.sort_unstable(); ids.dedup(); ids.truncate(MAX_FRIENDS);
    if !ids.is_empty() { let _=conn.send(net::emsg::CLIENT_REQUEST_FRIEND_DATA,&proto::CMsgClientRequestFriendData { persona_state_requested:Some(0x1fff), friends:ids }); }
}

pub(crate) async fn load_friends(conn:Connection, owner:SteamId, app_id:AppId, sink:Sink) {
    let result = if app_id == 0 || !authenticated(&conn,owner) { Err("Detail session unavailable".into()) } else {
        conn.call::<_, CPlayerGetFriendsGameplayInfoResponse>("Player.GetFriendsGameplayInfo#1", &CPlayerGetFriendsGameplayInfoRequest { appid:Some(app_id), ..Default::default() }).await
            .map(friends_response).map_err(|e| e.to_string())
    };
    if !authenticated(&conn,owner) { return; }
    if let Ok(r)=&result { request_personas(&conn,[&r.in_game,&r.played_recently,&r.played_ever,&r.in_wishlist].into_iter().flatten().map(|f| f.steam_id)); }
    sink(Event::DetailFriendsGameplay { owner, app_id, result });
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

fn basic_kind(event:&UserNewsEvent, names:&std::collections::HashMap<String,String>) -> Option<AppUserNewsKind> {
    use AppUserNewsKind::*;
    match event.eventtype? {
        2 => Some(AchievementUnlocked(event.achievement_names.iter().filter_map(|k|names.get(k)).take(12).cloned().collect())),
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

async fn user_news(conn:&Connection, owner:SteamId, app_id:AppId, language:&str) -> Result<Vec<AppUserNewsEvent>,String> {
    if app_id == 0 || !authenticated(conn,owner) { return Err("Detail session unavailable".into()); }
    let req=user_news_request(app_id,language);
    let response=conn.call::<_,GetUserNewsResponse>("UserNews.GetUserNews#1", &req).await.map_err(|e|e.to_string())?;
    let names:std::collections::HashMap<_,_> = response.achievement_display_data.into_iter().filter(|r|r.appid==Some(app_id)).flat_map(|r|r.achievements).take(512).filter_map(|r|Some((r.name?,r.display_name?.chars().take(160).collect()))).collect();
    let mut news=Vec::new();
    let mut seen=std::collections::HashSet::new();
    for event in response.news.into_iter().take(NEWS_COUNT as usize) {
        if !authenticated(conn,owner) { return Err("Detail session unavailable".into()); }
        let Some((actor, time)) = event_identity(&event, app_id) else { continue; };
        let kind = if event.eventtype==Some(16) {
            // SteamUI sp.js uses eventtime as GetPostedStatus postid.
            let r=conn.call::<_,CPlayerGetPostedStatusResponse>("Player.GetPostedStatus#1", &CPlayerGetPostedStatusRequest { steamid:Some(actor), postid:Some(time) }).await;
            r.ok().and_then(|r|status_receipt(r,app_id,actor,time)).map(AppUserNewsKind::UserStatus)
        } else { basic_kind(&event,&names) };
        let Some(kind)=kind else {continue;};
        if seen.insert((actor,time,event.eventtype)) { news.push(AppUserNewsEvent {app_id, actor, time, kind}); }
    }
    news.sort_by_key(|r|std::cmp::Reverse(r.time));
    Ok(news)
}

pub(crate) async fn load_news(conn:Connection, owner:SteamId, app_id:AppId, requested:String, sink:Sink) {
    let language=language(&requested);
    let result=user_news(&conn,owner,app_id,&language).await;
    if !authenticated(&conn,owner) {return;}
    if let Ok(r)=&result {request_personas(&conn,r.iter().map(|n|n.actor));}
    sink(Event::DetailUserNews { owner, app_id, language, result });
}

fn fallback_allowed(error:&net::Error)->bool {
    // Only explicit server rejection; an ambiguous timeout is not permission
    // to retry the side effect through another transport.
    match error {
        net::Error::EResult(code,detail) => *code==net::eresult::ACCESS_DENIED || *code==24
            || (*code==net::eresult::FAIL && ["unsupported","not implemented","method not found","unknown method"].iter().any(|s|detail.trim().eq_ignore_ascii_case(s))),
        _ => false,
    }
}

pub(crate) async fn post_status(conn:Connection, owner:SteamId, app_id:AppId, status_text:String, requested:String,
    refresh:String, web:crate::market::WebCache, sink:Sink) {
    let language=language(&requested);
    let text=status_text.trim();
    let result=if app_id==0 || text.is_empty() || text.chars().count()>MAX_STATUS_CHARS || !authenticated(&conn,owner) {
        Err("Status is empty, too long, or the session is unavailable".into())
    } else {
        let req=CPlayerPostStatusToFriendsRequest {appid:Some(app_id),status_text:Some(text.to_owned())};
        match conn.call::<_,CPlayerPostStatusToFriendsResponse>("Player.PostStatusToFriends#1", &req).await {
            Ok(_)=>Ok(()),
            Err(e) if fallback_allowed(&e) && authenticated(&conn,owner) => match crate::market::web(&conn,owner,&refresh,&web).await {
                Ok(web) if web.me==owner && authenticated(&conn,owner) => crate::feed::post_status(&web,owner,text,app_id).await,
                _ => Err("Posting status updates is unavailable right now".into()),
            },
            Err(_) => Err("Posting status updates is unavailable right now".into()),
        }
    };
    if !authenticated(&conn,owner) {return;}
    let refresh_news=result.is_ok();
    sink(Event::DetailStatusPosted {owner,app_id,result});
    if refresh_news {load_news(conn,owner,app_id,language,sink).await;}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn w103_post_fallback_is_only_explicit_rejection() {
        assert!(fallback_allowed(&net::Error::EResult(15,String::new())));
        assert!(fallback_allowed(&net::Error::EResult(2,"unsupported".into())));
        assert!(!fallback_allowed(&net::Error::Timeout));
        assert!(!fallback_allowed(&net::Error::Disconnected));
        assert!(!fallback_allowed(&net::Error::EResult(2,"unknown outcome".into())));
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
        let commands = state.request_detail_social(42, "japanese");
        let [Command::LoadFriendsGameplayInfo { app_id: 42 },
            Command::LoadAppUserNews { app_id: 42, language: captured }] = commands.as_slice()
            else { panic!("detail must queue the exact platform language"); };
        assert_eq!(captured, "japanese");
        assert!(matches!(state.app_user_news.get(&(42, captured.clone())), Some(None)));
        let dispatched = language_or(captured, || "french".into());
        let wire = user_news_request(42, &dispatched);
        assert_eq!(wire.language.as_deref(), Some("japanese"));
        assert_eq!(wire.filterappid, Some(42));
        state.apply(&Event::DetailUserNews { owner: 100, app_id: 42, language: dispatched, result: Ok(vec![]) });
        assert!(matches!(state.app_user_news.get(&(42, "japanese".into())), Some(Some(Ok(events))) if events.is_empty()));
        assert!(state.request_detail_social(42, "japanese").is_empty());

        let other = state.request_detail_social(42, "french");
        assert!(matches!(other.as_slice(), [Command::LoadAppUserNews { app_id: 42, language }] if language == "french"));
        assert!(matches!(state.app_user_news.get(&(42, "french".into())), Some(None)));
        // A stale owner's receipt must not complete the new key.
        state.apply(&Event::DetailUserNews { owner: 101, app_id: 42, language: "french".into(), result: Ok(vec![]) });
        assert!(matches!(state.app_user_news.get(&(42, "french".into())), Some(None)));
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
}
