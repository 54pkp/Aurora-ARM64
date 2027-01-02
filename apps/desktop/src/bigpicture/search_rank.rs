//! Deterministic, zero-disk-state Steam Game Mode library search ranker.
//!
//! Privacy (C09): this module performs pure in-memory ranking on caller-owned
//! slices. It never writes search queries, Pinyin input, or history to disk,
//! and keeps no global mutable state.

use std::cmp::Ordering;

pub(crate) use super::screens::library_search::rank_filtered_entries_with_aliases;

/// Only titles of the current snapshot, never paths, user handles, or Steam launch options.
pub(crate) fn library_copy_aliases<'a>(state: &'a client::State, local: &'a local::LocalState)
    -> std::collections::HashMap<model::AppId, Vec<&'a str>>
{
    let copies = local.games.iter();
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    let copies = copies.chain(local.installations.iter());
    let copies = copies.map(|g| (g.app_id, g.name.as_str()));
    let history = (state.steam_id != 0).then(|| state.player_games.get(&state.steam_id))
        .flatten().and_then(|rows| rows.as_ref().ok()).into_iter().flat_map(|rows| rows.iter())
        .map(|g| (g.app_id, g.name.as_str()));
    let mut aliases = super::screens::library_search::copy_titles(copies.chain(history));
    // Do not allocate a Vec for every unchanged owned title in a five-digit account.
    // Both the Steam game model and this ranker use the same owner's history and scanned copies.
    if let Some(apps) = &state.apps {
        aliases.retain(|id, names| {
            let Some(title) = apps.get(id).map(|g| g.name.as_str())
                .filter(|n| super::screens::library_search::usable_title(n)) else { return true };
            if names.iter().all(|&name| name == title) { return false; }
            if !names.contains(&title) { names.push(title); }
            true
        });
    }
    aliases
}

/// Input is already account-scoped. IDs here are row ordinals, *not* Steam AppIDs:
/// multiple shortcuts may have the same or zero AppID but must never share an alias.
pub(crate) fn ranked_shortcut_indices<'a>(
    raw: &str, rows: impl Iterator<Item = (usize, &'a str, &'a str)>,
) -> Vec<usize> {
    use super::screens::library_search::Query;
    if raw.trim().is_empty() { return rows.map(|(i, _, _)| i).collect(); }
    let query = Query::new(raw);
    let mut aliases = Vec::new();
    let mut matched = Vec::new();
    for (index, title, label) in rows {
        if query.matches_title_or_aliases(title, &[label]) {
            let ordinal = aliases.len() as u32;
            aliases.push([label]);
            matched.push((ordinal, title, index));
        }
    }
    rank_filtered_entries_with_aliases(raw, &mut matched, |r| (r.0, r.1, false, 0),
        |ordinal| &aliases[ordinal as usize]);
    matched.into_iter().map(|(_, _, index)| index).collect()
}


/// Rank the already admitted cross-source rows without using any real AppID,
/// SteamID or shortcut key as a ranker's alias index. The shared library
/// ranker supplies the same literal/Unicode/acronym/Pinyin tiers; an unscored
/// provider row stays in its original fallback order and is not filtered out.
/// This is entirely a projection of the supplied snapshot.
pub(crate) fn ranked_admitted_indices<'a>(
    raw: &str, rows: &'a [(&'a str, Vec<&'a str>, bool)],
) -> Vec<usize> {
    if raw.trim().is_empty() || rows.len() > u32::MAX as usize {
        return (0..rows.len()).collect();
    }
    let mut ranked: Vec<_> = rows.iter().enumerate()
        .map(|(index, (title, _, installed))| (index as u32, *title, *installed, index))
        .collect();
    rank_filtered_entries_with_aliases(raw, &mut ranked,
        |r| (r.0, r.1, r.2, 0), |ordinal| rows[ordinal as usize].1.as_slice());
    ranked.into_iter().map(|(_, _, _, index)| index).collect()
}

#[cfg(test)]
mod admitted_rank_tests {
    use super::*;

    #[test]
    fn typed_admitted_rank_keeps_literal_alias_and_provider_fallback_order() {
        let rows = vec![
            ("Side Alpha", vec![], false),
            ("Alpha", vec![], false),
            ("Alpha Guide", vec![], false),
            ("Friend", vec!["Alpha"], false),
            ("Provider Z", vec![], false),
            ("Provider A", vec![], false),
            ("Alpha", vec![], true),
        ];
        assert_eq!(ranked_admitted_indices("alpha", &rows), [6, 1, 3, 2, 0, 4, 5]);
        assert_eq!(ranked_admitted_indices(" ", &rows), [0, 1, 2, 3, 4, 5, 6]);
    }


    #[test]
    fn mixed_han_width_and_blank_keep_exact_tier_and_same_title_ordinals() {
        use crate::bigpicture::screens::library_search::Query;

        let raw = "\u{3000}\t龍门　ＲＡＩＬ ２ \n";
        let exact = "龍门 Rail 2";
        let other_script = "龙門 Rail 2";
        let prefix = "龍门 Rail 2 Deluxe";
        let query = Query::new(raw);
        assert!(query.matches(exact));
        assert!(!query.matches(other_script));
        assert!(query.matches_title_or_aliases(other_script, &[exact]));

        // Provider order is given, not inferred from names or popularity.
        // Installation only breaks ties *within* the exact tier. The two
        // identical titles are distinct rows; one alone has the current alias.
        let rows = [
            ("Popular seasonal", vec![], false),
            (prefix, vec![], true),
            (exact, vec![], false),
            (other_script, vec![], true),
            (other_script, vec![exact, exact], true),
            ("Aardvark fallback", vec![], false),
        ];
        assert_eq!(ranked_admitted_indices(raw, &rows), [4, 2, 1, 0, 3, 5]);
        assert!(Query::new("\u{3000}\t\n").is_empty());
        assert_eq!(ranked_admitted_indices("\u{3000}\t\n", &rows), [0, 1, 2, 3, 4, 5]);
    }

    #[test]
    fn mixed_pinyin_terms_on_distinct_aliases_out_rank_unscored_rows_in_a_large_snapshot() {
        const FIRST: &str = "\u{661f}\u{6d77}";
        const SECOND: &str = "\u{8f68}\u{9053}";
        const SINGLE: &str = "\u{661f}\u{6d77} \u{8f68}\u{9053}";
        let titles: Vec<_> = (0..16_384).map(|i| format!("Fixture {i:05}")).collect();
        let mut rows: Vec<_> = titles.iter().map(|title| (title.as_str(), vec![], false)).collect();
        // A title alone must not borrow an alias from the next ordinal, even
        // when both display titles and the nonmatching aliases are identical.
        rows.extend([(FIRST, vec![], false), (FIRST, vec![SECOND, SECOND], false),
            (SINGLE, vec![], false), ("Other", vec![SECOND], false)]);
        let order = ranked_admitted_indices("\u{661f}\u{6d77} \u{ff27}\u{ff35}\u{ff29}dao", &rows);
        assert_eq!(&order[..3], &[16_386, 16_385, 0]);
        assert_eq!(&order[order.len()-2..], &[16_384, 16_387]);
        let mut unique = order.clone();
        unique.sort_unstable();
        assert!(unique.into_iter().eq(0..rows.len()));
    }


    #[test]
    fn w53_mixed_han_latin_case_refresh_keeps_fuzzy_tier_and_distinct_ordinals() {
        use crate::bigpicture::screens::library_search::Query;
        let query = "ＲＡＩＬ２";
        let compiled = CompiledQuery::new(query);
        let admitted = Query::new(query);
        let mut scratch = SearchScratch::default();
        for form in ["星河rail2", "星河Rail2", "星河ＲＡＩＬ２"] {
            // All were already admitted as the same literal suffix. Roman
            // capitalization must not create/delete a script word boundary.
            assert!(admitted.matches(form));
            assert_eq!(cmp_normalized(form, "星河rail2"), Ordering::Equal);
            assert_eq!(compiled.match_aliases(form, &[], &mut scratch), Some(MatchTier::Acronym));
            assert_eq!(compiled.match_candidate(form, None, &mut scratch), Some(MatchTier::Acronym));

            // Exact and prefix still outrank every fuzzy result. Repeated
            // aliases boost only their own identity; equal captions retain
            // distinct admitted ordinals and the provider fallback order.
            let rows = [
                ("Provider Z", vec![], false),
                ("星河Rail2", vec![], false),
                ("Rail2 Deluxe", vec![], true),
                (form, vec![], true),
                ("Rail2", vec![], false),
                ("Provider A", vec![], false),
                ("星河rail2", vec![], false),
                ("Alias row", vec!["星河rail2", "星河Rail2", "星河rail2"], true),
            ];
            let order = ranked_admitted_indices(query, &rows);
            assert_eq!(order, [4, 2, 7, 3, 1, 6, 0, 5]);
            let mut unique = order;
            unique.sort_unstable();
            assert!(unique.into_iter().eq(0..rows.len()));
        }
    }

    #[test]
    fn w53_rank_han_transition_is_bidirectional_without_splitting_han_words() {
        use crate::bigpicture::screens::library_search::Query;
        let mut scratch = SearchScratch::default();
        for title in ["Rail星2", "rail星２", "ＲＡＩＬ星2"] {
            assert!(Query::new("星２").matches(title));
            assert_eq!(CompiledQuery::new("星２").match_aliases(title, &[], &mut scratch),
                Some(MatchTier::Acronym));
        }
        // A run of Han characters is still one word, not an arbitrary
        // subsequence/initials match. Neither rank nor admission changes here.
        assert!(!Query::new("星轨").matches("星海轨道"));
        assert_eq!(CompiledQuery::new("星轨").match_aliases("星海轨道", &[], &mut scratch), None);
        assert_eq!(scratch.words.ranges.len(), 1);
    }

    #[test]
    fn admitted_alias_rank_reuses_pinyin_and_kana_without_filtering_provider_rows() {
        let rows = vec![
            ("Plain A", vec!["\u{591c}\u{4e4b}\u{661f}\u{6d77}"], false),
            ("Plain B", vec!["\u{661f}\u{6d77}\u{5192}\u{9669}"], false),
            ("XH Classic", vec![], false),
        ];
        assert_eq!(ranked_admitted_indices("xh", &rows), [2, 1, 0]);
        let kana = vec![("Other", vec![], false), ("\u{304b}\u{3099}", vec![], false),
            ("\u{304c}\u{304f}", vec![], false)];
        assert_eq!(ranked_admitted_indices("\u{304c}", &kana), [1, 2, 0]);
    }
    #[test]
    fn m54o_short_exact_aliases_win_top_n_without_conflating_shortcut_and_app_focus() {
        use crate::bigpicture::screens::library_search::{GridAnchor, Query};
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        enum Key { Native(u32), Shortcut(u32), Provider(u32) }

        let mut source = vec![
            (Key::Provider(1), ("Provider Z", vec![], false)),
            (Key::Provider(2), ("Provider B", vec![], false)),
            (Key::Shortcut(2), ("A Rail", vec![], false)),
            (Key::Native(8), ("A Rail", vec!["星", "星"], true)),
        ];
        // Real short exact matches appear *after* a long prefix population
        // in the admitted source. No pre-sort truncation is allowed.
        let many: Vec<_> = (0..64).map(|i| format!("A Prefix {i:02}")).collect();
        source.extend(many.iter().enumerate()
            .map(|(i, name)| (Key::Native(100 + i as u32), (name.as_str(), vec![], true))));
        source.extend([
            (Key::Native(7), ("星", vec!["A", "星 Rail", "A"], false)),
            (Key::Shortcut(7), ("星", vec![], false)),
            (Key::Shortcut(8), ("Ａ", vec![], false)),
            (Key::Native(9), ("星 Rail Deluxe", vec!["Rail"], true)),
        ]);

        // The real typed admission and cross-source ranking use independent
        // ordinals. Keep the two provider fallback rows, like a global search
        // provider which already made its own admission decision.
        let rank = |raw: &str, rows: &[(Key, (&str, Vec<&str>, bool))]| {
            let q = Query::new(raw);
            let admitted: Vec<_> = rows.iter().filter(|(id, (name, aliases, _))|
                matches!(id, Key::Provider(_)) || q.matches_title_or_aliases(name, aliases)).collect();
            let inputs: Vec<_> = admitted.iter().map(|(_, row)| row.clone()).collect();
            let order = ranked_admitted_indices(raw, &inputs);
            let ids: Vec<_> = order.into_iter().map(|i| admitted[i].0).collect();
            assert_eq!(ids.iter().copied().collect::<std::collections::HashSet<_>>().len(), ids.len());
            ids
        };
        let short = rank("Ａ", &source);
        assert_eq!(&short[..3], &[Key::Shortcut(8), Key::Native(7), Key::Native(100)]);
        assert_eq!(&short[short.len()-2..], &[Key::Provider(1), Key::Provider(2)]);
        assert_eq!(short, rank(" a ", &source));
        assert!(short.contains(&Key::Native(8)));
        assert!(!short.contains(&Key::Shortcut(7)), "native English alias must not cross to the same-caption shortcut");
        // Admission of the shortcut is real, not inferred from its native
        // peer's title or AppID. Fullwidth/short exact and same name survive.
        assert_eq!(ranked_shortcut_indices("星",
            [(7_usize, "星", ""), (99, "星", ""), (8, "Ａ", ""), (2, "A Rail", "")].into_iter()),
            [7, 99]);
        let han = rank("星", &source);
        assert_eq!(&han[..3], &[Key::Native(8), Key::Native(7), Key::Shortcut(7)]);
        // An identical display caption and numeric ID must not become an
        // interchangeable identity when the input is extended.
        let shortcut = GridAnchor::at(2, 3, |i| han[i]).unwrap();
        let native = GridAnchor::at(1, 3, |i| han[i]).unwrap();
        let extended = rank("星 ＲＡＩＬ", &source);
        assert_eq!(&extended[..3], &[Key::Native(7), Key::Native(9), Key::Native(8)]);
        assert!(!extended.contains(&Key::Shortcut(7)));
        assert_eq!(shortcut.replacement(Some(Key::Shortcut(7)), 3, |i| extended[i]),
            Some(Key::Native(7)));
        assert_eq!(native.replacement(Some(Key::Native(7)), 3, |i| extended[i]), None,
            "the surviving native ID continues to own focus after rank movement");
        assert_eq!(shortcut.replacement(None, 3, |i| extended[i]), None,
            "a toolbar/editor focus change is never stolen");

        // Equivalent duplicate alias list reordering must not alter ranking,
        // top-N, or rebind the same numeric shortcut/native ID.
        let native_aliases = &mut source.iter_mut().find(|(key, _)| *key == Key::Native(7)).unwrap().1.1;
        native_aliases.reverse();
        native_aliases.push("星 Rail");
        assert_eq!(rank("Ａ", &source), short);
        assert_eq!(rank("星", &source), han);
        assert_eq!(rank("星 ＲＡＩＬ", &source), extended);
        // A current owner loss/alias withdrawal leaves only its literal
        // evidence. The formerly exact native row cannot keep top-N via
        // remembered aliases or a same-caption shortcut.
        let native_aliases = &mut source.iter_mut().find(|(key, _)| *key == Key::Native(7)).unwrap().1.1;
        native_aliases.clear();
        let withdrawn = rank("星 ＲＡＩＬ", &source);
        assert_eq!(&withdrawn[..2], &[Key::Native(9), Key::Native(8)]);
        assert!(!withdrawn.contains(&Key::Native(7)));
    }

}

#[cfg(test)]
use model::AppId;

#[cfg(test)]
mod shortcut_alias_tests {
    use super::*;
    #[test]
    fn filters_then_ranks_aliases_without_conflating_rows_or_stealing_focus() {
        let source = [(9, "Plain A", "夜空星河"), (41, "Plain B", "星河冒险"),
            (3, "Plain C", "XH Classic"), (7, "No Match", "unused")];
        let ranked = ranked_shortcut_indices("xh", source.into_iter());
        assert_eq!(ranked, [3, 41, 9]); // literal, Pinyin prefix, Pinyin infix
        assert_eq!(ranked_shortcut_indices("  ", source.into_iter()), [9, 41, 3, 7]);
        let anchor = crate::bigpicture::screens::library_search::GridAnchor::at(1, ranked.len(), |i| ranked[i]).unwrap();
        assert_eq!(anchor.replacement(Some(41), 2, |i| [9, 3][i]), Some(9));
        assert_eq!(anchor.replacement(Some(999), 2, |i| [9, 3][i]), None);
    }
}

/// Reusable scratch buffers for zero-allocation-per-candidate search ranking.
#[derive(Default)]
pub(crate) struct SearchScratch {
    norm_title: String,
    norm_localized: String,
    alias_token_hits: Vec<bool>,
    words: WordScratch,
    dp: AcronymDpScratch,
}

#[derive(Default)]
struct WordScratch {
    chars: Vec<char>,
    ranges: Vec<(u32, u32)>,
}

#[derive(Default)]
struct AcronymDpScratch {
    single: Vec<u32>,
    multi: Vec<u32>,
    next_single: Vec<u32>,
    next_multi: Vec<u32>,
}

/// Pre-normalized query compiled once per keystroke and reused across all
/// library candidates without per-candidate query allocations.
pub(crate) struct CompiledQuery {
    norm_query: String,
    token_ranges: Vec<(usize, usize)>,
    token_acronyms: Vec<Option<(usize, usize)>>,
    acronym_chars: Vec<char>,
    single_acronym: Option<(usize, usize)>,
}

impl CompiledQuery {
    pub(crate) fn new(query: &str) -> Self {
        let mut norm_query = String::new();
        normalize_into(query, &mut norm_query);

        let mut token_ranges = Vec::new();
        let mut token_acronyms = Vec::new();
        let mut acronym_chars = Vec::new();

        if !norm_query.is_empty() {
            let mut start = 0usize;
            for (idx, b) in norm_query.bytes().enumerate() {
                if b == b' ' {
                    token_ranges.push((start, idx));
                    start = idx + 1;
                }
            }
            token_ranges.push((start, norm_query.len()));

            for &(t_start, t_end) in &token_ranges {
                let token = &norm_query[t_start..t_end];
                let c_start = acronym_chars.len();
                let mut all_alnum = true;
                for ch in token.chars() {
                    if !ch.is_alphanumeric() {
                        all_alnum = false;
                        break;
                    }
                    acronym_chars.push(ch);
                }
                let c_end = acronym_chars.len();
                if all_alnum && c_end - c_start >= 2 {
                    token_acronyms.push(Some((c_start, c_end)));
                } else {
                    acronym_chars.truncate(c_start);
                    token_acronyms.push(None);
                }
            }
        }

        let single_acronym = if token_ranges.len() == 1 {
            token_acronyms.first().copied().flatten()
        } else {
            None
        };

        Self {
            norm_query,
            token_ranges,
            token_acronyms,
            acronym_chars,
            single_acronym,
        }
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.norm_query.is_empty()
    }

    /// Evaluate the winning [`MatchTier`] for a single candidate using `scratch`
    /// with zero per-candidate heap allocations once `scratch` is warmed.
    pub(crate) fn match_aliases(&self, title: &str, aliases: &[&str], scratch: &mut SearchScratch) -> Option<MatchTier> {
        if self.norm_query.is_empty(){return Some(MatchTier::Unfiltered);}
        let single=self.single_acronym.map(|(start,end)|&self.acronym_chars[start..end]);
        let multi=self.token_ranges.len()>=2;
        scratch.alias_token_hits.clear();
        if multi{scratch.alias_token_hits.resize(self.token_ranges.len(),false);}
        let mut best=None;
        // Normalize each distinct title once. A paired primary+alias loop
        // repeatedly decoded the primary and missed a query split over three
        // real names of the *same* app. The caller still controls alias scope.
        for name in std::iter::once(title).chain(aliases.iter().enumerate()
            .filter_map(|(i,&alias)|(!alias.is_empty()&&alias!=title&&!aliases[..i].contains(&alias)).then_some(alias))) {
            normalize_into(name,&mut scratch.norm_title);
            best=best_tier(best,match_title(&self.norm_query,single,name,&scratch.norm_title,
                &mut scratch.words,&mut scratch.dp));
            if best==Some(MatchTier::Exact){return best;}
            if multi&&best.is_none(){
                let mut words_ready=false;
                for (index,(&(start,end),&acronym)) in self.token_ranges.iter().zip(&self.token_acronyms).enumerate(){
                    if scratch.alias_token_hits[index]{continue;}
                    if scratch.norm_title.contains(&self.norm_query[start..end]){
                        scratch.alias_token_hits[index]=true;
                    }else if let Some((first,last))=acronym {
                        if !words_ready {extract_words_into(name,&mut scratch.words);words_ready=true;}
                        scratch.alias_token_hits[index]=matches_acronym_scratch(&scratch.words,
                            &self.acronym_chars[first..last],&mut scratch.dp);
                    }
                }
            }
        }
        if best.is_none()&&multi&&scratch.alias_token_hits.iter().all(|hit|*hit){
            Some(MatchTier::Substring)
        }else{best}
    }

    pub(crate) fn match_candidate(
        &self,
        title: &str,
        localized_title: Option<&str>,
        scratch: &mut SearchScratch,
    ) -> Option<MatchTier> {
        if self.norm_query.is_empty() {
            return Some(MatchTier::Unfiltered);
        }

        let single_acronym = self
            .single_acronym
            .map(|(s, e)| &self.acronym_chars[s..e]);

        normalize_into(title, &mut scratch.norm_title);
        let best_single = match_title(
            &self.norm_query,
            single_acronym,
            title,
            &scratch.norm_title,
            &mut scratch.words,
            &mut scratch.dp,
        );

        let best_localized = if let Some(raw_loc) = localized_title {
            normalize_into(raw_loc, &mut scratch.norm_localized);
            if scratch.norm_localized.is_empty() {
                None
            } else {
                match_title(
                    &self.norm_query,
                    single_acronym,
                    raw_loc,
                    &scratch.norm_localized,
                    &mut scratch.words,
                    &mut scratch.dp,
                )
            }
        } else {
            scratch.norm_localized.clear();
            None
        };

        let mut tier = best_tier(best_single, best_localized);

        // Multi-token fallback: every whitespace-separated token must match
        // against either the primary title or the localized title.
        if tier.is_none() && self.token_ranges.len() >= 2 {
            let has_loc = localized_title.is_some() && !scratch.norm_localized.is_empty();
            let all_tokens_match =
                self.token_ranges
                    .iter()
                    .zip(self.token_acronyms.iter())
                    .all(|(&(t_start, t_end), &acro_range)| {
                        let token = &self.norm_query[t_start..t_end];
                        if scratch.norm_title.contains(token)
                            || (has_loc && scratch.norm_localized.contains(token))
                        {
                            return true;
                        }
                        if let Some((a_start, a_end)) = acro_range {
                            let token_chars = &self.acronym_chars[a_start..a_end];
                            extract_words_into(title, &mut scratch.words);
                            if matches_acronym_scratch(&scratch.words, token_chars, &mut scratch.dp) {
                                return true;
                            }
                            if let Some(raw_loc) = localized_title {
                                extract_words_into(raw_loc, &mut scratch.words);
                                if matches_acronym_scratch(
                                    &scratch.words,
                                    token_chars,
                                    &mut scratch.dp,
                                ) {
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

        tier
    }
}

/// A library item considered by [`rank_candidates`].
#[cfg(test)]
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
#[cfg(test)]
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
#[cfg(test)]
pub(crate) fn rank_candidates<'a>(
    query: &str,
    candidates: &'a [SearchCandidate<'a>],
) -> Vec<RankedCandidate<'a>> {
    let mut scratch = SearchScratch::default();
    rank_candidates_with_scratch(query, candidates, &mut scratch)
}

/// Rank `candidates` against `query` reusing caller-owned [`SearchScratch`]
/// buffers to avoid per-keystroke heap churn across 13,569+ game libraries.
#[cfg(test)]
pub(crate) fn rank_candidates_with_scratch<'a>(
    query: &str,
    candidates: &'a [SearchCandidate<'a>],
    scratch: &mut SearchScratch,
) -> Vec<RankedCandidate<'a>> {
    let compiled = CompiledQuery::new(query);
    if compiled.is_empty() {
        let mut ranked: Vec<RankedCandidate<'a>> = candidates
            .iter()
            .map(|candidate| RankedCandidate { candidate, tier: MatchTier::Unfiltered })
            .collect();
        sort_ranked(&mut ranked);
        return ranked;
    }

    let mut ranked: Vec<RankedCandidate<'a>> = Vec::new();
    for candidate in candidates {
        if let Some(tier) =
            compiled.match_candidate(candidate.title, candidate.localized_title, scratch)
        {
            ranked.push(RankedCandidate { candidate, tier });
        }
    }

    sort_ranked(&mut ranked);
    ranked
}

fn best_tier(a: Option<MatchTier>, b: Option<MatchTier>) -> Option<MatchTier> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

#[cfg(test)]
fn sort_ranked(ranked: &mut [RankedCandidate<'_>]) {
    ranked.sort_by(|a, b| {
        a.tier
            .cmp(&b.tier)
            .then_with(|| b.candidate.installed.cmp(&a.candidate.installed))
            .then_with(|| b.candidate.last_played.cmp(&a.candidate.last_played))
            .then_with(|| cmp_normalized(a.candidate.title, b.candidate.title))
            .then_with(|| a.candidate.title.cmp(b.candidate.title))
            .then_with(|| a.candidate.app_id.cmp(&b.candidate.app_id))
    });
}

/// Compare two raw titles in normalized form without allocating temporary Strings.
pub(crate) fn cmp_normalized(a: &str, b: &str) -> Ordering {
    NormalizedChars::new(a).cmp(NormalizedChars::new(b))
}

struct NormalizedChars<'a> {
    chars: KeyboardChars<'a>,
    lower: Option<std::char::ToLowercase>,
    emitted_any: bool,
    pending_space: bool,
}

impl<'a> NormalizedChars<'a> {
    #[inline]
    fn new(text: &'a str) -> Self {
        Self { chars: KeyboardChars::new(text), lower: None, emitted_any: false, pending_space: false }
    }
}

impl Iterator for NormalizedChars<'_> {
    type Item = char;

    #[inline]
    fn next(&mut self) -> Option<char> {
        if let Some(ref mut lower) = self.lower {
            if let Some(ch) = lower.next() {
                self.emitted_any = true;
                return Some(ch);
            }
            self.lower = None;
        }
        for ch in self.chars.by_ref() {
            if ch.is_whitespace() {
                if self.emitted_any {
                    self.pending_space = true;
                }
                continue;
            }
            if self.pending_space {
                self.pending_space = false;
                self.lower = Some(ch.to_lowercase());
                self.emitted_any = true;
                return Some(' ');
            }
            let mut iter = ch.to_lowercase();
            let first = iter.next();
            self.lower = Some(iter);
            if let Some(c) = first {
                self.emitted_any = true;
                return Some(c);
            }
        }
        None
    }
}

fn match_title(
    norm_query: &str,
    acronym_query: Option<&[char]>,
    raw_title: &str,
    norm_title: &str,
    words: &mut WordScratch,
    dp: &mut AcronymDpScratch,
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
        extract_words_into(raw_title, words);
        if matches_acronym_scratch(words, query_chars, dp) {
            return Some(MatchTier::Acronym);
        }
    }
    if norm_title.contains(norm_query) {
        return Some(MatchTier::Substring);
    }
    None
}

/// Compose canonical keyboard sequences, fold full-width ASCII (`！..=～`) to ASCII, lowercase via Unicode case
/// mapping, and collapse all whitespace runs to a single ASCII space into `out`.
fn normalize_into(text: &str, out: &mut String) {
    out.clear();
    if text.is_ascii() {
        let mut pending_space = false;
        for &b in text.as_bytes() {
            if matches!(b, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
                if !out.is_empty() {
                    pending_space = true;
                }
            } else {
                if pending_space {
                    out.push(' ');
                    pending_space = false;
                }
                out.push(b.to_ascii_lowercase() as char);
            }
        }
        return;
    }
    let mut pending_space = false;
    for ch in KeyboardChars::new(text) {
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
}

#[inline]
pub(crate) fn fold_keyboard_char(ch: char) -> char {
    match ch {
        // Use canonical letter starters before combining marks are composed.
        // Lowercasing these afterward would miss e.g. Kelvin sign + acute.
        '\u{2126}' => 'Ω', // Ohm sign
        '\u{212a}' => 'K', // Kelvin sign
        '\u{212b}' => 'Å', // Angstrom sign
        // In caseless search, final and medial sigma share a key. Retain
        // uppercase Sigma here for the acronym word-boundary splitter.
        'ς' => 'σ',
        // Common keyboard/IME variants should share exact/prefix tiers.
        '\u{2018}' | '\u{2019}' => '\'',
        '\u{2010}' | '\u{2011}' => '-',
        '！'..='～' => char::from_u32(ch as u32 - 0xfee0).unwrap_or(ch),
        _ => ch,
    }
}

/// Read one keyboard scalar shared by the filter, ranking and tie comparison.
/// Never consume a mark without a canonical adjacent pair.
#[inline]
pub(crate) fn next_keyboard_char(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<char> {
    let ch = chars.next()?;
    if let Some(hangul) = compose_hangul(ch, chars) {
        return Some(hangul);
    }
    if matches!(ch, 'う'..='ゝ' | 'ウ'..='ヽ')
        && let Some(&mark) = chars.peek()
        && let Some(composed) = compose_kana_mark(ch, mark)
    {
        let _ = chars.next();
        return Some(composed);
    }
    Some(fold_keyboard_char(ch))
}


/// The filter, ranking and title tie-break share this stream. Keep ordinary
/// scalar input and simple adjacent pairs allocation-free. Compound Latin
/// and Cyrillic segments share one stable combining-mark ordering.
pub(crate) struct KeyboardChars<'a> {
    chars: std::iter::Peekable<std::str::Chars<'a>>,
    pending: std::vec::IntoIter<char>,
}

impl<'a> KeyboardChars<'a> {
    pub(crate) fn new(text: &'a str) -> Self {
        Self { chars: text.chars().peekable(), pending: Vec::new().into_iter() }
    }
}

impl Iterator for KeyboardChars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        if let Some(mark) = self.pending.next() {
            return Some(mark);
        }
        let mut base = next_keyboard_char(&mut self.chars)?;
        if !base.is_ascii() {
            base = fold_greek_oxia(base);
        }
        let cyrillic = matches!(base, '\u{0400}'..='\u{052f}') && base.is_alphabetic();
        let greek = is_greek_keyboard_starter(base);
        let combining_class = |mark| keyboard_combining_class(mark, cyrillic);
        if (!cyrillic && !greek && !is_latin_keyboard_starter(base))
            || !self.chars.peek().is_some_and(|&mark| combining_class(mark) != 0)
        {
            return Some(base);
        }
        let pairs = if greek {
            GREEK_MARK_PAIRS
        } else if cyrillic {
            CYRILLIC_MARK_PAIRS
        } else {
            LATIN_MARK_PAIRS
        };
        if base.is_ascii() || cyrillic || is_plain_greek_vowel(base) {
            let mut look = self.chars.clone();
            if let Some(mark) = look.next()
                && !matches!(mark, '\u{0340}' | '\u{0341}' | '\u{0343}' | '\u{0344}')
                && !look.peek().is_some_and(|&next| combining_class(next) != 0)
            {
                // If no canonical mapping exists, leave the mark for the next
                // iteration rather than strip or fold it into the plain letter.
                if let Some(composed) = compose_keyboard_pair(pairs, base, mark) {
                    self.chars = look;
                    return Some(composed);
                }
                return Some(base);
            }
        }

        // A precomposed starter can itself contain a mark which must be
        // ordered against incoming marks, e.g. â + dot-below equals ậ.
        let mut marks = Vec::new();
        while let Some((starter, mark)) = decompose_keyboard_pair(pairs, base) {
            marks.push(mark);
            base = starter;
        }
        marks.reverse();
        while let Some(mark) = self.chars.next_if(|&mark| combining_class(mark) != 0) {
            match mark {
                '\u{0340}' => marks.push('\u{0300}'),
                '\u{0341}' => marks.push('\u{0301}'),
                '\u{0343}' => marks.push('\u{0313}'),
                '\u{0344}' => marks.extend(['\u{0308}', '\u{0301}']),
                _ => marks.push(mark),
            }
        }
        // Stable sort preserves distinctions between marks of equal class. A
        // mark that did not compose blocks another of the same class.
        marks.sort_by_key(|&mark| combining_class(mark));
        let mut blocking_class = 0;
        marks.retain(|&mark| {
            let class = combining_class(mark);
            if blocking_class < class && let Some(composed) = compose_keyboard_pair(pairs, base, mark) {
                base = composed;
                false
            } else {
                blocking_class = class;
                true
            }
        });
        self.pending = marks.into_iter();
        Some(base)
    }
}

// Keep case for CamelCase word boundaries; callers still apply their existing
// lowercase conversion. Only Greek letter aliases for tonos/dialytika fold.
fn fold_greek_oxia(ch: char) -> char {
    match ch {
        '\u{1f71}' => 'ά', '\u{1f73}' => 'έ', '\u{1f75}' => 'ή', '\u{1f77}' => 'ί',
        '\u{1f79}' => 'ό', '\u{1f7b}' => 'ύ', '\u{1f7d}' => 'ώ',
        '\u{1fbb}' => 'Ά', '\u{1fc9}' => 'Έ', '\u{1fcb}' => 'Ή', '\u{1fdb}' => 'Ί',
        '\u{1ff9}' => 'Ό', '\u{1feb}' => 'Ύ', '\u{1ffb}' => 'Ώ',
        '\u{1fd3}' => 'ΐ', '\u{1fe3}' => 'ΰ',
        _ => ch,
    }
}

fn is_plain_greek_vowel(ch: char) -> bool {
    matches!(ch, 'Α' | 'Ε' | 'Η' | 'Ι' | 'Ο' | 'Υ' | 'Ω' | 'α' | 'ε' | 'η' | 'ι' | 'ο' | 'υ' | 'ω')
}

fn is_greek_keyboard_starter(ch: char) -> bool {
    is_plain_greek_vowel(ch)
        || matches!(ch,
            'Ά' | 'Έ' | 'Ή' | 'Ί' | 'Ό' | 'Ύ' | 'Ώ' | 'ά' | 'έ' | 'ή' | 'ί' | 'ό' | 'ύ' | 'ώ'
            | 'Ϊ' | 'Ϋ' | 'ϊ' | 'ϋ' | 'ΐ' | 'ΰ')
}

// Modern Greek canonical NFC pairs. Same-class marks keep their input order:
// diaeresis then acute can compose to ΐ/ΰ, but acute then diaeresis cannot.
const GREEK_MARK_PAIRS: &[(char, &str)] = &[
    ('\u{0301}', "ΑΆΕΈΗΉΙΊΟΌΥΎΩΏαάεέηήιίοόυύωώϊΐϋΰ"),
    ('\u{0308}', "ΙΪΥΫιϊυϋ"),
];

fn is_latin_keyboard_starter(ch: char) -> bool {
    ch.is_ascii_alphabetic()
        || matches!(ch, '\u{00c0}'..='\u{02af}' | '\u{1d00}'..='\u{1eff}'
            | '\u{2c60}'..='\u{2c7f}' | '\u{a720}'..='\u{a7ff}' | '\u{ab30}'..='\u{ab6f}')
            && ch.is_alphabetic()
}

fn keyboard_combining_class(mark: char, cyrillic: bool) -> u8 {
    if cyrillic && matches!(
        mark,
        '\u{0483}'..='\u{0487}' | '\u{2de0}'..='\u{2dff}' | '\u{a66f}'
            | '\u{a674}'..='\u{a67d}' | '\u{a69e}'..='\u{a69f}'
    ) {
        // These Cyrillic combining letters can block a later composition.
        // They are retained verbatim, not treated as equivalent to an accent.
        return 230;
    }
    latin_combining_class(mark)
}

fn latin_combining_class(mark: char) -> u8 {
    match mark {
        '\u{0300}'..='\u{0314}' => 230,
        '\u{0315}' => 232,
        '\u{0316}'..='\u{0319}' => 220,
        '\u{031a}' => 232,
        '\u{031b}' => 216,
        '\u{031c}'..='\u{0320}' => 220,
        '\u{0321}'..='\u{0322}' => 202,
        '\u{0323}'..='\u{0326}' => 220,
        '\u{0327}'..='\u{0328}' => 202,
        '\u{0329}'..='\u{0333}' => 220,
        '\u{0334}'..='\u{0338}' => 1,
        '\u{0339}'..='\u{033c}' => 220,
        '\u{033d}'..='\u{0344}' => 230,
        '\u{0345}' => 240,
        '\u{0346}' => 230,
        '\u{0347}'..='\u{0349}' => 220,
        '\u{034a}'..='\u{034c}' => 230,
        '\u{034d}'..='\u{034e}' => 220,
        '\u{0350}'..='\u{0352}' => 230,
        '\u{0353}'..='\u{0356}' => 220,
        '\u{0357}' => 230,
        '\u{0358}' => 232,
        '\u{0359}'..='\u{035a}' => 220,
        '\u{035b}' => 230,
        '\u{035c}' => 233,
        '\u{035d}'..='\u{035e}' => 234,
        '\u{035f}' => 233,
        '\u{0360}'..='\u{0361}' => 234,
        '\u{0362}' => 233,
        '\u{0363}'..='\u{036f}' => 230,
        _ => 0,
    }
}

// Unicode 13.0.0 canonical NFC pairs for Latin letters using U+0300–036F
// (no compatibility, accent-stripping or locale-specific substitutions).
// Each string is successive (starter, composed) chars for the given mark.
const LATIN_MARK_PAIRS: &[(char, &str)] = &[
    ('\u{0300}', "AÀEÈIÌNǸOÒUÙWẀYỲaàeèiìnǹoòuùwẁyỳÂẦÊỀÔỒÜǛâầêềôồüǜĂẰăằĒḔēḕŌṐōṑƠỜơờƯỪưừ"),
    ('\u{0301}', "AÁCĆEÉGǴIÍKḰLĹMḾNŃOÓPṔRŔSŚUÚWẂYÝZŹaácćeégǵiíkḱlĺmḿnńoópṕrŕsśuúwẃyýzźÂẤÅǺÆǼÇḈÊẾÏḮÔỐÕṌØǾÜǗâấåǻæǽçḉêếïḯôốõṍøǿüǘĂẮăắĒḖēḗŌṒōṓŨṸũṹƠỚơớƯỨưứ"),
    ('\u{0302}', "AÂCĈEÊGĜHĤIÎJĴOÔSŜUÛWŴYŶZẐaâcĉeêgĝhĥiîjĵoôsŝuûwŵyŷzẑẠẬạậẸỆẹệỌỘọộ"),
    ('\u{0303}', "AÃEẼIĨNÑOÕUŨVṼYỸaãeẽiĩnñoõuũvṽyỹÂẪÊỄÔỖâẫêễôỗĂẴăẵƠỠơỡƯỮưữ"),
    ('\u{0304}', "AĀEĒGḠIĪOŌUŪYȲaāeēgḡiīoōuūyȳÄǞÆǢÕȬÖȪÜǕäǟæǣõȭöȫüǖǪǬǫǭȦǠȧǡȮȰȯȱḶḸḷḹṚṜṛṝ"),
    ('\u{0306}', "AĂEĔGĞIĬOŎUŬaăeĕgğiĭoŏuŭȨḜȩḝẠẶạặ"),
    ('\u{0307}', "AȦBḂCĊDḊEĖFḞGĠHḢIİMṀNṄOȮPṖRṘSṠTṪWẆXẊYẎZŻaȧbḃcċdḋeėfḟgġhḣmṁnṅoȯpṗrṙsṡtṫwẇxẋyẏzżŚṤśṥŠṦšṧſẛṢṨṣṩ"),
    ('\u{0308}', "AÄEËHḦIÏOÖUÜWẄXẌYŸaäeëhḧiïoötẗuüwẅxẍyÿÕṎõṏŪṺūṻ"),
    ('\u{0309}', "AẢEẺIỈOỎUỦYỶaảeẻiỉoỏuủyỷÂẨÊỂÔỔâẩêểôổĂẲăẳƠỞơởƯỬưử"),
    ('\u{030a}', "AÅUŮaåuůwẘyẙ"),
    ('\u{030b}', "OŐUŰoőuű"),
    ('\u{030c}', "AǍCČDĎEĚGǦHȞIǏKǨLĽNŇOǑRŘSŠTŤUǓZŽaǎcčdďeěgǧhȟiǐjǰkǩlľnňoǒrřsštťuǔzžÜǙüǚƷǮʒǯ"),
    ('\u{030f}', "AȀEȄIȈOȌRȐUȔaȁeȅiȉoȍrȑuȕ"),
    ('\u{0311}', "AȂEȆIȊOȎRȒUȖaȃeȇiȋoȏrȓuȗ"),
    ('\u{031b}', "OƠUƯoơuư"),
    ('\u{0323}', "AẠBḄDḌEẸHḤIỊKḲLḶMṂNṆOỌRṚSṢTṬUỤVṾWẈYỴZẒaạbḅdḍeẹhḥiịkḳlḷmṃnṇoọrṛsṣtṭuụvṿwẉyỵzẓƠỢơợƯỰưự"),
    ('\u{0324}', "UṲuṳ"),
    ('\u{0325}', "AḀaḁ"),
    ('\u{0326}', "SȘTȚsștț"),
    ('\u{0327}', "CÇDḐEȨGĢHḨKĶLĻNŅRŖSŞTŢcçdḑeȩgģhḩkķlļnņrŗsştţ"),
    ('\u{0328}', "AĄEĘIĮOǪUŲaąeęiįoǫuų"),
    ('\u{032d}', "DḒEḘLḼNṊTṰUṶdḓeḙlḽnṋtṱuṷ"),
    ('\u{032e}', "HḪhḫ"),
    ('\u{0330}', "EḚIḬUṴeḛiḭuṵ"),
    ('\u{0331}', "BḆDḎKḴLḺNṈRṞTṮZẔbḇdḏhẖkḵlḻnṉrṟtṯzẕ"),
];

// Unicode canonical NFC pairs for Cyrillic letters in U+0400..U+052F.
// Plain letters and all marks without a canonical composition remain distinct.
const CYRILLIC_MARK_PAIRS: &[(char, &str)] = &[
    ('\u{0300}', "\u{0415}\u{0400}\u{0418}\u{040d}\u{0435}\u{0450}\u{0438}\u{045d}"),
    ('\u{0301}', "\u{0413}\u{0403}\u{041a}\u{040c}\u{0433}\u{0453}\u{043a}\u{045c}"),
    ('\u{0304}', "\u{0418}\u{04e2}\u{0438}\u{04e3}\u{0423}\u{04ee}\u{0443}\u{04ef}"),
    ('\u{0306}', "\u{0423}\u{040e}\u{0418}\u{0419}\u{0438}\u{0439}\u{0443}\u{045e}\u{0416}\u{04c1}\
        \u{0436}\u{04c2}\u{0410}\u{04d0}\u{0430}\u{04d1}\u{0415}\u{04d6}\u{0435}\u{04d7}"),
    ('\u{0308}', "\u{0415}\u{0401}\u{0406}\u{0407}\u{0435}\u{0451}\u{0456}\u{0457}\u{0410}\u{04d2}\
        \u{0430}\u{04d3}\u{04d8}\u{04da}\u{04d9}\u{04db}\u{0416}\u{04dc}\u{0436}\u{04dd}\
        \u{0417}\u{04de}\u{0437}\u{04df}\u{0418}\u{04e4}\u{0438}\u{04e5}\u{041e}\u{04e6}\
        \u{043e}\u{04e7}\u{04e8}\u{04ea}\u{04e9}\u{04eb}\u{042d}\u{04ec}\u{044d}\u{04ed}\
        \u{0423}\u{04f0}\u{0443}\u{04f1}\u{0427}\u{04f4}\u{0447}\u{04f5}\u{042b}\u{04f8}\
        \u{044b}\u{04f9}"),
    ('\u{030b}', "\u{0423}\u{04f2}\u{0443}\u{04f3}"),
    ('\u{030f}', "\u{0474}\u{0476}\u{0475}\u{0477}"),
];

fn compose_keyboard_pair(table: &[(char, &str)], base: char, mark: char) -> Option<char> {
    let i = table.binary_search_by_key(&mark, |&(mark, _)| mark).ok()?;
    let mut pairs = table[i].1.chars();
    while let (Some(starter), Some(composed)) = (pairs.next(), pairs.next()) {
        if starter == base {
            return Some(composed);
        }
    }
    None
}

fn decompose_keyboard_pair(table: &[(char, &str)], ch: char) -> Option<(char, char)> {
    if !ch.is_ascii() {
        for &(mark, pairs) in table {
            let mut pairs = pairs.chars();
            while let (Some(starter), Some(composed)) = (pairs.next(), pairs.next()) {
                if composed == ch {
                    return Some((starter, mark));
                }
            }
        }
    }
    None
}

/// Compose only Unicode's modern Hangul L+V+[T] and LV+T sequences.
/// Isolated Jamo, compatibility letters and nonadjacent syllables stay distinct.
#[inline]
fn compose_hangul(
    first: char,
    tail: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> Option<char> {
    const L_BASE: u32 = 0x1100;
    const V_BASE: u32 = 0x1161;
    const T_BASE: u32 = 0x11a7;
    const S_BASE: u32 = 0xac00;
    const V_COUNT: u32 = 21;
    const T_COUNT: u32 = 28;
    const N_COUNT: u32 = V_COUNT * T_COUNT;
    let first = first as u32;
    let mut syllable = if (L_BASE..L_BASE + 19).contains(&first) {
        let vowel = *tail.peek()? as u32;
        if !(V_BASE..V_BASE + V_COUNT).contains(&vowel) {
            return None;
        }
        tail.next();
        S_BASE + (first - L_BASE) * N_COUNT + (vowel - V_BASE) * T_COUNT
    } else if (S_BASE..S_BASE + 19 * N_COUNT).contains(&first)
        && (first - S_BASE) % T_COUNT == 0
    {
        first
    } else {
        return None;
    };
    if let Some(final_jamo) = tail.peek().map(|&c| c as u32)
        && (T_BASE + 1..T_BASE + T_COUNT).contains(&final_jamo)
    {
        tail.next();
        syllable += final_jamo - T_BASE;
    }
    char::from_u32(syllable)
}

#[inline]
fn compose_kana_mark(base: char, mark: char) -> Option<char> {
    // Only the canonical pairs for COMBINING KATAKANA-HIRAGANA VOICED
    // / SEMI-VOICED SOUND MARK. No width, script or accent removal.
    let delta = match (base, mark) {
        ('う', '\u{3099}') => return Some('ゔ'),
        ('ウ', '\u{3099}') => return Some('ヴ'),
        ('か' | 'き' | 'く' | 'け' | 'こ' |
         'さ' | 'し' | 'す' | 'せ' | 'そ' |
         'た' | 'ち' | 'つ' | 'て' | 'と' |
         'は' | 'ひ' | 'ふ' | 'へ' | 'ほ' | 'ゝ' |
         'カ' | 'キ' | 'ク' | 'ケ' | 'コ' |
         'サ' | 'シ' | 'ス' | 'セ' | 'ソ' |
         'タ' | 'チ' | 'ツ' | 'テ' | 'ト' |
         'ハ' | 'ヒ' | 'フ' | 'ヘ' | 'ホ' | 'ヽ', '\u{3099}') => 1,
        ('は' | 'ひ' | 'ふ' | 'へ' | 'ほ' |
         'ハ' | 'ヒ' | 'フ' | 'ヘ' | 'ホ', '\u{309a}') => 2,
        ('ワ'..='ヲ', '\u{3099}') => 8,
        _ => return None,
    };
    char::from_u32(base as u32 + delta)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharKind {
    Digit,
    Han,
    Upper,
    LowerOrOther,
}

/// Split a raw title into lowercase alphanumeric words on punctuation,
/// whitespace, CamelCase boundaries, Han/script and letter/digit transitions
/// into `words`.
fn extract_words_into(raw: &str, words: &mut WordScratch) {
    words.chars.clear();
    words.ranges.clear();
    let mut word_start = 0u32;
    let mut prev_kind: Option<CharKind> = None;

    for ch in KeyboardChars::new(raw) {
        if !ch.is_alphanumeric() {
            let end = words.chars.len() as u32;
            if end > word_start {
                words.ranges.push((word_start, end));
                word_start = end;
            }
            prev_kind = None;
            continue;
        }

        let kind = if ch.is_numeric() {
            CharKind::Digit
        } else if matches!(ch, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}') {
            // Han has no case. Do not let the case of an adjacent Latin
            // word decide whether it has a ranker's word boundary.
            CharKind::Han
        } else if ch.is_uppercase() {
            CharKind::Upper
        } else {
            CharKind::LowerOrOther
        };

        let is_boundary = match prev_kind {
            Some(CharKind::LowerOrOther) if kind == CharKind::Upper => true,
            Some(prev) if (prev == CharKind::Digit) != (kind == CharKind::Digit) => true,
            // Keep a contiguous Han run as one word; only the transition to
            // or from another script adds an acronym boundary. Admission
            // still belongs to the unchanged Query/Pinyin filter.
            Some(prev) if (prev == CharKind::Han) != (kind == CharKind::Han) => true,
            _ => false,
        };

        if is_boundary {
            let end = words.chars.len() as u32;
            if end > word_start {
                words.ranges.push((word_start, end));
                word_start = end;
            }
        }

        words.chars.extend(ch.to_lowercase());
        prev_kind = Some(kind);
    }

    let end = words.chars.len() as u32;
    if end > word_start {
        words.ranges.push((word_start, end));
    }
}

/// Match `query` as a word-boundary acronym / initials sequence across `words`.
///
/// Rules:
/// - `query[0]` must match the first character of some word.
/// - Each subsequent query character either jumps to the first character of a
///   later word, or advances forward inside the current word (whose first
///   character was already matched).
/// - At least two distinct words must contribute a word-start match.
fn matches_acronym_scratch(words: &WordScratch, query: &[char], dp: &mut AcronymDpScratch) -> bool {
    const NONE: u32 = u32::MAX;
    let n_words = words.ranges.len();
    if query.len() < 2 || n_words < 2 {
        return false;
    }

    // For each word `w`, store the earliest char index `c` reached in `words[w]`
    // after matching the current query prefix:
    // - `single[w]`: only word `w` has been used so far.
    // - `multi[w]`: at least two distinct words have been used, ending in `w`.
    dp.single.clear();
    dp.single.resize(n_words, NONE);
    dp.multi.clear();
    dp.multi.resize(n_words, NONE);

    let mut any_single = false;
    for (w, &(start, end)) in words.ranges.iter().enumerate() {
        if start < end && words.chars[start as usize] == query[0] {
            dp.single[w] = 0;
            any_single = true;
        }
    }
    if !any_single {
        return false;
    }

    for &qch in &query[1..] {
        dp.next_single.clear();
        dp.next_single.resize(n_words, NONE);
        dp.next_multi.clear();
        dp.next_multi.resize(n_words, NONE);
        let mut seen_any_prev = false;
        let mut any_alive = false;

        for (w, &(start, end)) in words.ranges.iter().enumerate() {
            let word = &words.chars[start as usize..end as usize];
            if seen_any_prev && word.first() == Some(&qch) {
                dp.next_multi[w] = 0;
                any_alive = true;
            }

            let s_pos = dp.single[w];
            if s_pos != NONE {
                let next_from = s_pos as usize + 1;
                if let Some(rel) = word[next_from..].iter().position(|&c| c == qch) {
                    dp.next_single[w] = (next_from + rel) as u32;
                    any_alive = true;
                }
            }

            let m_pos = dp.multi[w];
            if dp.next_multi[w] == NONE && m_pos != NONE {
                let next_from = m_pos as usize + 1;
                if let Some(rel) = word[next_from..].iter().position(|&c| c == qch) {
                    dp.next_multi[w] = (next_from + rel) as u32;
                    any_alive = true;
                }
            }

            if s_pos != NONE || m_pos != NONE {
                seen_any_prev = true;
            }
        }

        std::mem::swap(&mut dp.single, &mut dp.next_single);
        std::mem::swap(&mut dp.multi, &mut dp.next_multi);

        if !any_alive {
            return false;
        }
    }

    dp.multi.iter().any(|&v| v != NONE)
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
    fn w52_rank_splits_mixed_tokens_across_current_aliases_without_cross_candidate_leak(){
        let mut scratch=SearchScratch::default();
        let mixed=CompiledQuery::new("ALPHA beta gaMmA");
        assert_eq!(mixed.match_aliases("Alpha", &["Beta","Gamma","Alpha","Gamma"],&mut scratch),Some(MatchTier::Substring));
        assert_eq!(mixed.match_aliases("Alpha",&["Beta"],&mut scratch),None);
        assert_eq!(mixed.match_aliases("Alpha",&["Gamma","Beta"],&mut scratch),Some(MatchTier::Substring));
        assert_eq!(CompiledQuery::new("ＢＥＴＡ").match_aliases("Alpha",&["Beta"],&mut scratch),Some(MatchTier::Exact));
        assert_eq!(CompiledQuery::new("  ").match_aliases("Alpha",&["Beta"],&mut scratch),Some(MatchTier::Unfiltered));
    }

    #[test]
    fn m28z_rank_long_mixed_keyboard_literal_does_not_leak_between_candidates() {
        let text = format!("{}\u{0130} \u{1f469}\u{200d}\u{1f680}", "\u{661f}\u{6cb3}\u{ff21}bc ".repeat(128));
        let query = CompiledQuery::new(&text);
        let normalized = format!("{}\u{0069}\u{0307} \u{1f469}\u{200d}\u{1f680}",
            "\u{661f}\u{6cb3}abc ".repeat(128));
        let mut scratch = SearchScratch::default();
        assert_eq!(query.match_aliases(&normalized, &[], &mut scratch), Some(MatchTier::Exact));
        assert_eq!(query.match_aliases("unrelated", &[], &mut scratch), None);
        assert_eq!(query.match_aliases("fixture title", &[&normalized], &mut scratch), Some(MatchTier::Exact));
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
    fn w52_kana_marks_share_exact_prefix_acronym_and_tie_normalization() {
        let mut scratch = SearchScratch::default();
        for (key, title) in [("ガ", "カ\u{3099}"), ("ぱ", "は\u{309a}")] {
            assert_eq!(cmp_normalized(key, title), Ordering::Equal);
            for (query, name) in [(key, title), (title, key)] {
                let query = CompiledQuery::new(query);
                assert_eq!(
                    query.match_aliases("Other title", &[name], &mut scratch),
                    Some(MatchTier::Exact)
                );
                assert_eq!(
                    query.match_candidate(&format!("{name}後"), None, &mut scratch),
                    Some(MatchTier::Prefix)
                );
            }
        }

        assert_eq!(
            CompiledQuery::new("ガミ").match_aliases("カ\u{3099}メ・ミチ", &[], &mut scratch),
            Some(MatchTier::Acronym)
        );
        for (plain, marked) in [("カ", "カ\u{3099}"), ("は", "は\u{309a}"), ("ば", "は\u{309a}")] {
            assert_ne!(cmp_normalized(plain, marked), Ordering::Equal);
            assert_eq!(CompiledQuery::new(plain).match_aliases(marked, &[], &mut scratch), None);
        }
        let orphan = CompiledQuery::new("\u{3099}");
        assert_eq!(orphan.match_aliases("カ\u{3099}", &[], &mut scratch), None);
        assert_eq!(
            orphan.match_aliases("カ \u{3099}", &[], &mut scratch),
            Some(MatchTier::Substring)
        );
        assert_eq!(cmp_normalized("ガ", "カ \u{3099}"), Ordering::Greater);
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

    #[test]
    fn cmp_normalized_matches_materialized_normalization_across_unicode() {
        let samples = [
            "",
            "   \t\u{3000}",
            "Alpha",
            "  alpha  ",
            "Alpha   Beta",
            "Ａｌｐｈａ　Ｂｅｔａ",
            "İstanbul Run",
            "istanbul run",
            "Été: Paris",
            "МИР ТАНКОВ",
            "黑神话：悟空",
            "黑神话:悟空",
            "🪐星河列车",
        ];
        let mut buf_a = String::new();
        let mut buf_b = String::new();
        for &a in &samples {
            normalize_into(a, &mut buf_a);
            for &b in &samples {
                normalize_into(b, &mut buf_b);
                assert_eq!(
                    cmp_normalized(a, b),
                    buf_a.cmp(&buf_b),
                    "a={a:?}, b={b:?}"
                );
            }
        }
    }

    #[test]
    fn zero_alloc_scratch_ranks_13569_plus_library_deterministically() {
        let count = 13_569usize;
        let titles: Vec<String> = (0..count)
            .map(|i| match i {
                100 => String::from("Hades"),
                200 => String::from("Hades II"),
                300 => String::from("Heroic Adventures Dark Eternal Saga"),
                400 => String::from("Super Hades Quest"),
                _ => format!("Library Game Title {i:05}"),
            })
            .collect();
        let candidates: Vec<SearchCandidate<'_>> = titles
            .iter()
            .enumerate()
            .map(|(i, title)| SearchCandidate {
                app_id: (i + 1) as AppId,
                title: title.as_str(),
                localized_title: if i == 500 { Some("黑神话：悟空") } else { None },
                installed: i % 17 == 0,
                last_played: (i as u64) * 10,
            })
            .collect();

        let mut scratch = SearchScratch::default();
        let ranked = rank_candidates_with_scratch("hades", &candidates, &mut scratch);
        let ids: Vec<(AppId, MatchTier)> =
            ranked.iter().map(|r| (r.candidate.app_id, r.tier)).collect();
        assert_eq!(
            ids,
            vec![
                (101, MatchTier::Exact),
                (201, MatchTier::Prefix),
                (301, MatchTier::Acronym),
                (401, MatchTier::Substring),
            ]
        );

        // Warmed scratch should not grow on repeated keystrokes over the same library.
        let norm_cap = scratch.norm_title.capacity();
        let words_cap = scratch.words.chars.capacity();
        let ranges_cap = scratch.words.ranges.capacity();
        let cjk = rank_candidates_with_scratch("黑神话", &candidates, &mut scratch);
        assert_eq!(cjk.len(), 1);
        assert_eq!(cjk[0].candidate.app_id, 501);
        assert_eq!(cjk[0].tier, MatchTier::Prefix);
        assert_eq!(scratch.norm_title.capacity(), norm_cap);
        assert_eq!(scratch.words.chars.capacity(), words_cap);
        assert_eq!(scratch.words.ranges.capacity(), ranges_cap);
    }
}

#[cfg(test)]
mod w27b_search {
    use super::*;
    #[test]
    fn ime_apostrophes_and_hyphens_rank_like_keyboard_forms() {
        let mut scratch = SearchScratch::default();
        let title = "龙’s Half‑Life";
        assert_eq!(CompiledQuery::new("龙's half-life").match_candidate(title, None, &mut scratch),
                   Some(MatchTier::Exact));
        assert_eq!(cmp_normalized(title, "龙's Half-Life"), Ordering::Equal);
    }
}

#[cfg(test)]
mod canonical_hangul_search {
    use super::*;
    use crate::bigpicture::screens::library_search::Query;

    #[test]
    fn mixed_ime_hangul_uses_the_same_admission_and_rank_as_catalog_titles() {
        const TITLE: &str = "\u{d55c}\u{ad6d} Blue \u{30ac} \u{661f}";
        let decomposed = "\u{1112}\u{1161}\u{11ab}\u{1100}\u{116e}\u{11a8} \u{ff22}LUE \u{30ab}\u{3099} \u{661f}";
        let short = "\u{1112}\u{1161}\u{11ab} b";
        let mut scratch = SearchScratch::default();
        assert_eq!(cmp_normalized(TITLE, decomposed), Ordering::Equal);
        assert!(Query::new(decomposed).matches(TITLE));
        assert!(Query::new(TITLE).matches(decomposed));
        assert!(Query::new(short).matches(TITLE));
        assert_eq!(CompiledQuery::new(decomposed).match_candidate(TITLE, None, &mut scratch),
            Some(MatchTier::Exact));
        assert_eq!(CompiledQuery::new("\u{1112}\u{1161}\u{11ab}").match_candidate(TITLE, None, &mut scratch),
            Some(MatchTier::Prefix));
        assert!(!Query::new("\u{1112}\u{1161}\u{11af}").matches(TITLE));
    }

    #[test]
    fn hangul_composition_leaves_nonadjacent_and_compatibility_letters_distinct() {
        let chars = |s: &str| {
            let mut input = s.chars().peekable();
            std::iter::from_fn(|| next_keyboard_char(&mut input)).collect::<String>()
        };
        assert_eq!(chars("\u{d558}\u{11ab}\u{1112}\u{1175}\u{11c2}"), "\u{d55c}\u{d7a3}");
        assert_eq!(chars("\u{1112} \u{1161}\u{11ab}\u{314e}"), "\u{1112} \u{1161}\u{11ab}\u{314e}");
        assert_eq!(chars("\u{d55c}\u{11ab}"), "\u{d55c}\u{11ab}");
        assert_eq!(chars("\u{1100}\u{1161}\u{1100}\u{1161}"), "\u{ac00}\u{ac00}");
    }
}

#[cfg(test)]
mod canonical_cyrillic_search {
    use super::*;
    use crate::bigpicture::screens::library_search::Query;

    #[test]
    fn w53_cyrillic_canonical_search_queries_keep_exact_prefix_and_distinct_plain() {
        const NFC: &str = "\u{0419}\u{043e}\u{0434} \u{0401}\u{043b}\u{043a}\u{0430}";
        const NFD: &str = "\u{0438}\u{0306}\u{043e}\u{0434} \u{0435}\u{0308}\u{043b}\u{043a}\u{0430}";
        const SHORT_NFD: &str = "\u{0418}\u{0306}\u{041e}\u{0414}";
        const PLAIN: &str = "\u{0418}\u{043e}\u{0434} \u{0415}\u{043b}\u{043a}\u{0430}";

        let mut scratch = SearchScratch::default();
        for (query, title) in [(NFC, NFD), (NFD, NFC)] {
            assert_eq!(cmp_normalized(query, title), Ordering::Equal);
            assert!(Query::new(query).matches(title));
            assert!(!Query::new(query).matches(PLAIN));
            assert!(!Query::new(PLAIN).matches(title));
            assert_eq!(CompiledQuery::new(query).match_aliases("Unrelated", &[title], &mut scratch),
                Some(MatchTier::Exact));
            assert_eq!(CompiledQuery::new(query).match_aliases("Unrelated", &[PLAIN], &mut scratch),
                None);
        }

        let longer = format!("{NFC} Deluxe");
        let rows = [(12, "Same display title", PLAIN), (91, "Same display title", &longer[..]),
            (37, "Same display title", NFC), (18, "Same display title", NFD)];
        assert_eq!(ranked_shortcut_indices(NFD, rows.into_iter()), [37, 18, 91]);
        assert_eq!(ranked_shortcut_indices(NFC, rows.into_iter()), [37, 18, 91]);
        assert_eq!(CompiledQuery::new(SHORT_NFD).match_aliases("Unrelated", &[NFC], &mut scratch),
            Some(MatchTier::Prefix));
        assert!(Query::new(SHORT_NFD).matches(NFC));
        assert_ne!(cmp_normalized(NFC, PLAIN), Ordering::Equal);
    }

    #[test]
    fn w53_cyrillic_canonical_marks_keep_blockers_and_unknown_marks() {
        let normalized = |s: &str| NormalizedChars::new(s).collect::<String>();
        // A different class is reordered but kept, and same-class marks
        // retain source order. A blocked breve does not become a plain Й.
        assert_eq!(normalized("\u{0419}\u{0323}"), normalized("\u{0418}\u{0323}\u{0306}"));
        assert_eq!(normalized("\u{0418}\u{0483}\u{0306}"), "\u{0438}\u{0483}\u{0306}");
        assert_eq!(normalized("\u{0418}\u{0301}\u{0306}"), "\u{0438}\u{0301}\u{0306}");
        assert_eq!(normalized("\u{0418}\u{034f}\u{0306}"), "\u{0438}\u{034f}\u{0306}");
        assert_ne!(normalized("\u{0419}\u{0301}"), normalized("\u{0418}\u{0301}\u{0306}"));
        assert_ne!(normalized("\u{0415}\u{0301}"), normalized("\u{0415}"));
        assert_eq!(normalized("\u{0415}\u{0344}"), normalized("\u{0401}\u{0301}"));
    }

    #[test]
    fn w53_cyrillic_all_canonical_pairs_keep_plain_letter_distinct() {
        for &(mark, pairs) in CYRILLIC_MARK_PAIRS {
            let mut chars = pairs.chars();
            while let (Some(starter), Some(composed)) = (chars.next(), chars.next()) {
                let decomposed = format!("{starter}{mark}");
                assert_eq!(KeyboardChars::new(&decomposed).next(), Some(composed));
                assert_eq!(KeyboardChars::new(&decomposed).count(), 1);
                assert_eq!(cmp_normalized(&decomposed, &composed.to_string()), Ordering::Equal);
                assert_ne!(cmp_normalized(&decomposed, &starter.to_string()), Ordering::Equal);
            }
        }
    }
}

#[cfg(test)]
mod canonical_greek_search {
    use super::*;
    use crate::bigpicture::screens::library_search::Query;

    #[test]
    fn w53_greek_tonos_filter_exact_prefix_and_mixed_rank_keep_distinct_rows() {
        const NFC: &str = "Κόσμος";
        const NFD: &str = "Κο\u{0301}σμος";
        const PLAIN: &str = "Κοσμος";
        const LOOKALIKE: &str = "Kόσμος";

        let mut scratch = SearchScratch::default();
        for (key, title) in [(NFC, NFD), (NFD, NFC)] {
            assert_eq!(cmp_normalized(key, title), Ordering::Equal);
            assert!(Query::new(key).matches(title));
            assert!(Query::new(key).matches_title_or_aliases("Display title", &[title]));
            assert!(!Query::new(key).matches(PLAIN));
            assert!(!Query::new(PLAIN).matches(title));
            assert!(!Query::new(key).matches(LOOKALIKE));
            assert_ne!(cmp_normalized(key, LOOKALIKE), Ordering::Equal);
            assert_eq!(CompiledQuery::new(key).match_aliases("Different title", &[title], &mut scratch),
                Some(MatchTier::Exact));
            // Apply the same compiled ranker to multilingual in-memory inputs.
            for suffix in [" Deluxe", " 游戏"] {
                let longer = format!("{title}{suffix}");
                assert_eq!(CompiledQuery::new(key).match_candidate(&longer, None, &mut scratch),
                    Some(MatchTier::Prefix));
                let rows = [(longer.as_str(), vec![], false), ("Display title", vec![NFC], false),
                    ("Display title", vec![NFD], true), (PLAIN, vec![], false)];
                assert_eq!(ranked_admitted_indices(key, &rows), [2, 1, 0, 3]);
            }
        }
        assert!(Query::new("Κο\u{0301}σ").matches(NFC));
        assert!(!Query::new("Κοσ").matches(NFC));
    }

    #[test]
    fn w53_greek_dialytika_preserves_equal_class_order_and_unconsumed_marks() {
        let scalars = |s: &str| KeyboardChars::new(s).collect::<String>();
        for (nfc, nfd) in [
            ("ΐ", "ι\u{0308}\u{0301}"), ("ΰ", "υ\u{0308}\u{0301}"),
            ("Ϋ", "Ϋ"), ("Ι\u{0308}\u{0301}", "Ϊ\u{0301}"),
            ("ΐ", "ι\u{0344}"), ("ΐ", "\u{1fd3}"),
            ("Κόσμος", "Κ\u{1f79}σμος"),
        ] {
            assert_eq!(scalars(nfc), scalars(nfd));
            assert!(Query::new(nfc).matches(nfd));
            assert!(Query::new(nfd).matches(nfc));
            assert_eq!(cmp_normalized(nfc, nfd), Ordering::Equal);
        }
        assert_eq!(scalars("ι\u{0301}\u{0308}"), "ί\u{0308}");
        assert_ne!(scalars("ι\u{0301}\u{0308}"), scalars("ΐ"));
        assert_ne!(cmp_normalized("ι\u{0301}\u{0308}", "ΐ"), Ordering::Equal);
        assert_eq!(scalars("ι\u{034f}\u{0308}\u{0301}"), "ι\u{034f}\u{0308}\u{0301}");
        assert_ne!(cmp_normalized("ι", "ϊ"), Ordering::Equal);
        assert_eq!(scalars("Α\u{0301}"), "Ά"); // keep word-boundary case
        assert_eq!(scalars("ガか\u{3099}"), "ガが");
    }

    #[test]
    fn w53_greek_canonical_pairs_and_oxia_aliases_are_search_only() {
        for &(mark, pairs) in GREEK_MARK_PAIRS {
            let mut chars = pairs.chars();
            while let (Some(starter), Some(composed)) = (chars.next(), chars.next()) {
                let input = format!("{starter}{mark}");
                assert!(KeyboardChars::new(&input).eq([composed]));
                assert_ne!(cmp_normalized(&input, &starter.to_string()), Ordering::Equal);
            }
        }
        for (alias, nfc) in "\u{1f71}\u{1f73}\u{1f75}\u{1f77}\u{1f79}\u{1f7b}\u{1f7d}\
            \u{1fbb}\u{1fc9}\u{1fcb}\u{1fdb}\u{1ff9}\u{1feb}\u{1ffb}\u{1fd3}\u{1fe3}"
            .chars().zip("άέήίόύώΆΈΉΊΌΎΏΐΰ".chars())
        {
            assert!(KeyboardChars::new(&alias.to_string()).eq([nfc]));
        }
        assert_ne!(cmp_normalized("\u{1fbe}", "ι"), Ordering::Equal); // not tonos/dialytika
    }
}

#[cfg(test)]
mod m43b_unicode_search {
    use super::*;
    use crate::bigpicture::screens::library_search::Query;

    #[test]
    fn m43b_search_canonical_singletons_compose_before_mixed_query_ranking() {
        // An IME/pasted title can use the canonical letter aliases before a mark.
        // Full-width ASCII must keep using the same ranking and filtering stream.
        let cases = [
            ("星K\u{0301}２", "星Ḱ2", "星K2"),
            ("星Å\u{0301}２", "星Ǻ2", "星Å2"),
            ("星Ω\u{0301}２", "星Ώ2", "星Ω2"),
        ];
        let mut scratch = SearchScratch::default();
        for (alias, canonical, without_accent) in cases {
            for (query, exact) in [(alias, canonical), (canonical, alias)] {
                let prefix = format!("{exact} Deluxe");
                let rows = [
                    (without_accent, vec![], true),
                    (prefix.as_str(), vec![], true),
                    (exact, vec![], false),
                    ("Store fallback", vec![], false),
                ];
                assert!(Query::new(query).matches(exact), "{query:?} versus {exact:?}");
                assert!(!Query::new(query).matches(without_accent));
                assert_eq!(cmp_normalized(query, exact), Ordering::Equal);
                assert_eq!(CompiledQuery::new(query).match_candidate(exact, None, &mut scratch),
                    Some(MatchTier::Exact));
                assert_eq!(CompiledQuery::new(query).match_candidate(&prefix, None, &mut scratch),
                    Some(MatchTier::Prefix));
                assert_eq!(ranked_admitted_indices(query, &rows), [2, 1, 0, 3]);
            }
        }
    }

    #[test]
    fn m43b_search_casefold_rewrite_keeps_exact_before_prefix_and_evidence_scoped() {
        const EXACT: &str = "星 Κόσμος 2";
        const PREFIX: &str = "星 Κο\u{0301}σμος ２ Deluxe";
        const PLAIN: &str = "星 Κοσμος 2";
        let rows = [
            (PLAIN, vec![], true),
            (PREFIX, vec![], true),
            (EXACT, vec![], false),
            ("Provider fallback", vec![], false),
        ];
        for query in ["星 ΚΟ\u{0301}ΣΜΟΣ ２", "星 Κόσμοσ 2", "星 Κόσμος 2"] {
            assert_eq!(ranked_admitted_indices(query, &rows), [2, 1, 0, 3]);
            assert!(Query::new(query).matches(EXACT));
            assert!(!Query::new(query).matches(PLAIN));
        }
        assert_eq!(ranked_admitted_indices("星 Κοσμος 2", &rows), [0, 1, 2, 3]);
    }
}
