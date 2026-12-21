//! Responsive shelves for the account-backed Installed and Soundtracks tabs.
use egui::{Id, Rect, Ui};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::Semaphore};

#[path = "gap15_rules.rs"]
mod rules;
pub(super) use rules::{Gallery, Section, dated_bucket};

/// Keep the old six-column packer for six-up views; smaller or larger layouts
/// use the same stable source indices and section breaks with their actual columns.
pub(super) enum ShelfRows {
    Six(rules::Shelves),
    Reflow { cells: Vec<rules::Cell>, headings: Vec<(Section, f32)>, rows: Vec<usize> },
}

impl ShelfRows {
    pub(super) fn pack(grid: Gallery, columns: usize, keys: impl IntoIterator<Item = Section>) -> Self {
        if columns == 6 { return Self::Six(rules::Shelves::pack(grid, keys)); }
        let cols = columns.max(1);
        let (mut cells, mut headings, mut rows) = (Vec::new(), Vec::new(), Vec::new());
        let (mut previous, mut column, mut y) = (None, 0, 0.0);
        for key in keys {
            let changed = previous != Some(key);
            if changed || column == cols {
                if !rows.is_empty() { y += grid.pitch() + if changed { 90.0 * grid.u } else { 0.0 }; }
                rows.push(cells.len());
                column = 0;
            }
            if changed && key != Section::Flat { headings.push((key, y - 51.0 * grid.u)); }
            cells.push(rules::Cell { row: rows.len() - 1, col: column, y });
            column += 1;
            previous = Some(key);
        }
        Self::Reflow { cells, headings, rows }
    }
    pub(super) fn cells(&self) -> &[rules::Cell] {
        match self { Self::Six(s) => &s.cells, Self::Reflow { cells, .. } => cells }
    }
    pub(super) fn headings(&self) -> &[(Section, f32)] {
        match self { Self::Six(s) => &s.headings, Self::Reflow { headings, .. } => headings }
    }
    pub(super) fn page(&self, from: Option<usize>, down: bool, count: usize) -> Option<usize> {
        match self {
            Self::Six(s) => s.page(from, down, count),
            Self::Reflow { cells, rows, .. } => {
                if rows.is_empty() { return None; }
                let Some(cell) = from.and_then(|i| cells.get(i)) else { return down.then_some(0); };
                let step = count.max(1);
                let row = if down { cell.row.saturating_add(step).min(rows.len()-1) }
                          else { cell.row.saturating_sub(step) };
                let end = rows.get(row+1).copied().unwrap_or(cells.len());
                Some((rows[row] + cell.col).min(end-1))
            }
        }
    }
}

pub(super) fn shelf_grid(metrics: &super::LibraryGridMetrics, unit: f32, album: bool) -> Gallery {
    Gallery { u: unit, album, edge: metrics.gutter, gap: metrics.gap, width: metrics.card_w,
        height: if album { metrics.card_w } else { metrics.card_h }, row_gap: metrics.row_gap }
}


#[derive(Clone, Copy)]
pub(super) struct Reference<'a> {
    pub grid: Gallery,
    pub steam_root: &'a Path,
    pub runtime: &'a Handle,
}

pub(super) fn candidate(model: &super::LibraryModel) -> bool {
    use super::LibraryTab;
    matches!(
        model.active_tab,
        LibraryTab::Installed | LibraryTab::Soundtracks
    ) && !model.loading_library
        && !model.games.is_empty()
        && model.drilled_collection.is_none()
        && !model.search_open
        && model.search_query.is_empty()
}

pub(super) fn heading(key: Section) -> Option<std::borrow::Cow<'static, str>> {
    use i18n::t;
    let han = i18n::language() == i18n::Lang::SimplifiedChinese;
    Some(match key {
        Section::Flat => return None,
        Section::Unknown => t!("Unknown").into(),
        Section::Never if han => "从不".into(),
        Section::Never => t!("Never").into(),
        Section::Recent => t!("Recent").into(),
        Section::Year(y) => y.to_string().into(),
        Section::Month(m) if han => {
            let months = [
                "一月",
                "二月",
                "三月",
                "四月",
                "五月",
                "六月",
                "七月",
                "八月",
                "九月",
                "十月",
                "十一月",
                "十二月",
            ];
            (*months.get(usize::from(m.checked_sub(1)?))?).into()
        }
        Section::Month(m) => {
            let names = [
                t!("January"),
                t!("February"),
                t!("March"),
                t!("April"),
                t!("May"),
                t!("June"),
                t!("July"),
                t!("August"),
                t!("September"),
                t!("October"),
                t!("November"),
                t!("December"),
            ];
            (*names.get(usize::from(m.checked_sub(1)?))?).into()
        }
    })
}

/// Only a local Steam soundtrack's own app directory, never an account-wide search,
/// remote URL, first arbitrary JPEG, parent-game cover or file from another AppId.
fn album_file(root: &Path, app_id: model::AppId) -> Option<String> {
    if !root.is_absolute() || app_id == 0 {
        return None;
    }
    let base = root
        .join("appcache")
        .join("librarycache")
        .canonicalize()
        .ok()?;
    let dir = base.join(app_id.to_string());
    if !dir.symlink_metadata().ok()?.file_type().is_dir() {
        return None;
    }
    let mut named = Vec::new();
    let mut hashed = Vec::new();
    for (i, entry) in dir.read_dir().ok()?.enumerate() {
        if i >= 128 {
            return None;
        }
        let entry = entry.ok()?;
        if !entry.file_type().ok()?.is_file() {
            continue;
        }
        let path = entry.path();
        let ext = path
            .extension()
            .and_then(|v| v.to_str())
            .unwrap_or_default();
        if !["jpg", "jpeg", "png", "webp"]
            .iter()
            .any(|e| ext.eq_ignore_ascii_case(e))
        {
            continue;
        }
        let stem = path.file_stem()?.to_str()?.to_ascii_lowercase();
        let labelled = matches!(
            stem.as_str(),
            "album_cover" | "albumcover" | "cover_art" | "album"
        );
        if !labelled && !(stem.len() == 40 && stem.bytes().all(|c| c.is_ascii_hexdigit())) {
            continue;
        }
        if entry.metadata().ok()?.len() > 8 * 1024 * 1024 {
            continue;
        }
        let Ok((w, h)) = image::image_dimensions(&path) else {
            continue;
        };
        // Reject small icons/avatars and portrait/header art. Ambiguous square candidates fall back.
        if w != h || !(256..=2048).contains(&w) {
            continue;
        }
        if labelled {
            named.push(path);
        } else {
            hashed.push(path);
        }
    }
    let choices = if named.is_empty() { &hashed } else { &named };
    let [only] = choices.as_slice() else {
        return None;
    };
    reqwest::Url::from_file_path(only)
        .ok()
        .map(|url| url.to_string())
}

pub(super) type ArtRoot<'a> = (&'a Path, &'a Handle);

/// Only explicitly named header art for this AppId. Never use another game's
/// cover, a logo/icon or a directory/symlink masquerading as an image.
fn game_header_file(root: &Path, app: model::AppId) -> Option<String> {
    if app == 0 || !root.is_absolute() { return None; }
    let root = root.canonicalize().ok()?;
    let cache = root.join("appcache").join("librarycache").canonicalize().ok()?;
    if !cache.starts_with(&root) { return None; }
    let dir = cache.join(app.to_string());
    let safe_dir = dir.symlink_metadata().is_ok_and(|m| m.file_type().is_dir())
        && dir.canonicalize().is_ok_and(|path| path.starts_with(&cache));
    for ext in ["jpg", "jpeg", "png", "webp"] {
        let flat = cache.join(format!("{app}_header.{ext}"));
        let nested = safe_dir.then(|| dir.join(format!("header.{ext}")));
        for path in nested.into_iter().chain(std::iter::once(flat)) {
            if !path.symlink_metadata().is_ok_and(|m| m.file_type().is_file() && m.len() <= 8*1024*1024) { continue; }
            let Ok((w,h)) = image::image_dimensions(&path) else { continue };
            if h > 0 && w >= h && w <= 8192 && h <= 4096 {
                if let Ok(url) = reqwest::Url::from_file_path(&path) { return Some(url.to_string()); }
            }
        }
    }
    None
}

pub(super) fn game_header(ui: &Ui, art: ArtRoot<'_>, id: model::AppId, rect: Rect) -> Option<String> {
    if !rect.intersect(ui.clip_rect()).is_positive() { return None; }
    resolve_local_art(ui, art, id, false)
}

pub(super) fn album_cover(
    ui: &Ui,
    scene: Reference<'_>,
    id: model::AppId,
    rect: Rect,
) -> Option<String> {
    if !scene.grid.album
        || !scene.steam_root.is_absolute()
        || !rect.intersect(ui.clip_rect()).is_positive()
    {
        return None;
    }
    resolve_local_art(ui, (scene.steam_root, scene.runtime), id, true)
}

fn resolve_local_art(ui: &Ui, (root, runtime): ArtRoot<'_>, id: model::AppId, album: bool) -> Option<String> {
    if !root.is_absolute() || id == 0 { return None; }
    type Entry = (Instant, Option<String>);
    let key = Id::new(("aurora-library-local-art", root, id, album));
    if let Some((_, url)) = ui
        .data(|d| d.get_temp::<Entry>(key))
        .filter(|(when, _)| when.elapsed() < Duration::from_secs(180))
    {
        return url;
    }
    let throttle = ui.data_mut(|d| {
        d.get_temp_mut_or_insert_with(Id::new("w196-gap15-art-workers"), || {
            Arc::new(Semaphore::new(2))
        })
        .clone()
    });
    let permit = throttle.try_acquire_owned().ok()?;
    ui.data_mut(|d| d.insert_temp(key, (Instant::now(), None::<String>)));
    let root = root.to_owned();
    let ctx = ui.ctx().clone();
    runtime.spawn_blocking(move || {
        let url = if album { album_file(&root, id) } else { game_header_file(&root, id) };
        ctx.data_mut(|d| d.insert_temp(key, (Instant::now(), url)));
        drop(permit);
        ctx.request_repaint();
    });
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn responsive_shelves_keep_focus_on_the_ragged_last_row() {
        use super::*;
        let metrics = super::super::LibraryGridMetrics { gutter: 16., cols: 3, gap: 12.,
            row_gap: 20., card_w: 120., card_h: 180. };
        for album in [false,true] {
            let g=shelf_grid(&metrics,1.,album);
            assert_eq!(g.height, if album { g.width } else { 180. });
            for cols in [1,3,6] {
                let p=ShelfRows::pack(g, cols, [Section::Flat; 8]);
                assert_eq!(p.cells()[7].row, 7/cols);
                assert_eq!(p.cells()[7].col, 7%cols);
                assert_eq!(p.page(Some(cols-1),true,20), Some(7));
                assert!(p.cells()[7].y > 0.0);
            }
        }
    }
    use super::*;
    #[test]
    fn local_header_is_app_scoped_and_supports_both_cache_layouts() {
        let temp = tempfile::tempdir().unwrap();
        let cache = temp.path().join("appcache/librarycache");
        std::fs::create_dir_all(cache.join("42")).unwrap();
        let image = image::RgbImage::new(460, 215);
        image.save(cache.join("42/header.png")).unwrap();
        assert!(game_header_file(temp.path(),42).unwrap().ends_with("/42/header.png"));
        assert!(game_header_file(temp.path(),43).is_none());
        image.save(cache.join("43_header.png")).unwrap();
        assert!(game_header_file(temp.path(),43).unwrap().ends_with("/43_header.png"));
        assert!(game_header_file(temp.path(),0).is_none());
    }
    #[test]
    fn w196_gap15_album_lookup_is_app_scoped_square_and_unambiguous() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("appcache/librarycache/44");
        std::fs::create_dir_all(&dir).unwrap();
        let hash_a = format!("{}.png", "a".repeat(40));
        let hash_b = format!("{}.png", "b".repeat(40));
        let save = |p: &Path, w, h| image::RgbImage::new(w, h).save(p).unwrap();
        save(&dir.join(&hash_a), 32, 32);
        save(&dir.join("header.png"), 256, 256);
        assert!(album_file(tmp.path(), 44).is_none());
        save(&dir.join(&hash_a), 256, 256);
        assert!(album_file(tmp.path(), 44).unwrap().ends_with(&hash_a));
        assert!(album_file(tmp.path(), 45).is_none());
        save(&dir.join(&hash_b), 256, 256);
        assert!(album_file(tmp.path(), 44).is_none());
        save(&dir.join("album_cover.png"), 256, 256);
        assert!(
            album_file(tmp.path(), 44)
                .unwrap()
                .ends_with("/album_cover.png")
        );
    }
}
