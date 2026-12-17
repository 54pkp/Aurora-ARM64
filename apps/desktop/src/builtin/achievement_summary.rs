//! Steam Game Mode achievement summary view model.
//!
//! Pure, deterministic view-model helpers for rendering a game's achievement
//! header, rarest unlocked highlight, hidden-achievement masking, honest
//! offline sync status, and sorted achievement lists.
#![allow(dead_code)]

use std::cmp::Ordering;

pub(crate) const HIDDEN_DESCRIPTION_ZH: &str = "隐藏成就 · 解锁后可见";
pub(crate) const HIDDEN_DESCRIPTION_EN: &str = "Hidden achievement · Details revealed once unlocked";

pub(crate) const PERFECT_GAME_BADGE_ZH: &str = "全成就达成";
pub(crate) const PERFECT_GAME_BADGE_EN: &str = "Perfect Game";

/// Honest provenance of the currently displayed achievement data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncFreshness {
    /// Freshly synchronized with Steam servers in the current online session.
    LiveSynced,
    /// Loaded from local cache while offline or unreachable; never presented as live.
    CachedOffline,
    /// Local unlock state has not yet finished syncing back to Steam.
    SyncPending,
}

impl SyncFreshness {
    /// Whether this data is confirmed freshly synced with Steam right now.
    pub(crate) fn is_live(self) -> bool {
        matches!(self, Self::LiveSynced)
    }

    /// Localized Game Mode status badge for the specified language.
    pub(crate) fn badge_for(self, lang: i18n::Lang) -> &'static str {
        match (self, lang) {
            (Self::LiveSynced, i18n::Lang::SimplifiedChinese) => "已同步",
            (Self::LiveSynced, _) => "Synced",
            (Self::CachedOffline, i18n::Lang::SimplifiedChinese) => "离线缓存 · 未实时同步",
            (Self::CachedOffline, _) => "Cached offline · Not live-synced",
            (Self::SyncPending, i18n::Lang::SimplifiedChinese) => "待同步 · 仅本地记录",
            (Self::SyncPending, _) => "Sync pending · Local only",
        }
    }

    /// Localized Game Mode status badge using the current global UI language.
    pub(crate) fn badge(self) -> &'static str {
        self.badge_for(i18n::language())
    }
}

/// Deterministic sorting modes for the Game Mode achievement list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum AchievementSort {
    /// Unlocked achievements first (most recently unlocked first), then locked.
    #[default]
    UnlockedRecent,
    /// Lowest valid global unlock percentage first; missing/invalid rarity last.
    RarestFirst,
    /// Case-insensitive alphabetical order by display name, then stable ID.
    Alphabetical,
}

/// View-model entry for a single achievement in Steam Game Mode.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AchievementEntry {
    /// Stable achievement identifier (e.g. Steam API name) for deterministic tie-breaking.
    pub id: String,
    /// Display title shown in Game Mode.
    pub name: String,
    /// Raw description from Steam schema or local cache.
    pub description: String,
    /// Whether Steam flags this achievement as hidden until unlocked.
    pub hidden: bool,
    /// Whether the player has unlocked this achievement.
    pub unlocked: bool,
    /// Unix timestamp in seconds when unlocked (`None` when locked or unknown).
    pub unlock_time: Option<u64>,
    /// Global player unlock percentage (`0.0..=100.0`).
    /// May contain `NaN`, infinities, or out-of-range values from raw payloads;
    /// use [`Self::sanitized_global_percent`] for safe reads.
    pub global_percent: Option<f32>,
}

impl AchievementEntry {
    /// Convert a shared `model::Achievement` into a Game Mode view-model entry.
    pub(crate) fn from_model(id: impl Into<String>, ach: &model::Achievement) -> Self {
        Self {
            id: id.into(),
            name: ach.name.clone(),
            description: ach.description.clone(),
            hidden: ach.hidden,
            unlocked: ach.unlocked,
            unlock_time: (ach.unlocked && ach.unlock_time > 0).then_some(ach.unlock_time),
            global_percent: sanitize_percent(ach.global_percent),
        }
    }

    /// Returns the global unlock percentage only when it is finite and within `0.0..=100.0`.
    pub(crate) fn sanitized_global_percent(&self) -> Option<f32> {
        self.global_percent.and_then(sanitize_percent)
    }

    /// True when the achievement is hidden and still locked, so its description must be masked.
    pub(crate) fn is_description_masked(&self) -> bool {
        self.hidden && !self.unlocked
    }

    /// Returns the description safe to display for `lang`.
    /// Locked hidden achievements mask their description while preserving `global_percent`.
    pub(crate) fn display_description_for(&self, lang: i18n::Lang) -> &str {
        if self.is_description_masked() {
            match lang {
                i18n::Lang::SimplifiedChinese => HIDDEN_DESCRIPTION_ZH,
                _ => HIDDEN_DESCRIPTION_EN,
            }
        } else {
            self.description.as_str()
        }
    }

    /// Returns the description safe to display using the current global UI language.
    pub(crate) fn display_description(&self) -> &str {
        self.display_description_for(i18n::language())
    }
}

/// Summary highlight for the rarest unlocked achievement in a game.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RarestAchievement {
    pub id: String,
    pub name: String,
    pub global_percent: f32,
}

/// Aggregated Steam Deck Game Mode achievement summary for a game.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AchievementSummary {
    pub unlocked_count: usize,
    pub total_count: usize,
    /// Exact completion percentage clamped to `0.0..=100.0` (`0.0` when `total_count == 0`).
    pub completion_percent: f32,
    /// True only when `total_count > 0` and every achievement is unlocked.
    pub is_perfect_game: bool,
    /// Unlocked achievement with the lowest valid global unlock percentage (`0.0..=100.0`).
    pub rarest_unlocked: Option<RarestAchievement>,
    /// Number of hidden achievements still locked (currently description-masked).
    pub hidden_locked_count: usize,
    /// Honest sync status of the underlying achievement data.
    pub sync_freshness: SyncFreshness,
}

impl AchievementSummary {
    /// Localized "Perfect Game / 全成就达成" badge when `is_perfect_game` is true.
    pub(crate) fn perfect_game_badge_for(&self, lang: i18n::Lang) -> Option<&'static str> {
        if !self.is_perfect_game {
            return None;
        }
        Some(match lang {
            i18n::Lang::SimplifiedChinese => PERFECT_GAME_BADGE_ZH,
            _ => PERFECT_GAME_BADGE_EN,
        })
    }

    /// Localized "Perfect Game / 全成就达成" badge using the current global UI language.
    pub(crate) fn perfect_game_badge(&self) -> Option<&'static str> {
        self.perfect_game_badge_for(i18n::language())
    }

    /// Localized sync status badge for `lang`.
    pub(crate) fn sync_badge_for(&self, lang: i18n::Lang) -> &'static str {
        self.sync_freshness.badge_for(lang)
    }

    /// Localized sync status badge using the current global UI language.
    pub(crate) fn sync_badge(&self) -> &'static str {
        self.sync_freshness.badge()
    }
}

/// Validate a raw percentage value, rejecting `NaN`, infinities, and values outside `0.0..=100.0`.
/// Normalizes `-0.0` to `0.0` for consistent comparisons.
pub(crate) fn sanitize_percent(pct: f32) -> Option<f32> {
    if pct.is_finite() && (0.0..=100.0).contains(&pct) {
        Some(if pct == 0.0 { 0.0 } else { pct })
    } else {
        None
    }
}

/// Build an [`AchievementSummary`] from a slice of [`AchievementEntry`] items.
pub(crate) fn summarize_achievements(
    entries: &[AchievementEntry],
    sync_freshness: SyncFreshness,
) -> AchievementSummary {
    let total_count = entries.len();
    let unlocked_count = entries.iter().filter(|e| e.unlocked).count();
    let hidden_locked_count = entries.iter().filter(|e| e.is_description_masked()).count();
    let is_perfect_game = total_count > 0 && unlocked_count == total_count;

    let completion_percent = if total_count == 0 || unlocked_count == 0 {
        0.0
    } else if unlocked_count == total_count {
        100.0
    } else {
        let raw = ((unlocked_count as f64 / total_count as f64) * 100.0) as f32;
        if raw >= 100.0 {
            f32::from_bits(100.0_f32.to_bits() - 1)
        } else {
            raw.clamp(0.0, 100.0)
        }
    };

    let mut rarest: Option<(&AchievementEntry, f32)> = None;
    for entry in entries.iter().filter(|e| e.unlocked) {
        let Some(pct) = entry.sanitized_global_percent() else {
            continue;
        };
        let is_rarer = match rarest {
            None => true,
            Some((best_entry, best_pct)) => match pct.total_cmp(&best_pct) {
                Ordering::Less => true,
                Ordering::Greater => false,
                Ordering::Equal => cmp_text_tiebreak(entry, best_entry) == Ordering::Less,
            },
        };
        if is_rarer {
            rarest = Some((entry, pct));
        }
    }

    let rarest_unlocked = rarest.map(|(entry, global_percent)| RarestAchievement {
        id: entry.id.clone(),
        name: entry.name.clone(),
        global_percent,
    });

    AchievementSummary {
        unlocked_count,
        total_count,
        completion_percent,
        is_perfect_game,
        rarest_unlocked,
        hidden_locked_count,
        sync_freshness,
    }
}

/// Return a deterministically sorted copy of `entries` according to `sort`.
pub(crate) fn sort_achievements(
    entries: &[AchievementEntry],
    sort: AchievementSort,
) -> Vec<AchievementEntry> {
    let mut out = entries.to_vec();
    out.sort_by(|a, b| match sort {
        AchievementSort::UnlockedRecent => b
            .unlocked
            .cmp(&a.unlocked)
            .then_with(|| {
                let tb = b.unlocked.then_some(b.unlock_time).flatten();
                let ta = a.unlocked.then_some(a.unlock_time).flatten();
                tb.cmp(&ta)
            })
            .then_with(|| cmp_text_tiebreak(a, b)),
        AchievementSort::RarestFirst => cmp_optional_percent(
            a.sanitized_global_percent(),
            b.sanitized_global_percent(),
        )
        .then_with(|| b.unlocked.cmp(&a.unlocked))
        .then_with(|| cmp_text_tiebreak(a, b)),
        AchievementSort::Alphabetical => cmp_text_tiebreak(a, b),
    });
    out
}

fn cmp_optional_percent(a: Option<f32>, b: Option<f32>) -> Ordering {
    match (a, b) {
        (Some(pa), Some(pb)) => pa.total_cmp(&pb),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    }
}

fn cmp_text_tiebreak(a: &AchievementEntry, b: &AchievementEntry) -> Ordering {
    a.name
        .to_lowercase()
        .cmp(&b.name.to_lowercase())
        .then_with(|| a.name.cmp(&b.name))
        .then_with(|| a.id.cmp(&b.id))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(
        id: &str,
        name: &str,
        description: &str,
        hidden: bool,
        unlocked: bool,
        unlock_time: Option<u64>,
        global_percent: Option<f32>,
    ) -> AchievementEntry {
        AchievementEntry {
            id: id.into(),
            name: name.into(),
            description: description.into(),
            hidden,
            unlocked,
            unlock_time,
            global_percent,
        }
    }

    #[test]
    fn zero_achievements_is_never_perfect_game_and_has_zero_completion() {
        let summary = summarize_achievements(&[], SyncFreshness::LiveSynced);
        assert_eq!(summary.unlocked_count, 0);
        assert_eq!(summary.total_count, 0);
        assert_eq!(summary.completion_percent, 0.0);
        assert!(!summary.is_perfect_game);
        assert_eq!(summary.perfect_game_badge_for(i18n::Lang::SimplifiedChinese), None);
        assert_eq!(summary.perfect_game_badge_for(i18n::Lang::English), None);
        assert_eq!(summary.rarest_unlocked, None);
        assert_eq!(summary.hidden_locked_count, 0);
    }

    #[test]
    fn perfect_game_requires_all_unlocked_and_reports_exact_100_percent() {
        let entries = vec![
            entry("ach_1", "First Blood", "Win your first battle", false, true, Some(100), Some(82.5)),
            entry("ach_2", "True Ending", "Finish the secret epilogue", true, true, Some(200), Some(3.2)),
            entry("ach_3", "Speedrunner", "Clear under 2 hours", false, true, Some(300), Some(0.8)),
        ];

        let summary = summarize_achievements(&entries, SyncFreshness::LiveSynced);
        assert_eq!(summary.unlocked_count, 3);
        assert_eq!(summary.total_count, 3);
        assert_eq!(summary.completion_percent, 100.0);
        assert!(summary.is_perfect_game);
        assert_eq!(
            summary.perfect_game_badge_for(i18n::Lang::SimplifiedChinese),
            Some("全成就达成")
        );
        assert_eq!(
            summary.perfect_game_badge_for(i18n::Lang::English),
            Some("Perfect Game")
        );
        assert_eq!(
            summary.rarest_unlocked,
            Some(RarestAchievement {
                id: "ach_3".into(),
                name: "Speedrunner".into(),
                global_percent: 0.8,
            })
        );
        assert_eq!(summary.hidden_locked_count, 0);
    }

    #[test]
    fn partial_completion_calculates_exact_percentage_and_is_not_perfect() {
        let entries = vec![
            entry("a1", "One", "Desc 1", false, true, Some(10), Some(50.0)),
            entry("a2", "Two", "Desc 2", false, false, None, Some(1.0)),
            entry("a3", "Three", "Desc 3", true, false, None, Some(0.5)),
            entry("a4", "Four", "Desc 4", false, true, Some(20), Some(12.5)),
        ];

        let summary = summarize_achievements(&entries, SyncFreshness::LiveSynced);
        assert_eq!(summary.unlocked_count, 2);
        assert_eq!(summary.total_count, 4);
        assert_eq!(summary.completion_percent, 50.0);
        assert!(!summary.is_perfect_game);
        assert_eq!(summary.hidden_locked_count, 1);
        // Locked rarer achievements (1.0%, 0.5%) must not be selected as rarest_unlocked.
        assert_eq!(
            summary.rarest_unlocked,
            Some(RarestAchievement {
                id: "a4".into(),
                name: "Four".into(),
                global_percent: 12.5,
            })
        );
    }

    #[test]
    fn hidden_achievement_masks_only_when_locked_and_preserves_global_percent() {
        let hidden_locked = entry(
            "secret_boss",
            "Secret Boss",
            "Defeat the hidden final boss without taking damage",
            true,
            false,
            None,
            Some(1.7),
        );
        assert!(hidden_locked.is_description_masked());
        assert_eq!(
            hidden_locked.display_description_for(i18n::Lang::SimplifiedChinese),
            "隐藏成就 · 解锁后可见"
        );
        assert_eq!(
            hidden_locked.display_description_for(i18n::Lang::English),
            "Hidden achievement · Details revealed once unlocked"
        );
        assert_eq!(hidden_locked.sanitized_global_percent(), Some(1.7));

        let hidden_unlocked = entry(
            "secret_boss",
            "Secret Boss",
            "Defeat the hidden final boss without taking damage",
            true,
            true,
            Some(1_700_000_000),
            Some(1.7),
        );
        assert!(!hidden_unlocked.is_description_masked());
        assert_eq!(
            hidden_unlocked.display_description_for(i18n::Lang::SimplifiedChinese),
            "Defeat the hidden final boss without taking damage"
        );
        assert_eq!(
            hidden_unlocked.display_description_for(i18n::Lang::English),
            "Defeat the hidden final boss without taking damage"
        );
        assert_eq!(hidden_unlocked.sanitized_global_percent(), Some(1.7));

        let visible_locked = entry(
            "normal",
            "Explorer",
            "Visit every region",
            false,
            false,
            None,
            Some(33.3),
        );
        assert!(!visible_locked.is_description_masked());
        assert_eq!(
            visible_locked.display_description_for(i18n::Lang::SimplifiedChinese),
            "Visit every region"
        );
    }

    #[test]
    fn nan_infinity_and_out_of_range_rarity_are_guarded_safely() {
        let entries = vec![
            entry("nan", "NaN Badge", "Corrupt NaN", false, true, Some(1), Some(f32::NAN)),
            entry("neg", "Negative", "Below zero", false, true, Some(2), Some(-5.0)),
            entry("over", "Over 100", "Above 100", false, true, Some(3), Some(105.5)),
            entry("inf", "Infinite", "Inf", false, true, Some(4), Some(f32::INFINITY)),
            entry("neg_inf", "NegInf", "NegInf", false, true, Some(5), Some(f32::NEG_INFINITY)),
            entry("valid_hi", "Common", "Valid common", false, true, Some(6), Some(42.0)),
            entry("valid_lo", "Rare", "Valid rare", false, true, Some(7), Some(2.4)),
        ];

        let summary = summarize_achievements(&entries, SyncFreshness::LiveSynced);
        assert_eq!(
            summary.rarest_unlocked,
            Some(RarestAchievement {
                id: "valid_lo".into(),
                name: "Rare".into(),
                global_percent: 2.4,
            })
        );

        // When every unlocked achievement has invalid rarity, rarest_unlocked is None.
        let all_invalid = vec![
            entry("nan", "NaN", "d", false, true, Some(1), Some(f32::NAN)),
            entry("neg", "Neg", "d", false, true, Some(2), Some(-0.1)),
            entry("over", "Over", "d", false, true, Some(3), Some(100.1)),
            entry("none", "None", "d", false, true, Some(4), None),
        ];
        let invalid_summary = summarize_achievements(&all_invalid, SyncFreshness::LiveSynced);
        assert_eq!(invalid_summary.rarest_unlocked, None);
        assert!(invalid_summary.is_perfect_game);

        // Boundary values 0.0 (including -0.0) and 100.0 are accepted.
        assert_eq!(sanitize_percent(-0.0), Some(0.0));
        assert_eq!(sanitize_percent(0.0), Some(0.0));
        assert_eq!(sanitize_percent(100.0), Some(100.0));
        assert_eq!(sanitize_percent(f32::NAN), None);
        assert_eq!(sanitize_percent(-0.001), None);
        assert_eq!(sanitize_percent(100.001), None);
    }

    #[test]
    fn offline_and_pending_sync_status_never_masquerade_as_live_synced() {
        let live = summarize_achievements(&[], SyncFreshness::LiveSynced);
        let cached = summarize_achievements(&[], SyncFreshness::CachedOffline);
        let pending = summarize_achievements(&[], SyncFreshness::SyncPending);

        assert!(live.sync_freshness.is_live());
        assert!(!cached.sync_freshness.is_live());
        assert!(!pending.sync_freshness.is_live());

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            let live_badge = live.sync_badge_for(lang);
            let cached_badge = cached.sync_badge_for(lang);
            let pending_badge = pending.sync_badge_for(lang);

            assert_ne!(cached_badge, live_badge);
            assert_ne!(pending_badge, live_badge);
            assert_ne!(cached_badge, pending_badge);
        }

        assert!(cached.sync_badge_for(i18n::Lang::SimplifiedChinese).contains("离线缓存"));
        assert!(cached.sync_badge_for(i18n::Lang::English).contains("Cached offline"));
        assert!(pending.sync_badge_for(i18n::Lang::SimplifiedChinese).contains("待同步"));
        assert!(pending.sync_badge_for(i18n::Lang::English).contains("Sync pending"));
    }

    #[test]
    fn sorting_is_deterministic_across_all_modes_and_input_permutations() {
        let base = vec![
            entry("id_c", "beta", "d", false, false, None, Some(5.0)),
            entry("id_a", "Alpha", "d", false, true, Some(100), Some(5.0)),
            entry("id_b", "alpha", "d", false, true, Some(100), Some(f32::NAN)),
            entry("id_d", "Gamma", "d", false, true, Some(250), Some(1.2)),
            entry("id_e", "Delta", "d", false, true, None, Some(12.0)),
            entry("id_f", "Epsilon", "d", false, false, None, None),
        ];
        let mut reversed = base.clone();
        reversed.reverse();

        // UnlockedRecent: unlocked first (newest timestamp desc, then no-time), then locked; ties by name/id.
        let recent_1: Vec<_> = sort_achievements(&base, AchievementSort::UnlockedRecent)
            .into_iter()
            .map(|e| e.id)
            .collect();
        let recent_2: Vec<_> = sort_achievements(&reversed, AchievementSort::UnlockedRecent)
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(recent_1, recent_2);
        assert_eq!(recent_1, vec!["id_d", "id_a", "id_b", "id_e", "id_c", "id_f"]);

        // RarestFirst: valid percent asc, ties prefer unlocked then name/id; invalid/None last.
        let rarest_1: Vec<_> = sort_achievements(&base, AchievementSort::RarestFirst)
            .into_iter()
            .map(|e| e.id)
            .collect();
        let rarest_2: Vec<_> = sort_achievements(&reversed, AchievementSort::RarestFirst)
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(rarest_1, rarest_2);
        assert_eq!(rarest_1, vec!["id_d", "id_a", "id_c", "id_e", "id_b", "id_f"]);

        // Alphabetical: case-insensitive name, then exact name ('A' < 'a'), then id.
        let alpha_1: Vec<_> = sort_achievements(&base, AchievementSort::Alphabetical)
            .into_iter()
            .map(|e| e.id)
            .collect();
        let alpha_2: Vec<_> = sort_achievements(&reversed, AchievementSort::Alphabetical)
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(alpha_1, alpha_2);
        assert_eq!(alpha_1, vec!["id_a", "id_b", "id_c", "id_e", "id_f", "id_d"]);
    }

    #[test]
    fn from_model_sanitizes_rarity_and_unlock_time() {
        let model_ach = model::Achievement {
            name: "Champion".into(),
            description: "Win the tournament".into(),
            icon: String::new(),
            icon_gray: String::new(),
            hidden: true,
            unlocked: false,
            unlock_time: 999,
            global_percent: f32::NAN,
        };
        let converted = AchievementEntry::from_model("champ", &model_ach);
        assert_eq!(converted.id, "champ");
        assert_eq!(converted.unlock_time, None);
        assert_eq!(converted.global_percent, None);
        assert!(converted.is_description_masked());
    }

    #[test]
    fn all_hidden_locked_and_all_hidden_perfect_edge_cases() {
        let all_hidden_locked = vec![
            entry("h1", "Secret I", "", true, false, None, Some(2.5)),
            entry("h2", "Secret II", "Hidden spoiler", true, false, None, Some(0.3)),
        ];
        let locked_summary = summarize_achievements(&all_hidden_locked, SyncFreshness::CachedOffline);
        assert_eq!(locked_summary.total_count, 2);
        assert_eq!(locked_summary.unlocked_count, 0);
        assert_eq!(locked_summary.completion_percent, 0.0);
        assert!(!locked_summary.is_perfect_game);
        assert_eq!(locked_summary.hidden_locked_count, 2);
        assert_eq!(locked_summary.rarest_unlocked, None);
        // Empty description on a locked hidden achievement must still display the masked label.
        assert_eq!(
            all_hidden_locked[0].display_description_for(i18n::Lang::English),
            HIDDEN_DESCRIPTION_EN
        );
        assert_eq!(
            all_hidden_locked[0].display_description_for(i18n::Lang::SimplifiedChinese),
            HIDDEN_DESCRIPTION_ZH
        );

        let all_hidden_unlocked = vec![
            entry("h1", "Secret I", "First secret", true, true, Some(10), Some(2.5)),
            entry("h2", "Secret II", "Second secret", true, true, Some(20), Some(0.3)),
        ];
        let perfect_summary =
            summarize_achievements(&all_hidden_unlocked, SyncFreshness::LiveSynced);
        assert_eq!(perfect_summary.total_count, 2);
        assert_eq!(perfect_summary.unlocked_count, 2);
        assert_eq!(perfect_summary.completion_percent, 100.0);
        assert!(perfect_summary.is_perfect_game);
        assert_eq!(perfect_summary.hidden_locked_count, 0);
        assert_eq!(
            perfect_summary.rarest_unlocked,
            Some(RarestAchievement {
                id: "h2".into(),
                name: "Secret II".into(),
                global_percent: 0.3,
            })
        );
        assert_eq!(
            all_hidden_unlocked[1].display_description_for(i18n::Lang::English),
            "Second secret"
        );
    }

    #[test]
    fn single_achievement_and_rarest_zero_tie_and_stale_locked_timestamp() {
        // 0/1 -> 0%, not perfect; 1/1 -> 100%, perfect.
        let one_locked = vec![entry("only", "Only One", "Desc", false, false, None, Some(10.0))];
        let s0 = summarize_achievements(&one_locked, SyncFreshness::LiveSynced);
        assert_eq!(s0.completion_percent, 0.0);
        assert!(!s0.is_perfect_game);

        let one_unlocked = vec![entry("only", "Only One", "Desc", false, true, Some(1), Some(10.0))];
        let s1 = summarize_achievements(&one_unlocked, SyncFreshness::LiveSynced);
        assert_eq!(s1.completion_percent, 100.0);
        assert!(s1.is_perfect_game);

        // -0.0 and 0.0 tie deterministically by name/id regardless of input order.
        let tied = vec![
            entry("z_id", "Zeta", "d", false, true, Some(1), Some(-0.0)),
            entry("a_id", "Alpha", "d", false, true, Some(2), Some(0.0)),
        ];
        let mut tied_rev = tied.clone();
        tied_rev.reverse();
        assert_eq!(
            summarize_achievements(&tied, SyncFreshness::LiveSynced).rarest_unlocked,
            summarize_achievements(&tied_rev, SyncFreshness::LiveSynced).rarest_unlocked
        );
        assert_eq!(
            summarize_achievements(&tied, SyncFreshness::LiveSynced)
                .rarest_unlocked
                .unwrap()
                .id,
            "a_id"
        );

        // Locked entry with stale unlock_time must not jump ahead of alphabetically earlier locked entry.
        let stale_locked = vec![
            entry("b_id", "Beta", "d", false, false, Some(999_999), None),
            entry("a_id", "Alpha", "d", false, false, None, None),
        ];
        let sorted_ids: Vec<_> = sort_achievements(&stale_locked, AchievementSort::UnlockedRecent)
            .into_iter()
            .map(|e| e.id)
            .collect();
        assert_eq!(sorted_ids, vec!["a_id", "b_id"]);
    }
}
