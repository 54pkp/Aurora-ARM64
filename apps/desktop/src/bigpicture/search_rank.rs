//! Deterministic, zero-disk-state Steam Game Mode library search ranker.
//!
//! Privacy (C09): this module performs pure in-memory ranking on caller-owned
//! slices. It never writes search queries, Pinyin input, or history to disk,
//! and keeps no global mutable state.

#![allow(dead_code)]

use model::AppId;

/// A library item considered by [`rank_candidates`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SearchCandidate<'a> {
    pub app_id: AppId,
    pub title: &'a str,
    pub localized_title: Option<&'a str>,
    pub installed: bool,
    pub last_played: u64,
}

/// Match quality tier, ordered from strongest (lowest discriminant) to weakest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MatchTier {
    Exact = 0,
    Prefix = 1,
    Acronym = 2,
    Substring = 3,
    Unfiltered = 4,
}

/// A candidate that matched the query, paired with its winning [`MatchTier`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RankedCandidate<'a> {
    pub candidate: &'a SearchCandidate<'a>,
    pub tier: MatchTier,
}

/// Rank `candidates` against `query` in deterministic order.
///
/// Ranking tiers (highest to lowest):
/// 1. [`MatchTier::Exact`] — exact title or localized title match.
/// 2. [`MatchTier::Prefix`] — case-insensitive, Unicode-safe prefix match.
/// 3. [`MatchTier::Acronym`] — word-boundary acronym / initials match
///    (e.g. `"hl2"` -> `"Half-Life 2"`, `"tk2"` -> `"Toukiden 2"`,
///    `"ai"` -> `"Alien Isolation"`).
/// 4. [`MatchTier::Substring`] — CJK / English substring match (including
///    multi-token queries matched across title and localized title).
///
/// When `query` is empty or whitespace-only, all candidates are returned under
/// [`MatchTier::Unfiltered`].
///
/// Within the same tier, ties break deterministically by:
/// 1. `installed` (`true` before `false`),
/// 2. `last_played` (more recent timestamp first),
/// 3. normalized title ascending, then raw title ascending, then `app_id` ascending.
pub(crate) fn rank_candidates<'a>(
    query: &str,
    candidates: &'a [SearchCandidate<'a>],
) -> Vec<RankedCandidate<'a>> {
    let norm_query = normalize(query);
    if norm_query.is_empty() {
        let mut ranked: Vec<(RankedCandidate<'a>, String)> = candidates
            .iter()
            .map(|candidate| {
                (
                    RankedCandidate { candidate, tier: MatchTier::Unfiltered },
                    normalize(candidate.title),
                )
            })
            .collect();
        sort_ranked(&mut ranked);
        return ranked.into_iter().map(|(item, _)| item).collect();
    }

    let query_tokens: Vec<&str> = norm_query.split(' ').collect();
    let acronym_query: Option<Vec<char>> = if query_tokens.len() == 1 {
        let chars: Vec<char> = norm_query.chars().collect();
        if chars.len() >= 2 && chars.iter().all(|ch| ch.is_alphanumeric()) {
            Some(chars)
        } else {
            None
        }
    } else {
        None
    };

    let mut ranked: Vec<(RankedCandidate<'a>, String)> = Vec::new();
    for candidate in candidates {
        let norm_title = normalize(candidate.title);
        let norm_localized = candidate.localized_title.map(normalize);

        let best_single = match_title(
            &norm_query,
            acronym_query.as_deref(),
            candidate.title,
            &norm_title,
        );
        let best_localized = match (candidate.localized_title, norm_localized.as_deref()) {
            (Some(raw_loc), Some(norm_loc)) if !norm_loc.is_empty() => {
                match_title(&norm_query, acronym_query.as_deref(), raw_loc, norm_loc)
            }
            _ => None,
        };

        let mut tier = best_tier(best_single, best_localized);

        // Multi-token fallback: every whitespace-separated token must match
        // against either the primary title or the localized title.
        if tier.is_none() && query_tokens.len() >= 2 {
            let all_tokens_match = query_tokens.iter().all(|token| {
                let token_in_title = norm_title.contains(token);
                let token_in_localized =
                    norm_localized.as_deref().is_some_and(|loc| loc.contains(token));
                if token_in_title || token_in_localized {
                    return true;
                }
                let token_chars: Vec<char> = token.chars().collect();
                if token_chars.len() >= 2 && token_chars.iter().all(|ch| ch.is_alphanumeric()) {
                    let title_words = extract_words(candidate.title);
                    if matches_acronym(&title_words, &token_chars) {
                        return true;
                    }
                    if let Some(raw_loc) = candidate.localized_title {
                        let loc_words = extract_words(raw_loc);
                        if matches_acronym(&loc_words, &token_chars) {
                            return true;
                        }
                    }
                }
                false
            });
            if all_tokens_match {
                tier = Some(MatchTier::Substring);
            }
        }

        if let Some(tier) = tier {
            ranked.push((RankedCandidate { candidate, tier }, norm_title));
        }
    }

    sort_ranked(&mut ranked);
    ranked.into_iter().map(|(item, _)| item).collect()
}

fn best_tier(a: Option<MatchTier>, b: Option<MatchTier>) -> Option<MatchTier> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn sort_ranked(ranked: &mut [(RankedCandidate<'_>, String)]) {
    ranked.sort_by(|(a, a_norm), (b, b_norm)| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| b.candidate.installed.cmp(&a.candidate.installed))
            .then_with(|| b.candidate.last_played.cmp(&a.candidate.last_played))
            .then_with(|| a_norm.cmp(b_norm))
            .then_with(|| a.candidate.title.cmp(b.candidate.title))
            .then_with(|| a.candidate.app_id.cmp(&b.candidate.app_id))
    });
}

fn match_title(
    norm_query: &str,
    acronym_query: Option<&[char]>,
    raw_title: &str,
    norm_title: &str,
) -> Option<MatchTier> {
    if norm_title.is_empty() {
        return None;
    }
    if norm_title == norm_query {
        return Some(MatchTier::Exact);
    }
    if norm_title.starts_with(norm_query) {
        return Some(MatchTier::Prefix);
    }
    if let Some(query_chars) = acronym_query {
        let words = extract_words(raw_title);
        if matches_acronym(&words, query_chars) {
            return Some(MatchTier::Acronym);
        }
    }
    if norm_title.contains(norm_query) {
        return Some(MatchTier::Substring);
    }
    None
}

/// Fold full-width ASCII (`！..=～`) to ASCII, lowercase via Unicode case
/// mapping, and collapse all whitespace runs to a single ASCII space.
fn normalize(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_space = false;
    for raw_ch in text.chars() {
        let ch = fold_fullwidth(raw_ch);
        if ch.is_whitespace() {
            if !out.is_empty() {
                pending_space = true;
            }
        } else {
            if pending_space {
                out.push(' ');
                pending_space = false;
            }
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

fn fold_fullwidth(ch: char) -> char {
    match ch {
        '！'..='～' => char::from_u32(ch as u32 - 0xfee0).unwrap_or(ch),
        _ => ch,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharKind {
    Digit,
    Upper,
    LowerOrOther,
}

/// Split a raw title into lowercase alphanumeric words on punctuation,
/// whitespace, CamelCase boundaries, and letter/digit transitions.
fn extract_words(raw: &str) -> Vec<Vec<char>> {
    let mut words = Vec::new();
    let mut current: Vec<char> = Vec::new();
    let mut prev_kind: Option<CharKind> = None;

    for raw_ch in raw.chars() {
        let ch = fold_fullwidth(raw_ch);
        if !ch.is_alphanumeric() {
            if !current.is_empty() {
                words.push(std::mem::take(&mut current));
            }
            prev_kind = None;
            continue;
        }

        let kind = if ch.is_numeric() {
            CharKind::Digit
        } else if ch.is_uppercase() {
            CharKind::Upper
        } else {
            CharKind::LowerOrOther
        };

        let is_boundary = match prev_kind {
            Some(CharKind::LowerOrOther) if kind == CharKind::Upper => true,
            Some(prev) if (prev == CharKind::Digit) != (kind == CharKind::Digit) => true,
            _ => false,
        };

        if is_boundary && !current.is_empty() {
            words.push(std::mem::take(&mut current));
        }

        current.extend(ch.to_lowercase());
        prev_kind = Some(kind);
    }

    if !current.is_empty() {
        words.push(current);
    }
    words
}

/// Match `query` as a word-boundary acronym / initials sequence across `words`.
///
/// Rules:
/// - `query[0]` must match the first character of some word.
/// - Each subsequent query character either jumps to the first character of a
///   later word, or advances forward inside the current word (whose first
///   character was already matched).
/// - At least two distinct words must contribute a word-start match.
fn matches_acronym(words: &[Vec<char>], query: &[char]) -> bool {
    if query.len() < 2 || words.len() < 2 {
        return false;
    }

    // For each word `w`, store the earliest char index `c` reached in `words[w]`
    // after matching the current query prefix:
    // - `single[w]`: only word `w` has been used so far.
    // - `multi[w]`: at least two distinct words have been used, ending in `w`.
    let mut single: Vec<Option<usize>> = words
        .iter()
        .map(|w| if w.first() == Some(&query[0]) { Some(0) } else { None })
        .collect();
    let mut multi: Vec<Option<usize>> = vec![None; words.len()];

    if single.iter().all(Option::is_none) {
        return false;
    }

    for &qch in &query[1..] {
        let mut next_single = vec![None; words.len()];
        let mut next_multi = vec![None; words.len()];
        let mut seen_any_prev = false;

        for (w, word) in words.iter().enumerate() {
            if seen_any_prev && word.first() == Some(&qch) {
                next_multi[w] = Some(0);
            }

            if let Some(pos) = single[w] {
                if let Some(rel) = word[pos + 1..].iter().position(|&c| c == qch) {
                    next_single[w] = Some(pos + 1 + rel);
                }
            }

            if next_multi[w].is_none() {
                if let Some(pos) = multi[w] {
                    if let Some(rel) = word[pos + 1..].iter().position(|&c| c == qch) {
                        next_multi[w] = Some(pos + 1 + rel);
                    }
                }
            }

            if single[w].is_some() || multi[w].is_some() {
                seen_any_prev = true;
            }
        }

        single = next_single;
        multi = next_multi;

        if single.iter().all(Option::is_none) && multi.iter().all(Option::is_none) {
            return false;
        }
    }

    multi.iter().any(Option::is_some)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cand<'a>(
        app_id: AppId,
        title: &'a str,
        localized_title: Option<&'a str>,
        installed: bool,
        last_played: u64,
    ) -> SearchCandidate<'a> {
        SearchCandidate { app_id, title, localized_title, installed, last_played }
    }

    #[test]
    fn exact_match_ranks_above_prefix_acronym_and_substring() {
        let items = [
            cand(1, "Super Star Wars", None, true, 500),
            cand(2, "Star Wars: Squadrons", None, true, 900),
            cand(3, "Star", None, false, 0),
            cand(4, "Silent Thunder And Rain", None, true, 1000),
        ];

        let ranked = rank_candidates("star", &items);
        let ids: Vec<(AppId, MatchTier)> =
            ranked.iter().map(|r| (r.candidate.app_id, r.tier)).collect();
        assert_eq!(
            ids,
            vec![
                (3, MatchTier::Exact),
                (2, MatchTier::Prefix),
                (4, MatchTier::Acronym),
                (1, MatchTier::Substring),
            ]
        );
    }

    #[test]
    fn exact_and_prefix_match_localized_chinese_titles() {
        let items = [
            cand(10, "Black Myth: Wukong", Some("黑神话：悟空"), false, 0),
            cand(11, "Wukong Chronicles", Some("悟空传"), true, 300),
            cand(12, "Mythical Journey", Some("黑神话：序章"), true, 400),
        ];

        // Full-width and ASCII colon both normalize to exact match.
        let exact = rank_candidates("黑神话:悟空", &items);
        assert_eq!(exact.len(), 1);
        assert_eq!(exact[0].candidate.app_id, 10);
        assert_eq!(exact[0].tier, MatchTier::Exact);

        // Prefix match across localized titles, tie-broken by installed/recency.
        let prefix = rank_candidates("黑神话", &items);
        assert_eq!(
            prefix.iter().map(|r| (r.candidate.app_id, r.tier)).collect::<Vec<_>>(),
            vec![(12, MatchTier::Prefix), (10, MatchTier::Prefix)]
        );

        // Substring vs prefix on "悟空".
        let wukong = rank_candidates("悟空", &items);
        assert_eq!(
            wukong.iter().map(|r| (r.candidate.app_id, r.tier)).collect::<Vec<_>>(),
            vec![(11, MatchTier::Prefix), (10, MatchTier::Substring)]
        );
    }

    #[test]
    fn acronym_and_initials_match_word_boundaries() {
        let items = [
            cand(220, "Half-Life 2", None, true, 100),
            cand(551730, "Toukiden 2", None, true, 200),
            cand(948740, "AI: THE SOMNIUM FILES", None, false, 50),
            cand(214490, "Alien: Isolation", None, true, 300),
            cand(999, "The Dark 2", None, true, 999),
            cand(998, "Saints Row", None, true, 999),
        ];

        let hl2 = rank_candidates("hl2", &items);
        assert_eq!(hl2.len(), 1);
        assert_eq!(hl2[0].candidate.app_id, 220);
        assert_eq!(hl2[0].tier, MatchTier::Acronym);

        let tk2 = rank_candidates("tk2", &items);
        assert_eq!(tk2.len(), 1);
        assert_eq!(tk2[0].candidate.app_id, 551730);
        assert_eq!(tk2[0].tier, MatchTier::Acronym);

        // "ai" is Prefix on "AI: THE SOMNIUM FILES", Acronym on "Alien: Isolation",
        // and Substring on "Saints Row".
        let ai = rank_candidates("ai", &items);
        assert_eq!(
            ai.iter().map(|r| (r.candidate.app_id, r.tier)).collect::<Vec<_>>(),
            vec![
                (948740, MatchTier::Prefix),
                (214490, MatchTier::Acronym),
                (998, MatchTier::Substring),
            ]
        );

        // Multi-word initials for "AI: THE SOMNIUM FILES".
        let atsf = rank_candidates("ATSF", &items);
        assert_eq!(atsf.len(), 1);
        assert_eq!(atsf[0].candidate.app_id, 948740);
        assert_eq!(atsf[0].tier, MatchTier::Acronym);
    }

    #[test]
    fn acronym_does_not_false_match_single_word_subsequence() {
        let items = [cand(1, "Half-Life", None, true, 100)];
        assert!(rank_candidates("hf", &items).is_empty());
    }

    #[test]
    fn camel_case_and_digit_transitions_form_acronym_boundaries() {
        let items = [
            cand(1, "BioShock Infinite", None, true, 100),
            cand(2, "Dota2", None, true, 100),
        ];

        let bsi = rank_candidates("bsi", &items);
        assert_eq!(bsi.len(), 1);
        assert_eq!(bsi[0].candidate.app_id, 1);
        assert_eq!(bsi[0].tier, MatchTier::Acronym);

        let d2 = rank_candidates("d2", &items);
        assert_eq!(d2.len(), 1);
        assert_eq!(d2[0].candidate.app_id, 2);
        assert_eq!(d2[0].tier, MatchTier::Acronym);
    }

    #[test]
    fn mixed_cjk_and_english_queries_match_across_titles() {
        let items = [
            cand(10, "Black Myth: Wukong", Some("黑神话：悟空"), true, 200),
            cand(11, "Cyberpunk 2077", Some("赛博朋克 2077"), true, 100),
            cand(12, "Half-Life 2", Some("半衰期 2"), false, 50),
        ];

        let mixed = rank_candidates("黑神话 wukong", &items);
        assert_eq!(mixed.len(), 1);
        assert_eq!(mixed[0].candidate.app_id, 10);
        assert_eq!(mixed[0].tier, MatchTier::Substring);

        let mixed_num = rank_candidates("赛博 2077", &items);
        assert_eq!(mixed_num.len(), 1);
        assert_eq!(mixed_num[0].candidate.app_id, 11);
        assert_eq!(mixed_num[0].tier, MatchTier::Substring);

        // Missing token must reject the candidate.
        assert!(rank_candidates("黑神话 2077", &items).is_empty());
    }

    #[test]
    fn empty_and_whitespace_queries_return_all_in_deterministic_tie_order() {
        let items = [
            cand(4, "Zeta", None, false, 999),
            cand(3, "Beta", None, true, 100),
            cand(2, "Alpha", None, true, 100),
            cand(1, "Gamma", None, true, 500),
            cand(5, "Delta", None, false, 100),
        ];

        for query in ["", "   ", "\t\n\u{3000}"] {
            let ranked = rank_candidates(query, &items);
            assert_eq!(
                ranked.iter().map(|r| (r.candidate.app_id, r.tier)).collect::<Vec<_>>(),
                vec![
                    (1, MatchTier::Unfiltered),
                    (2, MatchTier::Unfiltered),
                    (3, MatchTier::Unfiltered),
                    (4, MatchTier::Unfiltered),
                    (5, MatchTier::Unfiltered),
                ],
                "query={query:?}"
            );
        }
    }

    #[test]
    fn tie_breaking_orders_installed_then_recency_then_alphabetical_then_app_id() {
        let items = [
            cand(50, "Portal 2", None, false, 1000),
            cand(40, "Portal Knights", None, true, 200),
            cand(30, "Portal Stories: Mel", None, true, 500),
            cand(20, "Portal Bridge Constructor", None, true, 200),
            cand(10, "Portal", None, false, 0),
            cand(21, "portal bridge constructor", None, true, 200),
            cand(19, "Portal Bridge Constructor", None, true, 200),
        ];

        let ranked = rank_candidates("portal", &items);
        assert_eq!(
            ranked.iter().map(|r| (r.candidate.app_id, r.tier)).collect::<Vec<_>>(),
            vec![
                (10, MatchTier::Exact),
                (30, MatchTier::Prefix), // installed, last_played=500
                (19, MatchTier::Prefix), // installed, last_played=200, "Portal Bridge Constructor", id 19
                (20, MatchTier::Prefix), // installed, last_played=200, "Portal Bridge Constructor", id 20
                (21, MatchTier::Prefix), // installed, last_played=200, "portal bridge constructor" ('P' < 'p')
                (40, MatchTier::Prefix), // installed, last_played=200, "Portal Knights"
                (50, MatchTier::Prefix), // not installed, last_played=1000
            ]
        );
    }

    #[test]
    fn non_ascii_fullwidth_accented_cyrillic_and_emoji_edge_cases() {
        let items = [
            cand(1, "Été: Paris", None, true, 100),
            cand(2, "МИР ТАНКОВ", None, true, 100),
            cand(3, "Ｍｏｏｎ　Ｂａｓｅ　２", None, true, 100),
            cand(4, "🪐星河列车", None, true, 100),
            cand(5, "İstanbul Run", None, true, 100),
        ];

        let accented = rank_candidates("ÉTÉ", &items);
        assert_eq!(accented.len(), 1);
        assert_eq!(accented[0].candidate.app_id, 1);
        assert_eq!(accented[0].tier, MatchTier::Prefix);

        let cyrillic = rank_candidates("мир", &items);
        assert_eq!(cyrillic.len(), 1);
        assert_eq!(cyrillic[0].candidate.app_id, 2);
        assert_eq!(cyrillic[0].tier, MatchTier::Prefix);

        let fullwidth = rank_candidates("moon base 2", &items);
        assert_eq!(fullwidth.len(), 1);
        assert_eq!(fullwidth[0].candidate.app_id, 3);
        assert_eq!(fullwidth[0].tier, MatchTier::Exact);

        let fullwidth_acronym = rank_candidates("ＭＢ２", &items);
        assert_eq!(fullwidth_acronym.len(), 1);
        assert_eq!(fullwidth_acronym[0].candidate.app_id, 3);
        assert_eq!(fullwidth_acronym[0].tier, MatchTier::Acronym);

        let emoji = rank_candidates("🪐星河", &items);
        assert_eq!(emoji.len(), 1);
        assert_eq!(emoji[0].candidate.app_id, 4);
        assert_eq!(emoji[0].tier, MatchTier::Prefix);

        let cjk_after_emoji = rank_candidates("星河", &items);
        assert_eq!(cjk_after_emoji.len(), 1);
        assert_eq!(cjk_after_emoji[0].candidate.app_id, 4);
        assert_eq!(cjk_after_emoji[0].tier, MatchTier::Substring);

        // Multi-char Unicode lowercasing ('İ' -> 'i' + combining dot above) must not panic.
        let turkish = rank_candidates("İstanbul", &items);
        assert_eq!(turkish.len(), 1);
        assert_eq!(turkish[0].candidate.app_id, 5);
        assert_eq!(turkish[0].tier, MatchTier::Prefix);
    }

    #[test]
    fn empty_candidates_and_empty_titles_are_handled_safely() {
        assert!(rank_candidates("anything", &[]).is_empty());
        assert!(rank_candidates("", &[]).is_empty());

        let blank_items = [cand(1, "", Some("   "), true, 100)];
        assert!(rank_candidates("a", &blank_items).is_empty());
        assert_eq!(rank_candidates("", &blank_items).len(), 1);
    }
}
