//! The store's discovery queue and follow controls, adapted from upstream
//! work by `madonchik123` (PR #62 `731cef2`): a dozen games picked for you,
//! gone through one at a time, like Steam's.

use model::{AppId, SteamId};
use net::Connection;

// Serialise mutations/reads to Steam's one queue on this transport.
// Dropping a UI token doesn't undo a rebuild which was already submitted;
// wait for that operation before the next same-transport read.
#[derive(Clone,Default)]
pub(crate) struct QueueReadLane(std::sync::Arc<QueueReadLaneInner>);
#[derive(Default)]
struct QueueReadLaneInner {
    retired:std::sync::atomic::AtomicBool,
    serial:tokio::sync::Mutex<()>,
}
impl QueueReadLane {
    pub(crate) fn is_live(&self)->bool {
        !self.0.retired.load(std::sync::atomic::Ordering::Acquire)
    }
    pub(crate) fn retire(&mut self) {
        self.0.retired.store(true,std::sync::atomic::Ordering::Release);
        *self=Self::default();
    }
    pub(crate) async fn serial(&self)->tokio::sync::MutexGuard<'_,()> {
        self.0.serial.lock().await
    }
}

#[cfg(test)]
#[test]
fn w43_discovery_lane_retirement_does_not_revive_old_transport() {
    let mut lane=QueueReadLane::default();
    let old=lane.clone();
    assert!(old.is_live());
    lane.retire();
    assert!(!old.is_live());
    assert!(lane.is_live());
}

/// Shared admission for native scoped queue commands and their companion receipt.
pub(crate) fn scoped_queue_current(owner:SteamId, epoch:u64, current_owner:SteamId, current_epoch:u64,
    online:bool, request:&std::sync::Weak<()>) -> bool {
    online && owner!=0 && epoch!=0 && owner==current_owner && epoch==current_epoch && request.strong_count()!=0
}

#[cfg(test)]
#[test]
fn w43_discovery_queue_scoped_identity_and_lifetime() {
    let token=std::sync::Arc::new(());
    let request=std::sync::Arc::downgrade(&token);
    assert!(scoped_queue_current(7,9,7,9,true,&request));
    for (owner,epoch,live) in [(8,9,true),(7,10,true),(7,9,false),(0,9,true),(7,0,true)] {
        assert!(!scoped_queue_current(7,9,owner,epoch,live,&request));
    }
    drop(token);
    assert!(!scoped_queue_current(7,9,7,9,true,&request));
}

#[cfg(test)]
#[test]
fn m49d_discovery_dropped_view_does_not_let_retry_overtake_live_lane() {
    use std::future::Future as _;
    use std::sync::Arc;
    use std::task::{Context, Poll, Waker};

    let mut lane = QueueReadLane::default();
    let old = lane.clone();
    let retry_lane = lane.clone();
    let old_view = Arc::new(());
    let old_request = Arc::downgrade(&old_view);
    let retry_view = Arc::new(());
    let retry_request = Arc::downgrade(&retry_view);
    let mut cx = Context::from_waker(Waker::noop());
    let mut in_flight = std::pin::pin!(old.serial());
    let Poll::Ready(guard) = in_flight.as_mut().poll(&mut cx) else {
        panic!("idle transport unexpectedly blocked");
    };

    // The page went Back, but an operation already submitted still owns
    // the transport ordering. Retrying on the same connection has to wait.
    drop(old_view);
    assert!(!scoped_queue_current(7, 11, 7, 11, true, &old_request));
    assert!(scoped_queue_current(7, 11, 7, 11, true, &retry_request));
    let mut retry = std::pin::pin!(retry_lane.serial());
    assert!(retry.as_mut().poll(&mut cx).is_pending());

    // A connection change retires that lane, not the new connection.
    // The old retry is deliberately kept alive like a delayed completion.
    lane.retire();
    assert!(!old.is_live());
    assert!(!retry_lane.is_live());
    assert!(lane.is_live());
    let mut reopened = std::pin::pin!(lane.serial());
    let Poll::Ready(new_guard) = reopened.as_mut().poll(&mut cx) else {
        panic!("fresh transport inherited an old in-flight operation");
    };
    let new_view = Arc::new(());
    let new_request = Arc::downgrade(&new_view);
    assert!(scoped_queue_current(7, 12, 7, 12, true, &new_request));
    assert!(!scoped_queue_current(7, 11, 7, 12, true, &retry_request));
    assert!(retry.as_mut().poll(&mut cx).is_pending());

    drop(guard);
    let Poll::Ready(old_retry_guard) = retry.as_mut().poll(&mut cx) else {
        panic!("released transport did not wake its queued retry");
    };
    assert!(!retry_lane.is_live(), "old waiter cannot regain authority");
    assert!(lane.is_live(), "old completion cannot retire the new transport");
    assert!(scoped_queue_current(7, 12, 7, 12, true, &new_request));
    drop(old_retry_guard);
    drop(new_guard);
}

#[cfg(test)]
#[test]
fn w43_discovery_followed_receipt_is_current_and_legacy_stays_compatible() {
    use crate::{Event,Link,State};
    let mut state=State::default();
    state.apply(&Event::LoggedIn{steam_id:7,account:"fixture".into()});
    state.apply(&Event::LaunchEpoch{owner:7,epoch:11});
    state.apply(&Event::Link(Link::Online));
    state.apply(&Event::FollowedApps(vec![1]));
    let token=std::sync::Arc::new(());
    let request=std::sync::Arc::downgrade(&token);
    let event=|owner,launch_epoch,ids| Event::DiscoveryQueueFollowedScoped{
        owner,launch_epoch,request:request.clone(),ids};
    state.apply(&event(7,10,vec![99]));
    state.apply(&event(9,11,vec![99]));
    assert!(state.followed_apps.contains(&1));
    state.apply(&event(7,11,vec![2]));
    assert!(state.followed_apps.contains(&2)&&!state.followed_apps.contains(&1));
    drop(token);
    state.apply(&event(7,11,vec![99]));
    assert!(!state.followed_apps.contains(&99));
    state.apply(&Event::FollowedApps(vec![3]));
    assert!(state.followed_apps.contains(&3));
}

/// Your discovery queue (Steam keeps it until you've been through it; with
/// `rebuild` you get a fresh one).
pub async fn queue(conn: &Connection, country: &str, rebuild: bool) -> Result<Vec<AppId>, String> {
    let owner = conn.steam_id();
    require_queue_owner(conn, owner)?;
    if rebuild {
        // Only an explicit rebuild marks the previous confirmed rows seen.
        // This source list contains unique valid IDs and a failed response
        // or skip stops immediately; no automatic retry or extra queue.
        for app_id in fetch(conn, owner, country, false).await? {
            skip_for_owner(conn, owner, app_id).await?;
        }
    }
    fetch(conn, owner, country, rebuild).await
}

/// Retain source rank, never synthesize another app or count a duplicate
/// response as an additional queue step. Shared with recommendation reads;
/// each source keeps its own rank and independent empty/failure semantics.
pub(crate) fn unique_app_ids(ids: Vec<AppId>) -> Vec<AppId> {
    let mut seen = std::collections::HashSet::new();
    ids.into_iter().filter(|id| *id != 0 && seen.insert(*id)).collect()
}
fn queue_owner_current(expected: SteamId, current: SteamId, logged_on: bool) -> bool {
    logged_on && expected != 0 && expected == current
}
fn require_queue_owner(conn: &Connection, owner: SteamId) -> Result<(), String> {
    queue_owner_current(owner, conn.steam_id(), conn.is_logged_on())
        .then_some(()).ok_or_else(|| "Discovery queue session changed. Try again.".to_owned())
}
fn decode_queue(country: &str, response: proto::CStoreGetDiscoveryQueueResponse) -> Result<Vec<AppId>, String> {
    // Legacy wire may omit country, but a positively reported different
    // region must never be presented or used to mark items seen.
    if !country.is_empty() && response.country_code.as_deref()
        .is_some_and(|reported| !reported.eq_ignore_ascii_case(country)) {
        return Err("Discovery queue region changed. Try again.".into());
    }
    let raw_nonempty = !response.appids.is_empty();
    let ids = unique_app_ids(response.appids);
    if ids.is_empty() {
        if raw_nonempty {
            return Err("Discovery queue returned no valid game identifiers. Try again.".into());
        }
        // Empty is a successful terminal queue only with explicit evidence;
        // no synthetic end or extra fetch when this bit is omitted/false.
        if response.exhausted != Some(true) {
            return Err("Discovery queue completion was not confirmed. Try again.".into());
        }
    }
    Ok(ids)
}

fn queue_request(country: &str, rebuild: bool) -> proto::CStoreGetDiscoveryQueueRequest {
    proto::CStoreGetDiscoveryQueueRequest {
        queue_type: Some(proto::EStoreDiscoveryQueueType::KEStoreDiscoveryQueueTypeNew as i32),
        country_code: (!country.is_empty()).then(|| country.to_string()),
        rebuild_queue: Some(rebuild),
        // Entry, retry, and the explicit restart's preflight only read the
        // current queue. A stale queue must not promote any of them to a write.
        rebuild_queue_if_stale: Some(rebuild),
        ..Default::default()
    }
}

async fn fetch(conn: &Connection, owner: SteamId, country: &str, rebuild: bool) -> Result<Vec<AppId>, String> {
    require_queue_owner(conn, owner)?;
    let req = queue_request(country, rebuild);
    let r: proto::CStoreGetDiscoveryQueueResponse = conn.call("Store.GetDiscoveryQueue#1", &req).await.map_err(|e| e.to_string())?;
    require_queue_owner(conn, owner)?;
    decode_queue(country, r)
}

/// Mark a game in the queue as seen (Steam's "Next in queue").
pub async fn skip(conn: &Connection, app_id: AppId) -> Result<(), String> {
    skip_for_owner(conn, conn.steam_id(), app_id).await
}

async fn skip_for_owner(conn: &Connection, owner: SteamId, app_id: AppId) -> Result<(), String> {
    require_queue_owner(conn, owner)?;
    if app_id == 0 { return Err("Invalid discovery queue item.".into()); }
    let req = proto::CStoreSkipDiscoveryQueueItemRequest {
        queue_type: Some(proto::EStoreDiscoveryQueueType::KEStoreDiscoveryQueueTypeNew as i32),
        appid: Some(app_id),
        ..Default::default()
    };
    let response = conn.call::<_, proto::CStoreSkipDiscoveryQueueItemResponse>("Store.SkipDiscoveryQueueItem#1", &req).await;
    require_queue_owner(conn, owner)?;
    match response {
        Ok(_) => Ok(()),
        // EResult::DuplicateRequest (29) means this queue item was already marked skipped (e.g. Previous -> Next).
        Err(net::Error::EResult(29, _)) => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
#[test]
fn w52_discovery_passive_read_cannot_request_rebuild() {
    use prost::Message as _;

    for country in ["", "jp"] {
        for rebuild in [false, true] {
            let wire = queue_request(country, rebuild).encode_to_vec();
            let request = proto::CStoreGetDiscoveryQueueRequest::decode(wire.as_slice()).unwrap();
            assert_eq!(request.queue_type,
                Some(proto::EStoreDiscoveryQueueType::KEStoreDiscoveryQueueTypeNew as i32));
            assert_eq!(request.country_code.as_deref(), (!country.is_empty()).then_some(country));
            assert_eq!(request.rebuild_queue, Some(rebuild));
            assert_eq!(request.rebuild_queue_if_stale, Some(rebuild));
        }
    }
}

#[cfg(test)]
#[test]
fn w52_discovery_wire_dedup_region_and_real_exhaustion() {
    let response = |ids, country: Option<&str>, exhausted| proto::CStoreGetDiscoveryQueueResponse {
        appids: ids, country_code: country.map(str::to_owned), exhausted, ..Default::default()
    };
    let ids = vec![12, 0, 42, 12, 8, 42];
    assert_eq!(decode_queue("us", response(ids.clone(), Some("US"), Some(false))).unwrap(), [12,42,8]);
    assert_eq!(decode_queue("us", response(ids.clone(), None, None)).unwrap(), [12,42,8]);
    assert_eq!(decode_queue("us", response(ids.clone(), Some("us"), Some(true))).unwrap(), [12,42,8],
        "a terminal flag does not erase real remaining items");
    assert!(decode_queue("us", response(ids, Some("jp"), Some(false))).is_err());
    assert!(decode_queue("us", response(vec![0,0], Some("us"), Some(true))).is_err());
    assert!(decode_queue("us", response(vec![], Some("us"), Some(false))).is_err());
    assert!(decode_queue("us", response(vec![], None, None)).is_err());
    assert!(decode_queue("us", response(vec![], Some("US"), Some(true))).unwrap().is_empty());
    assert!(decode_queue("us", response(vec![], Some("cn"), Some(true))).is_err());
    assert!(queue_owner_current(41,41,true));
    assert!(!queue_owner_current(41,42,true));
    assert!(!queue_owner_current(41,41,false));
    assert!(!queue_owner_current(0,0,true));
}

/// Build the form parameters for Steam's "Not interested" endpoint.
pub(crate) fn ignore_form(session_id: &str, app_id: AppId, ignore: bool) -> Vec<(&'static str, String)> {
    let mut form = vec![
        ("sessionid", session_id.to_string()),
        ("appid", app_id.to_string()),
        ("snr", "1_4_4__100".to_string()),
    ];
    if ignore {
        form.push(("ignore_reason", "0".to_string()));
    } else {
        form.push(("remove", "1".to_string()));
    }
    form
}

/// "Not interested" (or undo it): Steam stops recommending the game.
pub async fn ignore(web: &crate::market::Web, app_id: AppId, ignore: bool) -> Result<(), String> {
    let form = ignore_form(&web.session_id, app_id, ignore);
    let r = web
        .http
        .post("https://store.steampowered.com/recommended/ignorerecommendation/")
        .header("Origin", "https://store.steampowered.com")
        .header("Referer", format!("https://store.steampowered.com/app/{app_id}/"))
        .header("X-Requested-With", "XMLHttpRequest")
        .form(&form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("Steam answered {}", r.status()));
    }
    Ok(())
}

/// Games the account follows in the store.
pub async fn followed(conn: &Connection, me: SteamId) -> Result<Vec<AppId>, String> {
    let req = proto::CStoreGetGamesFollowedRequest { steamid: Some(me) };
    let r: proto::CStoreGetGamesFollowedResponse = conn.call("Store.GetGamesFollowed#1", &req).await.map_err(|e| e.to_string())?;
    Ok(r.appids)
}

/// Build the form parameters for Steam's store follow toggle endpoint.
pub(crate) fn follow_form(session_id: &str, app_id: AppId, follow: bool) -> Vec<(&'static str, String)> {
    let mut form = vec![("sessionid", session_id.to_string()), ("appid", app_id.to_string())];
    if !follow {
        form.push(("unfollow", "1".to_string()));
    }
    form
}

/// Steam returns `true` or `{"success":true}` / `{"success":1}` on `/explore/followgame/`.
pub(crate) fn parse_follow_response(v: &serde_json::Value) -> bool {
    v.as_bool() == Some(true)
        || v.get("success").and_then(|s| s.as_bool()) == Some(true)
        || v.get("success").and_then(|s| s.as_i64()) == Some(1)
}

/// Follow or unfollow a game's store hub.
pub async fn follow(web: &crate::market::Web, app_id: AppId, follow: bool) -> Result<bool, String> {
    let form = follow_form(&web.session_id, app_id, follow);
    let r = web
        .http
        .post("https://store.steampowered.com/explore/followgame/")
        .header("Origin", "https://store.steampowered.com")
        .header("Referer", format!("https://store.steampowered.com/app/{app_id}/"))
        .header("X-Requested-With", "XMLHttpRequest")
        .form(&form)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("Steam answered {}", r.status()));
    }
    let v: serde_json::Value = r.json().await.map_err(|e| e.to_string())?;
    if parse_follow_response(&v) {
        Ok(follow)
    } else {
        Err("Couldn't update follow status. Try again in a moment.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn builds_ignore_and_follow_forms() {
        let ig = ignore_form("sess", 730, true);
        assert_eq!(ig[1], ("appid", "730".to_string()));
        assert_eq!(ig[3], ("ignore_reason", "0".to_string()));
        let unig = ignore_form("sess", 730, false);
        assert_eq!(unig[3], ("remove", "1".to_string()));

        assert_eq!(follow_form("sess", 570, true), vec![("sessionid", "sess".to_string()), ("appid", "570".to_string())]);
        assert_eq!(
            follow_form("sess", 570, false),
            vec![("sessionid", "sess".to_string()), ("appid", "570".to_string()), ("unfollow", "1".to_string())]
        );
    }

    #[test]
    fn parses_follow_answers() {
        assert!(parse_follow_response(&json!(true)));
        assert!(parse_follow_response(&json!({ "success": true })));
        assert!(parse_follow_response(&json!({ "success": 1 })));
        assert!(!parse_follow_response(&json!(false)));
        assert!(!parse_follow_response(&json!({ "success": false })));
    }
}
