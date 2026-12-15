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
}

fn fd(dir: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd()))
}

fn allowed(root: &Path, owner: u64, game: AppId) -> bool {
    root.is_absolute() && owner as u32 != 0 && game != 0
}

fn supported(path: &Path) -> bool {
    let ext = path.extension().and_then(|x| x.to_str()).unwrap_or_default();
    ["jpg", "jpeg", "png"].iter().any(|e| ext.eq_ignore_ascii_case(e))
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
        let path = entry.path();
        if supported(&path) && entry.file_type()?.is_file() {
            files.push((entry.metadata()?.modified()?, entry.file_name()));
        }
    }
    files.sort_unstable_by(|a, b| b.cmp(a));
    let names = files.into_iter().map(|(_, name)| name).collect();
    Ok(Some(Album { dir, path, names, at: 0 }))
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
        std::fs::symlink_metadata(fd(&self.dir).join(name)).ok()?.is_file().then(|| self.path.join(name))
    }

    fn image(&self) -> Option<egui::ColorImage> {
        let path = fd(&self.dir).join(self.names.get(self.at)?);
        let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path).ok()?;
        let meta = file.metadata().ok()?;
        if !meta.is_file() || meta.len() > 64 << 20 {
            return None;
        }
        Screenshots::decode_file(file, Some((1920, 1200))).ok()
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

impl Gallery {
    fn update(&mut self, app: &SteamApp, ctx: &egui::Context, id: AppId, toggle: bool) {
        let owner = app.state.steam_id;
        let root = &app.local.steam_root;
        if app.demo || app.state.phase != client::state::Phase::LoggedIn || owner as u32 == 0 || id == 0 {
            *self = Self { failed: true, ..Default::default() };
            return;
        }
        let fresh = !self.scope.as_ref().is_some_and(|(o, g, r)| *o == owner && *g == id && r == root);
        let switch = toggle && !fresh;
        if fresh || switch {
            // Drop the previous receiver, directory and texture together.
            *self = Self { scope: Some((owner, id, root.clone())), shared: shared_after_change(self.shared, fresh, toggle), ..Default::default() };
        }
        let shared = self.shared;
        if let Some(rx) = &mut self.pending {
            match rx.try_recv() {
                Err(oneshot::error::TryRecvError::Empty) => return,
                Ok(Ok(Some((album, image)))) => {
                    self.album = Some(album);
                    self.texture = image.map(|im| ctx.load_texture("local-shot", im, egui::TextureOptions::LINEAR));
                }
                Ok(Ok(None)) => {}
                _ => self.failed = true,
            }
            self.pending = None;
        }
        let step = std::mem::take(&mut self.step);
        if !fresh && !switch && (step == 0 || self.album.as_ref().is_none_or(|a| a.names.len() < 2)) {
            return;
        }
        let previous = self.album.take();
        self.texture = None;
        let root = root.clone();
        let (tx, rx) = oneshot::channel::<Reply>();
        self.pending = Some(rx);
        let ctx = ctx.clone();
        app._rt.spawn_blocking(move || {
            if tx.is_closed() {
                return;
            }
            let album = match previous {
                Some(a) => Ok(Some(a)),
                None => scan(&root, owner, id, shared),
            };
            if tx.is_closed() {
                return;
            }
            let result = album.map(|a| {
                a.map(|mut a| {
                    a.at = advance(a.at, a.names.len(), step);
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
        hit.activated
    };
    let (s, title_w) = header(area.width(), f.s.min(area.height() / 200.0));
    let hit = bp.focus.item(ui, Id::unique("bp-local-shot"), area, ui.clip_rect(), Place::Page);
    if hit.focused {
        bp.focus.hide_ring();
    }
    let label = if bp.media.shared { t!("Current account") } else { t!("Shared local screenshots") };
    let toggle = control(bp, 0, label);
    let copy = bp.media.album.as_ref().is_some_and(|a| !a.names.is_empty()) && control(bp, 1, t!("Copy path"));
    let gallery = &mut bp.media;
    if hit.activated {
        let pointer = hit.response.as_ref().filter(|r| r.clicked()).and_then(|r| r.interact_pointer_pos());
        gallery.step = if pointer.is_some_and(|pos| pos.x < area.center().x) { -1 } else { 1 };
    }
    gallery.update(f.app, ui.ctx(), id, toggle);
    if copy && !toggle && let Some(album) = &gallery.album {
        if let Some(path) = album.backup_path().and_then(|path| path.into_os_string().into_string().ok()) {
            ui.ctx().copy_text(path);
        } else {
            f.app.toast(f.now, t!("Unable to load local screenshots"), "");
        }
    }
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
    let album = gallery.album.as_ref().filter(|a| !a.names.is_empty());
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
        let label: String = a.names[a.at].to_string_lossy().chars().filter(|c| !c.is_control()).collect();
        paint::line(
            &p,
            pos2(area.center().x, area.bottom() - 22.0 * s),
            Align2::CENTER_CENTER,
            &label,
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
}
