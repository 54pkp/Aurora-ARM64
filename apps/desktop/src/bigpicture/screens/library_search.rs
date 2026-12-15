//! Local title matching for the library and manual shortcut picker.
//! Only the bundled dictionary is indexed. User queries and titles stay with
//! the caller and are never added to the dictionary.

use std::borrow::Cow;
use std::sync::OnceLock;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn usable_title(title: &str) -> bool {
    let title = title.trim();
    !title.is_empty() && !title.eq_ignore_ascii_case("unknown")
}

// One snapshot only. Extra installation names are search aliases, never
// evidence that a copy is reachable or that this account owns the game.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) fn copy_titles<'a>(rows: impl Iterator<Item = (u32, &'a str)>) -> std::collections::HashMap<u32, Vec<&'a str>> {
    let mut names = std::collections::HashMap::<_, Vec<_>>::new();
    for (id, name) in rows {
        if id != 0 && usable_title(name) {
            let copies = names.entry(id).or_default();
            if !copies.contains(&name) {
                copies.push(name);
            }
        }
    }
    names
}

// Keep the base array allocation-free when this AppID has no additional names.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(super) fn expand_titles<'a>(base: &'a [&'a str], extra: Option<&[&'a str]>) -> Cow<'a, [&'a str]> {
    let mut names = Cow::Borrowed(base);
    for &name in extra.unwrap_or_default() {
        if !names.contains(&name) {
            names.to_mut().push(name);
        }
    }
    names
}

pub(crate) struct Query {
    terms: Vec<Term>,
}

impl Query {
    pub(crate) fn new(raw: &str) -> Self {
        Self { terms: raw.split_whitespace().map(Term::new).collect() }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub(crate) fn matches(&self, name: &str) -> bool {
        self.matches_any(&[name])
    }

    /// Each term must match a single title, but different terms can come
    /// from different names for the same game (e.g. installed and owned).
    pub(crate) fn matches_any(&self, names: &[&str]) -> bool {
        self.terms.iter().all(|term| names.iter().any(|name| term.matches(name)))
    }
}

fn folded(text: &str) -> impl Iterator<Item = char> {
    text.chars()
        .map(|ch| match ch {
            // Full-width ASCII, commonly used in localized titles.
            '！'..='～' => char::from_u32(ch as u32 - 0xfee0).unwrap(),
            _ => ch,
        })
        .flat_map(char::to_lowercase)
}

fn separator(ch: char) -> bool {
    ch.is_whitespace()
        || matches!(
            ch,
            '-' | '_' | '–' | '—' | ':' | '.' | '·' | '・' | '\'' | '‘' | '’' | '(' | ')' | '[' | ']' | '【' | '】' | '®' | '™'
        )
}

struct Term {
    key: String,
    // Sorted byte offsets in `key` where the query had a separator (such as
    // a Pinyin apostrophe), preventing one Hanzi syllable from spanning it.
    breaks: Vec<usize>,
    skip_separators: bool,
    has_latin: bool,
}

impl Term {
    fn new(raw: &str) -> Self {
        let mut key = String::new();
        let mut breaks = Vec::new();
        let mut pending_break = false;
        for ch in folded(raw) {
            if separator(ch) {
                if !key.is_empty() {
                    pending_break = true;
                }
            } else {
                if pending_break {
                    breaks.push(key.len());
                    pending_break = false;
                }
                key.push(ch);
            }
        }
        // A punctuation-only query still searches for that punctuation.
        let skip_separators = !key.is_empty();
        if !skip_separators {
            key = folded(raw).collect();
        } else if pending_break {
            breaks.push(key.len());
        }
        let has_latin = key.bytes().any(|b| b.is_ascii_lowercase());
        Self { key, breaks, skip_separators, has_latin }
    }

    fn next_break(&self, at: usize) -> (usize, bool) {
        let idx = self.breaks.partition_point(|&b| b <= at);
        match self.breaks.get(idx) {
            Some(&b) => (b, true),
            None => (self.key.len(), false),
        }
    }

    fn matches(&self, name: &str) -> bool {
        if name.is_ascii() {
            // No title allocation or dictionary access for ASCII titles.
            if !self.key.is_ascii() {
                return false;
            }
            let key = self.key.as_bytes();
            let mut bytes =
                name.bytes().filter(|&b| !self.skip_separators || !separator(char::from(b))).map(|b| b.to_ascii_lowercase());
            while let Some(b) = bytes.next() {
                if b == key[0] && bytes.clone().take(key.len() - 1).eq(key[1..].iter().copied()) {
                    return true;
                }
            }
            return false;
        }

        // Literal Chinese and mixed-script matches need no transliteration.
        if name.contains(&self.key) {
            return true;
        }

        // Track matching byte offsets in the query, never combinations of
        // spellings for the title. Start a fresh match at every character.
        let (mut active, mut next) = (Vec::new(), Vec::new());
        for ch in folded(name) {
            if self.skip_separators && separator(ch) {
                continue;
            }
            let readings = if self.has_latin { spellings(ch) } else { &[] };
            for at in std::iter::once(0).chain(active.drain(..)) {
                let rest = &self.key[at..];
                if rest.starts_with(ch) {
                    if rest.len() == ch.len_utf8() {
                        return true;
                    }
                    next.push(at + ch.len_utf8());
                }
                if readings.is_empty() {
                    continue;
                }
                let (limit, has_break) = self.next_break(at);
                let seg = &self.key[at..limit];
                for (_, code) in readings {
                    if seg.as_bytes()[0] != code.as_bytes()[0] {
                        continue;
                    }
                    // Without a following separator, the last syllable may still be incomplete.
                    if !has_break && code.starts_with(seg) {
                        return true;
                    }
                    if at + 1 == self.key.len() {
                        return true;
                    }
                    next.push(at + 1); // ASCII initial
                    if matches!(code.as_bytes(), [b'z' | b'c' | b's', b'h', ..])
                        && matches!(seg.as_bytes(), [_, b'h', ..])
                    {
                        if at + 2 == self.key.len() {
                            return true;
                        }
                        next.push(at + 2); // Digraph initial (zh/ch/sh)
                    }
                    if seg.starts_with(code.as_ref()) {
                        if at + code.len() == self.key.len() {
                            return true;
                        }
                        next.push(at + code.len());
                    }
                }
            }
            next.sort_unstable();
            next.dedup();
            std::mem::swap(&mut active, &mut next);
        }
        false
    }
}

type Reading = (char, Cow<'static, str>);

fn spellings(ch: char) -> &'static [Reading] {
    if !matches!(ch, '\u{3400}'..='\u{9fff}' | '\u{20000}'..='\u{323af}') {
        return &[];
    }
    static INDEX: OnceLock<Vec<Reading>> = OnceLock::new();
    let index = INDEX.get_or_init(|| {
        let mut rows = Vec::new();
        for line in include_str!("../pinyin/lexicon.txt").lines() {
            let Some((code, words)) = line.split_once('\t') else { continue };
            if code.starts_with('~') {
                break; // The final section contains truncated IME suggestions.
            }
            for word in words.split_ascii_whitespace() {
                let mut chars = word.chars();
                let Some(c) = chars.next() else { continue };
                if chars.next().is_none() {
                    rows.push((c, Cow::Borrowed(code)));
                    if code.contains('v') {
                        rows.push((c, Cow::Owned(code.replace('v', "ü"))));
                    }
                }
            }
        }
        rows.sort_unstable_by_key(|r| r.0);
        rows
    });
    let start = index.partition_point(|r| r.0 < ch);
    let tail = &index[start..];
    // Only a few readings per character. Avoid a second binary search.
    &tail[..tail.iter().take_while(|r| r.0 == ch).count()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_collection_titles_use_a_named_copy_without_caching_a_removed_card() {
        let primary = [(7, "Unknown"), (8, "机身"), (9, "  ")];
        let card = [(7, "星河列车"), (8, "另一副本")];
        let both = copy_titles(primary.into_iter().chain(card));
        assert_eq!(both[&7], ["星河列车"]);
        assert_eq!(both[&8], ["机身", "另一副本"]);
        assert!(!both.contains_key(&9));
        let detached = copy_titles(primary.into_iter());
        assert!(!detached.contains_key(&7));
        assert_eq!(detached[&8], ["机身"]);
    }

    #[test]
    fn dual_disk_aliases_never_cross_game_ids_or_survive_eject() {
        let internal = [(42, "Sky Train"), (43, "Other")];
        let card = [(42, "星河列车"), (42, "Sky Train")];
        let names = copy_titles(internal.into_iter().chain(card));
        assert_eq!(names[&42], ["Sky Train", "星河列车"]);
        let query = Query::new("sky xinghe");
        let base = ["Sky Train", "Other label", ""];
        let combined = expand_titles(&base, names.get(&42).map(Vec::as_slice));
        assert_eq!(combined.len(), 4);
        assert!(query.matches_any(&combined));
        assert!(matches!(expand_titles(&base, None), Cow::Borrowed(_)));
        assert!(!query.matches_any(&expand_titles(&base, None)));
        assert!(!query.matches_any(&names[&43]));
        assert!(!query.matches_any(&copy_titles(internal.into_iter())[&42]));
    }

    #[test]
    fn terms_can_use_different_names_but_never_join_two_titles() {
        let names = ["星河列车", "Sky Train 2"];
        assert!(Query::new("TRAIN  星河　2").matches_any(&names));
        assert!(Query::new("sky lieche").matches_any(&names));
        assert!(!Query::new("列车sky").matches_any(&names));
        assert!(!Query::new("sky 3").matches_any(&names));
        assert!(!Query::new("sky").matches_any(&[]));
        let blank = Query::new(" \t　");
        assert!(blank.is_empty() && blank.matches_any(&[]) && blank.matches(""));
    }

    #[test]
    fn mixed_input_supports_literal_chars_initials_and_partial_spelling() {
        let title = "星河：音乐·Test ２";
        for key in ["星河", "xinghe", "xhyY", "he音yueTE", "xingh音乐", "yinyuetest2", "星heyi", "音Yt", "ＴｅＳＴ２"]
        {
            assert!(Query::new(key).matches(title), "{key}");
        }
        for key in ["xingyin", "河test", "yinyu3", "星河x", "xingxing"] {
            assert!(!Query::new(key).matches(title), "{key}");
        }
    }

    #[test]
    fn polyphones_and_umlaut_do_not_require_a_specific_word() {
        for key in ["chongqing", "zhongqing", "cq", "zq", "重q"] {
            assert!(Query::new(key).matches("重庆"), "{key}");
        }
        for key in ["nü", "nv", "NÜLV", "nv'lü"] {
            assert!(Query::new(key).matches("女旅"), "{key}");
        }
        assert!(!Query::new("nü").matches("NV"));
        assert!(Query::new("西’an").matches("西安"));
    }

    #[test]
    fn punctuation_width_and_unicode_are_handled_on_both_paths() {
        for title in ["Moon-Base: 2", "Ｍｏｏｎ—ＢＡＳＥ：２"] {
            assert!(Query::new("MOON_base2").matches(title));
            assert!(Query::new("２ Base").matches(title));
            assert!(!Query::new("moon3").matches(title));
        }
        assert!(Query::new("-").matches("A-B"));
        assert!(!Query::new("-").matches("AB"));
        assert!(!Query::new("C++").matches("CC"));
        assert!(Query::new("ÉTÉ").matches("été"));
        assert!(Query::new("мир").matches("МИР"));
        assert!(Query::new("🪐星").matches("a🪐星"));
        assert!(!Query::new("星").matches(""));
    }

    #[test]
    fn repeated_polyphones_do_not_expand_all_pronunciation_combinations() {
        let title = "重".repeat(96);
        assert!(Query::new(&"chongzhong".repeat(48)).matches(&title));
        assert!(!Query::new(&"z".repeat(97)).matches(&title));
    }

    #[test]
    fn repeated_polyphones_with_digraphs_and_breaks_stay_bounded() {
        let title = "重".repeat(96);
        assert!(Query::new(&"chzh".repeat(48)).matches(&title));
        assert!(!Query::new(&"chzh".repeat(49)).matches(&title));
        assert!(Query::new(&"zh'".repeat(96)).matches(&title));
        assert!(!Query::new(&"zh'".repeat(97)).matches(&title));
    }

    #[test]
    fn digraph_pinyin_initials_match_abbreviations_and_mixed_queries() {
        for key in ["chq", "zhq", "chqing", "zhqing", "ＣＨＱ", "ZHq", "ch'q", "zh'q"] {
            assert!(Query::new(key).matches("重庆"), "{key}");
        }
        for key in ["shq", "zhch", "chz", "chongz"] {
            assert!(!Query::new(key).matches("重庆"), "{key}");
        }

        for key in ["lch", "lch2", "liech2", "ch2"] {
            assert!(Query::new(key).matches("列车2"), "{key}");
        }
        for key in ["lch3", "lzh2", "lsh2", "zh2"] {
            assert!(!Query::new(key).matches("列车2"), "{key}");
        }
        assert!(Query::new("xhliech2").matches("星河列车2"));
        assert!(Query::new("xhlch2").matches("星河列车2"));
        assert!(Query::new("chTest").matches("车：Test"));
        assert!(Query::new("chq").matches("车庆"));
        assert!(!Query::new("zhq").matches("车庆"));
        assert!(!Query::new("chq").matches("西庆"));

        for key in ["shh", "shhe", "sh'h", "sh河", "s'h", "sh'", "shan'"] {
            assert!(Query::new(key).matches("山河"), "{key}");
        }
        for key in ["chh", "zhh", "shx"] {
            assert!(!Query::new(key).matches("山河"), "{key}");
        }
        for key in ["chzh", "zhch", "chch", "zhzh", "chongzh", "zhongch"] {
            assert!(Query::new(key).matches("重重"), "{key}");
        }
        assert!(!Query::new("chzhch").matches("重重"));
        assert!(Query::new("chzhch").matches("重重重"));

        // Non-digraph z/c/s readings must not match zh/ch/sh digraphs.
        for key in ["sh", "s'h", "san'he", "sanh", "san'"] {
            assert!(Query::new(key).matches("三河"), "{key}");
        }
        for key in ["shh", "shhe", "sh'h", "sh河"] {
            assert!(!Query::new(key).matches("三河"), "{key}");
        }
        for key in ["sh'", "sa'", "s'an", "sa'n"] {
            assert!(!Query::new(key).matches("三"), "{key}");
        }
        for key in ["cq", "c'q", "ciq", "ci'q", "ci'"] {
            assert!(Query::new(key).matches("次庆"), "{key}");
        }
        for key in ["chq", "ch'q", "chqing"] {
            assert!(!Query::new(key).matches("次庆"), "{key}");
        }
        assert!(!Query::new("ch'").matches("次"));
        for key in ["zq", "z'q", "ziq", "zi'q", "zi'"] {
            assert!(Query::new(key).matches("自庆"), "{key}");
        }
        for key in ["zhq", "zh'q", "zhqing"] {
            assert!(!Query::new(key).matches("自庆"), "{key}");
        }
        assert!(!Query::new("zh'").matches("自"));
    }

    #[test]
    fn query_separators_enforce_pinyin_syllable_boundaries_without_breaking_latin() {
        for key in ["xi'an", "xi’an", "xi‘an", "xi＇an", "西‘an", "xi-an", "x'a", "xi'a", "xi'", "x'a'", "xi'a'", "xi'an'"] {
            assert!(Query::new(key).matches("西安"), "{key}");
        }
        assert!(!Query::new("xi'an").matches("西"));
        assert!(!Query::new("xi'an").matches("星安"));
        assert!(Query::new("xian").matches("先"));
        assert!(!Query::new("xi'an").matches("先"));
        assert!(!Query::new("xi‘an").matches("先"));
        for key in ["a'", "an'"] {
            assert!(Query::new(key).matches("安"), "{key}");
        }
        assert!(!Query::new("a'n").matches("安"));

        for key in ["nv'lü", "nü'lü", "nü'lv", "nü'", "nv'", "--nü''lü--"] {
            assert!(Query::new(key).matches("女旅"), "{key}");
        }
        assert!(!Query::new("--nü''lü--").matches("女"));
        assert!(Query::new("--nü''lü--").matches("NÜ-LÜ"));
        assert!(!Query::new("n'v").matches("女"));
        assert!(!Query::new("n'ü").matches("女"));

        for key in ["xing'he", "xing'h", "x'he", "xing'河", "xing'", "'he", "xing''he", "xing：he"] {
            assert!(Query::new(key).matches("星河"), "{key}");
        }
        for key in ["xi'ng", "x'ing", "xi'n", "xi'"] {
            assert!(!Query::new(key).matches("星"), "{key}");
        }

        assert!(!Query::new("yu'e").matches("乐"));
        assert!(!Query::new("li'e").matches("列"));
        for key in ["ch'ong", "cho'ng", "zh'ong", "c'h", "z'h", "ch'o"] {
            assert!(!Query::new(key).matches("重"), "{key}");
        }
        for key in ["c'he", "ch'e", "c'h"] {
            assert!(!Query::new(key).matches("车"), "{key}");
        }
        for key in ["c'h", "c'he", "ch'h", "ch河"] {
            assert!(Query::new(key).matches("车河"), "{key}");
        }
        assert!(!Query::new("ch'e").matches("车河"));

        assert!(Query::new("sha").matches("山"));
        for key in ["sha'", "s'h", "sh'an", "sha'n"] {
            assert!(!Query::new(key).matches("山"), "{key}");
        }
        assert!(!Query::new("星heyi-").matches("星河：音乐"));
        assert!(Query::new("星heyin-").matches("星河：音乐"));

        // Punctuation-only query and Latin / mixed-script separator tolerance stay intact.
        assert!(Query::new("‘").matches("星‘河"));
        assert!(!Query::new("‘").matches("星河"));
        assert!(!Query::new("‘").matches("Moon-Base"));
        assert!(Query::new("星河").matches("星‘河"));
        assert!(Query::new("xinghe").matches("星‘河"));
        assert!(Query::new("Moon‘Base").matches("Moon-Base"));
        assert!(Query::new("xi‘an").matches("XIAN"));
        assert!(Query::new("Moon-Base").matches("MoonBase"));
        assert!(Query::new("Moon-Base").matches("ＭｏｏｎＢＡＳＥ"));
        assert!(Query::new("Moon-Base").matches("星河：MoonBase"));
        assert!(Query::new("Te-st").matches("星河：Test"));
        assert!(Query::new("xinghe-ÉTÉ").matches("星河：été"));
        assert!(Query::new("É'TÉ").matches("星河：été"));
        assert!(!Query::new("xi-ÉTÉ").matches("星：été"));
        assert!(Query::new("星-河").matches("星河"));
        assert!(Query::new("Moon-").matches("Moon-Base: 2"));
        assert!(Query::new("Moon-").matches("Ｍｏｏｎ—ＢＡＳＥ：２"));
        assert!(Query::new("xi'an").matches("星河：xian"));
    }
}
