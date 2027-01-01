//! Deterministic Steam Game Mode library sorting (`L01`/`L02` parity) and
//! recently-played selection.
//!
//! Guarantees total, deterministic ordering across all sort modes:
//! - `Alphabetical` (A–Z): case-insensitive and full-width-folded comparison
//!   with deterministic CJK/case/AppId tie-breaking.
//! - `RecentlyPlayed`: strictly descending `last_played` Unix timestamp;
//!   unplayed games (`None` or `Some(0)`) never sort ahead of played games.
//! - `Playtime`: descending played minutes; zero/unplayed games sort last.
//! - `DiskSize`: descending installed manifest bytes; unmounted/uninstalled
//!   entries (`None`) always sort after mounted/installed entries (even 0 B).

use model::{AppId, InstalledGame};
use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};

/// Library sort mode matching Steam Game Mode and Desktop Library.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum SortMode {
    #[default]
    Alphabetical,
    RecentlyPlayed,
    Playtime,
    DiskSize,
}

/// Extracted sort attributes for a single library entry.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SortKey<'a> {
    pub app_id: AppId,
    pub name: &'a str,
    /// Unix timestamp in seconds (`0` is normalized to unplayed/`None`).
    pub last_played: Option<u64>,
    /// Total playtime in minutes (`0` is normalized to unplayed/`None`).
    pub playtime_minutes: Option<u64>,
    /// Accurate byte size from an installed, mounted app manifest.
    /// `None` when the game is uninstalled or its library folder is unmounted.
    pub installed_size_bytes: Option<u64>,
}

impl<'a> SortKey<'a> {
    /// Build a sort key from a local manifest entry and optional account history.
    pub(crate) fn from_local(
        app_id: AppId,
        name: &'a str,
        installed: Option<&InstalledGame>,
        owns_history: bool,
    ) -> Self {
        let history = installed.filter(|_| owns_history);
        Self {
            app_id,
            name,
            last_played: history.and_then(|g| g.last_played).filter(|&t| t > 0),
            playtime_minutes: history.and_then(|g| g.playtime_minutes).filter(|&m| m > 0),
            installed_size_bytes: installed.map(|g| g.size_on_disk),
        }
    }
}

/// Fold full-width ASCII punctuation/alphanumerics and full-width spaces so
/// CJK-localized titles containing full-width Latin/digits sort alongside ASCII.
#[inline]
fn fold_width(ch: char) -> char {
    match ch {
        '\u{3000}' => ' ',
        '！'..='～' => char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch),
        _ => ch,
    }
}

/// Zero-allocation case- and width-folded character iterator for title sorting.
fn folded_chars(s: &str) -> impl Iterator<Item = char> + '_ {
    s.trim().chars().map(fold_width).flat_map(char::to_lowercase)
}

/// Deterministic A–Z title comparator with CJK/full-width folding and
/// case-insensitive primary order + exact-string tie-breaking.
pub(crate) fn cmp_title(a: &str, b: &str) -> Ordering {
    let primary = if a.is_ascii() && b.is_ascii() {
        a.trim()
            .bytes()
            .map(|c| c.to_ascii_lowercase())
            .cmp(b.trim().bytes().map(|c| c.to_ascii_lowercase()))
    } else {
        folded_chars(a).cmp(folded_chars(b))
    };
    primary
        .then_with(|| a.trim().cmp(b.trim()))
        .then_with(|| a.cmp(b))
}

/// Compare two library entries under `mode` with deterministic A–Z + `AppId`
/// tie-breaking.
pub(crate) fn cmp_sort_key(mode: SortMode, a: &SortKey<'_>, b: &SortKey<'_>) -> Ordering {
    let primary = match mode {
        SortMode::Alphabetical => Ordering::Equal,
        SortMode::RecentlyPlayed => {
            let a_ts = a.last_played.filter(|&t| t > 0);
            let b_ts = b.last_played.filter(|&t| t > 0);
            match (a_ts, b_ts) {
                (Some(ta), Some(tb)) => tb.cmp(&ta),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        SortMode::Playtime => {
            let a_min = a.playtime_minutes.filter(|&m| m > 0);
            let b_min = b.playtime_minutes.filter(|&m| m > 0);
            match (a_min, b_min) {
                (Some(ma), Some(mb)) => mb.cmp(&ma),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => Ordering::Equal,
            }
        }
        SortMode::DiskSize => match (a.installed_size_bytes, b.installed_size_bytes) {
            (Some(sa), Some(sb)) => sb.cmp(&sa),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => Ordering::Equal,
        },
    };

    primary
        .then_with(|| cmp_title(a.name, b.name))
        .then_with(|| a.app_id.cmp(&b.app_id))
}

/// Sort a slice in place using `mode` and a key extractor.
pub(crate) fn sort_slice<T>(items: &mut [T], mode: SortMode, key_of: impl Fn(&T) -> SortKey<'_>) {
    items.sort_by(|a, b| cmp_sort_key(mode, &key_of(a), &key_of(b)));
}

/// Merge recently played games across account history and local manifests.
///
/// Filters out unplayed and hidden entries. The timestamp is the freshest from
/// either source. The display title comes from the account when available,
/// then the newest non-empty title in that source, with a stable title tie-break.
/// This keeps duplicate install and account rows independent of scan order.
pub(crate) fn select_recently_played(
    account: impl IntoIterator<Item = (AppId, String, u64)>,
    local: impl IntoIterator<Item = (AppId, String, u64)>,
    hidden: Option<&BTreeSet<AppId>>,
) -> Vec<(AppId, String, u64)> {
    #[derive(Default)]
    struct RecentEntry {
        last_played: u64,
        name: Option<RecentName>,
    }
    struct RecentName {
        account: bool,
        last_played: u64,
        text: String,
    }

    let candidates = account.into_iter().map(|row| (true, row))
        .chain(local.into_iter().map(|row| (false, row)));
    let mut by_id: BTreeMap<AppId, RecentEntry> = BTreeMap::new();
    for (account, (id, name, time)) in candidates {
        if id == 0 || time == 0 || hidden.is_some_and(|h| h.contains(&id)) {
            continue;
        }
        let entry = by_id.entry(id).or_default();
        entry.last_played = entry.last_played.max(time);
        if !name.trim().is_empty() && entry.name.as_ref().is_none_or(|current| {
            account.cmp(&current.account)
                .then_with(|| time.cmp(&current.last_played))
                .then_with(|| cmp_title(&current.text, &name))
                .is_gt()
        }) {
            entry.name = Some(RecentName { account, last_played: time, text: name });
        }
    }
    let mut list: Vec<_> = by_id.into_iter().map(|(id, entry)| {
        (id, entry.name.map_or_else(String::new, |name| name.text), entry.last_played)
    }).collect();
    // Each AppID appears once, so the tie-break is total and needs no stable
    // sort scratch allocation.
    list.sort_unstable_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Debug)]
    struct Row {
        id: AppId,
        name: &'static str,
        last_played: Option<u64>,
        playtime_minutes: Option<u64>,
        installed_size_bytes: Option<u64>,
    }

    fn key(r: &Row) -> SortKey<'_> {
        SortKey {
            app_id: r.id,
            name: r.name,
            last_played: r.last_played,
            playtime_minutes: r.playtime_minutes,
            installed_size_bytes: r.installed_size_bytes,
        }
    }

    #[test]
    fn alphabetical_handles_case_fullwidth_cjk_and_appid_tiebreaks() {
        let mut rows = vec![
            Row { id: 50, name: "黑神话：悟空", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 20, name: "beta", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 10, name: "Alpha", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 12, name: "alpha", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 11, name: "Ａｌｐｈａ", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 30, name: "黑神话：a", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 31, name: "黑神话：B", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 9, name: "Alpha", last_played: None, playtime_minutes: None, installed_size_bytes: None },
        ];
        sort_slice(&mut rows, SortMode::Alphabetical, key);
        let ids: Vec<AppId> = rows.iter().map(|r| r.id).collect();
        // "Alpha" (id 9, 10) < "alpha" (id 12) < "Ａｌｐｈａ" (id 11) < "beta" (id 20)
        // < "黑神话：a" (id 30) < "黑神话：B" (id 31) < "黑神话：悟空" (id 50).
        assert_eq!(ids, vec![9, 10, 12, 11, 20, 30, 31, 50]);
    }

    #[test]
    fn recently_played_strictly_descending_and_unplayed_always_last() {
        let mut rows = vec![
            Row { id: 1, name: "Aaa Unplayed None", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 2, name: "Aab Unplayed Zero", last_played: Some(0), playtime_minutes: None, installed_size_bytes: None },
            Row { id: 3, name: "Zzz Played Old", last_played: Some(1_700_000_001), playtime_minutes: None, installed_size_bytes: None },
            Row { id: 4, name: "Mmm Played Newest", last_played: Some(1_700_000_999), playtime_minutes: None, installed_size_bytes: None },
            Row { id: 5, name: "Bbb Played Tied", last_played: Some(1_700_000_500), playtime_minutes: None, installed_size_bytes: None },
            Row { id: 6, name: "Aaa Played Tied", last_played: Some(1_700_000_500), playtime_minutes: None, installed_size_bytes: None },
        ];
        sort_slice(&mut rows, SortMode::RecentlyPlayed, key);
        let ids: Vec<AppId> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![4, 6, 5, 3, 1, 2]);
    }

    #[test]
    fn playtime_sorts_descending_and_zero_playtime_last() {
        let mut rows = vec![
            Row { id: 1, name: "Alpha", last_played: None, playtime_minutes: Some(0), installed_size_bytes: None },
            Row { id: 2, name: "Beta", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 3, name: "Gamma", last_played: None, playtime_minutes: Some(45), installed_size_bytes: None },
            Row { id: 4, name: "Delta", last_played: None, playtime_minutes: Some(300), installed_size_bytes: None },
            Row { id: 5, name: "Alpha Tied", last_played: None, playtime_minutes: Some(45), installed_size_bytes: None },
        ];
        sort_slice(&mut rows, SortMode::Playtime, key);
        let ids: Vec<AppId> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![4, 5, 3, 1, 2]);
    }

    #[test]
    fn disk_size_sorts_installed_bytes_descending_and_unmounted_last() {
        let mut rows = vec![
            Row { id: 1, name: "Aaa Uninstalled", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 2, name: "Zzz Installed Zero Manifest", last_played: None, playtime_minutes: None, installed_size_bytes: Some(0) },
            Row { id: 3, name: "Small Game", last_played: None, playtime_minutes: None, installed_size_bytes: Some(500_000_000) },
            Row { id: 4, name: "Large Game", last_played: None, playtime_minutes: None, installed_size_bytes: Some(80_000_000_000) },
            Row { id: 5, name: "Aaa Large Tie", last_played: None, playtime_minutes: None, installed_size_bytes: Some(80_000_000_000) },
        ];
        sort_slice(&mut rows, SortMode::DiskSize, key);
        let ids: Vec<AppId> = rows.iter().map(|r| r.id).collect();
        // Installed 80GB tie -> "Aaa Large Tie" (5) before "Large Game" (4)
        // -> 500MB (3) -> Installed 0B (2) -> Uninstalled/unmounted (1).
        assert_eq!(ids, vec![5, 4, 3, 2, 1]);
    }

    #[test]
    fn select_recently_played_drops_unplayed_and_hidden_and_picks_freshest() {
        let mut hidden = BTreeSet::new();
        hidden.insert(99);
        let merged = select_recently_played(
            [
                (1, String::new(), 100),
                (2, "Unplayed".into(), 0),
                (99, "Hidden".into(), 999),
                (3, "Older".into(), 200),
            ],
            [
                (1, "Filled Local Name".into(), 350),
                (4, "Local Recent".into(), 200),
                (5, "Local Zero".into(), 0),
            ],
            Some(&hidden),
        );
        assert_eq!(
            merged,
            vec![
                (1, "Filled Local Name".into(), 350),
                (3, "Older".into(), 200),
                (4, "Local Recent".into(), 200),
            ]
        );
    }

    #[test]
    fn recently_played_keeps_stable_display_names_through_source_batch_reordering() {
        let account = [
            (10, "Account old".to_owned(), 100),
            (10, "Account Z".to_owned(), 200),
            (10, "Account A".to_owned(), 200),
            (20, "Shared".to_owned(), 500),
            (40, "Unknown".to_owned(), 0),
        ];
        let local = [
            (10, "Local newer".to_owned(), 350),
            (20, "Local same game".to_owned(), 500),
            (21, "Shared".to_owned(), 500),
            (30, "Local old".to_owned(), 120),
            (30, "Local newer".to_owned(), 200),
        ];
        let expected = vec![
            (20, "Shared".to_owned(), 500),
            (21, "Shared".to_owned(), 500),
            (10, "Account A".to_owned(), 350),
            (30, "Local newer".to_owned(), 200),
        ];
        assert_eq!(select_recently_played(account.clone(), local.clone(), None), expected);
        assert_eq!(select_recently_played(account.into_iter().rev(), local.into_iter().rev(), None), expected);
    }

    #[test]
    fn refresh_sort_keeps_distinct_app_ids_with_equal_multilingual_titles() {
        let mut rows = [
            Row { id: 30, name: "冒険 Ａ", last_played: Some(60), playtime_minutes: None, installed_size_bytes: None },
            Row { id: 20, name: "冒険 A", last_played: None, playtime_minutes: None, installed_size_bytes: None },
            Row { id: 10, name: "冒険 A", last_played: Some(0), playtime_minutes: None, installed_size_bytes: None },
            Row { id: 40, name: "冒険 B", last_played: Some(60), playtime_minutes: None, installed_size_bytes: None },
        ];
        let selected_id = 20;
        let mut alphabetical = rows.clone();
        sort_slice(&mut alphabetical, SortMode::Alphabetical, key);
        assert_eq!(alphabetical.map(|row| row.id), [10, 20, 30, 40]);

        // No source-order dependency even when unplayed is reported as 0 on
        // one app and absent on its identically named neighbor.
        sort_slice(&mut rows, SortMode::RecentlyPlayed, key);
        assert_eq!(rows.clone().map(|row| row.id), [30, 40, 10, 20]);
        let old_index = rows.iter().position(|row| row.id == selected_id).unwrap();
        rows.reverse();
        sort_slice(&mut rows, SortMode::RecentlyPlayed, key);
        assert_eq!(rows.clone().map(|row| row.id), [30, 40, 10, 20]);
        assert_eq!(rows[old_index].id, selected_id);

        // A refresh with new evidence moves the selected app, not its
        // same-title neighbor. The caller's AppId stays meaningful.
        rows[old_index].last_played = Some(100);
        rows.reverse();
        sort_slice(&mut rows, SortMode::RecentlyPlayed, key);
        assert_eq!(rows.clone().map(|row| row.id), [20, 30, 40, 10]);
        assert_eq!(rows.iter().position(|row| row.id == selected_id), Some(0));
        assert_ne!(rows[old_index].id, selected_id);
        let mut empty = [];
        sort_slice(&mut empty, SortMode::RecentlyPlayed, key);
        assert!(empty.is_empty());
    }

    #[test]
    fn recent_refresh_excludes_hidden_and_unknown_in_either_source_order_and_empty() {
        let account = [
            (20, "冒険 A".to_owned(), 40),
            (21, "冒険 A".to_owned(), 50),
            (20, "冒険 Ａ".to_owned(), 40),
            (99, "冒険 A".to_owned(), u64::MAX),
            (50, "未知".to_owned(), 0),
            (0, "Invalid identity".to_owned(), u64::MAX),
        ];
        let local = [
            (20, "Local title".to_owned(), 50),
            (21, "Duplicate install".to_owned(), 3),
            (99, "Hidden in both sources".to_owned(), 42),
            (51, "未知".to_owned(), 0),
        ];
        let hidden = BTreeSet::from([99]);
        let expected = vec![(20, "冒険 A".into(), 50), (21, "冒険 A".into(), 50)];
        for (account, local) in [
            (account.to_vec(), local.to_vec()),
            (account.iter().cloned().rev().collect(), local.iter().cloned().rev().collect()),
        ] {
            assert_eq!(select_recently_played(account, local, Some(&hidden)), expected);
        }

        let all_hidden = BTreeSet::from([20, 21, 99]);
        assert!(select_recently_played(account, local, Some(&all_hidden)).is_empty());
        assert!(select_recently_played([], [], Some(&hidden)).is_empty());
        // The same AppIds can be rediscovered after an empty refresh.
        assert_eq!(
            select_recently_played([(21, "冒険 A".into(), 50)], [(20, "冒険 A".into(), 50)], Some(&hidden)),
            expected,
        );
    }
}
