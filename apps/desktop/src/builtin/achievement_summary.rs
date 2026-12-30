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
    pub(crate) fn from_read_state(online: bool, refresh_failed: bool) -> Self {
        if online && !refresh_failed {
            Self::LiveSynced
        } else {
            Self::CachedOffline
        }
    }

    /// A cached list still proves its own row counts, but must not supply a
    /// current global rarity claim or drive a ranking by that stale number.
    pub(crate) fn allows_rarity(self) -> bool {
        matches!(self, Self::LiveSynced)
    }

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
        let disclosed = achievement_is_disclosed(ach);
        Self {
            id: id.into(),
            name: if disclosed {
                ach.name.trim().to_owned()
            } else {
                i18n::t!("Hidden achievement").to_owned()
            },
            unlocked: ach.unlocked,
            global_percent: disclosed.then(|| model_global_percent(ach.global_percent)).flatten(),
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

pub(crate) fn achievement_is_disclosed(row: &model::Achievement) -> bool {
    !row.hidden || row.unlocked
}

pub(crate) fn achievement_unlock_date(row: &model::Achievement) -> Option<u64> {
    (row.unlocked && row.unlock_time != 0).then_some(row.unlock_time)
}

/// Personal detail order, applied only to rows the viewer can see. Unknown
/// public percentages are stable at the end of their group, not measured zeros.
pub(crate) fn ordered_disclosed_achievements(
    rows: &[model::Achievement],
) -> Vec<&model::Achievement> {
    ordered_disclosed_with_rarity(rows, true)
}

fn ordered_disclosed_with_rarity(
    rows: &[model::Achievement],
    show_rarity: bool,
) -> Vec<&model::Achievement> {
    let mut rows: Vec<_> = rows.iter().filter(|row| achievement_is_disclosed(row)).collect();
    rows.sort_by(|a, b| {
        b.unlocked.cmp(&a.unlocked)
            .then_with(|| achievement_unlock_date(b).cmp(&achievement_unlock_date(a)))
            .then_with(|| {
                if !show_rarity { return Ordering::Equal; }
                match (model_global_percent(a.global_percent), model_global_percent(b.global_percent)) {
                    (Some(a), Some(b)) => b.total_cmp(&a),
                    (Some(_), None) => Ordering::Less,
                    (None, Some(_)) => Ordering::Greater,
                    (None, None) => Ordering::Equal,
                }
            })
    });
    rows
}

/// A locked secret cannot displace a public row at the preview limit.
pub(crate) fn achievement_teaser(
    rows: &[model::Achievement],
    freshness: SyncFreshness,
) -> impl Iterator<Item = &model::Achievement> {
    let ordered = if freshness.allows_rarity() {
        ordered_disclosed_achievements(rows)
    } else {
        ordered_disclosed_with_rarity(rows, false)
    };
    ordered.into_iter().take(12)
}

/// A successful full list (even empty) takes precedence over the coarse
/// summary, whose zero/unknown denominator or invalid counts prove nothing.
pub(crate) fn resolved_achievement_progress(
    full_list_counts: Option<(usize, usize)>,
    coarse_counts: Option<(u32, u32)>,
) -> Option<(usize, usize)> {
    full_list_counts
        .map(|(done, total)| (done.min(total), total))
        .or_else(|| {
            coarse_counts
                .filter(|&(done, total)| total != 0 && done <= total)
                .map(|(done, total)| (done as usize, total as usize))
        })
}

/// Keep a real tiny positive percentage distinct from the model's unknown zero,
/// and never round a measured rate below 100% into universal completion.
pub(crate) fn achievement_rarity_number(percent: f32) -> String {
    if percent > 0.0 && percent < 0.05 {
        return "<0.1".to_owned();
    }
    let rounded = format!("{percent:.1}");
    if percent < 100.0 && rounded == "100.0" {
        ">99.9".to_owned()
    } else {
        rounded
    }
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
    for entry in entries.iter().filter(|e| e.unlocked && sync_freshness.allows_rarity()) {
        if entry.name.trim().is_empty() {
            continue;
        }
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

    fn detail_fixture(name: &str, hidden: bool, unlocked: bool, time: u64, pct: f32) -> model::Achievement {
        model::Achievement {
            name: name.into(),
            hidden,
            unlocked,
            unlock_time: time,
            global_percent: pct,
            ..Default::default()
        }
    }

    fn teaser_names(rows: &[model::Achievement]) -> Vec<&str> {
        achievement_teaser(rows, SyncFreshness::LiveSynced).map(|row| row.name.as_str()).collect()
    }

    #[test]
    fn w52_detail_achievement_teaser_never_spends_public_slots_on_locked_secrets() {
        let mut rows: Vec<_> = (1..=13)
            .map(|i| detail_fixture(&format!("public-{i:02}"), false, false, 0, i as f32))
            .collect();
        rows.insert(1, detail_fixture("secret-a", true, false, 9_999, 99.0));
        rows.insert(9, detail_fixture("secret-b", true, false, 3, 0.01));
        let expected: Vec<_> = (2..=13).rev().map(|i| format!("public-{i:02}")).collect();
        assert!(teaser_names(&rows).into_iter().eq(expected.iter().map(String::as_str)));

        rows[1].global_percent = 0.01;
        rows[1].unlock_time = 3;
        rows[9].global_percent = 99.0;
        rows[9].unlock_time = 9_999;
        assert!(teaser_names(&rows).into_iter().eq(expected.iter().map(String::as_str)));

        rows[1].unlocked = true;
        let names = teaser_names(&rows);
        assert_eq!(names.len(), 12);
        assert_eq!(names[0], "secret-a");
        assert!(names[1..].iter().copied().eq(expected[..11].iter().map(String::as_str)));
        assert!(!names.contains(&"secret-b"));
    }

    #[test]
    fn w52_detail_achievement_public_order_has_real_dates_and_never_ranks_unknown_zero_as_known() {
        let rows = [
            detail_fixture("unknown-zero", false, false, 999, 0.0),
            detail_fixture("rare-public", false, false, 0, 0.01),
            detail_fixture("older-unlock", false, true, 1, 100.0),
            detail_fixture("unknown-invalid", false, false, 0, f32::NAN),
            detail_fixture("newer-unlock", true, true, 9, 1.0),
            detail_fixture("common-public", false, false, 0, 55.0),
        ];
        assert_eq!(teaser_names(&rows), [
            "newer-unlock", "older-unlock", "common-public", "rare-public",
            "unknown-zero", "unknown-invalid",
        ]);
        assert_eq!(achievement_unlock_date(&rows[0]), None);
        assert_eq!(achievement_unlock_date(&rows[4]), Some(9));
        assert_eq!(model_global_percent(rows[0].global_percent), None);
        assert_eq!(achievement_rarity_number(rows[1].global_percent), "<0.1");
        assert_eq!(achievement_rarity_number(0.0), "0.0"); // Explicit typed zero only.
        assert_eq!(achievement_rarity_number(99.94), "99.9");
        assert_eq!(achievement_rarity_number(99.99), ">99.9");
        assert_eq!(
            achievement_rarity_number(f32::from_bits(100.0_f32.to_bits() - 1)),
            ">99.9"
        );
        assert_eq!(achievement_rarity_number(100.0), "100.0");
    }

    #[test]
    fn w52_detail_achievement_masked_only_cache_still_has_full_count_and_localized_read_status() {
        let mut rows = [
            detail_fixture("secret-a", true, false, 9_999, 63.0),
            detail_fixture("secret-b", true, false, 3, 0.01),
        ];
        assert!(teaser_names(&rows).is_empty());
        let entries = rows.iter().enumerate().map(|(i, row)| AchievementEntry::from_model(i.to_string(), row))
            .collect::<Vec<_>>();
        assert!(entries.iter().all(|entry| entry.name == i18n::t!("Hidden achievement") && entry.global_percent.is_none()));
        let cached = summarize_achievements(&entries, SyncFreshness::CachedOffline);
        assert_eq!((cached.unlocked_count, cached.total_count), (0, 2));
        assert!(cached.rarest_unlocked.is_none());
        assert!(!cached.is_perfect_game);
        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            assert_eq!(cached.sync_badge_for(lang), i18n::tr_for_language(lang, "Previously loaded achievement results."));
            assert_ne!(cached.sync_badge_for(lang), SyncFreshness::LiveSynced.badge_for(lang));
        }

        rows[1].unlocked = true;
        let unlocked = AchievementEntry::from_model("b", &rows[1]);
        let cached = summarize_achievements(&[entries[0].clone(), unlocked], SyncFreshness::CachedOffline);
        assert_eq!((cached.unlocked_count, cached.total_count), (1, 2));
        assert!(cached.rarest_unlocked.is_none());
        let live = summarize_achievements(
            &[entries[0].clone(), AchievementEntry::from_model("b", &rows[1])],
            SyncFreshness::LiveSynced,
        );
        assert_eq!(live.rarest_unlocked.unwrap().name, "secret-b");
    }

    #[test]
    fn w52_achievement_empty_full_list_is_authoritative_and_coarse_unknown_is_not_progress() {
        for total in 0..=32 {
            for done in 0..=33 {
                let coarse = Some((done, total));
                assert_eq!(resolved_achievement_progress(Some((0, 0)), coarse), Some((0, 0)));
                assert_eq!(resolved_achievement_progress(Some((3, 7)), coarse), Some((3, 7)));
                assert_eq!(resolved_achievement_progress(None, coarse),
                    (total != 0 && done <= total).then_some((done as usize, total as usize)));
            }
        }
        assert_eq!(resolved_achievement_progress(None, None), None);
    }

    #[test]
    fn w52_cached_achievement_rarity_neither_highlights_nor_reorders_the_visible_rows() {
        let mut rows = [
            detail_fixture("first", false, false, 0, 1.0),
            detail_fixture("second", false, false, 0, 99.0),
            detail_fixture("unlocked", false, true, 2, 5.0),
            detail_fixture("hidden", true, false, 900, 0.01),
        ];
        for online in [false, true] {
            for refresh_failed in [false, true] {
                let freshness = SyncFreshness::from_read_state(online, refresh_failed);
                let live = online && !refresh_failed;
                let entries: Vec<_> = rows.iter().enumerate()
                    .map(|(i, row)| AchievementEntry::from_model(i.to_string(), row))
                    .collect();
                let summary = summarize_achievements(&entries, freshness);
                assert_eq!((summary.unlocked_count, summary.total_count), (1, 4));
                assert_eq!(summary.rarest_unlocked.is_some(), live);
                assert!(!summary.is_perfect_game);
                let ordered: Vec<_> = achievement_teaser(&rows, freshness)
                    .map(|row| row.name.as_str()).collect();
                assert_eq!(ordered, if live { ["unlocked", "second", "first"] }
                    else { ["unlocked", "first", "second"] });
            }
        }
        // A readback unlock, not a display hint, now makes the secret eligible.
        rows[3].unlocked = true;
        rows[3].name = "Déverrouillé".into();
        let entries: Vec<_> = rows.iter().enumerate()
            .map(|(i, row)| AchievementEntry::from_model(i.to_string(), row))
            .collect();
        let live = summarize_achievements(&entries, SyncFreshness::LiveSynced);
        assert_eq!((live.unlocked_count, live.total_count), (2, 4));
        assert_eq!(live.rarest_unlocked.unwrap().name, "Déverrouillé");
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

    #[test]
    fn w53_achievement_summary_offline_switch_and_blank_name_guard() {
        let rows = [
            detail_fixture("   ", false, true, 10, 0.2),
            detail_fixture("Named Rare", false, true, 5, 4.5),
            detail_fixture("Common Locked", false, false, 0, 80.0),
            detail_fixture("Rare Locked", false, false, 0, 1.0),
        ];
        let entries: Vec<_> = rows
            .iter()
            .enumerate()
            .map(|(i, row)| AchievementEntry::from_model(format!("a-{i}"), row))
            .collect();

        // Online: blank-named unlocked counts toward progress, but rarest highlight skips blank title.
        let live = summarize_achievements(&entries, SyncFreshness::from_read_state(true, false));
        assert_eq!((live.unlocked_count, live.total_count), (2, 4));
        assert_eq!(live.rarest_unlocked.as_ref().map(|r| r.name.as_str()), Some("Named Rare"));

        // Offline or refresh-failed: suppresses stale rarity highlight and rarity-based teaser sort.
        for freshness in [
            SyncFreshness::from_read_state(false, false),
            SyncFreshness::from_read_state(true, true),
            SyncFreshness::from_read_state(false, true),
        ] {
            assert!(!freshness.allows_rarity());
            let cached = summarize_achievements(&entries, freshness);
            assert_eq!((cached.unlocked_count, cached.total_count), (2, 4));
            assert!(cached.rarest_unlocked.is_none());
            let teaser: Vec<_> = achievement_teaser(&rows, freshness)
                .map(|r| r.name.as_str())
                .collect();
            assert_eq!(teaser, ["   ", "Named Rare", "Common Locked", "Rare Locked"]);
        }

        // Clamping malformed full-list counts while keeping authoritative empty list intact.
        assert_eq!(resolved_achievement_progress(Some((9, 4)), Some((1, 4))), Some((4, 4)));
        assert_eq!(resolved_achievement_progress(Some((0, 0)), Some((3, 10))), Some((0, 0)));
    }
}
