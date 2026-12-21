//! Odin reference shelf for the two account-backed tabs. No fixture art is included.
use egui::{Id, Rect, Ui};
use std::{
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, sync::Semaphore};

#[path = "gap15_rules.rs"]
mod rules;
pub(super) use rules::{Gallery, Section, Shelves, dated_bucket};

#[derive(Clone, Copy)]
pub(super) struct Reference<'a> {
    pub grid: Gallery,
    pub steam_root: &'a Path,
    pub runtime: &'a Handle,
}

pub(super) fn candidate(model: &super::LibraryModel) -> bool {
    use super::{LibrarySortMode, LibraryTab, effective_sort};
    matches!(
        model.active_tab,
        LibraryTab::Installed | LibraryTab::Soundtracks
    ) && !model.loading_library
        && !model.games.is_empty()
        && model.drilled_collection.is_none()
        && !model.search_open
        && model.search_query.is_empty()
        && model.active_filter_count == 0
        && matches!(
            effective_sort(model.sort_mode),
            LibrarySortMode::Recent | LibrarySortMode::Title
        )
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
    type Entry = (Instant, Option<String>);
    let key = Id::new(("w196-gap15-album", scene.steam_root, id));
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
    let root = scene.steam_root.to_owned();
    let ctx = ui.ctx().clone();
    scene.runtime.spawn_blocking(move || {
        let url = album_file(&root, id);
        ctx.data_mut(|d| d.insert_temp(key, (Instant::now(), url)));
        drop(permit);
        ctx.request_repaint();
    });
    None
}

#[cfg(test)]
mod tests {
    use super::*;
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
