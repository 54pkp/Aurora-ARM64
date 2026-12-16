//! Locale-aware "What's New" (最新动态) installed-library news aggregator.
//!
//! Merges recent game announcements across recently played and installed games:
//! - Prioritizes recently played games, falling back to installed library games.
//! - Deduplicates identical Steam news GIDs across apps (e.g. shared franchise
//!   or cross-posted announcements) and within a single app's feed.
//! - Sorts strictly newest-first with deterministic tie-breaking while
//!   preserving each post's original index in its app's feed for article readers.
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

#[derive(Hash, PartialEq, Eq)]
enum DedupeKey {
    Gid(String),
    Fallback(AppId, u64, String),
}

impl DedupeKey {
    fn for_event(app_id: AppId, event: &GameEvent) -> Self {
        let gid = event.gid.trim();
        if !gid.is_empty() {
            Self::Gid(gid.to_owned())
        } else {
            Self::Fallback(app_id, event.time, event.title.trim().to_owned())
        }
    }
}

struct MergedItem {
    app_id: AppId,
    app_priority: usize,
    index: usize,
    event: GameEvent,
}

/// Merge, locale-filter, deduplicate by GID, and sort announcements newest-first.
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
    let active_locale = active_locale.trim();
    if per_app == 0 || active_locale.is_empty() {
        return Vec::new();
    }

    let mut deduped: HashMap<DedupeKey, MergedItem> = HashMap::new();

    for (app_priority, (app_id, locale, list)) in batches.iter().enumerate() {
        if *app_id == 0 || locale.trim() != active_locale {
            continue;
        }
        let mut taken_for_app = 0usize;
        for (index, event) in list.iter().enumerate() {
            if taken_for_app >= per_app {
                break;
            }
            if event.time == 0 {
                continue;
            }
            if max_age_secs > 0 && now_unix.saturating_sub(event.time) >= max_age_secs {
                continue;
            }
            let key = DedupeKey::for_event(*app_id, event);
            let keep_existing = deduped.get(&key).is_some_and(|existing| {
                existing.event.time > event.time
                    || (existing.event.time == event.time && existing.app_priority <= app_priority)
            });
            if keep_existing {
                // Existing copy is newer or from a higher-priority app; skip duplicate.
                continue;
            }
            deduped.insert(
                key,
                MergedItem {
                    app_id: *app_id,
                    app_priority,
                    index,
                    event: event.clone(),
                },
            );
            taken_for_app += 1;
        }
    }

    let mut items: Vec<MergedItem> = deduped.into_values().collect();
    items.sort_by(|a, b| {
        b.event
            .time
            .cmp(&a.event.time)
            .then_with(|| a.app_priority.cmp(&b.app_priority))
            .then_with(|| a.event.gid.cmp(&b.event.gid))
            .then_with(|| a.app_id.cmp(&b.app_id))
            .then_with(|| a.index.cmp(&b.index))
    });

    items
        .into_iter()
        .map(|item| (item.app_id, item.index, item.event))
        .collect()
}

/// Stateful, locale-aware aggregator cache for What's New feeds.
#[cfg_attr(not(test), allow(dead_code))]
#[derive(Debug, Default)]
pub(crate) struct WhatsNewAggregator {
    language: String,
    feeds: HashMap<AppId, Arc<Vec<GameEvent>>>,
}

impl WhatsNewAggregator {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(language: &str) -> Self {
        Self {
            language: language.trim().to_owned(),
            feeds: HashMap::new(),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn language(&self) -> &str {
        &self.language
    }

    /// Update the active UI locale. Drops all cached feeds if the locale changed
    /// and returns `true` when stale items were cleared.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn set_language(&mut self, language: &str) -> bool {
        let language = language.trim();
        if self.language == language {
            return false;
        }
        self.language.clear();
        self.language.push_str(language);
        self.feeds.clear();
        true
    }

    /// Ingest a fetched feed for `app_id` if and only if its `locale` matches
    /// the currently active language. Returns `false` if dropped as stale.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn ingest(&mut self, app_id: AppId, locale: &str, events: Arc<Vec<GameEvent>>) -> bool {
        if app_id == 0 || self.language.is_empty() || locale.trim() != self.language {
            return false;
        }
        self.feeds.insert(app_id, events);
        true
    }

    /// Aggregate cached feeds across `recently_played` and `installed` games.
    /// Returns `(posts, loading)` where `loading` is true if any candidate app
    /// has not yet been ingested for the active locale.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn aggregate(
        &self,
        recently_played: &[AppId],
        installed: &[AppId],
        now_unix: u64,
        max_apps: usize,
        per_app: usize,
        max_age_secs: u64,
    ) -> (Vec<(AppId, usize, GameEvent)>, bool) {
        let ids = candidate_apps(recently_played.iter().copied(), installed.iter().copied(), max_apps);
        let mut batches = Vec::with_capacity(ids.len());
        let mut loading = false;
        for id in ids {
            match self.feeds.get(&id) {
                Some(list) => batches.push((id, self.language.as_str(), Arc::clone(list))),
                None => loading = true,
            }
        }
        let posts = merge_localized_events(&batches, &self.language, now_unix, per_app, max_age_secs);
        (posts, loading)
    }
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
    fn language_switch_drops_stale_locale_items_and_rejects_late_responses() {
        let now = 1_700_000_000;
        let mut agg = WhatsNewAggregator::new("english");
        assert!(agg.ingest(
            10,
            "english",
            Arc::new(vec![make_event("gid-1", "English Patch Notes", now - 100)])
        ));
        assert!(!agg.ingest(
            20,
            "schinese",
            Arc::new(vec![make_event("gid-2", "中文更新日志", now - 50)])
        ));

        let (posts, loading) = agg.aggregate(&[10], &[20], now, 10, 3, DEFAULT_MAX_AGE_SECS);
        assert!(loading); // app 20 was rejected as wrong locale
        assert_eq!(posts.len(), 1);
        assert_eq!(posts[0].2.title, "English Patch Notes");

        // Switch UI language to Simplified Chinese: cached English items must be dropped.
        assert!(agg.set_language("schinese"));
        assert!(!agg.set_language("schinese")); // no-op when unchanged

        let (posts_after_switch, loading_after_switch) =
            agg.aggregate(&[10], &[20], now, 10, 3, DEFAULT_MAX_AGE_SECS);
        assert!(posts_after_switch.is_empty());
        assert!(loading_after_switch);

        // Late English response arriving after switch must be rejected.
        assert!(!agg.ingest(
            10,
            "english",
            Arc::new(vec![make_event("gid-late", "Stale English", now - 10)])
        ));
        // Fresh Chinese responses are accepted and merged.
        assert!(agg.ingest(
            10,
            "schinese",
            Arc::new(vec![make_event("gid-zh-1", "最新中文补丁", now - 30)])
        ));
        assert!(agg.ingest(
            20,
            "schinese",
            Arc::new(vec![make_event("gid-zh-2", "活动公告", now - 90)])
        ));

        let (zh_posts, zh_loading) = agg.aggregate(&[10], &[20], now, 10, 3, DEFAULT_MAX_AGE_SECS);
        assert!(!zh_loading);
        let titles: Vec<&str> = zh_posts.iter().map(|p| p.2.title.as_str()).collect();
        assert_eq!(titles, vec!["最新中文补丁", "活动公告"]);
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
