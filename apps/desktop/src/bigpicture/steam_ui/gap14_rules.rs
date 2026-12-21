//! Read-only layout and identity rules shared by the live gap14 renderer and standalone checks.

pub(super) fn pinned_top(flow: f32, viewport: f32) -> f32 {
    flow.max(viewport)
}

/// Card coordinates belong to page flow, not to the sticky viewport header.
pub(in crate::bigpicture::steam_ui) fn collection_body_top(flow_top: f32, bar_height: f32, unit: f32) -> f32 {
    flow_top + bar_height + 31.0 * unit
}

pub(super) fn collection_cell(index: usize, unit: f32) -> (f32, f32, f32) {
    let pitch = 393.0 * unit;
    // Rounded x offsets in the source plane are 0, 393, 786, 1180.
    let column = index % 4;
    let x = column as f32 * pitch + if column == 3 { unit } else { 0.0 };
    (x, (index / 4) as f32 * pitch, 351.0 * unit)
}

/// Adjacent real news posts on the same date share one context band. Other
/// kinds of activity have their own labels, even if the text happens to match.
pub(in crate::bigpicture::steam_ui) fn activity_context<'a>(
    current: &'a str, is_news: bool, previous_news: &mut Option<&'a str>,
) -> &'a str {
    let repeat = is_news && *previous_news == Some(current);
    *previous_news = is_news.then_some(current);
    if repeat { "" } else { current }
}

pub(super) fn entry_vertical(has_context: bool, unit: f32) -> (f32, f32, f32) {
    (
        if has_context { 48.0 * unit } else { 0.0 },
        84.0 * unit,
        40.0 * unit,
    )
}

pub(in crate::bigpicture) fn demo_parent(kind: &str, app: u32, parent: Option<u32>) -> Option<u32> {
    parent.filter(|p| kind.eq_ignore_ascii_case("demo") && app != 0 && *p != 0 && *p != app)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w198_collections_scroll_rows_while_strip_and_extent_stay_fixed() {
        for u in [0.5, 1.0, 1.25] {
            let view = 76.0 * u;
            let bar = 110.0 * u;
            let baseline = collection_body_top(view, bar, u);
            for step in [0.0, 1.0, 2.0, 10.0] {
                let delta = step * 393.0 * u;
                let top = view - delta;
                let body = collection_body_top(top, bar, u);
                assert_eq!(body, baseline - delta);
                assert_eq!(pinned_top(top, view), view);
                assert_eq!(body + collection_cell(80, u).1 - top,
                           baseline + collection_cell(80, u).1 - view);
            }
        }
    }
    #[test]
    fn w195_scroll_ten_steps_pins_only_after_reaching_chrome() {
        assert_eq!(pinned_top(96.0, 76.0), 96.0);
        for step in 0..=10 {
            assert_eq!(pinned_top(76.0 - 191.0 * step as f32, 76.0), 76.0);
        }
        assert_eq!(pinned_top(38.0 - 220.0, 38.0), 38.0);
    }
    #[test]
    fn w195_collections_use_live_four_column_squares_and_no_overlap() {
        assert_eq!(collection_cell(3, 1.0), (1180.0, 0.0, 351.0));
        assert_eq!(collection_cell(4, 1.0), (0.0, 393.0, 351.0));
        for i in 0..84 {
            let (x, y, w) = collection_cell(i, 0.5);
            if i % 4 != 3 {
                assert!(x + w < collection_cell(i + 1, 0.5).0);
            }
            assert!(y + w < collection_cell(i + 4, 0.5).1);
        }
    }
    #[test]
    fn w201_activity_groups_adjacent_news_dates_but_not_other_contexts() {
        let mut previous = None;
        let rows = [("Nov 25", true), ("Nov 25", true), ("Nov 25", false),
                    ("Nov 25", true), ("Oct 4", true), ("", true)];
        let actual = rows.map(|(text, news)| activity_context(text, news, &mut previous));
        assert_eq!(actual, ["Nov 25", "", "Nov 25", "Nov 25", "Oct 4", ""]);
    }

    #[test]
    fn w195_activity_context_is_optional_and_scroll_keeps_eight_rows_separate() {
        let mut bottom = 0.0;
        for i in 0..8 {
            let (label, h, gap) = entry_vertical(i % 2 == 0, 1.0);
            assert_eq!(label, if i % 2 == 0 { 48.0 } else { 0.0 });
            let next = bottom + label + h + gap;
            assert!(next > bottom + h);
            bottom = next;
        }
        assert_eq!(bottom, 1184.0);
    }
    #[test]
    fn w195_demo_parent_rejects_dlc_ordinary_zero_self_and_missing() {
        assert_eq!(demo_parent("DeMo", 42, Some(18)), Some(18));
        for (k, a, p) in [
            ("game", 42, Some(18)),
            ("dlc", 42, Some(18)),
            ("demo", 0, Some(18)),
            ("demo", 42, Some(0)),
            ("demo", 42, Some(42)),
            ("demo", 42, None),
        ] {
            assert_eq!(demo_parent(k, a, p), None);
        }
    }
}
