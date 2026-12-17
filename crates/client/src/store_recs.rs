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
    if limit == 0 || owned.is_empty() {
        return Vec::new();
    }

    let mut dedup = std::collections::HashMap::<model::AppId, (u32, bool)>::with_capacity(owned.len());
    for &(app_id, playtime_mins, installed) in owned {
        if app_id == 0 {
            continue;
        }
        dedup
            .entry(app_id)
            .and_modify(|(mins, inst)| {
                *mins = (*mins).max(playtime_mins);
                *inst |= installed;
            })
            .or_insert((playtime_mins, installed));
    }

    let mut candidates: Vec<PlayNextCandidate> = dedup
        .into_iter()
        .map(|(app_id, (playtime_mins, installed))| {
            let novelty: u32 = match playtime_mins {
                0 => 100,
                1..=30 => 80,
                31..=120 => 60,
                121..=600 => 30,
                _ => 10,
            };
            let installed_bonus: u32 = if installed { 50 } else { 0 };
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
