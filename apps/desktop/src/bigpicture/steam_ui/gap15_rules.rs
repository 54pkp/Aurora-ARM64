//! Static shelf rules derived from the two reference grids. Never persist AppIds, counts or pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Section {
    Flat,
    Recent,
    Month(u8),
    Year(i32),
    Never,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Gallery {
    pub u: f32,
    pub album: bool,
    pub edge: f32,
    pub gap: f32,
    pub width: f32,
    pub height: f32,
    pub row_gap: f32,
    pub installed_recent_css: Option<f32>,
}

impl Gallery {
    pub fn fit(width: f32, u: f32, album: bool) -> Option<Self> {
        if !width.is_finite()
            || !u.is_finite()
            || u <= 0.0
            || !(1840.0..=2000.0).contains(&(width / u))
        {
            return None;
        }
        let edge = 69.0 * u;
        let gap = 50.5 * u;
        let card = (width - edge * 2.0 - gap * 5.0) / 6.0;
        Some(Self {
            u,
            album,
            edge,
            gap,
            width: card,
            height: card * if album { 1.0 } else { 1.5 },
            row_gap: if album { 79.0 * u } else { 80.0 * u },
            installed_recent_css: None,
        })
    }
    /// Measured square soundtrack shelf is a separate material path. The
    /// old portrait-only flag must not select portrait paint for album art.
    fn measured_album_css(self)->Option<f32>{
        if !self.album{return None;}
        let css=self.width/(257.989*(2.0/3.0));
        let edge=(1353.5*0.028+8.0)*css;
        let gap=(1353.5*css-2.0*edge-6.0*self.width)/5.0;
        (css.is_finite() && css>0.0 && (self.height-self.width).abs()<0.01
            && (self.edge-edge).abs()<0.02 && (self.gap-gap).abs()<0.02
            && (self.row_gap-42.0*css).abs()<0.02).then_some(css)
    }
    fn leading_space(self) -> f32 {
        // dsh44 and tb1d1 nodes: flow tab bottom 98, ordinary card top 148.5.
        self.installed_recent_css.or_else(||self.measured_album_css()).map_or(95.0 * self.u, |css| 50.5 * css)
    }
    pub fn heading_lead(self) -> f32 {
        // Section label center 121.25, card top 148.5.
        self.installed_recent_css.or_else(||self.measured_album_css()).map_or(51.0 * self.u, |css| 27.25 * css)
    }
    pub fn top(self, strip_bottom: f32) -> f32 {
        strip_bottom + self.leading_space()
    }
    /// Only while a real shelf card takes focus. Use its artwork (not its optional date strip).
    /// Inputs are screen coordinates at the current animated page position; compare against
    /// the already queued target to avoid accumulating extra offsets during key repeat.
    pub fn reveal(
        self,
        target: f32,
        pos: f32,
        cover_top: f32,
        clip_top: f32,
        clip_bottom: f32,
    ) -> Option<f32> {
        if ![target, pos, cover_top, clip_top, clip_bottom]
            .into_iter()
            .all(f32::is_finite)
            || clip_bottom <= clip_top
        {
            return None;
        }
        let clip_height = clip_bottom - clip_top;
        if clip_height < self.height {
            // Both edges cannot fit. Keep the queued offset if the artwork
            // already spans the viewport; otherwise reveal its nearest edge.
            // Repeated requests for this card must not alternate between ends.
            let page_top = cover_top + pos;
            let leading = page_top - clip_top;
            let trailing = page_top + self.height - clip_bottom;
            return Some(target.max(leading).min(trailing).max(0.0));
        }
        let room = clip_height - self.height;
        let head = self.leading_space().min(room * 0.5);
        let foot = (72.0 * self.u).min(room * 0.5);
        let top_at_target = cover_top + pos - target;
        let next = if top_at_target < clip_top + head {
            cover_top + pos - (clip_top + head)
        } else if top_at_target + self.height > clip_bottom - foot {
            cover_top + pos + self.height - (clip_bottom - foot)
        } else {
            target
        };
        Some(next.max(0.0))
    }

    pub fn pitch(self) -> f32 {
        self.height + self.row_gap
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Cell {
    pub row: usize,
    pub col: usize,
    pub y: f32,
}

#[derive(Default)]
pub(crate) struct Shelves {
    pub cells: Vec<Cell>,
    pub headings: Vec<(Section, f32)>,
    rows: Vec<usize>,
}

impl Shelves {
    /// Match the sorted list without substituting captures. A new section opens a fresh row
    /// even when the preceding row is ragged; relative offsets track the one host scroller.
    pub fn pack(grid: Gallery, keys: impl IntoIterator<Item = Section>) -> Self {
        let mut result = Self::default();
        let mut last = None;
        let mut col = 0;
        let mut y = 0.0;
        for key in keys {
            let start = last != Some(key);
            if start || col == 6 {
                if !result.rows.is_empty() {
                    y += grid.pitch() + if start { 90.0 * grid.u } else { 0.0 };
                }
                col = 0;
                result.rows.push(result.cells.len());
            }
            if start && key != Section::Flat {
                result.headings.push((key, y - grid.heading_lead()));
            }
            result.cells.push(Cell {
                row: result.rows.len() - 1,
                col,
                y,
            });
            col += 1;
            last = Some(key);
        }
        result
    }

    pub fn page(&self, from: Option<usize>, down: bool, rows: usize) -> Option<usize> {
        if self.cells.is_empty() {
            return None;
        }
        let Some(cell) = from.and_then(|i| self.cells.get(i)) else {
            return down.then_some(0);
        };
        let step = rows.max(1);
        let row = if down {
            cell.row.saturating_add(step).min(self.rows.len() - 1)
        } else {
            cell.row.saturating_sub(step)
        };
        let first = self.rows[row];
        let end = self.rows.get(row + 1).copied().unwrap_or(self.cells.len());
        Some((first + cell.col).min(end - 1))
    }
}

pub(crate) fn dated_bucket(
    date: Option<(i32, u8)>,
    today: Option<(i32, u8)>,
    undated: Section,
) -> Section {
    match (date, today) {
        (Some((year, month)), Some((cy, cm)))
            if (1..=12).contains(&month) && (year, month) <= (cy, cm) =>
        {
            if year != cy {
                Section::Year(year)
            } else if month != cm {
                Section::Month(month)
            } else {
                Section::Recent
            }
        }
        _ => undated,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn w196_gap15_portrait_square_and_density_fallback() {
        let i = Gallery::fit(1920., 1., false).unwrap();
        let a = Gallery::fit(1920., 1., true).unwrap();
        assert!((i.width - 255.).abs() < 1.);
        assert!((i.height - 382.).abs() < 1. && (i.pitch() - 462.).abs() < 1.);
        assert_eq!(i.width, a.height);
        assert!((a.pitch() - 334.).abs() < 1.);
        assert_eq!(i.top(186.), 281.);
        let half = Gallery::fit(960., 0.5, true).unwrap();
        assert_eq!(a.pitch(), half.pitch() * 2.);
        for (w, u) in [(1600., 1.), (1920., 0.), (f32::NAN, 1.)] {
            assert!(Gallery::fit(w, u, false).is_none());
        }
    }
    #[test]
    fn w52x_installed_recent_anchors_heading_and_strip_in_page_space() {
        for width in [1920., 2560.] {
            let u = width / 1920.;
            let css = width / 1353.5;
            let legacy = Gallery::fit(width, u, false).unwrap();
            let grid = Gallery {
                installed_recent_css: Some(css),
                ..legacy
            };
            let clip_top = 186.0 * u;
            let clip_bottom = 1002.0 * u;
            let first = grid.top(clip_top);
            let packed = Shelves::pack(grid, [Section::Recent; 7]);
            let near = |actual: f32, expected: f32| {
                assert!((actual - expected).abs() < 0.001, "{actual} vs {expected}");
            };
            near(first - clip_top, 50.5 * css);
            near(first + packed.headings[0].1 - clip_top, 23.25 * css);
            near(packed.cells[6].y, legacy.pitch());
            assert_eq!(packed.page(Some(0), true, 1), Some(6));
            // The flow strip scrolls with its row; focus reveals relative to the pinned strip.
            near(grid.top(clip_top - 120.0) + 120.0, first);
            near(grid.reveal(120.0, 120.0, first - 120.0, clip_top, clip_bottom).unwrap(), 0.0);
            assert_eq!(grid.reveal(0.0, 0.0, first, clip_top, clip_bottom), Some(0.0));
        }
    }

    #[test]
    fn w196_gap15_live_month_break_and_partial_rows() {
        let g = Gallery::fit(1920., 1., false).unwrap();
        let keys = [Section::Recent; 3]
            .into_iter()
            .chain([Section::Month(11); 8]);
        let map = Shelves::pack(g, keys);
        assert_eq!(map.cells.len(), 11);
        assert_eq!((map.cells[3].row, map.cells[3].col), (1, 0));
        assert_eq!((map.cells[10].row, map.cells[10].col), (2, 1));
        assert_eq!(
            map.headings,
            [
                (Section::Recent, -51.),
                (Section::Month(11), g.pitch() + 39.)
            ]
        );
        assert_eq!(map.page(Some(8), true, 1), Some(10));
        assert_eq!(map.page(Some(8), false, 1), Some(2));
    }
    #[test]
    fn w196_gap15_eight_navigation_steps_and_last_row_clamp() {
        for (album, n) in [(false, 62), (true, 85)] {
            let g = Gallery::fit(1920., 1., album).unwrap();
            let m = Shelves::pack(g, std::iter::repeat_n(Section::Flat, n));
            let mut current = 2;
            for row in 1..=8 {
                current = m.page(Some(current), true, 1).unwrap();
                assert_eq!(current, 2 + row * 6);
                assert!((m.cells[current].y - g.pitch() * row as f32).abs() < 0.01);
            }
            assert_eq!(m.page(Some(n - 1), true, 3), Some(n - 1));
            assert_eq!(m.page(None, false, 1), None);
            assert_eq!(m.page(None, true, 1), Some(0));
        }
    }
    #[test]
    fn w196_gap15_cover_reveal_tracks_focus_and_does_not_accumulate_on_repeat() {
        let portrait = Gallery::fit(1920., 1., false).unwrap();
        let album = Gallery::fit(1920., 1., true).unwrap();
        for (g, first_moving_row, expected_y) in [(portrait, 1, 548.), (album, 2, 675.)] {
            let mut target = 0.0;
            for row in 0..9 {
                let top = g.top(186.) + row as f32 * g.pitch();
                let next = g.reveal(target, 0., top, 186., 1002.).unwrap();
                if row < first_moving_row {
                    assert_eq!(next, 0.);
                } else {
                    assert!((top - next - expected_y).abs() < 1.1);
                }
                assert_eq!(
                    g.reveal(next, next / 2., top - next / 2., 186., 1002.),
                    Some(next)
                );
                target = next;
            }
            assert_eq!(
                g.reveal(target, target, g.top(186.) - target, 186., 1002.),
                Some(0.)
            );
        }
        assert_eq!(album.reveal(0., 0., 281., 900., 800.), None);
    }
    #[test]
    fn w196_gap15_recent_month_year_and_missing_history_are_distinct() {
        let now = Some((2026, 12));
        assert_eq!(dated_bucket(now, now, Section::Unknown), Section::Recent);
        assert_eq!(
            dated_bucket(Some((2026, 11)), now, Section::Unknown),
            Section::Month(11)
        );
        assert_eq!(
            dated_bucket(Some((2025, 12)), now, Section::Unknown),
            Section::Year(2025)
        );
        assert_eq!(dated_bucket(None, now, Section::Never), Section::Never);
        assert_eq!(dated_bucket(None, now, Section::Unknown), Section::Unknown);
        assert_eq!(
            dated_bucket(Some((2027, 1)), now, Section::Unknown),
            Section::Unknown
        );
    }

    #[test]
    fn m46u_short_viewport_reveal_is_stable_on_the_same_card() {
        for (width, unit) in [(1920., 1.), (960., 0.5)] {
            for album in [false, true] {
                let grid = Gallery::fit(width, unit, album).unwrap();
                let t = 186.0 * unit;
                let b = t + grid.height * 0.6;
                for count in [1, 8] {
                    let packed = Shelves::pack(grid, [Section::Flat; 8].into_iter().take(count));
                    let index = packed.page(Some((count - 1).min(5)), true, 1).unwrap();
                    assert_eq!(index, count - 1);
                    assert_eq!(packed.page(Some(index), true, 1), Some(index));
                    let page_top = grid.top(t) + packed.cells[index].y;
                    let leading = page_top - t;
                    let trailing = page_top + grid.height - b;
                    let midway = (leading + trailing) / 2.0;
                    for (target, expected) in [(0., leading), (midway, midway), (trailing + grid.height, trailing)] {
                        let next = grid.reveal(target, 0.0, page_top, t, b).unwrap();
                        assert!((next - expected).abs() < 0.001);
                        for pos in [0.0, next * 0.5, next] {
                            let repeated = grid.reveal(next, pos, page_top - pos, t, b).unwrap();
                            assert!((repeated - next).abs() < 0.001);
                            assert!(page_top - repeated <= t + 0.001);
                            assert!(page_top - repeated + grid.height >= b - 0.001);
                        }
                    }
                }
            }
        }
    }
}
