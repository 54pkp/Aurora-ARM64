//! Local title matching for the library and manual shortcut picker.
//! Only the bundled dictionary is indexed. User queries and titles stay with
//! the caller and are never added to the dictionary.

use std::borrow::Cow;
use std::sync::OnceLock;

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
            '-' | '_' | '–' | '—' | ':' | '.' | '·' | '・' | '\'' | '’' | '(' | ')' | '[' | ']' | '【' | '】' | '®' | '™'
        )
}

struct Term {
    key: String,
    skip_separators: bool,
    has_latin: bool,
}

impl Term {
    fn new(raw: &str) -> Self {
        let mut key: String = folded(raw).collect();
        // A punctuation-only query still searches for that punctuation.
        let skip_separators = key.chars().any(|ch| !separator(ch));
        if skip_separators {
            key.retain(|ch| !separator(ch));
        }
        let has_latin = key.bytes().any(|b| b.is_ascii_lowercase());
        Self { key, skip_separators, has_latin }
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
                for (_, code) in readings {
                    if rest.as_bytes()[0] != code.as_bytes()[0] {
                        continue;
                    }
                    // The last syllable may still be incomplete while typing.
                    if code.starts_with(rest) {
                        return true;
                    }
                    next.push(at + 1); // ASCII initial
                    if rest.starts_with(code.as_ref()) {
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
}
