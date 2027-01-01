//! What the store recommends to you, from Steam's own personal sources:
//! discovery queues (built from what you play, wishlist and ignore), games
//! trending among your friends, and the tags you like most.

use model::{AppId, StoreRecommendations};
use net::Connection;
use proto::*;

/// Actions with an existing Store/Discovery backend. Preparing an action never
/// starts I/O, and a command is not proof that Steam accepted the request.
pub enum StoreManagementAction {
    LoadDiscoveryQueue,
    /// The existing backend marks the previous queue seen before rebuilding.
    /// Use only after the user explicitly chooses to start another queue.
    StartAnotherDiscoveryQueue,
    MarkDiscoveryItemSeen { app_id: AppId, request: std::sync::Weak<()> },
    SetNotInterested { app_id: AppId, ignored: bool },
    SetFollowing { app_id: AppId, following: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreManagementBlocked {
    Offline,
    StaleSession,
    InvalidItem,
    StaleQueueStep,
}

/// Bind a deferred management choice (for example, a Settings confirmation)
/// to the login under which it was made. Immediate discovery controls can
/// instead prepare a command directly against their current state snapshot.
#[derive(Clone, Copy)]
pub struct StoreManagementSession {
    owner: model::SteamId,
    launch_epoch: u64,
}

impl StoreManagementSession {
    pub fn capture(state: &crate::State) -> Result<Self, StoreManagementBlocked> {
        require_live_store(state)?;
        if state.launch_epoch == 0 {
            return Err(StoreManagementBlocked::StaleSession);
        }
        Ok(Self { owner: state.steam_id, launch_epoch: state.launch_epoch })
    }

    pub fn prepare(
        self, state: &crate::State, action: StoreManagementAction,
    ) -> Result<crate::Command, StoreManagementBlocked> {
        require_live_store(state)?;
        if self.owner != state.steam_id || self.launch_epoch != state.launch_epoch {
            return Err(StoreManagementBlocked::StaleSession);
        }
        prepare_store_management(state, action)
    }
}

fn require_live_store(state: &crate::State) -> Result<(), StoreManagementBlocked> {
    if state.account == "demo" || state.steam_id == 0 || !state.online()
        || state.phase != crate::state::Phase::LoggedIn
    {
        return Err(StoreManagementBlocked::Offline);
    }
    Ok(())
}

/// Prepare an immediate action from the live, signed-in Store surface.
/// Preference labels must follow confirmed state, and queue steps must still
/// wait for the corresponding DiscoverySkipped event.
pub fn prepare_store_management(
    state: &crate::State, action: StoreManagementAction,
) -> Result<crate::Command, StoreManagementBlocked> {
    use crate::Command;
    use StoreManagementAction as A;

    require_live_store(state)?;
    Ok(match action {
        A::LoadDiscoveryQueue => Command::LoadDiscoveryQueue {
            country: state.country.clone(), rebuild: false,
        },
        A::StartAnotherDiscoveryQueue => Command::LoadDiscoveryQueue {
            country: state.country.clone(), rebuild: true,
        },
        A::MarkDiscoveryItemSeen { app_id, .. }
        | A::SetNotInterested { app_id, .. }
        | A::SetFollowing { app_id, .. } if app_id == 0 => {
            return Err(StoreManagementBlocked::InvalidItem);
        }
        A::MarkDiscoveryItemSeen { app_id, request } => {
            if request.strong_count() == 0 {
                return Err(StoreManagementBlocked::StaleQueueStep);
            }
            Command::SkipDiscoveryQueueItem { app_id, owner: state.steam_id, request }
        }
        A::SetNotInterested { app_id, ignored } => Command::IgnoreApp { app_id, ignore: ignored },
        A::SetFollowing { app_id, following } => Command::FollowApp { app_id, follow: following },
    })
}

/// Steam's queue types (`EStoreDiscoveryQueueType`) the store shows, with
/// the shelf id the app uses for each.
pub const QUEUES: [(i32, &str); 4] = [
    (5, "ml"),         // MLRecommender: "Recommended for you"
    (11, "on_sale"),   // RecommendedOnSale
    (10, "free"),      // RecommendedFree
    (9, "coming_soon"), // RecommendedComingSoon
];

/// Scope of one recommendation read, not a cache key or an admission receipt.
#[derive(Clone, PartialEq, Eq)]
pub struct StoreRecsTicket {
    pub owner: u64,
    pub launch_epoch: u64,
    pub language: String,
    pub attempt: u64,
}

impl std::fmt::Debug for StoreRecsTicket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreRecsTicket")
            .field("attempt", &self.attempt)
            .finish_non_exhaustive()
    }
}

impl StoreRecsTicket {
    pub fn new(owner: u64, launch_epoch: u64, language: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let attempt = NEXT
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| next.checked_add(1))
            .expect("store recommendation attempt counter exhausted");
        Self { owner, launch_epoch, language: language.to_owned(), attempt }
    }
}

/// A successful empty source has its bit clear. Failed sources have no data.
/// Bits 0..=3 correspond to QUEUES in order, then friends (4) and tags (5).
#[derive(Clone)]
pub struct StoreRecsResult {
    pub data: StoreRecommendations,
    pub failed: u8,
}

impl std::fmt::Debug for StoreRecsResult {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreRecsResult")
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

pub const STORE_RECS_ALL_FAILED: u8 = 0b11_1111;
const FRIENDS_FAILED: u8 = 1 << 4;
const TAGS_FAILED: u8 = 1 << 5;
const SOURCE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

fn recommendation_owner_current(owner: u64, current: u64, logged_on: bool) -> bool {
    logged_on && owner != 0 && owner == current
}

async fn scoped_source<T>(
    conn: &Connection,
    owner: u64,
    request: impl std::future::Future<Output = net::Result<T>>,
) -> net::Result<T> {
    if !recommendation_owner_current(owner, conn.steam_id(), conn.is_logged_on()) {
        return Err(net::Error::Disconnected);
    }
    let result = tokio::time::timeout(SOURCE_TIMEOUT, request)
        .await
        .map_err(|_| net::Error::Timeout)?;
    if !recommendation_owner_current(owner, conn.steam_id(), conn.is_logged_on()) {
        return Err(net::Error::Disconnected);
    }
    result
}

fn invalid_recommendation_source() -> net::Error {
    net::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidData,
        "recommendation source contained no valid identifiers"))
}

// Preserve genuinely successful empty sources, while an entirely invalid
// nonempty source is unavailable rather than a trustworthy empty shelf.
fn normalize_recommendations<T>(
    rows: Vec<T>, mut valid_id: impl FnMut(&T) -> Option<u32>,
) -> net::Result<Vec<T>> {
    let had_rows = !rows.is_empty();
    let mut seen = std::collections::HashSet::new();
    let clean: Vec<T> = rows.into_iter()
        .filter(|row| valid_id(row).is_some_and(|id| id != 0 && seen.insert(id)))
        .collect();
    if had_rows && clean.is_empty() { return Err(invalid_recommendation_source()); }
    Ok(clean)
}
fn normalize_recommended_apps(ids: Vec<AppId>) -> net::Result<Vec<AppId>> {
    let had_rows = !ids.is_empty();
    let clean = crate::discovery::unique_app_ids(ids);
    if had_rows && clean.is_empty() { return Err(invalid_recommendation_source()); }
    Ok(clean)
}
fn normalize_recommended_friends(rows: Vec<(AppId,u32)>) -> net::Result<Vec<(AppId,u32)>> {
    // First real server-ranked observation, never sum duplicate friend counts.
    normalize_recommendations(rows, |(id, _)| Some(*id))
}
fn normalize_recommended_tags(rows: Vec<(u32,String)>) -> net::Result<Vec<(u32,String)>> {
    normalize_recommendations(rows, |(id,name)| (!name.trim().is_empty()).then_some(*id))
}

async fn queue(conn: &Connection, owner: u64, kind: i32) -> net::Result<Vec<AppId>> {
    let req = CStoreGetDiscoveryQueueRequest {
        queue_type: Some(kind),
        rebuild_queue_if_stale: Some(true),
        settings: Some(CStoreDiscoveryQueueSettings {
            exclude_soundtracks: Some(true),
            exclude_videos: Some(true),
            exclude_software: Some(true),
            exclude_dlc: Some(true),
            ..Default::default()
        }),
        ..Default::default()
    };
    scoped_source(conn, owner, conn.call::<_, CStoreGetDiscoveryQueueResponse>("Store.GetDiscoveryQueue#1", &req))
        .await
        .and_then(|r| normalize_recommended_apps(r.appids))
}

fn source_or_empty<T: Default>(failed: &mut u8, bit: u8, result: net::Result<T>) -> T {
    match result {
        Ok(data) => data,
        Err(_) => {
            *failed |= bit;
            T::default()
        }
    }
}

/// Preserve the existing queue order. Each sequential source receives an
/// independent deadline, so a stalled queue cannot discard the other sources.
pub async fn load(conn: &Connection, language: &str) -> StoreRecsResult {
    // Do not keep reading sequential sources under a changed connection
    // owner. The outer exact ticket still owns same-login/attempt publication.
    let owner = conn.steam_id();
    let mut failed = 0;
    let mut queues = Vec::with_capacity(QUEUES.len());
    for (i, (kind, id)) in QUEUES.into_iter().enumerate() {
        queues.push((id.to_owned(), source_or_empty(&mut failed, 1 << i, queue(conn, owner, kind).await)));
    }
    let friends_req = CStoreGetTrendingAppsAmongFriendsRequest {
        num_apps: Some(24), num_top_friends: Some(3),
    };
    let friends = scoped_source(conn, owner, conn.call::<_, CStoreGetTrendingAppsAmongFriendsResponse>(
        "Store.GetTrendingAppsAmongFriends#1", &friends_req,
    )).await.and_then(|r| normalize_recommended_friends(
        r.trending_apps.iter().map(|a| (a.appid(), a.total_friends())).collect()));
    let friends = source_or_empty(&mut failed, FRIENDS_FAILED, friends);

    let tags_req = CStoreGetRecommendedTagsForUserRequest {
        language: Some(language.to_owned()), country_code: None, favor_rarer_tags: Some(false),
    };
    let tags = scoped_source(conn, owner, conn.call::<_, CStoreGetRecommendedTagsForUserResponse>(
        "Store.GetRecommendedTagsForUser#1", &tags_req,
    )).await.and_then(|r| normalize_recommended_tags(
        r.tags.iter().map(|t| (t.tagid(), t.name().to_owned())).collect()));
    let tags = source_or_empty(&mut failed, TAGS_FAILED, tags);
    StoreRecsResult { data: StoreRecommendations { queues, friends, tags }, failed }
}

/// Fetch the account's Play Next order, using Steam's one-day freshness limit.
async fn fetch_play_next(conn: &Connection) -> net::Result<CPlayerGetPlayNextResponse> {
    let req = CPlayerGetPlayNextRequest {
        max_age_seconds: Some(24 * 60 * 60),
        ignore_appids: Vec::new(),
    };
    conn.call("Player.GetPlayNext#1", &req).await
}

/// Choose server-ranked eligible games when available, otherwise rank local ones.
/// The caller supplies the current account's already-filtered owned candidates.
pub async fn load_play_next(
    conn: Option<&Connection>,
    owned: &[(AppId, u32, bool)],
    limit: usize,
) -> Vec<AppId> {
    if limit == 0 || owned.iter().all(|(id, _, _)| *id == 0) {
        return Vec::new();
    }
    let response = match conn.filter(|conn| conn.is_logged_on()) {
        Some(conn) => fetch_play_next(conn).await.ok(),
        None => None,
    };
    pick_play_next(response, owned, limit)
}

fn pick_play_next(
    response: Option<CPlayerGetPlayNextResponse>,
    owned: &[(AppId, u32, bool)],
    limit: usize,
) -> Vec<AppId> {
    if let Some(response) = response {
        let eligible: std::collections::HashSet<AppId> =
            owned.iter().map(|(id, _, _)| *id).filter(|id| *id != 0).collect();
        let mut seen = std::collections::HashSet::new();
        let play_next: Vec<AppId> = response.appids.into_iter()
            .filter(|id| eligible.contains(id) && seen.insert(*id))
            .take(limit)
            .collect();
        if !play_next.is_empty() {
            return play_next;
        }
    }
    build_play_next_candidates(owned, limit).into_iter().map(|app| app.app_id).collect()
}

/// Ranked candidate for the Home "Play next" shelf.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PlayNextCandidate {
    pub app_id: model::AppId,
    pub score: u32,
}

/// Pure, deterministic "Play next" ranking over owned games `(app_id, playtime_mins, installed)`.
///
/// Prioritizes unplayed and barely-started games alongside locally installed
/// titles ready to launch immediately, with zero blocking I/O.
pub fn build_play_next_candidates(
    owned: &[(model::AppId, u32, bool)],
    limit: usize,
) -> Vec<PlayNextCandidate> {
    let scoped: Vec<_> = owned.iter().map(|&(id, mins, installed)| {
        (id, Some(mins), Some(installed))
    }).collect();
    build_play_next_candidates_scoped(&scoped, limit)
}

/// Local ranking with authoritative playtime and install observations. Missing
/// history is never an unplayed result; an unfinished inventory is not absent.
pub fn build_play_next_candidates_scoped(
    owned: &[(AppId, Option<u32>, Option<bool>)],
    limit: usize,
) -> Vec<PlayNextCandidate> {
    if limit == 0 || owned.is_empty() {
        return Vec::new();
    }

    let mut dedup = std::collections::HashMap::<AppId, (Option<u32>, Option<bool>)>::with_capacity(owned.len());
    for &(app_id, playtime_mins, installed) in owned {
        if app_id == 0 {
            continue;
        }
        dedup.entry(app_id).and_modify(|(mins, inst)| {
            *mins = (*mins).max(playtime_mins);
            *inst = (*inst).max(installed);
        }).or_insert((playtime_mins, installed));
    }

    let mut candidates: Vec<PlayNextCandidate> = dedup
        .into_iter()
        .map(|(app_id, (playtime_mins, installed))| {
            let novelty: u32 = match playtime_mins {
                Some(0) => 100,
                Some(1..=30) => 80,
                Some(31..=120) => 60,
                Some(121..=600) => 30,
                Some(_) => 10,
                None => 0,
            };
            let installed_bonus: u32 = if installed == Some(true) { 50 } else { 0 };
            PlayNextCandidate {
                app_id,
                score: novelty.saturating_add(installed_bonus),
            }
        })
        .collect();

    candidates.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.app_id.cmp(&b.app_id)));
    candidates.truncate(limit);
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w37_store_fixture() -> crate::State {
        let mut state = crate::State::default();
        state.steam_id = 7;
        state.launch_epoch = 9;
        state.phase = crate::state::Phase::LoggedIn;
        state.link = crate::Link::Online;
        state.country = "xx".into();
        state
    }

    #[test]
    fn w37_store_management_rejects_offline_demo_and_stale_login() {
        use StoreManagementAction as A;
        use StoreManagementBlocked as B;

        let state = w37_store_fixture();
        let session = StoreManagementSession::capture(&state).expect("live fixture");
        // The link defaults to Online. Keep the login current and vary only the link.
        let mut offline = w37_store_fixture();
        offline.link = crate::Link::Offline;
        let preference = || A::SetNotInterested { app_id: 17, ignored: true };
        assert!(matches!(session.prepare(&offline, preference()), Err(B::Offline)));
        assert!(matches!(prepare_store_management(&offline, A::StartAnotherDiscoveryQueue), Err(B::Offline)));
        assert!(matches!(StoreManagementSession::capture(&offline), Err(B::Offline)));

        let mut reconnecting = w37_store_fixture();
        reconnecting.link = crate::Link::Reconnecting { attempt: 1, retry_in: 0 };
        assert!(matches!(session.prepare(&reconnecting, preference()), Err(B::Offline)));
        assert!(matches!(prepare_store_management(&reconnecting, preference()), Err(B::Offline)));

        let mut stale = w37_store_fixture();
        stale.launch_epoch += 1;
        assert!(matches!(session.prepare(&stale, preference()), Err(B::StaleSession)));
        stale.launch_epoch = state.launch_epoch;
        stale.steam_id += 1;
        assert!(matches!(session.prepare(&stale, preference()), Err(B::StaleSession)));
        stale.steam_id = state.steam_id;
        stale.account = "demo".into();
        assert!(matches!(prepare_store_management(&stale, preference()), Err(B::Offline)));
        assert!(matches!(session.prepare(&stale, preference()), Err(B::Offline)));
        stale.account.clear();
        stale.launch_epoch = 0;
        assert!(matches!(StoreManagementSession::capture(&stale), Err(B::StaleSession)));

        let mut signed_out = w37_store_fixture();
        signed_out.phase = crate::state::Phase::LoggedOut;
        assert!(matches!(prepare_store_management(&signed_out, preference()), Err(B::Offline)));

        let mut no_owner = w37_store_fixture();
        no_owner.steam_id = 0;
        assert!(matches!(prepare_store_management(&no_owner, preference()), Err(B::Offline)));
        assert!(matches!(session.prepare(&no_owner, preference()), Err(B::Offline)));
    }

    #[test]
    fn w37_store_management_prepares_only_existing_confirmed_paths() {
        use crate::Command;
        use StoreManagementAction as A;
        use StoreManagementBlocked as B;

        let state = w37_store_fixture();
        let prepare = |action| prepare_store_management(&state, action);
        let session = StoreManagementSession::capture(&state).expect("live fixture");
        assert!(matches!(session.prepare(&state, A::SetNotInterested { app_id: 17, ignored: true }),
            Ok(Command::IgnoreApp { app_id: 17, ignore: true })));
        assert!(matches!(prepare(A::LoadDiscoveryQueue), Ok(Command::LoadDiscoveryQueue { country, rebuild: false }) if country == "xx"));
        assert!(matches!(prepare(A::StartAnotherDiscoveryQueue), Ok(Command::LoadDiscoveryQueue { rebuild: true, .. })));
        for desired in [false, true] {
            assert!(matches!(prepare(A::SetNotInterested { app_id: 17, ignored: desired }),
                Ok(Command::IgnoreApp { app_id: 17, ignore }) if ignore == desired));
            assert!(matches!(prepare(A::SetFollowing { app_id: 17, following: desired }),
                Ok(Command::FollowApp { app_id: 17, follow }) if follow == desired));
        }
        assert!(matches!(prepare(A::SetNotInterested { app_id: 0, ignored: true }), Err(B::InvalidItem)));

        let request = std::sync::Arc::new(());
        let pending = std::sync::Arc::downgrade(&request);
        assert!(matches!(prepare(A::MarkDiscoveryItemSeen { app_id: 17, request: pending.clone() }),
            Ok(Command::SkipDiscoveryQueueItem { app_id: 17, owner: 7, request }) if request.ptr_eq(&pending)));
        drop(request);
        assert!(matches!(prepare(A::MarkDiscoveryItemSeen { app_id: 17, request: pending }), Err(B::StaleQueueStep)));
        assert!(!state.ignored_apps.contains(&17));
        assert!(!state.followed_apps.contains(&17));
    }

    #[test]
    fn w33_store_recs_ticket_same_account_relogin_and_language_have_distinct_attempts() {
        let a = StoreRecsTicket::new(41, 1, "english");
        let b = StoreRecsTicket::new(41, 2, "english");
        let c = StoreRecsTicket::new(41, 2, "french");
        assert!(a.attempt > 0 && a.attempt < b.attempt && b.attempt < c.attempt);
        assert_eq!(a.clone(), a);
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert_eq!((c.owner, c.launch_epoch, c.language.as_str()), (41, 2, "french"));
    }

    #[test]
    fn w52_recommendation_sources_keep_first_rank_without_false_empty_or_cross_shelf_loss() {
        assert_eq!(normalize_recommended_apps(vec![4, 0, 7, 4, 2, 7]).unwrap(), [4,7,2]);
        let first = normalize_recommended_apps(vec![4, 8, 4]).unwrap();
        let sale = normalize_recommended_apps(vec![8, 9, 9]).unwrap();
        // A game may be legitimate in two distinct sources. The view with
        // confirmed ratings and owned state dedups display later.
        assert_eq!(first, [4,8]);
        assert_eq!(sale, [8,9]);
        assert_eq!(normalize_recommended_friends(vec![(4,2),(0,9),(4,8),(8,0)]).unwrap(), [(4,2),(8,0)]);
        assert_eq!(normalize_recommended_tags(vec![
            (19,"Action".into()), (19,"Later duplicate".into()), (0,"Invalid".into()),
            (27,"  ".into()), (27,"Adventure".into())
        ]).unwrap(), [(19,String::from("Action")),(27,String::from("Adventure"))]);
        let mut failed = 0;
        let empty = source_or_empty(&mut failed, 1, normalize_recommended_apps(vec![]));
        let invalid = source_or_empty(&mut failed, 2, normalize_recommended_apps(vec![0,0]));
        let invalid_tags = source_or_empty(&mut failed, TAGS_FAILED,
            normalize_recommended_tags(vec![(19,"".into())]));
        assert!(empty.is_empty() && invalid.is_empty() && invalid_tags.is_empty());
        assert_eq!(failed, 2 | TAGS_FAILED);
        assert!(recommendation_owner_current(7,7,true));
        assert!(!recommendation_owner_current(7,8,true));
        assert!(!recommendation_owner_current(7,7,false));
        assert!(!recommendation_owner_current(0,0,true));
    }

    #[test]
    fn w33_store_recs_source_failures_preserve_successful_empty_and_order() {
        assert_eq!(QUEUES.map(|(_, id)| id), ["ml", "on_sale", "free", "coming_soon"]);
        let mut mask = 0;
        let source_outcomes = [Ok(vec![42, 11]), Err(net::Error::Timeout), Ok(vec![]), Ok(vec![33])];
        let queues: Vec<_> = QUEUES.into_iter().zip(source_outcomes).enumerate()
            .map(|(i, ((_, id), outcome))| (id, source_or_empty(&mut mask, 1 << i, outcome)))
            .collect();
        let friends: Vec<(AppId, u32)> =
            source_or_empty(&mut mask, FRIENDS_FAILED, Err(net::Error::Disconnected));
        let tags = source_or_empty(&mut mask, TAGS_FAILED, Ok(vec![(7, String::from("synthetic"))]));
        assert_eq!(queues, [("ml", vec![42, 11]), ("on_sale", vec![]), ("free", vec![]), ("coming_soon", vec![33])]);
        assert!(friends.is_empty());
        assert_eq!(tags, [(7, String::from("synthetic"))]);
        assert_eq!(mask, (1 << 1) | FRIENDS_FAILED);
        let mut mask = 0;
        for i in 0..6 {
            let out: Vec<AppId> = source_or_empty(&mut mask, 1 << i, Err(net::Error::Timeout));
            assert!(out.is_empty());
        }
        assert_eq!(mask, STORE_RECS_ALL_FAILED);
    }

    #[test]
    fn m49d_mixed_recommendation_outcomes_keep_each_surviving_source_rank() {
        // Vary each provider independently. An empty confirmed shelf and an
        // invalid-only response carry different admission evidence.
        for requested_failure in 0..=STORE_RECS_ALL_FAILED {
            let mut failed = 0;
            let replies = [
                if requested_failure & 1 != 0 { Err(net::Error::Timeout) }
                else { normalize_recommended_apps(vec![71, 0, 42, 71, 36, 42]) },
                if requested_failure & 2 != 0 { normalize_recommended_apps(vec![0, 0]) }
                else { normalize_recommended_apps(vec![]) },
                if requested_failure & 4 != 0 { Err(net::Error::Disconnected) }
                else { normalize_recommended_apps(vec![42, 23, 42]) },
                if requested_failure & 8 != 0 { Err(net::Error::Timeout) }
                else { normalize_recommended_apps(vec![23, 71, 23]) },
            ];
            let queues: Vec<_> = QUEUES.into_iter().zip(replies).enumerate()
                .map(|(i, ((_, name), result))| {
                    (name, source_or_empty(&mut failed, 1 << i, result))
                })
                .collect();
            let friends = source_or_empty(&mut failed, FRIENDS_FAILED,
                if requested_failure & FRIENDS_FAILED != 0 { Err(net::Error::Timeout) }
                else { normalize_recommended_friends(vec![(42, 2), (0, 8), (42, 9), (71, 0)]) });
            let tags = source_or_empty(&mut failed, TAGS_FAILED, normalize_recommended_tags(
                if requested_failure & TAGS_FAILED != 0 { vec![(4, "  ".into())] }
                else { vec![(4, " ".into()), (13, "Adventure".into()),
                            (4, "Action".into()), (13, "Later duplicate".into())] }));

            assert_eq!(failed, requested_failure, "source mask {requested_failure:#08b}");
            assert_eq!(queues, [
                ("ml", if failed & 1 == 0 { vec![71, 42, 36] } else { vec![] }),
                ("on_sale", vec![]),
                ("free", if failed & 4 == 0 { vec![42, 23] } else { vec![] }),
                ("coming_soon", if failed & 8 == 0 { vec![23, 71] } else { vec![] }),
            ]);
            assert_eq!(friends, if failed & FRIENDS_FAILED == 0 { vec![(42, 2), (71, 0)] } else { vec![] });
            assert_eq!(tags, if failed & TAGS_FAILED == 0 {
                vec![(13, String::from("Adventure")), (4, String::from("Action"))]
            } else { vec![] });
        }
    }

    #[test]
    fn ui_w14_play_next_uses_only_observed_novelty_and_install_evidence() {
        let ranked = build_play_next_candidates_scoped(&[
            (1, None, None), (2, Some(0), None), (3, None, Some(true)),
            (4, Some(3), Some(false)), (4, None, None),
            (5, Some(0), Some(false)), (5, Some(900), None),
            (6, None, Some(false)),
        ], 6);
        let expected = [(2, 100), (4, 80), (3, 50), (5, 10), (1, 0), (6, 0)];
        assert_eq!(ranked.iter().map(|c| (c.app_id, c.score)).collect::<Vec<_>>(), expected);
    }

    #[test]
    fn play_next_keeps_server_order_without_duplicates_or_ineligible_games() {
        let response = CPlayerGetPlayNextResponse {
            last_update_time: Some(1),
            appids: vec![0, 99, 3, 3, 2, 1],
        };
        let owned = [(1, 0, true), (2, 3, true), (3, 400, false)];
        assert_eq!(pick_play_next(Some(response), &owned, 2), [3, 2]);
    }

    #[test]
    fn play_next_empty_or_stale_server_ids_use_local_candidates() {
        let owned = [(1, 0, true), (2, 400, false)];
        for response in [
            None,
            Some(CPlayerGetPlayNextResponse::default()),
            Some(CPlayerGetPlayNextResponse { appids: vec![99, 0], ..Default::default() }),
        ] {
            assert_eq!(pick_play_next(response, &owned, 1), [1]);
        }
        assert!(pick_play_next(None, &owned, 0).is_empty());
    }

    #[tokio::test]
    async fn play_next_offline_does_not_require_connection() {
        assert_eq!(load_play_next(None, &[(2, 800, false), (7, 0, true)], 2).await, [7, 2]);
    }

    #[test]
    fn play_next_ranks_installed_and_unplayed_games_deterministically() {
        let owned = [
            (500, 900, false), // heavily played, uninstalled -> 10
            (400, 0, false),   // unplayed, uninstalled -> 100
            (300, 15, true),   // barely tried, installed -> 130
            (200, 0, true),    // unplayed, installed -> 150
            (100, 0, true),    // unplayed, installed -> 150 (tie-breaks ahead of 200)
            (0, 0, true),      // invalid app_id 0 ignored
        ];

        let ranked = build_play_next_candidates(&owned, 4);
        assert_eq!(
            ranked,
            vec![
                PlayNextCandidate { app_id: 100, score: 150 },
                PlayNextCandidate { app_id: 200, score: 150 },
                PlayNextCandidate { app_id: 300, score: 130 },
                PlayNextCandidate { app_id: 400, score: 100 },
            ]
        );

        // Input order must not affect deterministic output.
        let mut reversed = owned.to_vec();
        reversed.reverse();
        assert_eq!(build_play_next_candidates(&reversed, 4), ranked);
    }

    #[test]
    fn play_next_handles_empty_zero_limit_and_duplicate_app_ids() {
        assert!(build_play_next_candidates(&[], 10).is_empty());
        assert!(build_play_next_candidates(&[(42, 0, true)], 0).is_empty());

        // Duplicate entries merge installed=true and max playtime_mins.
        let dupes = [(42, 0, false), (42, 20, true)];
        let ranked = build_play_next_candidates(&dupes, 5);
        assert_eq!(ranked, vec![PlayNextCandidate { app_id: 42, score: 130 }]);
    }
}
