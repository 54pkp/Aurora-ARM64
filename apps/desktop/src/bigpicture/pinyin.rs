//! Offline Simplified Chinese composition for the on-screen keyboard.
//!
//! The sorted dictionary is borrowed directly from the executable. Only the
//! current composition is kept, with no user dictionary, history or I/O.

use std::cmp::Ordering;

pub(super) const PAGE_SIZE: usize = 5;
const MAX_INPUT: usize = 64;
const DATA: &str = include_str!("pinyin/lexicon.txt");

/// Find one frequency-ranked row without decoding the dictionary at startup.
/// All notice lines sort before the ASCII keys. Only slice text at line ends:
/// the middle byte may be in the middle of a UTF-8 character.
fn lookup(key: &str) -> Option<&'static str> {
    let mut rows = DATA;
    while !rows.is_empty() {
        let mid = rows.len() / 2;
        let start = rows.as_bytes()[..mid].iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
        let line = &rows[start..];
        let (row, tail) = line.split_once('\n').unwrap_or((line, ""));
        let (code, words) = row.split_once('\t').unwrap_or(("", ""));
        match code.cmp(key) {
            Ordering::Less => rows = tail,
            Ordering::Greater => rows = &rows[..start],
            Ordering::Equal => return Some(words.trim_end()),
        }
    }
    None
}

#[derive(Clone, Default)]
pub(super) struct Pinyin {
    raw: String,
    words: Vec<&'static str>,
    // Bytes to remove from raw on selection. A prefix may leave another word.
    consumed: Vec<u8>,
    page: usize,
}

impl Pinyin {
    pub(super) fn preedit(&self) -> &str {
        &self.raw
    }

    pub(super) fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub(super) fn clear(&mut self) {
        self.raw.clear();
        self.words.clear();
        self.consumed.clear();
        self.page = 0;
    }

    /// Accept letters, ü (also typed as v), and explicit syllable separators.
    /// Keep partial syllables editable even when they have no match yet.
    pub(super) fn push(&mut self, ch: char) -> bool {
        if self.raw.len() >= MAX_INPUT {
            return false;
        }
        let ch = match ch {
            'a'..='z' | 'A'..='Z' => ch.to_ascii_lowercase(),
            'ü' | 'Ü' => 'v',
            '\'' | '’' if !self.raw.is_empty() && !self.raw.ends_with('\'') => '\'',
            _ => return false,
        };
        self.raw.push(ch);
        self.refresh();
        true
    }

    pub(super) fn backspace(&mut self) -> bool {
        if self.raw.pop().is_none() {
            return false;
        }
        self.refresh();
        true
    }

    /// One-based page number for display. No candidates means 0 of 0.
    pub(super) fn page(&self) -> usize {
        if self.words.is_empty() { 0 } else { self.page + 1 }
    }

    pub(super) fn page_count(&self) -> usize {
        self.words.len().div_ceil(PAGE_SIZE)
    }

    pub(super) fn next_page(&mut self) -> bool {
        if self.page + 1 >= self.page_count() {
            return false;
        }
        self.page += 1;
        true
    }

    pub(super) fn prev_page(&mut self) -> bool {
        if self.page == 0 {
            return false;
        }
        self.page -= 1;
        true
    }

    pub(super) fn candidates(&self) -> &[&'static str] {
        let start = self.page * PAGE_SIZE;
        &self.words[start..(start + PAGE_SIZE).min(self.words.len())]
    }

    /// Select by zero-based index within the current page.
    pub(super) fn commit(&mut self, index: usize) -> Option<&'static str> {
        let word = *self.candidates().get(index)?;
        let end = self.consumed[self.page * PAGE_SIZE + index] as usize;
        self.raw.drain(..end);
        self.refresh();
        Some(word)
    }

    fn refresh(&mut self) {
        self.page = 0;
        self.words.clear();
        self.consumed.clear();
        if self.raw.is_empty() {
            return;
        }

        // Keep offsets into the actual input, including apostrophes. Each
        // separator requires another syllable: xi'an must not produce 先.
        let mut code = String::with_capacity(self.raw.len() + 1);
        code.push('~'); // separate index for initials and incomplete input
        let mut ends = [0; MAX_INPUT + 1];
        for (i, b) in self.raw.bytes().enumerate() {
            if b != b'\'' {
                code.push(b as char);
            }
            ends[code.len() - 1] = i + 1;
        }

        // Longest matches first, then shorter prefixes. Selecting 你好 from
        // nihaoyouxi leaves youxi ready for a second selection.
        for n in (1..code.len()).rev() {
            let end = ends[n];
            let separators = end - n - usize::from(self.raw.as_bytes()[end - 1] == b'\'');
            let matches = lookup(&code[1..=n]).or_else(|| {
                if n + 1 == code.len() && self.raw.len() == n { lookup(&code) } else { None }
            });
            let Some(matches) = matches else { continue };
            for word in matches.split_ascii_whitespace() {
                if (separators == 0 || word.chars().count() > separators) && !self.words.contains(&word) {
                    self.words.push(word);
                    self.consumed.push(end as u8);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn compose(text: &str) -> Pinyin {
        let mut ime = Pinyin::default();
        for ch in text.chars() {
            assert!(ime.push(ch));
        }
        ime
    }

    #[test]
    fn full_words_polyphones_and_abbreviations() {
        for (code, text) in [
            ("NiHao", "你好"), ("zhongwen", "中文"), ("zhongguo", "中国"),
            ("youxi", "游戏"), ("youxiku", "游戏库"), ("shoubing", "手柄"),
            ("shurufa", "输入法"), ("chongqing", "重庆"), ("yinyue", "音乐"),
            ("yinhang", "银行"), ("nü", "女"), ("lvxing", "旅行"),
            ("xi'an", "西安"), ("xi’an", "西安"), ("xian", "先"), ("yx", "游戏"),
        ] {
            let mut ime = compose(code);
            assert_eq!(ime.commit(0), Some(text), "{code}");
            assert!(ime.is_empty());
        }
    }

    #[test]
    fn committing_a_prefix_preserves_the_remainder() {
        for raw in ["nihaoyouxi", "ni'hao'you'xi"] {
            let mut ime = compose(raw);
            assert_eq!(ime.commit(0), Some("你好"));
            assert_eq!(ime.preedit(), if raw.contains('\'') { "you'xi" } else { "youxi" });
            assert_eq!(ime.commit(0), Some("游戏"));
            assert_eq!(ime.commit(0), None);
        }
    }

    #[test]
    fn paging_is_local_and_safe_at_both_ends() {
        let mut ime = compose("shi");
        assert_eq!(ime.page(), 1);
        assert!(ime.page_count() > 2);
        assert!(!ime.prev_page());
        assert_eq!(ime.commit(PAGE_SIZE), None);
        assert!(ime.next_page());
        assert_eq!(ime.page(), 2);
        let word = ime.candidates()[1];
        assert!(ime.prev_page());
        assert!(ime.next_page());
        assert_eq!(ime.commit(1), Some(word));
        assert!(ime.is_empty());

        let mut ime = compose("yi");
        while ime.next_page() {}
        assert_eq!(ime.page(), ime.page_count());
        assert_eq!(ime.commit(usize::MAX), None);
        assert!(!ime.next_page());
        assert!(ime.backspace());
        assert!(ime.page() <= 1);
    }

    #[test]
    fn editing_invalid_input_and_reset() {
        let mut ime = Pinyin::default();
        assert_eq!((ime.page(), ime.page_count()), (0, 0));
        assert!(!ime.backspace());
        for ch in ['\'', ' ', '9', '\n', '好'] {
            assert!(!ime.push(ch));
        }
        assert!(ime.push('N'));
        assert!(ime.push('Ü'));
        assert_eq!(ime.preedit(), "nv");
        assert!(ime.push('\''));
        assert!(!ime.push('\''));
        assert!(ime.backspace());
        assert_eq!(ime.commit(0), Some("女"));
        for _ in 0..MAX_INPUT {
            assert!(ime.push('q'));
        }
        assert!(!ime.push('q'));
        ime.clear();
        assert!(ime.is_empty());
        assert!(ime.candidates().is_empty());
    }

    #[test]
    fn dictionary_is_searchable_sorted_and_complete() {
        let mut previous = "";
        let mut count = 0;
        for row in DATA.lines().filter(|line| !line.starts_with('#')) {
            let (key, words) = row.split_once('\t').unwrap();
            assert!(previous < key && !words.is_empty());
            assert_eq!(lookup(key), Some(words));
            previous = key;
            count += 1;
        }
        assert!(count >= 80_000);
        assert_eq!(lookup("zzzzzzzz"), None);
    }
}
