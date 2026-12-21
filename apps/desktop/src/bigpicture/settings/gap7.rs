//! Gap7 measurements, in 1920 x 1080 reference units. No textures, capture data or account state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CardGrid {
    pub columns: usize,
    pub gap: f32,
    pub width: f32,
    pub art_h: f32,
    pub row_pitch: f32,
}

impl CardGrid {
    pub(crate) fn hidden(inside: f32, unit: f32) -> Self {
        let gap = 52.0 * unit;
        let width = (inside - 5.0 * gap).max(6.0 * unit) / 6.0;
        let art_h = width * 1.5;
        Self {
            columns: 6,
            gap,
            width,
            art_h,
            row_pitch: art_h + 98.0 * unit,
        }
    }
    pub(crate) fn at(self, index: usize) -> (f32, f32) {
        (
            (index % self.columns) as f32 * (self.width + self.gap),
            (index / self.columns) as f32 * self.row_pitch,
        )
    }
}
/// Measured right-hand action: inset 23, width 304 and height 76. Clamp before use.
pub(crate) fn action(width: f32, height: f32, unit: f32) -> (f32, f32, f32) {
    let inset = 23.0 * unit;
    let w = (304.0 * unit).min((width - 2.0 * inset).max(unit) * 0.45);
    (inset, w, (76.0 * unit).min(height - 8.0 * unit).max(unit))
}
pub(crate) fn modal_width(available: f32, unit: f32) -> f32 {
    (1070.0 * unit).min(available)
}
/// Keep native post identities and order: a filtered card must open the same article.
pub(crate) fn visible_news<T>(
    posts: impl IntoIterator<Item = T>,
    updates_only: bool,
    is_update: impl Fn(&T) -> bool,
) -> impl Iterator<Item = T> {
    posts
        .into_iter()
        .filter(move |entry| !updates_only || is_update(entry))
}
/// Vertical clipping of the scrolled first row, never baked into a cover.
pub(crate) fn top_shade(card_top: f32, card_bottom: f32, clip_top: f32, unit: f32) -> Option<f32> {
    (card_top < clip_top && clip_top < card_bottom)
        .then(|| (30.0 * unit).min(card_bottom - clip_top))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w195_gap7_settings_cta_uses_real_right_edge() {
        let (pad, w, h) = action(1357.0, 122.0, 1.0);
        assert_eq!((510.0 + 1357.0 - pad - w, pad, h), (1540.0, 23.0, 76.0));
        assert_eq!(
            action(1357.0 / 2.0, 61.0, 0.5),
            (pad / 2.0, w / 2.0, h / 2.0)
        );
    }
    #[test]
    fn w195_gap7_hidden_uses_live_count_six_columns_and_scroll_extent() {
        let grid = CardGrid::hidden(1788.0, 1.0);
        assert!(grid.at(5).0 + grid.width <= 1788.01);
        assert_eq!(grid.at(6), (0.0, grid.row_pitch));
        assert_eq!(grid.art_h, 1.5 * grid.width);
    }
    #[test]
    fn w195_gap7_filter_keeps_original_post_indexes_and_order() {
        let posts = [(7, 41, false), (7, 8, true), (9, 2, true), (7, 5, false)];
        let all: Vec<_> = visible_news(posts, false, |r| r.2).collect();
        assert_eq!(all, posts);
        let updates: Vec<_> = visible_news(posts, true, |r| r.2).collect();
        assert_eq!(updates, [posts[1], posts[2]]);
    }

    #[test]
    fn w195_gap7_modal_width_and_scrolled_collection_shade_are_bounded() {
        assert_eq!(modal_width(1800.0, 1.0), 1070.0);
        assert_eq!(modal_width(600.0, 1.0), 600.0);
        assert_eq!(top_shade(200.0, 400.0, 200.0, 1.0), None);
        assert_eq!(top_shade(100.0, 400.0, 200.0, 1.0), Some(30.0));
        assert_eq!(top_shade(100.0, 210.0, 200.0, 1.0), Some(10.0));
    }
}
