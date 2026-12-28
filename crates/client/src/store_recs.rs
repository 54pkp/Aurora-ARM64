//! What the store recommends to you, from Steam's own personal sources:
//! discovery queues (built from what you play, wishlist and ignore), games
//! trending among your friends, and the tags you like most.

use model::{AppId, StoreRecommendations};
use net::Connection;
use proto::*;

/// Steam's queue types (`EStoreDiscoveryQueueType`) the store shows, with
/// the shelf id the app uses for each.
pub const QUEUES: [(i32, &str); 4] = [
    (5, "ml"),         // MLRecommender: "Recommended for you"
    (11, "on_sale"),   // RecommendedOnSale
    (10, "free"),      // RecommendedFree
    (9, "coming_soon"), // RecommendedComingSoon
];

async fn queue(conn: &Connection, kind: i32) -> Vec<AppId> {
    let req = CStoreGetDiscoveryQueueRequest {
        queue_type: Some(kind),
        rebuild_queue_if_stale: Some(true),
        settings: Some(CStoreDiscoveryQueueSettings { exclude_soundtracks: Some(true), exclude_videos: Some(true), exclude_software: Some(true), exclude_dlc: Some(true), ..Default::default() }),
        ..Default::default()
    };
    match conn.call::<_, CStoreGetDiscoveryQueueResponse>("Store.GetDiscoveryQueue#1", &req).await {
        Ok(r) => r.appids,
        Err(e) => {
            tracing::warn!("store: discovery queue {kind} failed: {e}");
            Vec::new()
        }
    }
}

/// Everything at once; a source that fails is left empty.
pub async fn load(conn: &Connection, language: &str) -> StoreRecommendations {
    let queues = queues(conn).await;
    let friends = conn
        .call::<_, CStoreGetTrendingAppsAmongFriendsResponse>("Store.GetTrendingAppsAmongFriends#1", &CStoreGetTrendingAppsAmongFriendsRequest { num_apps: Some(24), num_top_friends: Some(3) })
        .await
        .map(|r| r.trending_apps.iter().map(|a| (a.appid(), a.total_friends())).collect())
        .unwrap_or_default();
    let tags = conn
        .call::<_, CStoreGetRecommendedTagsForUserResponse>(
            "Store.GetRecommendedTagsForUser#1",
            &CStoreGetRecommendedTagsForUserRequest { language: Some(language.to_string()), country_code: None, favor_rarer_tags: Some(false) },
        )
        .await
        .map(|r| r.tags.iter().map(|t| (t.tagid(), t.name().to_string())).collect())
        .unwrap_or_default();
    StoreRecommendations { queues, friends, tags }
}

async fn queues(conn: &Connection) -> Vec<(String, Vec<AppId>)> {
    let mut out = Vec::new();
    // Steam builds each queue on its side; asking one after another keeps
    // the connection's request queue short.
    for (kind, id) in QUEUES {
        out.push((id.to_string(), queue(conn, kind).await));
    }
    out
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
