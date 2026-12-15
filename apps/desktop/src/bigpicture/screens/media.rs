//! Read-only, one game at a time. Legacy pictures require an explicit source change.
use super::*;
use crate::builtin::screenshots::Screenshots;
use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Component, Path, PathBuf};
use tokio::sync::oneshot;

struct Album {
    dir: File,
    path: PathBuf,
    names: Vec<std::ffi::OsString>,
    at: usize,
    label: String,
    inspected: Option<FileStamp>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileStamp(u64, u64, u64, i64, i64);

fn stamp(meta: &std::fs::Metadata) -> Option<FileStamp> {
    use std::os::unix::fs::MetadataExt;
    (meta.is_file() && meta.len() > 0 && meta.len() <= 64 << 20)
        .then(|| FileStamp(meta.dev(), meta.ino(), meta.len(), meta.mtime(), meta.mtime_nsec()))
}

fn fd(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn allowed(root: &Path, owner: u64, game: AppId) -> bool {
    root.is_absolute() && owner as u32 != 0 && game != 0
}

fn supported(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Some(name) = path.file_name() else { return false };
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.starts_with(b".") {
        return false;
    }
    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or_default();
    ["jpg", "jpeg", "png"].iter().any(|e| ext.eq_ignore_ascii_case(e))
}

fn sanitize_filename(name: &std::ffi::OsStr) -> String {
    let raw = name.to_string_lossy();
    let mut out = String::with_capacity(raw.len());
    let mut pending_space = false;
    for c in raw.chars() {
        if c.is_control()
            || matches!(
                c,
                '\u{061C}' | '\u{200B}'..='\u{200F}'
                    | '\u{2028}'..='\u{202E}'
                    | '\u{2066}'..='\u{2069}'
                    | '\u{FEFF}'
            )
        {
            continue;
        }
        if matches!(c, ' ' | '\t' | '\u{00A0}' | '\u{3000}') {
            if !out.is_empty() {
                pending_space = true;
            }
            continue;
        }
        if pending_space {
            out.push(' ');
            pending_space = false;
        }
        out.push(c);
    }
    out
}

fn display_name(names: &[std::ffi::OsString], at: usize) -> String {
    let Some(current) = names.get(at) else { return String::new() };
    let clean = sanitize_filename(current);
    let base = if clean.is_empty() || clean.starts_with('.') {
        format!("#{}", at + 1)
    } else {
        clean
    };
    let ambiguous = names
        .iter()
        .enumerate()
        .any(|(i, other)| i != at && sanitize_filename(other) == base);
    if ambiguous {
        format!("{base} (#{})", at + 1)
    } else {
        base
    }
}

fn location(root: &Path, owner: u64, game: AppId) -> Option<PathBuf> {
    if !allowed(root, owner, game) {
        return None;
    }
    Some(client::ingame::screenshots_dir(root, owner as u32, game))
}

fn source(root: &Path, owner: u64, game: AppId, shared: bool, config: impl FnOnce() -> PathBuf) -> Option<(PathBuf, PathBuf)> {
    if owner as u32 == 0 || game == 0 {
        return None;
    }
    if shared {
        let base = config();
        return base.is_absolute().then(|| (base.clone(), base.join("screenshots").join(game.to_string())));
    }
    Some((root.to_owned(), location(root, owner, game)?))
}

// Anchor below the configured root. Follow no links within userdata, including
// when a directory or the selected file is replaced between listing and decoding.
fn scan(root: &Path, owner: u64, game: AppId, shared: bool) -> std::io::Result<Option<Album>> {
    let (base, path) = source(root, owner, game, shared, || {
        directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
            .map(|dirs| dirs.config_dir().to_owned()).unwrap_or_else(client::store::config_dir)
    }).ok_or(std::io::ErrorKind::InvalidInput)?;
    let root = base.as_path();
    let mut dir = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(root)?;
    for part in path.strip_prefix(root).map_err(|_| std::io::ErrorKind::InvalidInput)?.components() {
        let Component::Normal(name) = part else { return Err(std::io::ErrorKind::InvalidInput.into()) };
        match OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(fd(&dir).join(name))
        {
            Ok(next) => dir = next,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        }
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(fd(&dir))? {
        let entry = entry?;
        if !supported(&entry.path()) {
            continue;
        }
        let meta = match entry.metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if meta.is_file() {
            files.push((meta.modified()?, entry.file_name()));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let names = files.into_iter().map(|(_, name)| name).collect();
    Ok(Some(Album { dir, path, names, at: 0, label: String::new(), inspected: None }))
}

impl Album {
    // Copy the original path only while it still names the open album.
    fn backup_path(&self) -> Option<PathBuf> {
        use std::os::unix::fs::MetadataExt;
        let opened = self.dir.metadata().ok()?;
        let current = std::fs::symlink_metadata(&self.path).ok()?;
        if !current.is_dir() || (current.dev(), current.ino()) != (opened.dev(), opened.ino()) {
            return None;
        }
        let name = self.names.get(self.at)?;
        let meta = std::fs::symlink_metadata(fd(&self.dir).join(name)).ok()?;
        (self.inspected? == stamp(&meta)?).then(|| self.path.join(name))
    }

    fn image(&mut self) -> Option<egui::ColorImage> {
        self.inspected = None;
        let path = fd(&self.dir).join(self.names.get(self.at)?);
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
        let meta = file.metadata().ok()?;
        let file_stamp = stamp(&meta)?;
        let image = Screenshots::decode_file(file, Some((1920, 1200))).ok()?;
        self.inspected = Some(file_stamp);
        Some(image)
    }
}

type Reply = std::io::Result<Option<(Album, Option<egui::ColorImage>)>>;

#[derive(Default)]
pub(in crate::bigpicture) struct Gallery {
    scope: Option<(u64, AppId, PathBuf)>,
    shared: bool,
    pending: Option<oneshot::Receiver<Reply>>,
    album: Option<Album>,
    texture: Option<egui::TextureHandle>,
    failed: bool,
    refresh: bool,
    pub(in crate::bigpicture) step: i8,
}

fn advance(i: usize, len: usize, step: i8) -> usize {
    if len == 0 {
        return 0;
    }
    let i = i.min(len - 1);
    match step {
        -1 => i.checked_sub(1).unwrap_or(len - 1),
        1 => (i + 1) % len,
        _ => i,
    }
}

fn neighbor_index(i: usize, len: usize, step: i8) -> usize {
    if len == 0 {
        return 0;
    }
    let i = i.min(len - 1);
    if step != 0 {
        advance(i, len, step)
    } else if i + 1 < len {
        i + 1
    } else {
        i.saturating_sub(1)
    }
}

/// Resolve the selected index after a gallery re-scan (new arrival, reorder,
/// or removal): keep identity by filename when still present, otherwise land
/// on the appropriate neighbor without skipping or repeating an entry.
fn selection(
    names: &[std::ffi::OsString],
    previous: Option<&std::ffi::OsStr>,
    previous_at: usize,
    step: i8,
    neighbor: Option<&std::ffi::OsStr>,
) -> usize {
    let len = names.len();
    if len == 0 {
        return 0;
    }
    if let Some(idx) = previous.and_then(|name| names.iter().position(|n| n.as_os_str() == name)) {
        return advance(idx, len, step);
    }
    // A simultaneous arrival can shift the deleted file's former index.
    if let Some(idx) = neighbor.and_then(|name| names.iter().position(|n| n.as_os_str() == name)) {
        return idx;
    }
    match step {
        1 => if previous_at < len { previous_at } else { 0 },
        -1 => previous_at.min(len).checked_sub(1).unwrap_or(len - 1),
        _ => previous_at.min(len - 1),
    }
}

fn fit([w, h]: [usize; 2], width: f32, height: f32) -> [f32; 2] {
    if w == 0 || h == 0 || width <= 0.0 || height <= 0.0 {
        return [0.0; 2];
    }
    let k = (width / w as f32).min(height / h as f32);
    [w as f32 * k, h as f32 * k]
}

fn header(width: f32, scale: f32) -> (f32, f32) {
    let s = scale.min(width / 360.0).max(0.0);
    (s, (width - 150.0 * s).max(0.0))
}

fn shared_after_change(shared: bool, fresh: bool, toggle: bool) -> bool {
    !fresh && (shared != toggle)
}

/// Effective `(shared_label, show_copy)` before `Gallery::update` runs on this frame,
/// preventing a 1-frame flash of a previous owner/game's source label or `Copy path`.
fn frame_controls(same_scope: bool, shared: bool, has_shot: bool) -> (bool, bool) {
    (same_scope && shared, same_scope && has_shot)
}

impl Gallery {
    fn matches(&self, owner: u64, game: AppId, root: &Path) -> bool {
        owner as u32 != 0 && game != 0
            && self.scope.as_ref().is_some_and(|(o, g, r)| *o == owner && *g == game && r == root)
    }

    fn same_scope(&self, app: &SteamApp, id: AppId) -> bool {
        !app.demo
            && app.state.phase == client::state::Phase::LoggedIn
            && self.matches(app.state.steam_id, id, &app.local.steam_root)
    }

    fn update(&mut self, app: &SteamApp, ctx: &egui::Context, id: AppId, toggle: bool) {
        let owner = app.state.steam_id;
        let root = &app.local.steam_root;
        if app.demo || app.state.phase != client::state::Phase::LoggedIn || owner as u32 == 0 || id == 0 {
            *self = Self { failed: true, ..Default::default() };
            return;
        }
        let fresh = !self.same_scope(app, id);
        let switch = toggle && !fresh;
        if fresh || switch {
            // Drop the previous receiver, directory and texture together.
            *self = Self {
                scope: Some((owner, id, root.clone())),
                shared: shared_after_change(self.shared, fresh, toggle),
                ..Default::default()
            };
        }
        let shared = self.shared;
        if let Some(rx) = &mut self.pending {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return,
                Ok(Ok(Some((album, image)))) => {
                    self.failed = false;
                    self.album = Some(album);
                    self.texture = image.map(|im| ctx.load_texture("local-shot", im, egui::TextureOptions::LINEAR));
                }
                Ok(Ok(None)) => {
                    self.failed = false;
                    self.album = None;
                    self.texture = None;
                    self.step = 0;
                }
                _ => {
                    self.failed = true;
                    self.album = None;
                    self.texture = None;
                    self.step = 0;
                }
            }
            self.pending = None;
        }
        let step = std::mem::take(&mut self.step);
        let refresh = std::mem::take(&mut self.refresh);
        if !fresh && !switch && !refresh && step == 0 {
            return;
        }
        // Keep displaying the same-scope frame during a user-requested read.
        // Only carry over the selected filename and one adjacent candidate.
        let prev_sel = self.album.as_ref().map(|a| {
            let neighbor = neighbor_index(a.at, a.names.len(), step);
            (a.names.get(a.at).cloned(), a.at, a.names.get(neighbor).cloned())
        });
        let root = root.clone();
        let (tx, rx) = oneshot::channel::<Reply>();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        app._rt.spawn_blocking(move || {
            if tx.is_closed() {
                return;
            }
            let album = scan(&root, owner, id, shared);
            if tx.is_closed() {
                return;
            }
            let (prev_name, prev_at, neighbor) = prev_sel.unwrap_or_default();
            let result = album.map(|a| {
                a.map(|mut a| {
                    a.at = selection(&a.names, prev_name.as_deref(), prev_at, step, neighbor.as_deref());
                    a.label = display_name(&a.names, a.at);
                    let image = a.image();
                    (a, image)
                })
            });
            if tx.send(result).is_ok() {
                ctx.request_repaint();
            }
        });
    }
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId) -> f32 {
    let mut area = f.view.shrink2(vec2(f.pad, 12.0 * f.s));
    // Left/right already turn pages. Stack actions for up/down navigation.
    let scale = f.s.min(area.height() / 460.0).min(area.width() / 490.0).max(0.1);
    let row = 60.0 * scale;
    area.max.y -= 2.0 * row;
    let control = |bp: &mut BigPicture, index: usize, label: &str| {
        let pos = pos2(area.left(), area.bottom() + row * index as f32 + 5.0 * scale);
        let rect = Rect::from_min_size(pos, vec2(area.width(), row - 10.0 * scale));
        let hit = bp.focus.item(ui, Id::unique(("media-action", index)), rect, ui.clip_rect(), Place::Page);
        let shown = paint::pill(ui, &f.t, rect, None, label, Kind::Secondary, &hit, scale, None);
        if hit.focused { bp.focus.ring_around(shown, shown.height() / 2.0); }
        hit.activated && !bp.focus.moved
    };
    let (s, title_w) = header(area.width(), f.s.min(area.height() / 200.0));
    let shot_id = Id::unique("bp-local-shot");
    bp.preferred = Some(shot_id);
    let hit = bp.focus.item(ui, shot_id, area, ui.clip_rect(), Place::Page);
    if hit.focused {
        bp.focus.hide_ring();
    }
    let same = bp.media.same_scope(f.app, id);
    let (show_shared, show_copy) = frame_controls(
        same,
        bp.media.shared,
        bp.media.texture.is_some()
            && bp.media.album.as_ref().is_some_and(|a| a.inspected.is_some() && a.at < a.names.len()),
    );
    let label = if show_shared { t!("Current account") } else { t!("Shared local screenshots") };
    let toggle = control(bp, 0, label);
    let copy = show_copy && control(bp, 1, t!("Copy path"));
    let gallery = &mut bp.media;
    if same && hit.activated && !bp.focus.moved {
        let pointer = hit.response.as_ref().filter(|r| r.clicked()).and_then(|r| r.interact_pointer_pos());
        gallery.step = if pointer.is_some_and(|pos| pos.x < area.center().x) { -1 } else { 1 };
    }
    // Act on the file visible at the time of the click, before consuming
    // any newly completed selection. A scope change never exposes Copy.
    if copy && !toggle && gallery.step == 0 && let Some(album) = &gallery.album {
        if let Some(path) = album.backup_path().and_then(|path| path.into_os_string().into_string().ok()) {
            ui.ctx().copy_text(path);
        } else {
            gallery.refresh = true;
            f.app.toast(f.now, t!("Unable to load local screenshots"), "");
        }
    }
    gallery.update(f.app, ui.ctx(), id, toggle);
    let p = ui.painter().with_clip_rect(area.intersect(ui.clip_rect()));
    let title = f
        .app
        .state
        .app_name(id)
        .or_else(|| f.app.local.games.iter().find(|g| g.app_id == id).map(|g| g.name.as_str()))
        .unwrap_or(t!("Screenshots"));
    let title = if gallery.shared { t!("Shared local screenshots") } else { title };
    let y = area.top() + 23.0 * s;
    paint::line(&p, pos2(area.left(), y), Align2::LEFT_CENTER, title, w::font_semibold(28.0 * s), f.t.text, title_w);
    let center = area.shrink2(vec2(52.0 * s, 52.0 * s));
    let album = gallery.album.as_ref().filter(|a| a.at < a.names.len());
    if let Some(a) = album {
        let count = format!("{} / {}", a.at + 1, a.names.len());
        paint::line(
            &p,
            pos2(area.right(), y),
            Align2::RIGHT_CENTER,
            &count,
            w::font(19.0 * s),
            f.t.text_dim,
            140.0 * s,
        );
        let label = &a.label;
        paint::line(
            &p,
            pos2(area.center().x, area.bottom() - 22.0 * s),
            Align2::CENTER_CENTER,
            label,
            w::font(19.0 * s),
            f.t.text_dim,
            area.width(),
        );
        if a.names.len() > 1 {
            for (side, icon) in [(-1, icons::CARET_LEFT), (1, icons::CARET_RIGHT)] {
                let x = area.center().x + side as f32 * (area.width() * 0.5 - 24.0 * s);
                p.text(pos2(x, area.center().y), Align2::CENTER_CENTER, icon, w::font(28.0 * s), f.t.text);
            }
        }
    }
    if let Some(tex) = &gallery.texture {
        let [w, h] = fit(tex.size(), center.width(), center.height());
        let dst = Rect::from_center_size(center.center(), vec2(w, h));
        p.image(tex.id(), dst, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    } else {
        let text = if gallery.pending.is_some() {
            t!("Loading…")
        } else if gallery.failed || album.is_some() {
            t!("Unable to load local screenshots")
        } else {
            t!("No screenshots yet")
        };
        paint::line(&p, center.center(), Align2::CENTER_CENTER, text, w::font(23.0 * s), f.t.text_dim, center.width());
    }
    f.view.height()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_media_requires_manual_choice_and_stays_in_game() {
        assert!(!shared_after_change(false, true, true));
        assert!(!shared_after_change(true, true, false));
        assert!(shared_after_change(false, false, true));
        assert!(!shared_after_change(true, false, true));
        let root = Path::new("/steam");
        assert_eq!(source(root, 7, 42, false, || panic!()).unwrap().1, root.join("userdata/7/760/remote/42/screenshots"));
        assert!(source(Path::new(""), 7, 42, false, || panic!()).is_none());
        assert!(source(root, 0, 42, true, || panic!()).is_none());
        assert!(source(root, 7, 0, true, || panic!()).is_none());
        let legacy = |game| source(root, 7, game, true, || "/config".into()).unwrap().1;
        assert_eq!(legacy(42), Path::new("/config/screenshots/42"));
        assert_ne!(legacy(42), legacy(43));
    }

    #[test]
    fn only_current_game_and_account() {
        let root = Path::new("/synthetic");
        let first = location(root, 1, 10).unwrap();
        assert!(first.ends_with("userdata/1/760/remote/10/screenshots"));
        assert_ne!(first, location(root, 2, 10).unwrap());
        assert_ne!(first, location(root, 1, 11).unwrap());
        assert!(location(root, 0, 10).is_none());
        assert!(location(root, 1, 0).is_none());
        assert!(location(Path::new(""), 1, 10).is_none());
    }

    #[test]
    fn filters_generated_names_by_account_game_and_extension() {
        let root = Path::new("/synthetic");
        let here = location(root, 1, 10).unwrap();
        let entries = [
            here.join("a.JPG"),
            here.join("另一个名字.png"),
            here.join("note.txt"),
            here.join("thumbnails/small.jpg"),
            location(root, 2, 10).unwrap().join("b.jpeg"),
            location(root, 1, 20).unwrap().join("c.png"),
        ];
        let selected: Vec<_> = entries.iter().filter(|p| p.parent() == Some(here.as_path()) && supported(p)).collect();
        assert_eq!(selected, [&entries[0], &entries[1]]);
    }

    #[test]
    fn wraps_inside_one_game() {
        let names = ["sample-3.jpg", "sample-2.png", "sample-1.jpeg"];
        assert_eq!(names[advance(0, names.len(), -1)], "sample-1.jpeg");
        assert_eq!(names[advance(2, names.len(), 1)], "sample-3.jpg");
        for n in 0..=1 {
            for step in [-1, 0, 1] {
                assert_eq!(advance(99, n, step), 0);
            }
        }
    }

    #[test]
    fn portrait_and_wide_rulers_leave_space_for_title_and_count() {
        assert_eq!(fit([1080, 1920], 960.0, 540.0), [303.75, 540.0]);
        assert_eq!(fit([2560, 1080], 960.0, 540.0), [960.0, 405.0]);
        assert_eq!(fit([0, 10], 960.0, 540.0), [0.0, 0.0]);
        for width in [320.0, 960.0, 1920.0] {
            for scale in [0.75, 1.0, 1.5, 2.0] {
                let (s, title) = header(width, scale);
                assert!(title > 0.0 && title + 140.0 * s < width);
            }
        }
    }

    #[test]
    fn selection_tracks_file_across_arrival_reorder_and_removal() {
        let os = |items: &[&str]| items.iter().copied().map(std::ffi::OsString::from).collect::<Vec<_>>();
        let cur = std::ffi::OsStr::new("截图2.png");

        // New screenshot arriving at index 0 keeps identity and steps accurately.
        let arrived = os(&["截图4.png", "截图3.png", "截图2.png", "截图1.png"]);
        assert_eq!(selection(&arrived, Some(cur), 1, 0, None), 2);
        assert_eq!(selection(&arrived, Some(cur), 1, 1, None), 3);
        assert_eq!(selection(&arrived, Some(cur), 1, -1, None), 1);

        // Reordered gallery stays anchored to the same filename on refresh.
        let reordered = os(&["截图1.png", "截图3.png", "截图2.png"]);
        assert_eq!(selection(&reordered, Some(cur), 1, 0, None), 2);
        assert_eq!(selection(&reordered, Some(cur), 1, 1, None), 0);

        // Removed current item (start, middle, end) lands on true neighbor without skipping.
        let removed_mid = os(&["截图3.png", "截图1.png"]);
        assert_eq!(selection(&removed_mid, Some(cur), 1, 0, None), 1);
        assert_eq!(selection(&removed_mid, Some(cur), 1, 1, None), 1);
        assert_eq!(selection(&removed_mid, Some(cur), 1, -1, None), 0);
        assert_eq!(selection(&removed_mid, Some(std::ffi::OsStr::new("截图0.png")), 2, 1, None), 0);
        assert_eq!(selection(&removed_mid, Some(std::ffi::OsStr::new("截图0.png")), 2, -1, None), 1);

        // Empty gallery (e.g. SD card removal / all deleted) returns 0 cleanly.
        assert_eq!(selection(&[], Some(cur), 1, 1, None), 0);
    }

    #[test]
    fn changing_owner_game_or_root_disables_the_old_shared_frame() {
        let root = Path::new("/synthetic");
        let gallery = Gallery { shared: true, scope: Some((1, 7, root.to_owned())), ..Default::default() };
        assert!(gallery.matches(1, 7, root));
        for (owner, game, dir) in [(0, 7, root), (2, 7, root), (1, 8, root), (1, 7, Path::new("/new"))] {
            let same = gallery.matches(owner, game, dir);
            assert_eq!(frame_controls(same, gallery.shared, true), (false, false));
            assert!(!shared_after_change(gallery.shared, !same, false));
        }
    }

    #[test]
    fn simultaneous_arrival_and_removal_follows_the_old_neighbor() {
        use std::ffi::{OsStr, OsString};
        let new = ["4.png", "3.png", "1.png"].map(OsString::from);
        let old = Some(OsStr::new("2.png"));
        assert_eq!(selection(&new, old, 1, 1, Some(OsStr::new("1.png"))), 2);
        assert_eq!(selection(&new, old, 1, -1, Some(OsStr::new("3.png"))), 1);
        for shared in [false, true] {
            assert_eq!(frame_controls(false, shared, true), (false, false));
            assert_eq!(frame_controls(true, shared, false), (shared, false));
        }
    }

    #[test]
    fn filters_hidden_sidecars_and_disambiguates_sanitized_filenames() {
        use std::os::unix::ffi::OsStrExt;
        assert!(!supported(Path::new("/synthetic/._shot1.jpg")));
        assert!(!supported(Path::new("/synthetic/.hidden.png")));
        assert!(!supported(Path::new("/synthetic/clip.webp")));
        assert!(supported(Path::new("/synthetic/截图1.png")));

        let names = vec![
            std::ffi::OsString::from("截图.png"),
            std::ffi::OsString::from("截图\u{200B}.png"),
            std::ffi::OsString::from("图\u{202E}gnp.jpg"),
            std::ffi::OsStr::from_bytes(b"shot_\xff.jpg").to_os_string(),
            std::ffi::OsStr::from_bytes(b"shot_\xfe.jpg").to_os_string(),
            std::ffi::OsString::from("\x07\u{200B}.png"),
        ];
        assert_eq!(display_name(&names, 0), "截图.png (#1)");
        assert_eq!(display_name(&names, 1), "截图.png (#2)");
        assert_eq!(display_name(&names, 2), "图gnp.jpg");
        assert_eq!(display_name(&names, 3), "shot_\u{FFFD}.jpg (#4)");
        assert_eq!(display_name(&names, 4), "shot_\u{FFFD}.jpg (#5)");
        assert_eq!(display_name(&names, 5), "#6");
        assert_eq!(frame_controls(false, true, true), (false, false));
        assert_eq!(frame_controls(true, true, true), (true, true));
    }

    #[test]
    fn refresh_after_simultaneous_arrival_and_removal_keeps_adjacent_neighbor() {
        use std::ffi::{OsStr, OsString};
        let old = ["3.png", "2.png", "1.png"].map(OsString::from);
        let mid_neighbor = old.get(neighbor_index(1, old.len(), 0)).map(OsString::as_os_str);
        assert_eq!(mid_neighbor, Some(OsStr::new("1.png")));
        let arrived = ["4.png", "3.png", "1.png"].map(OsString::from);
        assert_eq!(selection(&arrived, Some(OsStr::new("2.png")), 1, 0, mid_neighbor), 2);

        let end_neighbor = old.get(neighbor_index(2, old.len(), 0)).map(OsString::as_os_str);
        assert_eq!(end_neighbor, Some(OsStr::new("2.png")));
        let arrived_end = ["4.png", "3.png", "2.png"].map(OsString::from);
        assert_eq!(selection(&arrived_end, Some(OsStr::new("1.png")), 2, 0, end_neighbor), 2);

        assert_eq!(neighbor_index(0, 0, 0), 0);
        assert_eq!(neighbor_index(5, 1, 0), 0);
    }
}
