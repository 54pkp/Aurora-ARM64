//! The wishlist's order ("Your rank"), ported from upstream work by
//! `madonchik123` (PR #108 `95c9dcc`).
//!
//! Each game has a priority (1 is the top; 0 means not ranked yet, so it goes
//! after the ranked ones, oldest first). Moving a game renumbers the list and
//! sends Steam only the priorities that changed.

use model::AppId;
use serde_json::json;

/// Where Steam's wishlist page saves changes (its "Reorder" action).
const ACTION_URL: &str = "https://store.steampowered.com/wishlist/action";

/// One wishlisted game as Steam keeps it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ranked {
    pub app_id: AppId,
    /// 1 is the top; 0 is not ranked yet.
    pub priority: u32,
    /// When it was added (unix seconds).
    pub added: u64,
}

/// Filter applied to the user's wishlist view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WishlistFilter {
    #[default]
    All,
    OnSale,
}

impl WishlistFilter {
    pub const ALL: [Self; 2] = [Self::All, Self::OnSale];

    pub fn next(self) -> Self {
        match self {
            Self::All => Self::OnSale,
            Self::OnSale => Self::All,
        }
    }
}

/// Sort order applied to the user's wishlist view.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WishlistSort {
    #[default]
    Rank,
    Discount,
    Name,
    Added,
}

impl WishlistSort {
    pub const ALL: [Self; 4] = [Self::Rank, Self::Discount, Self::Name, Self::Added];

    pub fn next(self) -> Self {
        match self {
            Self::Rank => Self::Discount,
            Self::Discount => Self::Name,
            Self::Name => Self::Added,
            Self::Added => Self::Rank,
        }
    }
}

/// Lightweight wishlist view-model row for pure filtering and sorting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WishlistEntry {
    pub app_id: AppId,
    /// 1 is the top rank; 0 means not ranked yet (sorts after ranked items).
    pub priority: u32,
    /// Discount percentage in `0..=100` (`> 0` is treated as on sale).
    pub discount_percent: u8,
    /// Display title used for alphabetical sorting.
    pub name: String,
    /// Unix timestamp (seconds) when the item was added.
    pub added: u64,
}

/// Purely filter and sort wishlist entries with deterministic tie-breaking.
pub fn filter_and_sort(
    entries: &[WishlistEntry],
    filter: WishlistFilter,
    sort_mode: WishlistSort,
) -> Vec<WishlistEntry> {
    let mut out: Vec<WishlistEntry> = entries
        .iter()
        .filter(|entry| match filter {
            WishlistFilter::All => true,
            WishlistFilter::OnSale => entry.discount_percent > 0,
        })
        .cloned()
        .collect();

    let rank_key = |e: &WishlistEntry| (e.priority == 0, e.priority, e.added, e.app_id);
    match sort_mode {
        WishlistSort::Rank => out.sort_by_key(rank_key),
        WishlistSort::Discount => out.sort_by(|a, b| {
            b.discount_percent
                .cmp(&a.discount_percent)
                .then_with(|| rank_key(a).cmp(&rank_key(b)))
        }),
        WishlistSort::Name => out.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.app_id.cmp(&b.app_id))
        }),
        WishlistSort::Added => out.sort_by(|a, b| {
            b.added
                .cmp(&a.added)
                .then_with(|| (a.priority == 0, a.priority, a.app_id).cmp(&(b.priority == 0, b.priority, b.app_id)))
        }),
    }
    out
}

/// Steam's order: by priority (unranked last), then oldest first, then by app.
pub fn sort(items: &mut [Ranked]) {
    items.sort_by_key(|i| (i.priority == 0, i.priority, i.added, i.app_id));
}

/// For repeated app IDs in a merged list, retain the last entry in input order.
fn dedup_last<T: Copy>(items: &[T], app_id: impl Fn(&T) -> AppId) -> Vec<T> {
    let mut seen = std::collections::HashSet::with_capacity(items.len());
    let mut out = Vec::with_capacity(items.len());
    for &item in items.iter().rev() {
        if seen.insert(app_id(&item)) {
            out.push(item);
        }
    }
    out.reverse();
    out
}

/// Move `app_id` to `to` (0-based, in rank order) and number the list 1, 2,
/// 3…; returns the games whose priority changed, with their new one (the
/// only ones Steam needs to hear about). Empty when nothing moves.
pub fn move_updates(ranked: &[Ranked], app_id: AppId, to: usize) -> Vec<(AppId, u32)> {
    let mut order = dedup_last(ranked, |i| i.app_id);
    sort(&mut order);
    let Some(from) = order.iter().position(|i| i.app_id == app_id) else { return Vec::new() };
    let to = to.min(order.len() - 1);
    if from == to {
        return Vec::new();
    }
    let item = order.remove(from);
    order.insert(to, item);
    order.iter().enumerate().filter(|(i, r)| r.priority != *i as u32 + 1).map(|(i, r)| (r.app_id, i as u32 + 1)).collect()
}

/// The request body Steam's page sends: `{"m":"Reorder","mp":[[{appid, priority}, …]]}`.
pub fn reorder_body(updates: &[(AppId, u32)]) -> serde_json::Value {
    let latest = dedup_last(updates, |u| u.0);
    let list: Vec<serde_json::Value> = latest.iter().map(|(app, priority)| json!({ "appid": app, "priority": priority })).collect();
    json!({ "m": "Reorder", "mp": [list] })
}

/// Save new priorities on Steam, as the wishlist page does.
pub async fn reorder(web: &crate::market::Web, updates: &[(AppId, u32)]) -> Result<(), String> {
    if updates.is_empty() {
        return Ok(());
    }
    let r = web
        .http
        .post(ACTION_URL)
        .header("x-valve-request-type", "mutationAction")
        .json(&reorder_body(updates))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !r.status().is_success() {
        return Err(format!("Steam answered {}", r.status()));
    }
    let v: serde_json::Value = r.json().await.map_err(|e| e.to_string())?;
    match v.pointer("/data/result").and_then(|r| r.as_i64()) {
        Some(1) => Ok(()),
        other => Err(format!("Steam didn't save the order ({})", other.map(|r| r.to_string()).unwrap_or_else(|| "no answer".into()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(app_id: AppId, priority: u32, added: u64) -> Ranked {
        Ranked { app_id, priority, added }
    }

    #[test]
    fn sorts_like_steam() {
        let mut v = vec![r(30, 0, 5), r(10, 2, 9), r(20, 1, 9), r(40, 0, 1)];
        sort(&mut v);
        assert_eq!(v.iter().map(|i| i.app_id).collect::<Vec<_>>(), [20, 10, 40, 30]);
    }

    #[test]
    fn moving_sends_only_what_changed() {
        let list = [r(1, 1, 0), r(2, 2, 0), r(3, 3, 0), r(4, 4, 0)];
        // The last one to the top: everything shifts down by one.
        assert_eq!(move_updates(&list, 4, 0), [(4, 1), (1, 2), (2, 3), (3, 4)]);
        // Swapping the middle two touches just them.
        assert_eq!(move_updates(&list, 2, 2), [(3, 2), (2, 3)]);
        // Staying put, an unknown game: nothing to send.
        assert!(move_updates(&list, 2, 1).is_empty());
        assert!(move_updates(&list, 99, 0).is_empty());
        // Past the end goes last.
        assert_eq!(move_updates(&list, 1, 50), [(2, 1), (3, 2), (4, 3), (1, 4)]);
    }

    #[test]
    fn unranked_games_get_numbers() {
        // Two not ranked yet: moving one up numbers the rest too.
        let list = [r(1, 1, 0), r(2, 0, 10), r(3, 0, 20)];
        assert_eq!(move_updates(&list, 3, 1), [(3, 2), (2, 3)]);
    }

    #[test]
    fn body_matches_the_wishlist_page() {
        let body = reorder_body(&[(1245620, 1), (367520, 2)]);
        assert_eq!(body.to_string(), r#"{"m":"Reorder","mp":[[{"appid":1245620,"priority":1},{"appid":367520,"priority":2}]]}"#);
    }

    #[test]
    fn stale_duplicates_and_max_priority_do_not_corrupt_order() {
        // Ranked u32::MAX still orders ahead of unranked (priority 0).
        let mut max_vs_unranked = vec![r(1, 0, 1), r(2, u32::MAX, 9)];
        sort(&mut max_vs_unranked);
        assert_eq!(max_vs_unranked.iter().map(|i| i.app_id).collect::<Vec<_>>(), [2, 1]);

        // Stale entry (10 @ rank 1) superseded by newer entry (10 @ unranked) keeps latest only.
        let merged = [r(10, 1, 5), r(20, 3, 6), r(10, 0, 5)];
        assert_eq!(move_updates(&merged, 10, 0), [(10, 1), (20, 2)]);
        assert_eq!(move_updates(&merged, 20, 1), [(10, 1), (20, 2)]);
        assert!(move_updates(&merged, 10, 1).is_empty());

        // Duplicate updates in one reorder payload collapse to the latest priority per app.
        let body = reorder_body(&[(10, 1), (20, 2), (10, 3)]);
        assert_eq!(body.to_string(), r#"{"m":"Reorder","mp":[[{"appid":20,"priority":2},{"appid":10,"priority":3}]]}"#);
    }

    #[test]
    fn filter_and_sort_handles_discount_rank_name_and_added_orders() {
        let entries = vec![
            WishlistEntry { app_id: 100, priority: 2, discount_percent: 25, name: "zeta".into(), added: 1000 },
            WishlistEntry { app_id: 200, priority: 1, discount_percent: 0, name: "Alpha".into(), added: 500 },
            WishlistEntry { app_id: 300, priority: 0, discount_percent: 75, name: "beta".into(), added: 2000 },
            WishlistEntry { app_id: 400, priority: 0, discount_percent: 25, name: "Gamma".into(), added: 1500 },
        ];

        // Rank order: priority 1, priority 2, then unranked oldest first.
        let by_rank = filter_and_sort(&entries, WishlistFilter::All, WishlistSort::Rank);
        assert_eq!(by_rank.iter().map(|e| e.app_id).collect::<Vec<_>>(), [200, 100, 400, 300]);

        // OnSale filter excludes 0% discount (app_id 200) and sorts by highest discount first,
        // breaking 25% ties by rank (100 @ priority 2 ahead of 400 @ unranked).
        let on_sale_discount = filter_and_sort(&entries, WishlistFilter::OnSale, WishlistSort::Discount);
        assert_eq!(on_sale_discount.iter().map(|e| e.app_id).collect::<Vec<_>>(), [300, 100, 400]);

        // Case-insensitive Name sort across all entries.
        let by_name = filter_and_sort(&entries, WishlistFilter::All, WishlistSort::Name);
        assert_eq!(by_name.iter().map(|e| e.app_id).collect::<Vec<_>>(), [200, 300, 400, 100]);

        // Added sort: newest first.
        let by_added = filter_and_sort(&entries, WishlistFilter::All, WishlistSort::Added);
        assert_eq!(by_added.iter().map(|e| e.app_id).collect::<Vec<_>>(), [300, 400, 100, 200]);

        // Cycling helpers wrap cleanly.
        assert_eq!(WishlistFilter::All.next(), WishlistFilter::OnSale);
        assert_eq!(WishlistFilter::OnSale.next(), WishlistFilter::All);
        assert_eq!(WishlistSort::Rank.next(), WishlistSort::Discount);
        assert_eq!(WishlistSort::Added.next(), WishlistSort::Rank);
    }
}
