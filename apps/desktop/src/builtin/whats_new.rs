//! Locale-aware "What's New" (最新动态) installed-library news aggregator.
//!
//! Merges recent game announcements across recently played and installed games:
//! - Prioritizes recently played games, falling back to installed library games.
//! - Deduplicates identical Steam news GIDs across apps (e.g. shared franchise
//!   or cross-posted announcements) and within a single app's feed.
//! - Ranks the complete current feed before budgeting distinct results, so
//!   a later page cannot be silently lost to an earlier, older prefix.
//! - Preserves each post's original index in its one current app snapshot
//!   for article readers; conflicting same-app snapshots never share ordinals.
//! - Respects UI language switching by dropping stale-locale cached feeds and
//!   rejecting late-arriving responses tagged with a previous locale.

use model::AppId;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use store::events::GameEvent;

/// Default lookback window for What's New announcements (45 days, matching Steam).
pub(crate) const DEFAULT_MAX_AGE_SECS: u64 = 45 * 86_400;
/// Default maximum number of games queried for What's New.
pub(crate) const DEFAULT_MAX_APPS: usize = 10;
/// Default maximum number of recent posts kept per game.
pub(crate) const DEFAULT_PER_APP: usize = 3;

/// Select up to `max_apps` unique non-zero AppIDs, prioritizing `recently_played`
/// and filling remaining slots from `installed`.
pub(crate) fn candidate_apps(
    recently_played: impl IntoIterator<Item = AppId>,
    installed: impl IntoIterator<Item = AppId>,
    max_apps: usize,
) -> Vec<AppId> {
    if max_apps == 0 {
        return Vec::new();
    }
    let mut seen = HashSet::with_capacity(max_apps);
    let mut out = Vec::with_capacity(max_apps);
    for id in recently_played.into_iter().chain(installed) {
        if id == 0 || !seen.insert(id) {
            continue;
        }
        out.push(id);
        if out.len() >= max_apps {
            break;
        }
    }
    out
}

struct MergedItem<'a> {
    app_id: AppId,
    app_priority: usize,
    index: usize,
    event: &'a GameEvent,
}

// A missing GID is not an article identity. The existing legacy presentation
// can suppress exact repeated rows, but title/time alone cannot establish
// that two rows are the same source. Never mint a GID or an opening authority.
fn same_unidentified_row(a: &MergedItem<'_>, b: &MergedItem<'_>) -> bool {
    a.app_id == b.app_id
        && a.event.gid.trim().is_empty() && b.event.gid.trim().is_empty()
        && a.event.time == b.event.time && a.event.kind == b.event.kind
        && a.event.title == b.event.title && a.event.summary == b.event.summary
        && a.event.capsule == b.event.capsule && a.event.header == b.event.header
        && a.event.body == b.event.body
        && a.event.votes_up == b.event.votes_up && a.event.comments == b.event.comments
}

/// Merge, locale-filter, deduplicate by real GID, and sort announcements newest-first.
///
/// Batches are current full feed snapshots as supplied by the Library. The
/// output index is always the original index of that exact Arc; it is not a
/// pagination offset or a deduplicated list ordinal. Arc replays are harmless,
/// but two different snapshots of the same app cannot jointly authorize an
/// index. Without a publication generation here, discard that app until a
/// single current snapshot is supplied. No previously seen rows are retained.
///
/// Any batch whose locale does not match `active_locale` (after trimming) is
/// dropped so stale-locale posts can never leak after a language switch.
pub(crate) fn merge_localized_events(
    batches: &[(AppId, &str, Arc<Vec<GameEvent>>)],
    active_locale: &str,
    now_unix: u64,
    per_app: usize,
    max_age_secs: u64,
) -> Vec<(AppId, usize, GameEvent)> {
    merge_selected_events(batches, active_locale, now_unix, per_app, max_age_secs, false)
}

pub(crate) fn merge_selected_events(
    batches: &[(AppId, &str, Arc<Vec<GameEvent>>)],
    active_locale: &str,
    now_unix: u64,
    per_app: usize,
    max_age_secs: u64,
    updates_only: bool,
) -> Vec<(AppId, usize, GameEvent)> {
    let active_locale = active_locale.trim();
    if per_app == 0 || active_locale.is_empty() {
        return Vec::new();
    }

    // The production caller supplies one atomic snapshot per unique AppId,
    // already verified for visibility. Do not join separate snapshots by
    // app+ordinal (nor guess which publication is newer from arrival order).
    let mut current: HashMap<AppId, (usize, &Arc<Vec<GameEvent>>, bool)> = HashMap::new();
    for (priority, (app, locale, list)) in batches.iter().enumerate() {
        if *app == 0 || locale.trim() != active_locale { continue; }
        if let Some(entry) = current.get_mut(app) {
            if !Arc::ptr_eq(entry.1, list) { entry.2 = true; }
        } else {
            current.insert(*app, (priority, list, false));
        }
    }

    // Rank all eligible raw source rows before capping. Do not clone long
    // articles until they survive the ranking, GID dedup and per-app budget.
    let mut candidates = Vec::new();
    for (app_id, (app_priority, list, conflicted)) in current {
        if conflicted { continue; }
        for (index, event) in list.iter().enumerate() {
            if (updates_only && !event.kind.is_update()) || event.time == 0
                || (max_age_secs > 0 && now_unix.saturating_sub(event.time) >= max_age_secs)
            {
                continue;
            }
            candidates.push(MergedItem { app_id, app_priority, index, event });
        }
    }
    candidates.sort_by(|a, b| {
        b.event.time.cmp(&a.event.time)
            .then_with(|| a.app_priority.cmp(&b.app_priority))
            .then_with(|| a.event.gid.trim().cmp(b.event.gid.trim()))
            .then_with(|| a.app_id.cmp(&b.app_id))
            .then_with(|| a.index.cmp(&b.index))
    });

    let mut taken: HashMap<AppId, usize> = HashMap::new();
    let mut gids = HashSet::new();
    let mut items: Vec<MergedItem<'_>> = Vec::new();
    for item in candidates {
        let count = taken.entry(item.app_id).or_default();
        if *count >= per_app { continue; }
        let gid = item.event.gid.trim();
        let unique = if gid.is_empty() {
            // Only byte/equality-identical legacy rows from this same app
            // collapse. Different actual body/media/kind are not a title match.
            !items.iter().any(|previous| same_unidentified_row(previous, &item))
        } else {
            gids.insert(gid)
        };
        if !unique { continue; }
        *count += 1;
        items.push(item);
    }
    items.into_iter().map(|item| (item.app_id, item.index, item.event.clone())).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use store::events::EventKind;

    fn make_event(gid: &str, title: &str, time: u64) -> GameEvent {
        GameEvent {
            gid: gid.to_owned(),
            title: title.to_owned(),
            kind: EventKind::Update,
            time,
            capsule: None,
            header: None,
            body: Vec::new(),
            summary: String::new(),
            votes_up: 0,
            comments: 0,
        }
    }

    #[test]
    fn candidate_apps_prioritizes_recent_dedupes_and_falls_back_to_installed() {
        let ids = candidate_apps([0, 10, 20, 10], [20, 30, 0, 40, 50], 4);
        assert_eq!(ids, vec![10, 20, 30, 40]);
    }

    #[test]
    fn w53_home_update_budget_keeps_fourth_origin_and_age_boundary() {
        let now = 1_700_000_000;
        let mut rows = Vec::new();
        for (i, kind) in [EventKind::News, EventKind::InGameEvent, EventKind::News,
            EventKind::MajorUpdate, EventKind::SmallUpdate].into_iter().enumerate() {
            let mut event = make_event(&format!("gid-{i}"), "synthetic", now - i as u64);
            event.kind = kind;
            rows.push(event);
        }
        rows[4].time = now - DEFAULT_MAX_AGE_SECS;
        let feeds = [(42, "english", Arc::new(rows))];
        let all = merge_localized_events(&feeds, "english", now, DEFAULT_PER_APP, DEFAULT_MAX_AGE_SECS);
        assert_eq!(all.iter().map(|p| p.1).collect::<Vec<_>>(), [0, 1, 2]);
        let only = merge_selected_events(&feeds, "english", now, DEFAULT_PER_APP, DEFAULT_MAX_AGE_SECS, true);
        assert_eq!(only.iter().map(|(app, index, event)| (*app, *index, event.gid.as_str())).collect::<Vec<_>>(),
            [(42, 3, "gid-3")]);
    }

    #[test]
    fn merges_deduplicates_gids_and_sorts_newest_first() {
        let now = 1_700_000_000;
        let batches = vec![
            (
                100,
                "english",
                Arc::new(vec![
                    make_event("gid-shared", "Franchise Update", now - 200),
                    make_event("gid-old", "Very Old Patch", now - 60 * 86_400),
                    make_event("gid-100-b", "Hotfix 1.2", now - 500),
                ]),
            ),
            (
                200,
                "english",
                Arc::new(vec![
                    make_event("gid-shared", "Franchise Update (Crosspost)", now - 200),
                    make_event("gid-200-a", "Newest Patch", now - 60),
                    make_event("gid-200-a", "Duplicate In Same Feed", now - 60),
                ]),
            ),
        ];

        let posts = merge_localized_events(&batches, "english", now, 3, DEFAULT_MAX_AGE_SECS);
        let summary: Vec<(AppId, usize, &str)> =
            posts.iter().map(|(app, idx, e)| (*app, *idx, e.gid.as_str())).collect();
        // Newest first:
        // 1) (200, 1, "gid-200-a") at now - 60 (deduped against index 2)
        // 2) (100, 0, "gid-shared") at now - 200 (app 100 has higher priority than app 200)
        // 3) (100, 2, "gid-100-b") at now - 500 (preserves original index 2!)
        // "gid-old" is > 45 days old and dropped.
        assert_eq!(
            summary,
            vec![
                (200, 1, "gid-200-a"),
                (100, 0, "gid-shared"),
                (100, 2, "gid-100-b"),
            ]
        );
    }

    #[test]
    fn merge_localized_events_drops_mismatched_locale_batches_directly() {
        let now = 1_700_000_000;
        let batches = vec![
            (10, "english", Arc::new(vec![make_event("g1", "EN", now - 10)])),
            (20, "schinese", Arc::new(vec![make_event("g2", "ZH", now - 5)])),
        ];
        let posts = merge_localized_events(&batches, "schinese", now, 3, DEFAULT_MAX_AGE_SECS);
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].0, 20);
        assert_eq!(posts[0].2.gid, "g2");
    }

    #[test]
    fn w52_whats_new_appended_newer_rows_rank_before_quota_and_keep_raw_article_index() {
        let now = 1_700_000_000;
        let long_title = "Synthetic long title ".repeat(40);
        let original = Arc::new(vec![
            make_event("old-1", "Old", now - 700),
            make_event("old-2", "Old", now - 600),
            make_event("old-3", "Old", now - 500),
            make_event("new-1", &long_title, now - 1),
            make_event("new-1", "Replay same actual GID", now - 1),
            make_event("new-2", "Same headline as another source", now - 2),
        ]);
        let result = merge_localized_events(&[(10, "english", original.clone())],
            "english", now, 2, DEFAULT_MAX_AGE_SECS);
        assert_eq!(result.iter().map(|(app, i, e)| (*app, *i, e.gid.as_str())).collect::<Vec<_>>(),
            [(10, 3, "new-1"), (10, 5, "new-2")]);
        assert_eq!(result[0].2.title, long_title);
        // A re-ranked current list has different raw indexes. Returning the
        // same actual source/GID must refer to its real new ordinal, not the
        // presentation ordinal or old reader index. Preserve title/body.
        let reordered = Arc::new(vec![original[5].clone(), original[3].clone(), original[0].clone()]);
        let next = merge_localized_events(&[(10, "english", reordered)],
            "english", now, 2, DEFAULT_MAX_AGE_SECS);
        assert_eq!(next.iter().map(|(app, i, e)| (*app, *i, e.gid.as_str())).collect::<Vec<_>>(),
            [(10, 1, "new-1"), (10, 0, "new-2")]);
        assert_eq!(next[0].2.title, long_title);
    }

    #[test]
    fn w52_whats_new_crosspost_uses_actual_gid_then_backfills_each_source_quota() {
        let now = 1_700_000_000;
        let game_a = Arc::new(vec![
            make_event("shared", "Same title", now - 100),
            make_event("a-1", "Same title", now - 110),
            make_event("a-2", "Same title", now - 120),
        ]);
        let game_b = Arc::new(vec![
            make_event("shared", "Crosspost actual GID", now - 60),
            make_event("b-1", "Same title", now - 70),
            make_event("b-2", "Other", now - 80),
        ]);
        let merged = merge_localized_events(&[
            (10, "english", game_a), (20, "english", game_b),
        ], "english", now, 2, DEFAULT_MAX_AGE_SECS);
        // The newer actual GID copy wins, without costing the older source
        // one of its display slots. Distinct IDs with identical titles survive.
        assert_eq!(merged.iter().map(|(app, i, e)| (*app, *i, e.gid.as_str())).collect::<Vec<_>>(),
            [(20, 0, "shared"), (20, 1, "b-1"), (10, 1, "a-1"), (10, 2, "a-2")]);
    }

    #[test]
    fn w52_whats_new_same_app_snapshot_conflict_never_reintroduces_withdrawn_or_old_locale_row() {
        let now = 1_700_000_000;
        let old = Arc::new(vec![make_event("withdrawn", "Old source", now - 10),
            make_event("current", "Retained", now - 20)]);
        let replacement = Arc::new(vec![make_event("current", "Current revision", now - 20)]);
        let other = Arc::new(vec![make_event("other", "Retained", now - 20)]);
        let replay = merge_localized_events(&[(10, "english", old.clone()), (10, "english", old.clone())],
            "english", now, 1, DEFAULT_MAX_AGE_SECS);
        assert_eq!(replay.len(), 1);
        assert_eq!(replay[0].2.gid, "withdrawn");
        // Distinct snapshots have no common generation/index in the input
        // contract. Neither arrival order is a valid publication receipt.
        for (a, b) in [(old.clone(), replacement.clone()), (replacement.clone(), old.clone())] {
            let conflicted = merge_localized_events(&[(10, "english", a), (10, "english", b),
                (20, "english", other.clone())], "english", now, 5, DEFAULT_MAX_AGE_SECS);
            assert_eq!(conflicted.iter().map(|(app, _, e)| (*app, e.gid.as_str())).collect::<Vec<_>>(),
                [(20, "other")]);
        }
        let current = merge_localized_events(&[(10, "english", replacement.clone())],
            "english", now, 5, DEFAULT_MAX_AGE_SECS);
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].2.gid, "current");
        // Changing locale and then returning must not mix an old foreign
        // batch. This function retains no state from prior projection calls.
        let language = merge_localized_events(&[(10, "english", old.clone()),
            (10, "schinese", replacement.clone())], "schinese", now, 5, DEFAULT_MAX_AGE_SECS);
        assert_eq!(language.len(), 1);
        assert_eq!(language[0].2.gid, "current");
        let back = merge_localized_events(&[(10, "schinese", old),
            (10, "english", replacement)], "english", now, 5, DEFAULT_MAX_AGE_SECS);
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].2.gid, "current");
    }

    #[test]
    fn w52_whats_new_identical_headline_without_gid_does_not_claim_same_source() {
        let now = 1_700_000_000;
        let mut first = make_event("", "Same title", now - 10);
        first.summary = "Synthetic public announcement alpha".to_owned();
        first.body = vec![store::html::Block::Heading("alpha".into())];
        first.capsule = Some("synthetic-alpha".into());
        let mut second = first.clone();
        second.body = vec![store::html::Block::Heading("beta".into())];
        let mut third = first.clone();
        third.capsule = Some("synthetic-beta".into());
        let rows = vec![first.clone(), second, third, first.clone()];
        let distinct = merge_localized_events(&[(10, "english", Arc::new(rows)),
            (20, "english", Arc::new(vec![first]))], "english", now, 5, DEFAULT_MAX_AGE_SECS);
        assert_eq!(distinct.iter().map(|(app, i, _)| (*app, *i)).collect::<Vec<_>>(),
            [(10, 0), (10, 1), (10, 2), (20, 0)]);
        assert!(distinct.iter().all(|(_, _, e)| e.gid.is_empty()),
            "no presentation fallback fabricates a reader authority");
    }

    #[test]
    fn empty_gid_posts_do_not_collapse_unrelated_entries() {
        let now = 1_700_000_000;
        let batches = vec![
            (
                10,
                "english",
                Arc::new(vec![
                    make_event("", "Patch A", now - 100),
                    make_event("   ", "Patch B", now - 200),
                    make_event("", "Patch A", now - 100), // exact duplicate
                ]),
            ),
        ];
        let posts = merge_localized_events(&batches, "english", now, 3, DEFAULT_MAX_AGE_SECS);
        assert_eq!(posts.len(), 2);
        assert_eq!(posts[0].2.title, "Patch A");
        assert_eq!(posts[1].2.title, "Patch B");
    }
}
