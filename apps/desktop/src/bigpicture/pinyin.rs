//! Offline Simplified Chinese composition for the on-screen keyboard.
//!
//! The sorted dictionary is borrowed directly from the executable. Only the
//! current composition is kept, with no user dictionary, history, preferences,
//! filesystem, network or other I/O. Dropping or clearing the value discards
//! all per-session state.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::sync::OnceLock;

pub(super) const PAGE_SIZE: usize = 5;
const MAX_INPUT: usize = 64;
// Bound prefix probes on long inputs. Checked against the embedded keys below.
const MAX_KEY: usize = 32;
const BUCKET_COUNT: usize = 27; // 'a'..='z' (0..26) + '~' (26)
const SUB_BUCKET_COUNT: usize = 27; // '\t' exact 1-byte key (0) + 'a'..='z' (1..=26)
const VOWEL_MASK: u32 = (1 << (b'a' - b'a'))
    | (1 << (b'e' - b'a'))
    | (1 << (b'i' - b'a'))
    | (1 << (b'o' - b'a'))
    | (1 << (b'u' - b'a'))
    | (1 << (b'v' - b'a'));
const DATA: &str = include_str!("pinyin/lexicon.txt");

#[inline]
fn is_pinyin_vowel(b: u8) -> bool {
    b.is_ascii_lowercase() && (VOWEL_MASK & (1u32 << (b - b'a'))) != 0
}

#[inline]
fn bucket_index(byte: u8) -> Option<usize> {
    match byte {
        b'a'..=b'z' => Some((byte - b'a') as usize),
        b'~' => Some(26),
        _ => None,
    }
}

#[inline]
fn sub_bucket_index(second: Option<u8>) -> Option<usize> {
    match second {
        None => Some(0),
        Some(b @ b'a'..=b'z') => Some((b - b'a') as usize + 1),
        _ => None,
    }
}

fn line_lower_bound(target: u8) -> usize {
    let bytes = DATA.as_bytes();
    let mut lo = 0usize;
    let mut hi = bytes.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let line_start = bytes[lo..mid]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(lo, |i| lo + i + 1);
        let line_end = bytes[line_start..hi]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(hi, |i| line_start + i + 1);
        let first = bytes.get(line_start).copied().unwrap_or(0);
        if first < target {
            lo = line_end;
        } else {
            hi = line_start;
        }
    }
    lo
}

fn second_byte_lower_bound(mut lo: usize, mut hi: usize, target: u8) -> usize {
    let bytes = DATA.as_bytes();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let line_start = bytes[lo..mid]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(lo, |i| lo + i + 1);
        let line_end = bytes[line_start..hi]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(hi, |i| line_start + i + 1);
        let second = bytes.get(line_start + 1).copied().unwrap_or(0);
        if second < target {
            lo = line_end;
        } else {
            hi = line_start;
        }
    }
    lo
}

struct BucketIndex {
    first: [(usize, usize); BUCKET_COUNT],
    second: Box<[[(usize, usize); SUB_BUCKET_COUNT]; BUCKET_COUNT]>,
}

fn buckets() -> &'static BucketIndex {
    static BUCKETS: OnceLock<BucketIndex> = OnceLock::new();
    BUCKETS.get_or_init(|| {
        let mut first = [(0usize, 0usize); BUCKET_COUNT];
        for (i, slot) in first.iter_mut().take(26).enumerate() {
            let b = b'a' + i as u8;
            *slot = (line_lower_bound(b), line_lower_bound(b + 1));
        }
        first[26] = (line_lower_bound(b'~'), line_lower_bound(b'~' + 1));

        let mut second = Box::new([[(0usize, 0usize); SUB_BUCKET_COUNT]; BUCKET_COUNT]);
        for (bi, &(b_lo, b_hi)) in first.iter().enumerate() {
            second[bi][0] = (
                second_byte_lower_bound(b_lo, b_hi, b'\t'),
                second_byte_lower_bound(b_lo, b_hi, b'\t' + 1),
            );
            for si in 0..26 {
                let sb = b'a' + si as u8;
                second[bi][si + 1] = (
                    second_byte_lower_bound(b_lo, b_hi, sb),
                    second_byte_lower_bound(b_lo, b_hi, sb + 1),
                );
            }
        }
        BucketIndex { first, second }
    })
}

/// Find one frequency-ranked row without decoding the dictionary at startup.
/// All notice lines sort before the ASCII keys. Only slice text at line ends:
/// the middle byte may be in the middle of a UTF-8 character.
fn lookup(key: &str) -> Option<&'static str> {
    let bytes = key.as_bytes();
    let first = *bytes.first()?;
    if bytes.len() > MAX_KEY {
        return None;
    }
    let mut rows = match bucket_index(first) {
        Some(idx) => {
            let index = buckets();
            let (lo, hi) = match sub_bucket_index(bytes.get(1).copied()) {
                Some(sub) => index.second[idx][sub],
                None => index.first[idx],
            };
            &DATA[lo..hi]
        }
        None => DATA,
    };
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

/// Only needed for explicit separators. Walk the existing single-character
/// readings, allowing multiple syllables per group but never crossing a mark.
/// For example, the same dictionary row holds both fan'gan and fang'an.
fn matches_syllables(raw: &str, word: &str) -> bool {
    if !raw.is_ascii() {
        return false;
    }
    let Some(ch) = word.chars().next() else {
        return raw.is_empty();
    };
    let (first, rest) = word.split_at(ch.len_utf8());
    let reads = |code: &str| {
        lookup(code).is_some_and(|row| row.split_ascii_whitespace().any(|w| w == first))
    };
    // Input is normalized ASCII. The longest single syllable is six letters.
    let limit = raw.find('\'').unwrap_or(raw.len()).min(6);
    (1..=limit).any(|n| {
        let (code, tail) = raw.split_at(n);
        let tail = tail.strip_prefix('\'').unwrap_or(tail);
        if tail.is_empty() != rest.is_empty() {
            return false;
        }
        // The dictionary also indexes "ve" as "ue", even across the
        // syllable boundary in nü'er. Keep that spelling for separated input.
        let valid = reads(code)
            || match code {
                "nu" if tail.starts_with('e') => reads("nv"),
                "lu" if tail.starts_with('e') => reads("lv"),
                _ => false,
            };
        valid && matches_syllables(tail, rest)
    })
}

#[derive(Clone)]
pub(super) struct Pinyin {
    raw: String,
    words: Vec<&'static str>,
    // Bytes to remove from raw on selection. A prefix may leave another word.
    consumed: Vec<u8>,
    // Reused deduplication set (avoids O(N^2) linear scans and per-keystroke allocations).
    seen: HashSet<&'static str>,
    // Fixed-size prefix lookup cache for incremental typing and backspacing.
    cached_code: [u8; MAX_KEY],
    cached_len: u8,
    cached_rows: [Option<&'static str>; MAX_KEY],
    page: usize,
    // Local semantic revision, no spelling or private text enters gesture identity.
    revision:u64,
}

impl Default for Pinyin {
    fn default() -> Self {
        Self {
            raw: String::new(),
            words: Vec::new(),
            consumed: Vec::new(),
            seen: HashSet::new(),
            cached_code: [0; MAX_KEY],
            cached_len: 0,
            cached_rows: [None; MAX_KEY],
            page: 0,
            revision:1,
        }
    }
}

// A rejected candidate or a temporary extra keyboard page may need to
// restore the same live spelling. Never snapshot the committed field text.
pub(super) struct Spelling {
    bytes: [u8; MAX_INPUT],
    len: usize,
    page: usize,
}

impl Pinyin {
    pub(super) fn spelling(&self) -> Option<Spelling> {
        if self.is_empty() {
            return None;
        }
        let mut bytes = [0; MAX_INPUT];
        bytes[..self.raw.len()].copy_from_slice(self.raw.as_bytes());
        Some(Spelling { bytes, len: self.raw.len(), page: self.page })
    }

    pub(super) fn restore(&mut self, spelling: Spelling) {
        let len = spelling.len.min(MAX_INPUT);
        self.raw.clear();
        for &byte in &spelling.bytes[..len] {
            match byte {
                b'a'..=b'z' => self.raw.push(byte as char),
                b'\'' if !self.raw.is_empty() && !self.raw.ends_with('\'') => {
                    self.raw.push('\'');
                }
                _ => {}
            }
        }
        self.refresh();
        self.page = spelling.page.min(self.page_count().saturating_sub(1));
    }

    pub(super) fn revision(&self)->u64 {self.revision}

    fn changed(&mut self){self.revision=self.revision.wrapping_add(1);}

    pub(super) fn preedit(&self) -> &str {
        &self.raw
    }

    pub(super) fn is_empty(&self) -> bool {
        self.raw.is_empty()
    }

    pub(super) fn at_capacity(&self) -> bool {
        self.raw.len() >= MAX_INPUT
    }

    pub(super) fn clear(&mut self) {
        if !self.raw.is_empty()||!self.words.is_empty()||self.page!=0 {self.changed();}
        self.raw.clear();
        self.words.clear();
        self.consumed.clear();
        self.seen.clear();
        self.cached_code = [0; MAX_KEY];
        self.cached_len = 0;
        self.cached_rows = [None; MAX_KEY];
        self.page = 0;
    }

    /// Accept letters, ü (also typed as v), and explicit syllable separators.
    /// Keep partial syllables editable even when they have no match yet.
    pub(super) fn push(&mut self, ch: char) -> bool {
        if self.at_capacity() {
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
        if self.words.is_empty() {
            0
        } else {
            self.page.min(self.page_count() - 1) + 1
        }
    }

    pub(super) fn page_count(&self) -> usize {
        self.words.len().div_ceil(PAGE_SIZE)
    }

    pub(super) fn next_page(&mut self) -> bool {
        let Some(next) = self.page.checked_add(1) else {
            return false;
        };
        if next >= self.page_count() {
            return false;
        }
        self.page = next;
        self.changed();
        true
    }

    pub(super) fn prev_page(&mut self) -> bool {
        let count = self.page_count();
        if self.page == 0 || count == 0 {
            return false;
        }
        self.page = (self.page - 1).min(count - 1);
        self.changed();
        true
    }

    pub(super) fn candidates(&self) -> &[&'static str] {
        let start = self.page.saturating_mul(PAGE_SIZE).min(self.words.len());
        let end = start.saturating_add(PAGE_SIZE).min(self.words.len());
        &self.words[start..end]
    }

    /// Select by zero-based index within the current page.
    pub(super) fn commit(&mut self, index: usize) -> Option<&'static str> {
        let word = *self.candidates().get(index)?;
        let offset = self.page.saturating_mul(PAGE_SIZE).checked_add(index)?;
        let end = (*self.consumed.get(offset)? as usize).min(self.raw.len());
        if !self.raw.is_char_boundary(end) {
            return None;
        }
        self.raw.drain(..end);
        self.refresh();
        Some(word)
    }

    fn refresh(&mut self) {
        self.changed();
        self.page = 0;
        self.words.clear();
        self.consumed.clear();
        self.seen.clear();
        if self.raw.is_empty() {
            self.cached_len = 0;
            return;
        }

        // Stack-only normalization and code assembly: zero heap allocations per keystroke.
        // Keep offsets into the actual input, including apostrophes. Each
        // separator requires another syllable: xi'an must not produce 先.
        let raw_bytes = self.raw.as_bytes();
        let raw_len = raw_bytes.len().min(MAX_INPUT);
        let mut norm_buf = [0u8; MAX_INPUT];
        let mut code_buf = [0u8; MAX_INPUT + 1];
        code_buf[0] = b'~'; // separate index for initials and incomplete input
        let mut code_len = 1usize;
        let mut ends = [0usize; MAX_INPUT + 1];

        // The keyboard advertises v = ü. After j/q/x/y the dictionary uses
        // u instead. Keep the typed spelling for display, deletion and fallback.
        for (i, &b) in raw_bytes[..raw_len].iter().enumerate() {
            let norm = if b == b'v' && i > 0 && matches!(raw_bytes[i - 1], b'j' | b'q' | b'x' | b'y') {
                b'u'
            } else {
                b
            };
            norm_buf[i] = norm;
            if norm != b'\'' {
                code_buf[code_len] = norm;
                code_len += 1;
            }
            ends[code_len - 1] = i + 1;
        }
        // All bytes in norm_buf and code_buf are normalized ASCII ('a'..='z', '\'', '~').
        let raw = std::str::from_utf8(&norm_buf[..raw_len]).unwrap_or("");
        let code = std::str::from_utf8(&code_buf[..code_len]).unwrap_or("");

        // Reuse cached prefix lookups across incremental keystrokes and backspaces.
        let prefix_len = MAX_KEY.min(code_len - 1);
        let prev_len = usize::from(self.cached_len).min(prefix_len);
        let shared = self.cached_code[..prev_len]
            .iter()
            .zip(&code_buf[1..1 + prev_len])
            .take_while(|(a, b)| a == b)
            .count();
        for n in (shared + 1)..=prefix_len {
            self.cached_code[n - 1] = code_buf[n];
            self.cached_rows[n - 1] = lookup(&code[1..=n]);
        }
        self.cached_len = prefix_len as u8;

        // Longest matches first, then shorter prefixes. Selecting 你好 from
        // nihaoyouxi leaves youxi ready for a second selection.
        let mut initials = if code_len <= MAX_KEY && self.raw.len() + 1 == code_len {
            lookup(code)
        } else {
            None
        };
        for n in (1..=prefix_len).rev() {
            let end = ends[n];
            let matches = self.cached_rows[n - 1].or_else(|| {
                if (2..MAX_KEY).contains(&n) && end == n + 1 && raw[..end].ends_with('\'') {
                    // A complete initials group before an explicit boundary
                    // (yx'yx) can be selected independently. Never join two
                    // groups into one abbreviation or override a full spelling.
                    lookup(&code[..=n])
                } else if n + 1 == code_len {
                    initials.take()
                } else {
                    None
                }
            });
            let Some(matches) = matches else { continue };
            let spelling = raw[..end].trim_end_matches('\'');
            for word in matches.split_ascii_whitespace() {
                if (spelling.len() == n || matches_syllables(spelling, word)) && self.seen.insert(word) {
                    self.words.push(word);
                    self.consumed.push(end as u8);
                }
            }
        }
        // A complete spelling can also be initials (fa -> 方案). Preserve
        // every existing page and slot, including shorter spelling prefixes.
        if self.raw.len() > 1 && let Some(row) = initials {
            for word in row.split_ascii_whitespace() {
                if self.seen.insert(word) {
                    self.words.push(word);
                    self.consumed.push(self.raw.len() as u8);
                }
            }
        }
        self.prefer_complete_tail(&code[1..]);
    }

    // Keep all alternatives and their offsets together. Move only the
    // longest prefix group whose remainder can still be typed in full.
    fn prefer_complete_tail(&mut self, spelling: &str) {
        let Some(&first_byte) = self.consumed.first() else { return };
        let first = first_byte as usize;
        if first >= self.raw.len() || self.consumed.last() == Some(&first_byte) {
            return;
        }
        // A word may span several explicit groups. Only reconsider splits
        // inside the group containing its last syllable. An apostrophe
        // immediately after the word is an explicit choice of boundary.
        let prefix = &self.raw[..first];
        if prefix.ends_with('\'') {
            return;
        }
        let start = prefix.rfind('\'').map_or(0, |i| i + 1);
        let len = self.raw[start..].find('\'').map_or(self.raw.len(), |i| start + i);
        // consumed and complete use raw offsets, spelling omits apostrophes.
        let skipped = prefix.bytes().filter(|&b| b == b'\'').count();

        // Normalized ASCII, at most six letters per syllable. Only consider
        // ordinary vowel-bearing readings here: accepting standalone "ng"
        // would wrongly justify splitting gengxin as g + e + ng + xin.
        let mut complete = [false; MAX_INPUT + 1];
        complete[len] = true;
        let shortest = start.max(*self.consumed.last().unwrap() as usize);
        for i in (shortest..len).rev() {
            complete[i] = (i + 1..=len.min(i + 6)).rev().any(|j| {
                if !complete[j] {
                    return false;
                }
                let part = &spelling[i - skipped..j - skipped];
                part.bytes().any(is_pinyin_vowel) && lookup(part).is_some()
            });
            if i == first && complete[i] {
                return;
            }
        }
        if let Some(start) = self.consumed.iter().position(|&n| {
            complete.get(n as usize).copied().unwrap_or(false)
        }) {
            let end = self.consumed[start];
            let count = self.consumed[start..].iter().take_while(|&&n| n == end).count();
            self.words[..start + count].rotate_right(count);
            self.consumed[..start + count].rotate_right(count);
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
    fn keyboard_v_uses_standard_umlaut_spellings_without_rewriting_preedit() {
        for (raw, word) in [("jvese", "角色"), ("qvyv", "区域"), ("xve'xi", "学习"), ("yinyve", "音乐")] {
            let mut ime = compose(raw);
            assert_eq!(ime.preedit(), raw);
            assert_eq!(ime.commit(0), Some(word), "{raw}");
            assert!(ime.is_empty());
        }
        let mut ime = compose("xvehuanv");
        assert_eq!(ime.commit(0), Some("雪花"));
        assert_eq!(ime.preedit(), "nv");
        assert_eq!(ime.commit(0), Some("女"));
        assert_eq!(compose("lvxing").commit(0), Some("旅行"));
    }

    #[test]
    fn separators_disambiguate_the_same_dictionary_row() {
        for (raw, first, excluded) in [
            ("fan'gan", "反感", "方案"),
            ("fang'an", "方案", "反感"),
            ("xin’an", "新安", "西南"),
            ("xi'nan", "西南", "新安"),
            ("xing'an", "兴安", "心肝"),
            ("xi'anshi", "西安市", "显示"),
        ] {
            let mut ime = compose(raw);
            assert!(!ime.words.contains(&excluded), "{raw}");
            assert_eq!(ime.commit(0), Some(first), "{raw}");
            assert!(ime.is_empty());
        }
        assert_eq!(&compose("fangan").candidates()[..2], &["方案", "反感"]);
    }

    #[test]
    fn revising_a_boundary_rebuilds_choices_and_consumption() {
        let mut ime = compose("youxi'nicheng'fan'gan");
        assert_eq!(ime.commit(0), Some("游戏"));
        assert_eq!(ime.commit(0), Some("昵称"));
        assert_eq!(ime.preedit(), "fan'gan");
        assert_eq!(ime.candidates()[0], "反感");
        for _ in 0..4 {
            assert!(ime.backspace());
        }
        assert_eq!(ime.preedit(), "fan");
        for ch in "g'an".chars() {
            assert!(ime.push(ch));
        }
        assert_eq!(ime.commit(0), Some("方案"));
        assert!(ime.is_empty());
    }

    #[test]
    fn separated_words_keep_aliases_and_partial_input() {
        for raw in ["nü'er", "nu'er", "nv'er"] {
            assert_eq!(compose(raw).commit(0), Some("女儿"), "{raw}");
        }
        let mut ime = compose("fan'gan'lü'xing'chong'qin");
        assert_eq!(ime.commit(0), Some("反感"));
        assert_eq!(ime.preedit(), "lv'xing'chong'qin");
        assert_eq!(ime.commit(0), Some("旅行"));
        assert_eq!(ime.preedit(), "chong'qin");
        assert!(ime.push('g'));
        assert_eq!(ime.commit(0), Some("重庆"));
        assert!(ime.is_empty());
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
    fn w52_candidate_revision_retires_equal_spelling_and_page_after_aba() {
        let mut ime=compose("shi");
        let first=ime.revision();
        let words=ime.candidates().to_vec();
        assert!(ime.next_page());
        assert_ne!(ime.revision(),first);
        assert!(ime.prev_page());
        assert_eq!(ime.candidates(),words.as_slice());
        assert_ne!(ime.revision(),first);
        let page=ime.revision();
        assert!(!ime.prev_page());
        assert_eq!(ime.revision(),page);
        let saved=ime.spelling().unwrap();
        assert!(ime.push('a')&&ime.backspace());
        assert_eq!(ime.preedit(),"shi");
        assert_ne!(ime.revision(),page);
        let edited=ime.revision();
        ime.restore(saved);
        assert_eq!(ime.candidates(),words.as_slice());
        assert_ne!(ime.revision(),edited);
        let restored=ime.revision();
        ime.clear();
        for c in "shi".chars(){assert!(ime.push(c));}
        assert_eq!(ime.candidates(),words.as_slice());
        assert_ne!(ime.revision(),restored);
        let before_commit=ime.revision();
        assert!(ime.commit(0).is_some());
        assert_ne!(ime.revision(),before_commit);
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
    fn full_preedit_still_allows_paging_and_backspace() {
        let mut ime = compose(&"shi'".repeat(16));
        assert!(ime.at_capacity());
        assert!(ime.next_page());
        assert!(ime.at_capacity() && !ime.push('a'));
        assert!(ime.backspace() && !ime.at_capacity());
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
    fn ambiguous_prefix_keeps_the_next_word_spellable() {
        for (raw, first, tail, second) in [
            ("youxinicheng", "游戏", "nicheng", "昵称"),
            ("dajianimenhao", "大家", "nimenhao", "你们好"),
            ("lixiangengxin", "离线", "gengxin", "更新"),
            ("chongxingengxin", "重新", "gengxin", "更新"),
            ("nihaoyx", "你好", "yx", "游戏"),
            ("youxi'nicheng", "游戏", "nicheng", "昵称"),
        ] {
            let mut ime = compose(raw);
            assert_eq!(ime.commit(0), Some(first), "{raw}");
            assert_eq!(ime.preedit(), tail);
            assert_eq!(ime.commit(0), Some(second));
            assert!(ime.is_empty());
        }
        assert_eq!(compose("youxin").commit(0), Some("有心"));
        assert_eq!(compose("youxin'icheng").commit(0), Some("有心"));
        let mut ime = compose("youxinicheng");
        let index = ime.words.iter().position(|&w| w == "有心").unwrap();
        for _ in 0..index / PAGE_SIZE {
            assert!(ime.next_page());
        }
        assert_eq!(ime.commit(index % PAGE_SIZE), Some("有心"));
        assert_eq!(ime.preedit(), "icheng");
    }

    #[test]
    fn internal_separator_keeps_the_rest_of_a_word_spellable_across_pages() {
        let mut ime = compose("you'xinicheng'xiugai");
        assert_eq!(ime.candidates()[0], "游戏");
        assert!(ime.next_page());
        assert!(ime.prev_page());
        assert_eq!(ime.commit(0), Some("游戏"));
        assert_eq!(ime.preedit(), "nicheng'xiugai");
        assert_eq!(ime.commit(0), Some("昵称"));
        assert_eq!(ime.commit(0), Some("修改"));
        assert!(ime.is_empty());

        let mut ime = compose("you'xinicheng");
        let index = ime.words.iter().position(|&w| w == "有心").unwrap();
        for _ in 0..index / PAGE_SIZE {
            assert!(ime.next_page());
        }
        assert_eq!(ime.commit(index % PAGE_SIZE), Some("有心"));
        assert_eq!(ime.preedit(), "icheng");
        assert_eq!(compose("you'xin'icheng").commit(0), Some("有心"));
    }

    #[test]
    fn later_separator_preserves_the_first_complete_phrase() {
        let mut ime = compose("youxinicheng'xiugai");
        assert_eq!(ime.commit(0), Some("游戏"));
        assert_eq!(ime.preedit(), "nicheng'xiugai");
        assert_eq!(ime.commit(0), Some("昵称"));
        assert_eq!(ime.commit(0), Some("修改"));
        assert!(ime.is_empty());
        assert_eq!(compose("youxin'icheng").commit(0), Some("有心"));
    }

    #[test]
    fn long_composition_repages_after_edit_and_stops_at_capacity() {
        let mut ime = compose(&"shi'".repeat(16));
        assert!(ime.next_page());
        let word = ime.candidates()[1];
        assert!(!ime.push('a'));
        assert_eq!(ime.page(), 2);
        assert_eq!(ime.commit(1), Some(word));
        assert_eq!(ime.preedit(), "shi'".repeat(16 - word.chars().count()));
        assert_eq!(ime.page(), 1);
        assert!(ime.next_page());
        assert!(ime.backspace());
        assert_eq!(ime.page(), 1);
        assert!(ime.push('\''));
        assert_eq!(ime.page(), 1);
        ime.clear();
        assert!(ime.preedit().is_empty() && ime.candidates().is_empty());
    }

    #[test]
    fn initials_after_a_full_spelling_preserve_pages_and_offsets() {
        let mut ime = compose("fa");
        assert_eq!(ime.candidates()[0], "发");
        assert!(ime.next_page());
        assert_eq!(ime.candidates()[0], "阀");
        assert!(ime.next_page());
        assert_eq!(ime.candidates(), ["方案", "妨碍", "法案"]);
        assert!(!ime.next_page());
        assert_eq!(ime.commit(3), None);
        assert_eq!((ime.page(), ime.preedit()), (3, "fa"));
        assert_eq!(ime.commit(0), Some("方案"));
        assert!(ime.is_empty());
        for raw in ["fa'", "f'a", "f’a"] {
            assert!(!compose(raw).words.contains(&"方案"));
        }
        let wan = compose("wan");
        let i = wan.words.iter().position(|&s| s == "挖").unwrap();
        assert_eq!(wan.consumed[i], 2);
        assert_eq!(wan.words.last(), Some(&"我爱你"));
        assert_eq!(compose("sedcswgzl").commit(0), Some("塞尔达传说王国之泪"));
    }

    #[test]
    fn w51_repeated_initials_keep_page_offsets_and_the_next_group() {
        let mut ime = compose("YX’yx'nihao");
        let mut single = compose("yx");
        assert_eq!(ime.candidates(), single.candidates());
        assert!(ime.next_page() && single.next_page());
        assert_eq!(ime.candidates(), single.candidates());
        let expected = single.candidates()[1];
        assert_eq!(ime.commit(1), Some(expected));
        assert_eq!((ime.preedit(), ime.page()), ("yx'nihao", 1));
        assert_eq!(ime.commit(0), Some("游戏"));
        assert_eq!(ime.commit(0), Some("你好"));
        assert!(ime.is_empty());

        let mut repeated = compose("nh'nh");
        assert_eq!(repeated.commit(0), Some("你好"));
        assert_eq!(repeated.commit(0), Some("你好"));
        assert!(repeated.is_empty());
        let mut editing = compose("yx'");
        assert_eq!(editing.candidates()[0], "游戏");
        assert!(editing.push('n') && editing.backspace());
        assert_eq!(editing.commit(0), Some("游戏"));
        assert!(editing.is_empty());
        assert!(!compose("y'x").words.contains(&"游戏"));
        assert!(!compose("fa'yx").words.contains(&"方案"));
    }

    #[test]
    fn repeated_selections_keep_static_ranking_without_history() {
        let baseline: Vec<&'static str> = compose("shi").candidates().to_vec();
        assert!(baseline.len() >= 3);
        let mut ime = compose("shi");
        assert!(ime.next_page());
        let later = ime.candidates()[1];
        assert_eq!(ime.commit(1), Some(later));
        assert!(ime.is_empty());
        // Re-typing the same syllable must return the exact static dictionary order.
        for ch in "shi".chars() {
            assert!(ime.push(ch));
        }
        assert_eq!(ime.candidates(), baseline.as_slice());
        assert_eq!(ime.page(), 1);
    }

    #[test]
    fn empty_and_oversized_composition_buffers_are_bounded() {
        let mut ime = Pinyin::default();
        assert!(ime.is_empty());
        assert!(!ime.at_capacity());
        assert_eq!(ime.preedit(), "");
        assert_eq!((ime.page(), ime.page_count()), (0, 0));
        assert!(ime.candidates().is_empty());
        assert!(!ime.backspace());
        assert!(!ime.next_page());
        assert!(!ime.prev_page());
        assert_eq!(ime.commit(0), None);
        assert_eq!(ime.commit(usize::MAX), None);

        for ch in "shi'".repeat(MAX_INPUT / 4).chars() {
            assert!(ime.push(ch));
        }
        assert_eq!(ime.preedit().len(), MAX_INPUT);
        assert!(ime.at_capacity());
        for ch in ['a', 'z', '\'', '’', 'ü', 'Ü', '1', ' ', '好'] {
            assert!(!ime.push(ch), "{ch:?}");
        }
        assert_eq!(ime.preedit().len(), MAX_INPUT);
        assert!(ime.backspace());
        assert!(!ime.at_capacity());
        assert!(ime.push('a'));
        assert!(ime.at_capacity());
        assert!(!ime.push('b'));
        while ime.backspace() {}
        assert!(ime.is_empty());
        assert_eq!(ime.preedit(), "");
        assert!(ime.candidates().is_empty());
        assert_eq!((ime.page(), ime.page_count()), (0, 0));
        ime.clear();
        assert!(!ime.at_capacity());
    }

    #[test]
    fn v_umlaut_initial_mapping_and_typed_preedit() {
        for (raw, preedit, word) in [
            ("jv", "jv", "据"),
            ("qv", "qv", "去"),
            ("xv", "xv", "需"),
            ("yv", "yv", "与"),
            ("jve", "jve", "决"),
            ("qve", "qve", "却"),
            ("xve", "xve", "学"),
            ("yve", "yve", "余额"),
            ("nve", "nve", "虐"),
            ("lve", "lve", "略"),
            ("nü", "nv", "女"),
            ("lü", "lv", "率"),
            ("NÜ", "nv", "女"),
        ] {
            let mut ime = compose(raw);
            assert_eq!(ime.preedit(), preedit, "{raw}");
            assert_eq!(ime.commit(0), Some(word), "{raw}");
            assert!(ime.is_empty());
        }
    }

    #[test]
    fn apostrophe_rules_and_trailing_separator_consumption() {
        let mut ime = Pinyin::default();
        assert!(!ime.push('\''));
        assert!(!ime.push('’'));
        assert!(ime.push('n'));
        assert!(ime.push('’'));
        assert_eq!(ime.preedit(), "n'");
        assert!(!ime.push('\''));
        assert!(!ime.push('’'));
        assert!(!ime.push(' '));
        assert_eq!(ime.preedit(), "n'");
        assert!(ime.push('i'));
        assert_eq!(ime.preedit(), "n'i");
        assert!(ime.backspace());
        assert_eq!(ime.preedit(), "n'");
        assert!(ime.backspace());
        assert_eq!(ime.preedit(), "n");

        let mut ime = compose("xi'an'");
        assert_eq!(ime.preedit(), "xi'an'");
        assert_eq!(ime.commit(0), Some("西安"));
        assert!(ime.is_empty());
        assert_eq!(ime.page(), 0);

        let mut ime = compose("fa'");
        assert!(!ime.words.contains(&"方案"));
        assert_eq!(ime.commit(0), Some("发"));
        assert!(ime.is_empty());
    }

    #[test]
    fn rejected_non_ascii_and_punctuation_preserve_composition() {
        let mut ime = compose("fa");
        assert!(ime.next_page());
        let page = ime.page();
        let preedit = ime.preedit().to_owned();
        let candidates = ime.candidates().to_vec();
        for ch in [
            ' ', '\t', '\n', '0', '9', '!', '-', '.', '/', '\\', '好', 'é', '中', '😀', '　', '‘',
            '`', '"',
        ] {
            assert!(!ime.push(ch), "{ch:?}");
            assert_eq!(ime.preedit(), preedit, "{ch:?}");
            assert_eq!(ime.page(), page, "{ch:?}");
            assert_eq!(ime.candidates(), candidates.as_slice(), "{ch:?}");
        }
    }

    #[test]
    fn page_navigation_clamps_at_both_ends_without_wrapping() {
        let mut ime = compose("shi");
        let total = ime.page_count();
        assert!(total > 2);
        assert_eq!(ime.page(), 1);
        assert!(!ime.prev_page());
        assert_eq!(ime.page(), 1);
        let mut seen = 1;
        while ime.next_page() {
            seen += 1;
            assert!(ime.page() >= 1 && ime.page() <= total);
        }
        assert_eq!(seen, total);
        assert_eq!(ime.page(), total);
        assert!(!ime.next_page());
        assert_eq!(ime.page(), total);
        let last = ime.candidates().to_vec();
        assert!(!last.is_empty() && last.len() <= PAGE_SIZE);
        assert_eq!(ime.commit(last.len()), None);
        assert_eq!(ime.commit(usize::MAX), None);
        assert_eq!(ime.page(), total);
        assert_eq!(ime.preedit(), "shi");
        assert_eq!(ime.commit(last.len() - 1), Some(last[last.len() - 1]));
        assert!(ime.is_empty());
        assert!(ime.candidates().is_empty());

        let mut ime = compose("yi");
        while ime.next_page() {}
        while ime.prev_page() {}
        assert_eq!(ime.page(), 1);
        assert!(!ime.prev_page());
        assert_eq!(ime.page(), 1);
    }

    #[test]
    fn chained_multi_word_segmentation_with_and_without_separators() {
        let mut ime = compose("zhong'guo'ren'min");
        assert_eq!(ime.commit(0), Some("中国人"));
        assert_eq!(ime.preedit(), "min");
        assert!(ime.commit(0).is_some());
        assert!(ime.is_empty());

        let mut ime = compose("zhongguorenmin");
        assert_eq!(ime.commit(0), Some("中国人"));
        assert_eq!(ime.preedit(), "min");
        assert!(ime.commit(0).is_some());
        assert!(ime.is_empty());

        let mut ime = compose("ni'hao'zhong'guo");
        assert_eq!(ime.commit(0), Some("你好"));
        assert_eq!(ime.preedit(), "zhong'guo");
        assert_eq!(ime.commit(0), Some("中国"));
        assert!(ime.is_empty());

        let mut ime = compose("nihaozhongguo");
        assert_eq!(ime.commit(0), Some("你好"));
        assert_eq!(ime.preedit(), "zhongguo");
        assert_eq!(ime.commit(0), Some("中国"));
        assert!(ime.is_empty());
    }

    #[test]
    fn composition_is_private_and_has_no_shared_history() {
        let baseline = compose("shi").words.clone();
        let mut first = compose("shi");
        assert!(first.next_page());
        assert!(first.commit(0).is_some());
        assert!(first.is_empty());
        let second = compose("shi");
        assert_eq!(second.words, baseline);
        assert_eq!(second.page(), 1);

        let mut live = compose("ni");
        let snapshot = live.preedit().to_owned();
        let cloned = live.clone();
        live.clear();
        assert!(live.preedit().is_empty());
        assert!(live.words.is_empty());
        assert!(live.consumed.is_empty());
        assert_eq!(live.page(), 0);
        assert_eq!(cloned.preedit(), snapshot);
        assert!(!cloned.words.is_empty());
    }

    #[test]
    fn spelling_snapshot_roundtrips_and_clamps_oversized_input() {
        let mut ime = compose("shi");
        assert!(ime.next_page());
        let spelling = ime.spelling().expect("composition has spelling");
        let mut restored = Pinyin::default();
        restored.restore(spelling);
        assert_eq!(restored.preedit(), ime.preedit());
        assert_eq!(restored.page(), ime.page());
        assert_eq!(restored.candidates(), ime.candidates());

        let mut bytes = [0u8; MAX_INPUT];
        bytes[..4].copy_from_slice(b"shi'");
        let mut restored = Pinyin::default();
        restored.restore(Spelling { bytes, len: MAX_INPUT + 7, page: usize::MAX });
        assert_eq!(restored.preedit(), "shi'");
        assert_eq!(restored.page(), restored.page_count());
        assert!(!restored.is_empty());

        let mut bytes = [b'a'; MAX_INPUT];
        bytes[MAX_INPUT - 1] = b'\'';
        let mut restored = Pinyin::default();
        restored.restore(Spelling { bytes, len: MAX_INPUT + 1, page: 99 });
        assert_eq!(restored.preedit().len(), MAX_INPUT);
        assert!(restored.at_capacity());
        assert!(restored.page() >= 1 && restored.page() <= restored.page_count());

        assert!(Pinyin::default().spelling().is_none());
    }

    #[test]
    fn c07_umlaut_separator_polyphones_and_chuansongmen_partial_commit() {
        // v -> ü single characters and multi-letter finals.
        let mut lv = compose("lv");
        assert!(lv.candidates().contains(&"绿"));
        assert!(lv.candidates().contains(&"旅"));
        assert_eq!(lv.commit(2), Some("绿"));
        assert!(lv.is_empty());

        let mut nv = compose("nv");
        assert_eq!(nv.commit(0), Some("女"));
        assert!(nv.is_empty());

        let mut lve = compose("lve");
        assert_eq!(lve.commit(0), Some("略"));
        assert!(lve.is_empty());

        let mut nve = compose("nve");
        assert_eq!(nve.commit(0), Some("虐"));
        assert!(nve.is_empty());

        // Apostrophe separator disambiguates xi'an (西安) from xian (先/现).
        let mut sep = compose("xi'an");
        assert!(!sep.words.contains(&"先"));
        assert!(!sep.words.contains(&"现"));
        assert_eq!(sep.commit(0), Some("西安"));
        assert!(sep.is_empty());

        let mut merged = compose("xian");
        assert!(merged.candidates().contains(&"现"));
        assert_eq!(merged.commit(0), Some("先"));
        assert!(merged.is_empty());

        // Polyphone readings resolve in both single-char and word contexts.
        assert_eq!(compose("hang").commit(0), Some("行"));
        assert_eq!(compose("xing").commit(0), Some("行"));
        assert_eq!(compose("yinhang").commit(0), Some("银行"));
        assert_eq!(compose("lvxing").commit(0), Some("旅行"));
        assert_eq!(compose("yinyue").commit(0), Some("音乐"));
        assert_eq!(compose("chongqing").commit(0), Some("重庆"));

        // Partial prefix commit preserves unconsumed tail for continued selection.
        for (raw, prefix_slot, expected_prefix) in [
            ("chuansongmen", 0, "传送"),
            ("chuansongmen", 2, "传颂"),
            ("chuansong'men", 0, "传送"),
        ] {
            let mut ime = compose(raw);
            assert_eq!(ime.commit(prefix_slot), Some(expected_prefix), "{raw}");
            assert_eq!(ime.preedit(), "men", "{raw}");
            assert_eq!(ime.candidates()[1], "门");
            assert_eq!(ime.commit(1), Some("门"));
            assert!(ime.is_empty());
        }
    }

    #[test]
    fn dictionary_is_searchable_sorted_and_complete() {
        let mut previous = "";
        let mut count = 0;
        for row in DATA.lines().filter(|line| !line.starts_with('#')) {
            let (key, words) = row.split_once('\t').unwrap();
            assert!(key.len() <= MAX_KEY, "{key}");
            assert!(previous < key && !words.is_empty());
            assert_eq!(lookup(key), Some(words));
            previous = key;
            count += 1;
        }
        assert!(count >= 80_000);
        assert_eq!(lookup("zzzzzzzz"), None);
    }

    #[test]
    fn he_multi_tone_pagination_and_incremental_lookup_determinism() {
        // Verify "he" preserves exact 1/9..9/9 multi-tone candidate pagination.
        let mut he = compose("he");
        assert_eq!((he.page(), he.page_count()), (1, 9));
        assert_eq!(he.candidates(), &["和", "合", "河", "喝", "何"]);
        let mut all_pages = vec![he.candidates().to_vec()];
        while he.next_page() {
            all_pages.push(he.candidates().to_vec());
        }
        assert_eq!(all_pages.len(), 9);
        assert_eq!(he.page(), 9);
        assert!(he.candidates().contains(&"孩儿"));

        // Incremental typing, backspacing, and re-typing must match fresh composition identically.
        let mut reused = Pinyin::default();
        for phrase in ["he", "chuansongmen", "nihaoyouxi", "xve'xi", "fang'an", "fan'gan"] {
            for ch in phrase.chars() {
                assert!(reused.push(ch));
            }
            let fresh = compose(phrase);
            assert_eq!(reused.words, fresh.words, "{phrase}");
            assert_eq!(reused.consumed, fresh.consumed, "{phrase}");
            assert_eq!((reused.page(), reused.page_count()), (fresh.page(), fresh.page_count()), "{phrase}");

            // Backspace partway and re-type the suffix: cached prefixes must stay deterministic.
            let mid = phrase.chars().count() / 2;
            for _ in 0..mid {
                assert!(reused.backspace());
            }
            let prefix_str = reused.preedit().to_owned();
            assert_eq!(reused.words, compose(&prefix_str).words, "prefix {prefix_str}");
            for ch in phrase.chars().skip(phrase.chars().count() - mid) {
                assert!(reused.push(ch));
            }
            assert_eq!(reused.words, fresh.words, "retype {phrase}");
            assert_eq!(reused.consumed, fresh.consumed, "retype {phrase}");
            reused.clear();
            assert_eq!(reused.cached_len, 0);
            assert!(reused.seen.is_empty());
        }

        // Warmed repeated keystrokes should remain instantaneous (<1ms average even in debug builds).
        let start = std::time::Instant::now();
        let mut ime = Pinyin::default();
        for _ in 0..25 {
            for ch in "chuansongmen".chars() {
                assert!(ime.push(ch));
            }
            while ime.backspace() {}
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "600 incremental Pinyin keystrokes took {elapsed:?}"
        );
    }

    #[test]
    fn two_byte_sub_bucket_lookup_and_steady_state_buffer_reuse() {
        // Verify 1-byte, 2-byte, initials (~), and non-existent prefix buckets.
        assert!(lookup("a").is_some());
        assert!(lookup("e").is_some());
        assert!(lookup("ai").is_some());
        assert!(lookup("zhi").is_some());
        assert!(lookup("~zh").is_some());
        assert!(lookup("~yx").is_some());
        assert_eq!(lookup("zh"), None);
        assert_eq!(lookup("qz"), None);
        assert_eq!(lookup("vx"), None);
        assert_eq!(lookup("~~"), None);
        assert_eq!(lookup(""), None);

        // Warm up reusable buffers once, then verify repeated typing/clearing causes zero growth.
        let mut ime = Pinyin::default();
        for ch in "chuansongmen".chars() {
            assert!(ime.push(ch));
        }
        let words_cap = ime.words.capacity();
        let consumed_cap = ime.consumed.capacity();
        let seen_cap = ime.seen.capacity();
        for _ in 0..10 {
            ime.clear();
            for ch in "nihao".chars() {
                assert!(ime.push(ch));
            }
            assert_eq!(ime.commit(0), Some("你好"));
            assert!(ime.is_empty());
        }
        assert_eq!(ime.words.capacity(), words_cap);
        assert_eq!(ime.consumed.capacity(), consumed_cap);
        assert_eq!(ime.seen.capacity(), seen_cap);
    }

    #[test]
    fn m28j_long_pinyin_last_page_selection_preserves_tail_and_word_completeness() {
        // Pin the intact word and the literal tail independently of the IME's offset table.
        for (raw, word, tail, tail_page) in [
            ("zhongguorenmin", "中国人", "guorenmin", 1),
            ("chuansongmen", "传送", "ansongmen", 1),
            ("nihaoyouxi", "你好", "ihaoyouxi", 0),
            ("zhongguorenminnihaoyouxizhongguorenm", "中国人", "guorenminnihaoyouxizhongguorenm", 1),
            ("shou", "手", "", 0),
        ] {
            let mut ime = compose(raw);
            let total = ime.page_count();
            assert!(total >= 2, "{raw} should span multiple pages");

            let mut paged_words = Vec::new();
            let mut page_idx = 1usize;
            loop {
                assert_eq!(ime.page(), page_idx, "{raw}");
                let page_words = ime.candidates();
                assert!(!page_words.is_empty() && page_words.len() <= PAGE_SIZE, "{raw}");
                paged_words.extend_from_slice(page_words);
                if !ime.next_page() {
                    break;
                }
                page_idx += 1;
            }
            assert_eq!(page_idx, total, "{raw}");
            assert_eq!(paged_words, ime.words, "{raw} must not drop or duplicate candidates across pages");
            assert!(paged_words.contains(&word), "{raw} must retain {word} as one candidate");
            assert!(!ime.next_page(), "{raw}");

            // The first absent slot must be inert on either a full or a partial last page.
            let last_len = ime.candidates().len();
            if raw == "shou" { assert_eq!(last_len, PAGE_SIZE); }
            else { assert!(last_len < PAGE_SIZE, "{raw} must exercise a partial last page"); }
            let before_rev = ime.revision();
            assert_eq!(ime.commit(last_len), None, "{raw}");
            assert_eq!((ime.preedit(), ime.page(), ime.revision()), (raw, total, before_rev), "{raw}");

            // Select the final candidate on the last page and verify exact consumed prefix + repaged tail.
            let last_slot = last_len - 1;
            let expected_word = ime.candidates()[last_slot];
            let expected_consumed = ime.consumed[ime.words.len() - 1] as usize;
            assert_eq!(&raw[expected_consumed..], tail, "{raw} consumed prefix");
            assert_eq!(ime.commit(last_slot), Some(expected_word), "{raw}");
            assert_eq!(ime.preedit(), tail, "{raw}");
            assert_eq!(ime.is_empty(), tail.is_empty(), "{raw}");
            let fresh = compose(tail);
            assert_eq!(ime.words, fresh.words, "{raw} tail candidates");
            assert_eq!((ime.page(), ime.page_count()), (tail_page, fresh.page_count()), "{raw}");
            assert_eq!(ime.candidates(), fresh.candidates(), "{raw} visible tail candidates");
            if tail_page == 0 {
                // A pending unmatched spelling is NOT an empty draft. No phantom page or fallback commit.
                let revision = ime.revision();
                assert_eq!((ime.page(), ime.page_count()), (0, 0), "{raw}");
                assert!(ime.candidates().is_empty());
                assert!(!ime.next_page() && !ime.prev_page());
                assert_eq!(ime.commit(0), None);
                assert_eq!((ime.preedit(), ime.revision()), (tail, revision));
            }
        }
    }

    #[test]
    fn m46u_every_backspace_retires_the_old_page_and_keeps_word_offsets_in_sync() {
        // Start a real composition, visit the last candidate page once before
        // every repeated deletion, then compare the newly visible choices to
        // an independently composed prefix. Exercise both explicit boundaries
        // and v/umlaut normalization, including no-match and empty states.
        for input in ["he", "chuansongmen", "ni'hao'you'xi", "xve'xi", "l\u{fc}xing"] {
            let mut ime = compose(input);
            let original = ime.preedit().to_owned();
            assert!(ime.page_count() > 1, "{input}");
            loop {
                while ime.next_page() {}
                let old_revision = ime.revision();
                let old_raw = ime.preedit().to_owned();
                if old_raw.is_empty() {
                    assert!(!ime.backspace());
                    assert_eq!(ime.revision(), old_revision);
                    break;
                }
                assert!(ime.backspace());
                assert_ne!(ime.revision(), old_revision, "{old_raw}");
                let remaining = &old_raw[..old_raw.len() - 1];
                let fresh = compose(remaining);
                assert_eq!(ime.preedit(), remaining);
                assert_eq!((ime.page(), ime.page_count()), (fresh.page(), fresh.page_count()));
                assert_eq!(ime.candidates(), fresh.candidates(), "{old_raw}");
                assert_eq!(ime.words, fresh.words);
                assert_eq!(ime.consumed, fresh.consumed);
                let mut selected = ime.clone();
                let mut expected = fresh.clone();
                if let Some(index) = fresh.candidates().len().checked_sub(1) {
                    assert_eq!(selected.commit(index), expected.commit(index));
                    assert_eq!(selected.preedit(), expected.preedit());
                    assert_eq!(selected.candidates(), expected.candidates());
                } else {
                    assert_eq!(selected.commit(0), None);
                    assert_eq!(selected.preedit(), remaining);
                }
            }
            assert!(ime.is_empty());
            assert_eq!((ime.page(), ime.page_count()), (0, 0));
            assert!(ime.candidates().is_empty() && ime.consumed.is_empty());
            let empty_revision = ime.revision();
            assert_eq!(ime.commit(0), None);
            assert!(!ime.next_page() && !ime.prev_page());
            ime.clear();
            assert_eq!(ime.revision(), empty_revision);
            for ch in input.chars() { assert!(ime.push(ch)); }
            assert_eq!(ime.preedit(), original);
            assert_eq!(ime.candidates(), compose(input).candidates());
        }
    }

    #[test]
    fn m46u_repage_edit_then_cancel_and_retype_umlaut_multisyllable() {
        // Independent literal expectation: deleting the final syllable suffix
        // and retyping must not make old later-page words share the new slot.
        for input in ["lvxing", "l\u{fc}xing"] {
            let mut ime = compose(input);
            assert!(ime.next_page());
            let saved = ime.spelling().expect("paged preedit");
            let saved_page = ime.page();
            let saved_words = ime.candidates().to_vec();
            let saved_revision = ime.revision();
            assert!(ime.backspace() && ime.backspace());
            assert_eq!(ime.preedit(), "lvxi");
            assert_eq!(ime.page(), 1);
            ime.restore(saved);
            assert_eq!(ime.page(), saved_page);
            assert_eq!(ime.candidates(), saved_words.as_slice());
            assert_ne!(ime.revision(), saved_revision);
            let restored_revision = ime.revision();
            ime.clear();
            assert!(!ime.backspace());
            assert_eq!(ime.commit(0), None);
            assert_ne!(ime.revision(), restored_revision);
            for ch in input.chars() { assert!(ime.push(ch)); }
            assert_eq!((ime.preedit(), ime.page()), ("lvxing", 1));
            assert_eq!(ime.commit(0), Some("\u{65c5}\u{884c}"));
            assert!(ime.is_empty());
        }
    }

    #[test]
    fn m48v_rejected_paged_prefix_and_same_code_resegmentation_keep_live_tail() {
        // The same normalized dictionary key can still mean different words
        // and byte offsets. A rejected write restores an exact candidate page.
        let mut ime = compose("shi’fan'gan");
        assert!(ime.next_page() && ime.next_page());
        let old_revision = ime.revision();
        let old_page = ime.candidates().to_vec();
        let original = ime.spelling().expect("paged preedit");
        assert_eq!((ime.page(), old_page[1]), (3, "时"));
        assert_eq!(ime.commit(1), Some("时"));
        assert_eq!((ime.preedit(), ime.page()), ("fan'gan", 1));
        assert_eq!(ime.candidates().first().copied(), Some("反感"));

        ime.restore(original);
        assert_ne!(ime.revision(), old_revision);
        assert_eq!((ime.preedit(), ime.page()), ("shi'fan'gan", 3));
        assert_eq!(ime.candidates(), old_page.as_slice());

        // Re-open a differently segmented spelling with the same normalized
        // key while the prefix lookup cache is still warm.
        let mut other = compose("shi'fang’an");
        assert!(other.next_page());
        let changed = ime.revision();
        let prior = ime.spelling().expect("spelling for rollback");
        ime.restore(other.spelling().expect("alternate spelling"));
        assert_ne!(ime.revision(), changed);
        assert_eq!((ime.preedit(), ime.page()), ("shi'fang'an", 2));
        assert_eq!(ime.candidates(), other.candidates());
        assert_eq!(ime.commit(0), Some("石方"));
        assert_eq!((ime.preedit(), ime.page()), ("an", 1));

        // Restore and finish the original split once more, then reject empty
        // actions and check that a no-match spelling exposes no saved slots.
        ime.restore(prior);
        assert_eq!(ime.commit(1), Some("时"));
        assert_eq!(ime.preedit(), "fan'gan");
        assert_eq!(ime.commit(0), Some("反感"));
        assert_eq!(ime.page_count(), 0);
        assert!(!ime.backspace() && !ime.prev_page() && !ime.next_page());
        assert!(ime.spelling().is_none() && ime.commit(0).is_none());

        for ch in "qqqq".chars() {
            assert!(ime.push(ch));
        }
        assert_eq!((ime.page(), ime.page_count()), (0, 0));
        assert!(ime.candidates().is_empty() && ime.commit(0).is_none());
        assert!(ime.backspace());
        ime.clear();
        let empty_revision = ime.revision();
        assert!(!ime.backspace() && !ime.prev_page() && !ime.next_page());
        assert_eq!(ime.revision(), empty_revision);

        for ch in "fang’an".chars() {
            assert!(ime.push(ch));
        }
        assert_eq!(ime.commit(0), Some("方案"));
        assert!(ime.is_empty());
    }

    #[test]
    fn w53_space_on_short_last_page_consumes_only_its_raw_prefix() {
        let mut ime = compose("He\u{2019}Nu\u{2019}E");
        assert!(ime.next_page());
        let before_append = ime.revision();
        assert!(ime.push('R'));
        assert_ne!(ime.revision(), before_append);
        assert_eq!((ime.preedit(), ime.page()), ("he'nu'er", 1));
        assert_eq!(ime.candidates()[0], "\u{548c}\u{52aa}\u{5c14}");

        // Space maps to index 0. The same key on page 1 commits the whole phrase.
        let mut first_page = ime.clone();
        assert_eq!(first_page.commit(0), Some("\u{548c}\u{52aa}\u{5c14}"));
        assert!(first_page.is_empty());

        while ime.next_page() {}
        assert!(ime.page() > 1);
        let before_erase = ime.revision();
        assert!(ime.backspace());
        assert_ne!(ime.revision(), before_erase);
        assert_eq!((ime.preedit(), ime.page()), ("he'nu'e", 1));
        let before_retype = ime.revision();
        assert!(ime.push('r'));
        assert_ne!(ime.revision(), before_retype);
        assert_eq!((ime.preedit(), ime.page()), ("he'nu'er", 1));

        while ime.next_page() {}
        let page = ime.page();
        let count = ime.page_count();
        let words = ime.candidates().to_vec();
        let revision = ime.revision();
        assert!(page > 1);
        assert_eq!(page, count);
        assert!(words.len() < PAGE_SIZE);
        assert_eq!(words[0], "\u{7fef}");
        assert_eq!(ime.commit(PAGE_SIZE - 1), None);
        assert_eq!((ime.preedit(), ime.page(), ime.page_count()), ("he'nu'er", page, count));
        assert_eq!(ime.candidates(), words.as_slice());
        assert_eq!(ime.revision(), revision);

        assert_eq!(ime.commit(0), Some("\u{7fef}"));
        assert_ne!(ime.revision(), revision);
        assert_eq!((ime.preedit(), ime.page()), ("nu'er", 1));
        assert_eq!(ime.commit(0), Some("\u{5973}\u{513f}"));
        assert_eq!((ime.preedit(), ime.page(), ime.page_count()), ("", 0, 0));
    }
}
