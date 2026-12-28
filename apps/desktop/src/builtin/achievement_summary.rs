//! Steam Game Mode achievement summary view model.
//!
//! Pure, deterministic view-model helpers for rendering a game's achievement
//! header, rarest unlocked highlight, and honest offline sync status.

use std::cmp::Ordering;

pub(crate) const PERFECT_GAME_BADGE_ZH: &str = "全成就达成";
pub(crate) const PERFECT_GAME_BADGE_EN: &str = "Perfect Game";

/// Presentation context supplied by the game-detail caller. The shared
/// cache does not carry a per-list fresh-session receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SyncFreshness {
    /// Legacy online variant: results available, not proof of a fresh sync.
    LiveSynced,
    /// Offline or a failed refresh; only previous results can be displayed.
    CachedOffline,
}

impl SyncFreshness {
    /// Localized Game Mode status badge for the specified language.
    pub(crate) fn badge_for(self, lang: i18n::Lang) -> &'static str {
        // An Online flag plus a cache hit cannot attest current-generation
        // synchrony. Likewise, a failed refresh while connected is not offline.
        let key = match self {
            Self::LiveSynced => "Achievement results",
            Self::CachedOffline => "Previously loaded achievement results.",
        };
        i18n::tr_for_language(lang, key)
    }

    /// Localized Game Mode status badge using the current global UI language.
    pub(crate) fn badge(self) -> &'static str {
        self.badge_for(i18n::language())
    }
}

/// View-model entry for a single achievement in Steam Game Mode.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AchievementEntry {
    /// Stable achievement identifier (e.g. Steam API name) for deterministic tie-breaking.
    pub id: String,
    /// Display title shown in Game Mode.
    pub name: String,
    /// Whether the player has unlocked this achievement.
    pub unlocked: bool,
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
            name: if ach.hidden && !ach.unlocked {
                i18n::t!("Hidden achievement").to_owned()
            } else {
                ach.name.trim().to_owned()
            },
            unlocked: ach.unlocked,
            global_percent: model_global_percent(ach.global_percent),
        }
    }

    /// Returns the global unlock percentage only when it is finite and within `0.0..=100.0`.
    pub(crate) fn sanitized_global_percent(&self) -> Option<f32> {
        self.global_percent.and_then(sanitize_percent)
    }
}

/// Summary highlight for the rarest unlocked achievement in a game.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RarestAchievement {
    #[cfg(test)]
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
    #[cfg(test)]
    pub completion_percent: f32,
    /// True only when `total_count > 0` and every achievement is unlocked.
    pub is_perfect_game: bool,
    /// Unlocked achievement with the lowest valid global unlock percentage (`0.0..=100.0`).
    pub rarest_unlocked: Option<RarestAchievement>,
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
    #[cfg(test)]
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

/// The current shared achievement model stores absent/unparseable rarity
/// as 0.0 (both personal and friend schema readers). Until that boundary
/// preserves provenance, a model zero is not evidence of a rare achievement.
/// Explicitly observed zeros in other typed inputs remain valid.
pub(crate) fn model_global_percent(raw: f32) -> Option<f32> {
    sanitize_percent(raw).filter(|pct| *pct > 0.0)
}

/// Clamp a count to the known total, keeping the full game denominator.
/// A zero total must not produce a percentage claim or a non-finite ratio.
pub(crate) fn completion_stats(done: usize, total: usize) -> (usize, usize, usize, f32) {
    let done = done.min(total);
    if total == 0 { return (0, 0, 0, 0.0); }
    let pct = ((done as u128 * 100) / total as u128) as usize;
    let ratio = (done as f64 / total as f64) as f32;
    let ratio = if done < total && ratio >= 1.0 {
        f32::from_bits(1.0_f32.to_bits() - 1)
    } else { ratio };
    (done, total, pct, ratio)
}

/// Build an [`AchievementSummary`] from a slice of [`AchievementEntry`] items.
pub(crate) fn summarize_achievements(
    entries: &[AchievementEntry],
    sync_freshness: SyncFreshness,
) -> AchievementSummary {
    let total_count = entries.len();
    let unlocked_count = entries.iter().filter(|e| e.unlocked).count();
    let is_perfect_game = total_count > 0 && unlocked_count == total_count;

    #[cfg(test)]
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
        #[cfg(test)]
        id: entry.id.clone(),
        name: entry.name.clone(),
        global_percent,
    });

    AchievementSummary {
        unlocked_count,
        total_count,
        #[cfg(test)]
        completion_percent,
        is_perfect_game,
        rarest_unlocked,
        sync_freshness,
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

    fn entry(id: &str, name: &str, unlocked: bool, global_percent: Option<f32>) -> AchievementEntry {
        AchievementEntry {
            id: id.into(),
            name: name.into(),
            unlocked,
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
    }

    #[test]
    fn perfect_game_requires_all_unlocked_and_reports_exact_100_percent() {
        let entries = vec![
            entry("ach_1", "First Blood", true, Some(82.5)),
            entry("ach_2", "True Ending", true, Some(3.2)),
            entry("ach_3", "Speedrunner", true, Some(0.8)),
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
    }

    #[test]
    fn partial_completion_calculates_exact_percentage_and_is_not_perfect() {
        let entries = vec![
            entry("a1", "One", true, Some(50.0)),
            entry("a2", "Two", false, Some(1.0)),
            entry("a3", "Three", false, Some(0.5)),
            entry("a4", "Four", true, Some(12.5)),
        ];

        let summary = summarize_achievements(&entries, SyncFreshness::LiveSynced);
        assert_eq!(summary.unlocked_count, 2);
        assert_eq!(summary.total_count, 4);
        assert_eq!(summary.completion_percent, 50.0);
        assert!(!summary.is_perfect_game);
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
    fn nan_infinity_and_out_of_range_rarity_are_guarded_safely() {
        let entries = vec![
            entry("nan", "NaN Badge", true, Some(f32::NAN)),
            entry("neg", "Negative", true, Some(-5.0)),
            entry("over", "Over 100", true, Some(105.5)),
            entry("inf", "Infinite", true, Some(f32::INFINITY)),
            entry("neg_inf", "NegInf", true, Some(f32::NEG_INFINITY)),
            entry("valid_hi", "Common", true, Some(42.0)),
            entry("valid_lo", "Rare", true, Some(2.4)),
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
            entry("nan", "NaN", true, Some(f32::NAN)),
            entry("neg", "Neg", true, Some(-0.1)),
            entry("over", "Over", true, Some(100.1)),
            entry("none", "None", true, None),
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
    fn offline_sync_status_never_masquerades_as_live_synced() {
        let live = summarize_achievements(&[], SyncFreshness::LiveSynced);
        let cached = summarize_achievements(&[], SyncFreshness::CachedOffline);

        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            let live_badge = live.sync_badge_for(lang);
            let cached_badge = cached.sync_badge_for(lang);
            assert_ne!(cached_badge, live_badge);
        }

        assert_eq!(live.sync_badge_for(i18n::Lang::English), "Achievement results");
        assert_eq!(cached.sync_badge_for(i18n::Lang::English), "Previously loaded achievement results.");
    }

    #[test]
    fn from_model_sanitizes_rarity() {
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
        assert_eq!(converted.name, i18n::t!("Hidden achievement"));
        assert!(!converted.unlocked);
        assert_eq!(converted.global_percent, None);
    }

    #[test]
    fn w37_model_fallback_zero_cannot_win_rarest_unlocked() {
        let zero = model::Achievement { name: "Ambiguous".into(), unlocked: true, global_percent: 0.0, ..Default::default() };
        let rare = model::Achievement { name: "Observed".into(), unlocked: true, global_percent: 1.3, ..Default::default() };
        let zero = AchievementEntry::from_model("zero", &zero);
        let rare = AchievementEntry::from_model("rare", &rare);
        assert_eq!(zero.global_percent, None);
        assert_eq!(model_global_percent(-0.0), None);
        assert_eq!(model_global_percent(100.0), Some(100.0));
        let summary = summarize_achievements(&[zero, rare], SyncFreshness::LiveSynced);
        assert_eq!(summary.rarest_unlocked.unwrap().id, "rare");
        let huge = completion_stats(usize::MAX - 1, usize::MAX);
        assert_eq!(huge.2, 99);
        assert!(huge.3 < 1.0);
    }

    #[test]
    fn single_achievement_and_rarest_zero_tie() {
        // 0/1 -> 0%, not perfect; 1/1 -> 100%, perfect.
        let one_locked = vec![entry("only", "Only One", false, Some(10.0))];
        let s0 = summarize_achievements(&one_locked, SyncFreshness::LiveSynced);
        assert_eq!(s0.completion_percent, 0.0);
        assert!(!s0.is_perfect_game);

        let one_unlocked = vec![entry("only", "Only One", true, Some(10.0))];
        let s1 = summarize_achievements(&one_unlocked, SyncFreshness::LiveSynced);
        assert_eq!(s1.completion_percent, 100.0);
        assert!(s1.is_perfect_game);

        // -0.0 and 0.0 tie deterministically by name/id regardless of input order.
        let tied = vec![
            entry("z_id", "Zeta", true, Some(-0.0)),
            entry("a_id", "Alpha", true, Some(0.0)),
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
    }
}
