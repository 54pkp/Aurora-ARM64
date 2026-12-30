//! Desktop Screenshots Manager (`View -> Screenshots`).
//!
//! Show the selected account or, on explicit request, unassigned local
//! screenshots. Neither source implies permission to delete shared files.

use egui::{Align, Color32, CornerRadius, Layout, Margin, Rect, Sense, Stroke, TextureHandle, TextureOptions, Ui, vec2};
use extensions::{Ctx, Extension, Manifest, PageSpec};
use i18n::t;
use local::media_manager::{
    MediaFilter, MediaKind, ShareMediaAction, ShareMediaOutcome,
};
use model::AppId;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use tokio::sync::mpsc;
use ui::{icons, widgets as w};

// Backend only: the viewer has not yet exposed a Crop action. The service
// binds to the exact successfully decoded viewer lease, not a bare path.
pub(crate) mod crop;

const MAX_SHOT_DIM: u32 = 8192;
const MAX_SHOT_ALLOC: u64 = 64 << 20;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ShotSort {
    #[default]
    Newest,
    Oldest,
    Name,
}

// A path or a second-resolution name is not the identity of the file it
// names. On native Linux the inode and change time also distinguish a
// replacement with the same size and displayed timestamp.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct ShotStamp {
    len: u64,
    modified: std::time::SystemTime,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64, i64, i64),
}

fn shot_stamp(meta: &std::fs::Metadata) -> Option<ShotStamp> {
    if !meta.is_file() || meta.len() == 0 { return None; }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    Some(ShotStamp {
        len: meta.len(), modified: meta.modified().ok()?, created: meta.created().ok(),
        #[cfg(unix)]
        inode: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
    })
}

fn same_shot(scanned: Option<ShotStamp>, observed: Option<ShotStamp>) -> bool {
    scanned.is_some() && scanned == observed
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShotEntry {
    app_id: AppId,
    name: String,
    path: PathBuf,
    modified: u64,
    stamp: Option<ShotStamp>,
    kind: MediaKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Scope {
    owner: Option<model::SteamId>,
    root: PathBuf,
    shared: bool,
}

impl Scope {
    fn new(owner: Option<model::SteamId>, steam: &Path, shared: bool) -> Self {
        let owner = owner.filter(|id| model::account_id(*id) != 0);
        let shared = owner.is_some() && shared;
        let root = if shared || owner.is_none() { PathBuf::new() } else { steam.to_owned() };
        Self { owner, root, shared }
    }

    fn album(&self, config: impl FnOnce() -> PathBuf) -> Option<(PathBuf, PathBuf)> {
        if self.shared {
            let root = config();
            return root.is_absolute().then(|| (root.clone(), root.join("screenshots")));
        }
        let id = model::account_id(self.owner?);
        self.root.is_absolute().then(|| {
            let remote = self.root.join("userdata").join(id.to_string()).join("760/remote");
            (self.root.clone(), remote)
        })
    }
}

fn game_filter(arg: Option<&str>) -> Option<AppId> {
    arg.and_then(|a| a.trim().parse().ok())
}

fn gallery_filter(app_id: Option<AppId>, kind: Option<MediaKind>) -> MediaFilter {
    MediaFilter { app_id, kind, ..Default::default() }
}

fn visible(shots: &[ShotEntry], app: Option<AppId>, kind: Option<MediaKind>, path: &Path) -> bool {
    let filter = gallery_filter(app, kind);
    shots.iter().any(|s| s.path == path && filter.accepts(Some(s.app_id), s.kind, false))
}

fn backup_path_is_current(
    shots: &[ShotEntry],
    app: Option<AppId>,
    kind: Option<MediaKind>,
    path: &Path,
    observe: impl FnOnce(&Path) -> Option<ShotStamp>,
) -> bool {
    // Like preview and delete, manual backup must refer to the scanned row,
    // not a different file that has since appeared at the same pathname.
    let mut matching = shots.iter().filter(|shot| shot.path == path);
    let Some(shot) = matching.next() else { return false };
    matching.next().is_none()
        && gallery_filter(app, kind).accepts(Some(shot.app_id), shot.kind, false)
        && shot.stamp.is_some()
        && same_shot(shot.stamp, observe(path))
}

fn filter_entries(
    shots: &[ShotEntry],
    filter_app: Option<AppId>,
    filter_kind: Option<MediaKind>,
    sort: ShotSort,
) -> Vec<ShotEntry> {
    let filter = gallery_filter(filter_app, filter_kind);
    let mut out: Vec<_> = shots.iter()
        .filter(|s| filter.accepts(Some(s.app_id), s.kind, false)).cloned().collect();
    // Directory enumeration order is not stable; a refreshed gallery must not
    // move the active card just because two files share a name or timestamp.
    match sort {
        ShotSort::Newest => out.sort_by(|a, b| b.modified.cmp(&a.modified)
            .then_with(|| b.name.cmp(&a.name)).then_with(|| a.path.cmp(&b.path))),
        ShotSort::Oldest => out.sort_by(|a, b| a.modified.cmp(&b.modified)
            .then_with(|| a.name.cmp(&b.name)).then_with(|| a.path.cmp(&b.path))),
        ShotSort::Name => out.sort_by_cached_key(|s| (s.name.to_lowercase(), s.name.clone(), s.path.clone())),
    }
    out
}

fn sibling_thumbnail_path(path: &Path) -> Option<PathBuf> {
    let (dir, name) = path.parent().zip(path.file_name())?;
    Some(dir.join("thumbnails").join(name))
}

fn sibling_thumbnail_source(root: &Path, path: &Path) -> Option<ShotSource> {
    let path = sibling_thumbnail_path(path)?;
    let stamp = Screenshots::current_stamp(root, &path)?;
    Some(ShotSource { path, stamp })
}

fn remove_sibling_thumbnail(root: &Path, path: &Path, reviewed: &ShotSource) {
    // Do not remove a thumbnail newly made for a replacement screenshot.
    if sibling_thumbnail_path(path).as_ref() != Some(&reviewed.path)
        || !std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return;
    }
    let Ok(opened) = Folder::image(root, &reviewed.path) else { return };
    let observed = opened.metadata().ok().and_then(|meta| shot_stamp(&meta));
    // Like the main file, the existing scoped pathname deletion is not an
    // atomic unlink-if-stamp operation. Keep the handle through submission.
    let allowed = root.to_owned();
    let _ = submit_if_same_shot(reviewed.stamp, observed, || {
        local::media_manager::delete_media_item(std::slice::from_ref(&allowed), &reviewed.path)
    });
    drop(opened);
}

const SHOT_THUMB_WORKERS: usize = 2;
const SHOT_THUMB_CACHE: usize = 48;
// A revoked receiver does not stop a decode already in spawn_blocking. Hold a
// process-wide slot until the worker actually finishes, even across navigation.
static SHOT_THUMB_SLOTS: tokio::sync::Semaphore =
    tokio::sync::Semaphore::const_new(SHOT_THUMB_WORKERS);
static SHOT_FULL_SLOTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShotSource {
    path: PathBuf,
    stamp: ShotStamp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShotDeleteReview {
    source: ShotSource,
    name: String,
    scope: Scope,
    generation: u64,
    view_epoch: u64,
    filter_app: Option<AppId>,
    filter_kind: Option<MediaKind>,
    opened_frame: u64,
    thumbnail: Option<ShotSource>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ShotDeleteOutcome {
    Deleted,
    Stale,
    Failed,
}

// This is an admission check, not a filesystem atomicity guarantee.
fn submit_if_same_shot<T>(expected: ShotStamp, observed: Option<ShotStamp>, submit: impl FnOnce() -> T) -> Option<T> {
    same_shot(Some(expected), observed).then(submit)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ShotDecodeLease {
    source: ShotSource,
    generation: u64,
    request: u64,
}

type ShotImage = Result<egui::ColorImage, String>;

enum DecodeResult {
    Thumb { lease: ShotDecodeLease, image: ShotImage },
    Full { lease: ShotDecodeLease, image: ShotImage },
}

pub struct Screenshots {
    rt: tokio::runtime::Handle,
    ctx: egui::Context,
    tx: mpsc::UnboundedSender<DecodeResult>,
    rx: mpsc::UnboundedReceiver<DecodeResult>,
    shots: Vec<ShotEntry>,
    scope: Option<Scope>,
    root: PathBuf,
    unavailable: bool,
    generation: u64,
    next_request: u64,
    view_epoch: Option<u64>,
    layout_stamp: Option<(u32, u32, u32)>,
    filter_app: Option<AppId>,
    filter_kind: Option<MediaKind>,
    sort: ShotSort,
    thumbs: VecDeque<(ShotSource, Option<TextureHandle>)>,
    in_flight: HashMap<PathBuf, ShotDecodeLease>,
    viewer: Option<PathBuf>,
    viewer_pending: Option<ShotDecodeLease>,
    viewer_decoded: Option<ShotDecodeLease>,
    crop_ticket: u64,
    viewer_tex: Option<(PathBuf, TextureHandle)>,
    viewer_err: Option<String>,
    confirm_delete: Option<ShotDeleteReview>,
}

impl Screenshots {
    pub fn new(rt: tokio::runtime::Handle, ctx: egui::Context) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        Self {
            rt,
            ctx,
            tx,
            rx,
            shots: Vec::new(),
            scope: None,
            root: PathBuf::new(),
            unavailable: false,
            generation: 0,
            next_request: 0,
            view_epoch: None,
            layout_stamp: None,
            filter_app: None,
            filter_kind: None,
            sort: ShotSort::Newest,
            thumbs: VecDeque::new(),
            in_flight: HashMap::new(),
            viewer: None,
            viewer_pending: None,
            viewer_decoded: None,
            crop_ticket: 0,
            viewer_tex: None,
            viewer_err: None,
            confirm_delete: None,
        }
    }

    fn reset(&mut self) {
        // A reset is the owner/album/visit boundary, not just a change of path.
        // The receiver and generation both fence late A → B → A replies.
        self.generation = self.generation.wrapping_add(1);
        (self.tx, self.rx) = mpsc::unbounded_channel();
        self.scope = None;
        self.view_epoch = None;
        self.layout_stamp = None;
        self.root.clear();
        self.shots.clear();
        self.thumbs.clear();
        self.in_flight.clear();
        self.confirm_delete = None;
        self.close_viewer();
    }

    fn backup_path(&self, path: &Path) -> bool {
        backup_path_is_current(&self.shots, self.filter_app, self.filter_kind, path, |path| {
            Self::current_stamp(&self.root, path)
        })
    }

    fn share_copy_path(&self, path: &Path) -> Option<String> {
        if !self.backup_path(path) {
            return None;
        }
        match local::media_manager::prepare_share_media(
            std::slice::from_ref(&self.root),
            path,
            ShareMediaAction::CopyFilePath,
        ) {
            Ok(ShareMediaOutcome::CopiedFilePath(p)) => Some(p),
            _ => None,
        }
    }

    fn share_open_folder(&self, path: &Path) -> Option<PathBuf> {
        if !self.backup_path(path) {
            return None;
        }
        match local::media_manager::prepare_share_media(
            std::slice::from_ref(&self.root),
            path,
            ShareMediaAction::OpenContainingFolder,
        ) {
            Ok(ShareMediaOutcome::ContainingFolder(dir)) => Some(dir),
            _ => None,
        }
    }

    fn owned_delete_scope(&self) -> Option<&Scope> {
        self.scope.as_ref().filter(|scope| !scope.shared && scope.owner.is_some()
            && scope.root == self.root && self.view_epoch.is_some())
    }

    fn delete_source_listed(&self, source: &ShotSource) -> bool {
        if self.owned_delete_scope().is_none() { return false; }
        let mut rows = self.shots.iter().filter(|entry| entry.path == source.path);
        let Some(row) = rows.next() else { return false };
        rows.next().is_none() && row.stamp == Some(source.stamp)
            && gallery_filter(self.filter_app, self.filter_kind).accepts(Some(row.app_id), row.kind, false)
    }

    fn can_delete(&self, source: &ShotSource) -> bool {
        self.delete_source_listed(source)
            && same_shot(Some(source.stamp), Self::current_stamp(&self.root, &source.path))
    }

    fn begin_delete(&self, displayed: &ShotEntry, opened_frame: u64) -> Option<ShotDeleteReview> {
        // The clicked card/viewer must provide its scanned stamp. Never take
        // the stamp of whatever happens to be at its path when clicked.
        let source = ShotSource { path: displayed.path.clone(), stamp: displayed.stamp? };
        let scope = self.owned_delete_scope()?.clone();
        if !self.can_delete(&source) { return None; }
        Some(ShotDeleteReview {
            thumbnail: sibling_thumbnail_source(&self.root, &source.path),
            source, name: displayed.name.clone(), scope, generation: self.generation,
            view_epoch: self.view_epoch?, filter_app: self.filter_app,
            filter_kind: self.filter_kind, opened_frame,
        })
    }

    fn delete_review_current(&self, review: &ShotDeleteReview) -> bool {
        self.owned_delete_scope() == Some(&review.scope)
            && self.generation == review.generation
            && self.view_epoch == Some(review.view_epoch)
            && self.filter_app == review.filter_app && self.filter_kind == review.filter_kind
            && self.delete_source_listed(&review.source)
    }

    fn take_delete_review(&mut self, displayed: &ShotDeleteReview) -> Option<ShotDeleteReview> {
        let review = self.confirm_delete.take()?;
        (review == *displayed && self.delete_review_current(&review)).then_some(review)
    }

    fn refresh_after_delete_mismatch(&mut self) {
        let epoch = self.view_epoch;
        if let Some(scope) = self.scope.clone() {
            self.reload(scope);
            self.view_epoch = epoch;
        } else {
            self.reset();
        }
        self.ctx.request_repaint();
    }

    fn delete_confirmed(&mut self, displayed: &ShotDeleteReview) -> ShotDeleteOutcome {
        // Retire the displayed consent before performing I/O, even on error.
        let Some(review) = self.take_delete_review(displayed) else { return ShotDeleteOutcome::Stale };
        let path = review.source.path.as_path();
        let Ok(opened) = Folder::image(&self.root, path) else { return ShotDeleteOutcome::Stale };
        let observed = opened.metadata().ok().and_then(|meta| shot_stamp(&meta));
        // Re-open immediately before the existing scoped delete. This checks
        // the original stamp and keeps the file handle alive, but the backend
        // still validates/unlinks a pathname: concurrent replacement between
        // this check and unlink is not atomically excluded.
        let outcome = submit_if_same_shot(review.source.stamp, observed, || {
            local::media_manager::delete_media_item(std::slice::from_ref(&self.root), path)
        });
        drop(opened);
        match outcome {
            None => ShotDeleteOutcome::Stale,
            Some(Err(_)) => ShotDeleteOutcome::Failed,
            Some(Ok(_)) => {
                if let Some(thumbnail) = &review.thumbnail {
                    remove_sibling_thumbnail(&self.root, path, thumbnail);
                }
                self.shots.retain(|s| s.path != path);
                self.forget_thumb(path);
                self.in_flight.remove(path);
                if self.viewer.as_deref() == Some(path) {
                    self.close_viewer();
                }
                ShotDeleteOutcome::Deleted
            }
        }
    }

    fn close_viewer(&mut self) {
        self.viewer_decoded = None;
        self.cancel_crop_copy();
        self.viewer = None;
        self.viewer_tex = None;
        self.viewer_err = None;
        self.viewer_pending = None;
    }

    fn reload(&mut self, scope: Scope) {
        self.reset();
        self.unavailable = false;
        if let Some((root, album)) = scope.album(|| directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust")
            .map(|dirs| dirs.config_dir().to_owned()).unwrap_or_else(client::store::config_dir)) {
            match scan(&root, &album, scope.shared) {
                Ok(shots) => self.shots = shots,
                Err(e) => self.unavailable = e.kind() != std::io::ErrorKind::NotFound || !root.is_dir(),
            }
            self.root = root;
        } else {
            self.unavailable = true;
        }
        self.scope = Some(scope);
    }

    fn current_stamp(root: &Path, path: &Path) -> Option<ShotStamp> {
        shot_stamp(&Folder::image(root, path).ok()?.metadata().ok()?)
    }

    fn entry_current(&self, shot: &ShotEntry) -> bool {
        same_shot(shot.stamp, Self::current_stamp(&self.root, &shot.path))
    }

    fn current_path(&self, path: &Path) -> bool {
        self.shots.iter().find(|shot| shot.path == path)
            .is_some_and(|shot| self.entry_current(shot))
    }

    fn decode_image_capped(root: &Path, path: &Path, expected: Option<ShotStamp>, size: (u32, u32)) -> Result<egui::ColorImage, String> {
        let file = Folder::image(root, path).map_err(|e| e.to_string())?;
        if !same_shot(expected, file.metadata().ok().and_then(|meta| shot_stamp(&meta))) {
            return Err("screenshot identity changed".into());
        }
        let image = Self::decode_file(file, Some(size));
        if !same_shot(expected, Self::current_stamp(root, path)) {
            return Err("screenshot moved or changed".into());
        }
        image
    }

    pub(crate) fn decode_file(file: std::fs::File, max_thumb: Option<(u32, u32)>) -> Result<egui::ColorImage, String> {
        let before = file.metadata().ok().and_then(|meta| shot_stamp(&meta))
            .ok_or("screenshot file identity unavailable")?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_SHOT_DIM);
        limits.max_image_height = Some(MAX_SHOT_DIM);
        limits.max_alloc = Some(MAX_SHOT_ALLOC);
        let reader = image::ImageReader::new(std::io::BufReader::new(&file))
            .with_guessed_format()
            .map_err(|e| e.to_string())?;
        let mut reader = reader;
        reader.limits(limits);
        let mut img = reader.decode().map_err(|e| e.to_string())?;
        if let Some((w, h)) = max_thumb {
            if img.width() > w || img.height() > h {
                img = img.thumbnail(w, h);
            }
        }
        let rgba = img.to_rgba8();
        let size = [rgba.width() as usize, rgba.height() as usize];
        if !same_shot(Some(before), file.metadata().ok().and_then(|meta| shot_stamp(&meta))) {
            return Err("screenshot changed during decode".into());
        }
        Ok(egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw()))
    }

    fn next_lease(&mut self, source: ShotSource) -> ShotDecodeLease {
        self.next_request = self.next_request.wrapping_add(1);
        ShotDecodeLease { source, generation: self.generation, request: self.next_request }
    }

    fn forget_thumb(&mut self, path: &Path) {
        self.thumbs.retain(|(key, _)| key.path != path);
    }

    fn use_thumb(&mut self, source: &ShotSource) -> Option<&Option<TextureHandle>> {
        let i = self.thumbs.iter().position(|(key, _)| key.path == source.path)?;
        let entry = self.thumbs.remove(i)?;
        if &entry.0 != source { return None; }
        self.thumbs.push_back(entry);
        self.thumbs.back().map(|(_, texture)| texture)
    }

    fn put_thumb(&mut self, source: ShotSource, texture: Option<TextureHandle>) {
        self.forget_thumb(&source.path);
        if self.thumbs.len() >= SHOT_THUMB_CACHE { self.thumbs.pop_front(); }
        self.thumbs.push_back((source, texture));
    }

    fn request_thumb(&mut self, source: &ShotSource) {
        if self.thumbs.iter().any(|(key, _)| key == source)
            || self.in_flight.contains_key(&source.path)
            || self.in_flight.len() >= SHOT_THUMB_WORKERS
        {
            return;
        }
        let Ok(slot) = SHOT_THUMB_SLOTS.try_acquire() else {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(50));
            return;
        };
        let lease = self.next_lease(source.clone());
        self.in_flight.insert(source.path.clone(), lease.clone());
        let root = self.root.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn_blocking(move || {
            if !tx.is_closed() {
                // Legacy sidecars have no authenticated binding to the current original.
                let image = Self::decode_image_capped(&root, &lease.source.path,
                    Some(lease.source.stamp), (420, 260));
                let _ = tx.send(DecodeResult::Thumb { lease, image });
            }
            drop(slot);
            ctx.request_repaint();
        });
    }

    fn request_full(&mut self) {
        if self.viewer_tex.is_some() || self.viewer_err.is_some() || self.viewer_pending.is_some() {
            return;
        }
        let Some(path) = self.viewer.clone() else { return; };
        let Some(stamp) = self.shots.iter().find(|s| s.path == path).and_then(|s| s.stamp) else {
            self.close_viewer();
            return;
        };
        let Ok(slot) = SHOT_FULL_SLOTS.try_acquire() else {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(50));
            return;
        };
        let lease = self.next_lease(ShotSource { path, stamp });
        self.viewer_pending = Some(lease.clone());
        let root = self.root.clone();
        let tx = self.tx.clone();
        let ctx = self.ctx.clone();
        self.rt.spawn_blocking(move || {
            if !tx.is_closed() {
                let image = Self::decode_image_capped(&root, &lease.source.path,
                    Some(lease.source.stamp), (1920, 1200));
                let _ = tx.send(DecodeResult::Full { lease, image });
            }
            drop(slot);
            ctx.request_repaint();
        });
    }

    fn drain_decoded(
        &mut self,
        ctx: &egui::Context,
        wanted: &[ShotSource],
        current: impl Fn(&ShotSource) -> bool,
    ) {
        // An offscreen request never becomes current again just because its
        // pathname comes back. Its running worker still owns its physical slot.
        self.in_flight.retain(|_, lease| wanted.contains(&lease.source));
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                DecodeResult::Thumb { lease, image } => {
                    if lease.generation != self.generation
                        || self.in_flight.get(&lease.source.path) != Some(&lease)
                    {
                        continue;
                    }
                    self.in_flight.remove(&lease.source.path);
                    if !current(&lease.source) { continue; }
                    let texture = image.ok().map(|im| ctx.load_texture("shot-thumb", im, TextureOptions::LINEAR));
                    self.put_thumb(lease.source, texture);
                    ctx.request_repaint();
                }
                DecodeResult::Full { lease, image } => {
                    if lease.generation != self.generation || self.viewer_pending.as_ref() != Some(&lease)
                        || self.viewer.as_ref() != Some(&lease.source.path)
                    {
                        continue;
                    }
                    self.viewer_pending = None;
                    if !current(&lease.source) {
                        self.close_viewer();
                        continue;
                    }
                    match image {
                        Ok(im) => {
                            let h = ctx.load_texture("shot-full", im, TextureOptions::LINEAR);
                            self.viewer_tex = Some((lease.source.path.clone(), h));
                            self.viewer_decoded = Some(lease);
                            self.viewer_err = None;
                        }
                        Err(_) => self.viewer_err = Some(t!("Preview unavailable").to_owned()),
                    }
                }
            }
        }
    }
}

// Keep an open handle while listing each directory. As in Big Picture, anchor
// every component below the configured root, including thumbnails, on Linux.
struct Folder {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    handle: std::fs::File,
}

impl Folder {
    fn open(root: &Path, path: &Path) -> std::io::Result<Self> {
        use std::io::ErrorKind::InvalidInput;
        let relative = path.strip_prefix(root).map_err(|_| InvalidInput)?;
        #[cfg(target_os = "linux")]
        use std::os::unix::fs::OpenOptionsExt;
        #[cfg(target_os = "linux")]
        let mut handle = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY).open(root)?;
        #[cfg(not(target_os = "linux"))]
        let mut cursor = root.to_owned();
        for part in relative.components() {
            let std::path::Component::Normal(name) = part else { return Err(InvalidInput.into()) };
            #[cfg(target_os = "linux")]
            {
                handle = std::fs::OpenOptions::new().read(true)
                    .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(Self::fd(&handle).join(name))?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                cursor.push(name);
                if !std::fs::symlink_metadata(&cursor)?.is_dir() { return Err(InvalidInput.into()); }
            }
        }
        Ok(Self {
            path: path.to_owned(),
            #[cfg(target_os = "linux")]
            handle,
        })
    }

    #[cfg(target_os = "linux")]
    fn fd(file: &std::fs::File) -> PathBuf {
        use std::os::fd::AsRawFd;
        PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
    }

    fn anchor(&self) -> PathBuf {
        #[cfg(target_os = "linux")]
        { Self::fd(&self.handle) }
        #[cfg(not(target_os = "linux"))]
        { self.path.clone() }
    }

    fn image(root: &Path, path: &Path) -> std::io::Result<std::fs::File> {
        use std::io::ErrorKind::InvalidInput;
        let parent = Self::open(root, path.parent().ok_or(InvalidInput)?)?;
        let entry = parent.anchor().join(path.file_name().ok_or(InvalidInput)?);
        if !std::fs::symlink_metadata(&entry)?.is_file() { return Err(InvalidInput.into()); }
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(target_os = "linux")]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        let file = opts.open(entry)?;
        if !file.metadata()?.is_file() { return Err(InvalidInput.into()); }
        Ok(file)
    }
}

fn scan(root: &Path, album: &Path, shared: bool) -> std::io::Result<Vec<ShotEntry>> {
    let base = Folder::open(root, album)?;
    let mut out = Vec::new();
    for game in std::fs::read_dir(base.anchor())? {
        let game = game?;
        if !game.file_type()?.is_dir() { continue; }
        let Some(app_id) = game.file_name().to_str().and_then(|s| s.parse::<AppId>().ok()) else { continue };
        let mut path = album.join(game.file_name());
        if !shared { path.push("screenshots"); }
        let dir = match Folder::open(root, &path) {
            Ok(dir) => dir,
            Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::InvalidInput) => continue,
            #[cfg(target_os = "linux")]
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP)) => continue,
            Err(e) => return Err(e),
        };
        for file in std::fs::read_dir(dir.anchor())? {
            let file = file?;
            if !file.file_type()?.is_file() { continue; }
            let path = dir.path.join(file.file_name());
            let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            let kind = match ext.as_str() {
                "jpg" | "jpeg" | "png" => MediaKind::Screenshot,
                "mp4" | "webm" | "mkv" => MediaKind::Clip,
                _ => continue,
            };
            let name = file.file_name().to_string_lossy().into_owned();
            let meta = file.metadata()?;
            let modified = meta.modified().ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
            let stamp = shot_stamp(&meta);
            out.push(ShotEntry { app_id, path, name, modified, stamp, kind });
        }
    }
    Ok(out)
}

impl Extension for Screenshots {
    fn manifest(&self) -> Manifest {
        Manifest {
            id: "screenshots",
            name: "Screenshots",
            author: "Aurora",
            description: "View, manage, and organize game screenshots",
            core: true,
            ..Manifest::DEFAULT
        }
    }

    fn pages(&self) -> Vec<PageSpec> {
        vec![PageSpec::new("screenshots", "Screenshots", icons::CAMERA).hidden().order(68)]
    }

    fn on_event(&mut self, event: &client::Event, _ctx: &mut Ctx) {
        if matches!(event, client::Event::LoggedOut { .. } | client::Event::LoggedIn { .. }) {
            self.reset();
        }
    }

    fn on_navigate(&mut self, _page: &str, arg: Option<&str>) {
        self.reset();
        self.filter_app = game_filter(arg);
    }

    fn page(&mut self, _page: &str, ui: &mut Ui, ctx: &mut Ctx) {
        let t = ctx.theme.clone();
        let owner = (client::store::preview_root().is_none()
            && ctx.state.phase == client::state::Phase::LoggedIn && ctx.state.account != "demo")
            .then_some(ctx.state.steam_id).filter(|id| model::account_id(*id) != 0);
        let shared = self.scope.as_ref().is_some_and(|s| s.owner == owner && s.shared);
        let scope = Scope::new(owner, &ctx.local.steam_root, shared);
        let epoch = ctx.state.launch_epoch;
        if self.scope.as_ref() != Some(&scope) || self.view_epoch != Some(epoch) {
            self.reload(scope);
            self.view_epoch = Some(epoch);
        }
        let viewport = ui.ctx().content_rect();
        let layout = (viewport.width().to_bits(), viewport.height().to_bits(), ui.ctx().pixels_per_point().to_bits());
        let layout_changed = self.layout_stamp.replace(layout).is_some_and(|old| old != layout);
        if layout_changed {
            self.confirm_delete = None;
            self.close_viewer();
        }
        if self.viewer.as_ref().is_some_and(|path| !self.current_path(path)) {
            self.close_viewer();
        }
        let mut thumb_wanted = Vec::new();
        let mut open_shot: Option<PathBuf> = None;
        let mut reload_now = false;
        let mut request_delete: Option<ShotEntry> = None;
        let frame_nr = ui.ctx().cumulative_frame_nr();

        egui::Frame::new().inner_margin(Margin::same(22)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(w::text_bold(format!("{}  {}", icons::CAMERA, t!("Screenshots")), 20.0, t.text));
                ui.add_space(10.0);
                w::pill(ui, t!("Local media only (never modifies Steam VDF)"), t.text_dim, t.surface);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if w::button(ui, &t, Some(icons::REFRESH), t!("Refresh"), w::Kind::Primary, w::Size::Sm).clicked() {
                        reload_now = true;
                    }
                });
            });
            ui.add_space(10.0);

            ui.horizontal_wrapped(|ui| {
                if w::chip(ui, &t, t!("Current account"), !shared).clicked() && shared {
                    self.reload(Scope::new(owner, &ctx.local.steam_root, false));
                }
                if owner.is_some() && w::chip(ui, &t, t!("Shared local screenshots"), shared).clicked() && !shared {
                    self.reload(Scope::new(owner, &ctx.local.steam_root, true));
                }
                ui.add_space(12.0);
                let previous_kind = self.filter_kind;
                if w::chip(ui, &t, t!("All media"), self.filter_kind.is_none()).clicked() {
                    self.filter_kind = None;
                }
                if w::chip(ui, &t, t!("Screenshots"), self.filter_kind == Some(MediaKind::Screenshot)).clicked() {
                    self.filter_kind = Some(MediaKind::Screenshot);
                }
                if w::chip(ui, &t, t!("Game clips"), self.filter_kind == Some(MediaKind::Clip)).clicked() {
                    self.filter_kind = Some(MediaKind::Clip);
                }
                if previous_kind != self.filter_kind {
                    self.confirm_delete = None;
                    self.close_viewer();
                }
            });
            if self.scope.as_ref().is_some_and(|s| s.shared) {
                ui.label(w::text(t!("These older screenshots have no account information. Open the folder to back them up manually."), 13.0, t.text_dim));
            }
            if self.unavailable {
                ui.label(w::text(t!("Screenshot folder unavailable. Check the account or storage and refresh."), 13.0, t.text_dim));
            }
            let previous = self.filter_app;
            let mut app_counts: BTreeMap<AppId, usize> = BTreeMap::new();
            for s in &self.shots {
                *app_counts.entry(s.app_id).or_insert(0) += 1;
            }
            ui.horizontal(|ui| {
                let selected_label = self
                    .filter_app
                    .map(|id| {
                        ctx.state
                            .app_name(id)
                            .map(String::from)
                            .unwrap_or_else(|| format!("App {id}"))
                    })
                    .unwrap_or_else(|| t!("All games").to_string());
                egui::ComboBox::from_id_salt("shot-app-filter")
                    .selected_text(w::text(selected_label, 13.0, t.text))
                    .width(240.0)
                    .show_ui(ui, |ui| {
                        if ui.selectable_label(self.filter_app.is_none(), t!("All games")).clicked() {
                            self.filter_app = None;
                        }
                        for (app_id, count) in app_counts {
                            let name = ctx
                                .state
                                .app_name(app_id)
                                .map(String::from)
                                .unwrap_or_else(|| format!("App {app_id}"));
                            if ui.selectable_label(self.filter_app == Some(app_id), format!("{name} ({count})")).clicked() {
                                self.filter_app = Some(app_id);
                            }
                        }
                    });
                ui.add_space(8.0);
                if w::chip(ui, &t, t!("Newest"), self.sort == ShotSort::Newest).clicked() {
                    self.sort = ShotSort::Newest;
                }
                if w::chip(ui, &t, t!("Oldest"), self.sort == ShotSort::Oldest).clicked() {
                    self.sort = ShotSort::Oldest;
                }
                if w::chip(ui, &t, t!("Name"), self.sort == ShotSort::Name).clicked() {
                    self.sort = ShotSort::Name;
                }
            });
            ui.add_space(12.0);

            if previous != self.filter_app {
                self.confirm_delete = None;
                self.close_viewer();
            }
            let visible = filter_entries(&self.shots, self.filter_app, self.filter_kind, self.sort);
            let allow_delete = self.owned_delete_scope().is_some();

            if self.unavailable { return; }
            if visible.is_empty() {
                w::empty(ui, &t, icons::CAMERA, t!("No screenshots yet"), t!("Take screenshots in-game with F12 or from the Shift+Tab overlay."));
                return;
            }

            let width = ui.available_width().max(1.0);
            let cols = ((width + 12.0) / 252.0).floor().max(1.0) as usize;
            let card_w = ((width - 12.0 * (cols as f32 - 1.0)) / cols as f32).clamp(1.0, 280.0);
            let inner_w = (card_w - 16.0).max(1.0);
            let img_h = (inner_w * 9.0 / 16.0).round().max(1.0);

            egui::ScrollArea::vertical().id_salt("shots-grid").auto_shrink([false, false]).show(ui, |ui| {
                for row in visible.chunks(cols) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 12.0;
                        for shot in row {
                            let game_name = ctx
                                .state
                                .app_name(shot.app_id)
                                .map(String::from)
                                .unwrap_or_else(|| format!("App {}", shot.app_id));
                            // Stable identity across game/name ties, rows, sort and scale.
                            let frame_resp = ui.push_id((shot.app_id, &shot.path, shot.stamp), |ui| egui::Frame::new()
                                .fill(t.surface)
                                .stroke(Stroke::new(1.0, t.border))
                                .corner_radius(t.corner_small())
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    ui.set_width(inner_w);
                                    let (img_rect, img_resp) = ui.allocate_exact_size(vec2(inner_w, img_h), Sense::click());
                                    if shot.kind == MediaKind::Clip {
                                        ui.painter().rect_filled(img_rect, CornerRadius::same(4), t.raised);
                                        ui.painter().text(
                                            img_rect.center(),
                                            egui::Align2::CENTER_CENTER,
                                            format!("{}  {}", icons::PLAY, t!("Game clips")),
                                            w::font_semibold(14.0),
                                            t.accent,
                                        );
                                        if img_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                            if let Some(dir) = self.share_open_folder(&shot.path) {
                                                let _ = open::that_detached(dir);
                                            } else {
                                                ctx.toast(t!("The library changed. Review your selection and try again."));
                                            }
                                        }
                                    } else if ui.is_rect_visible(img_rect) {
                                        let source = shot.stamp.filter(|_| self.entry_current(shot))
                                            .map(|stamp| ShotSource { path: shot.path.clone(), stamp });
                                        if let Some(source) = &source {
                                            thumb_wanted.push(source.clone());
                                        } else {
                                            self.forget_thumb(&shot.path);
                                        }
                                        let thumbnail = source.as_ref().and_then(|key| self.use_thumb(key));
                                        match thumbnail {
                                            Some(Some(tex)) => {
                                                ui.painter().rect_filled(img_rect, CornerRadius::same(4), t.raised);
                                                let ts = tex.size_vec2();
                                                let scale = (img_rect.width() / ts.x.max(1.0)).min(img_rect.height() / ts.y.max(1.0)).min(1.0);
                                                let dst = Rect::from_center_size(img_rect.center(), ts * scale);
                                                ui.painter().image(
                                                    tex.id(),
                                                    dst,
                                                    Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                                                    Color32::WHITE,
                                                );
                                            }
                                            Some(None) => {
                                                ui.painter().text(img_rect.center(), egui::Align2::CENTER_CENTER, t!("Preview unavailable"), w::font(13.0), t.text_dim);
                                            }
                                            None if source.is_none() => {
                                                ui.painter().text(img_rect.center(), egui::Align2::CENTER_CENTER, t!("Preview unavailable"), w::font(13.0), t.text_dim);
                                            }
                                            None => {
                                                w::skeleton(ui, &t, img_rect, CornerRadius::same(4));
                                            }
                                        }
                                        if source.is_some() && !layout_changed && img_resp.on_hover_cursor(egui::CursorIcon::ZoomIn).clicked() {
                                            open_shot = Some(shot.path.clone());
                                        }
                                    }
                                    ui.add_space(6.0);
                                    ui.add(egui::Label::new(w::text_semibold(&game_name, 13.0, t.text)).truncate());
                                    ui.horizontal(|ui| {
                                        let when = if shot.modified > 0 { ui::date(shot.modified) } else { shot.name.clone() };
                                        ui.add(egui::Label::new(w::text(when, 11.5, t.text_dim)).truncate());
                                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                            if allow_delete && w::icon_button(ui, &t, icons::TRASH, t!("Delete"), false, 0).clicked() {
                                                request_delete = Some(shot.clone());
                                            }
                                            if w::icon_button(ui, &t, icons::COPY, t!("Copy path"), false, 0).clicked() {
                                                if let Some(p) = self.share_copy_path(&shot.path) {
                                                    ui.ctx().copy_text(p);
                                                    ctx.toast(t!("Screenshot path copied"));
                                                } else {
                                                    ctx.toast(t!("The library changed. Review your selection and try again."));
                                                }
                                            }
                                            if w::icon_button(ui, &t, icons::FOLDER, t!("Open folder"), false, 0).clicked() {
                                                if let Some(dir) = self.share_open_folder(&shot.path) {
                                                    let _ = open::that_detached(dir);
                                                } else {
                                                    ctx.toast(t!("The library changed. Review your selection and try again."));
                                                }
                                            }
                                        });
                                    });
                                })
                                .response).inner;
                            if frame_resp.hovered() {
                                ui.painter().rect_stroke(frame_resp.rect, t.corner_small(), Stroke::new(1.5, t.accent), egui::StrokeKind::Inside);
                            }
                        }
                    });
                    ui.add_space(12.0);
                }
            });
        });

        if !reload_now && !layout_changed && self.confirm_delete.is_none()
            && let Some(shot) = request_delete
        {
            if let Some(review) = self.begin_delete(&shot, frame_nr) {
                self.confirm_delete = Some(review);
            } else {
                reload_now = true;
                ctx.toast(t!("The library changed. Review your selection and try again."));
            }
        }

        if reload_now {
            if let Some(scope) = self.scope.clone() { self.reload(scope); }
            ui.ctx().request_repaint();
        } else {
            if let Some(path) = open_shot.filter(|p| visible(&self.shots, self.filter_app, self.filter_kind, p) && self.current_path(p)) {
                self.close_viewer();
                self.viewer = Some(path);
            }
            // At this point the actual scrolled viewport is known. Validate
            // the launch stamp before allocating any finished texture.
            let root = self.root.clone();
            self.drain_decoded(ui.ctx(), &thumb_wanted, |source| {
                Self::current_stamp(&root, &source.path) == Some(source.stamp)
            });
            self.request_full();
            for source in &thumb_wanted { self.request_thumb(source); }
        }

        // Confirm-gated local delete modal (Cancel is first and default-focused).
        if let Some(review) = self.confirm_delete.clone() {
            let opened_frame = review.opened_frame;
            let mut cancel = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let mut confirm = false;
            let modal_id = egui::Id::unique(("shot-delete-confirm", opened_frame, review.generation,
                &review.source.path, review.source.stamp));
            let modal = ui::widgets::modal(ui.ctx(), modal_id).show(ui.ctx(), |ui| {
                ui.set_width(440.0);
                ui.label(w::text(icons::TRASH, 26.0, t.danger));
                ui.label(w::text_bold(t!("Delete this screenshot?"), 18.0, t.text));
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(&review.name, 13.5, t.text)).truncate());
                ui.add(egui::Label::new(w::text(t!("This permanently deletes the screenshot file from this device."), 13.0, t.text_dim)).wrap());
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    let cancel_btn = w::button(ui, &t, None, t!("Cancel"), w::Kind::Secondary, w::Size::Md);
                    if frame_nr == opened_frame {
                        cancel_btn.request_focus();
                    }
                    if cancel_btn.clicked() {
                        cancel = true;
                    }
                    if w::button(ui, &t, Some(icons::TRASH), t!("Confirm delete"), w::Kind::Danger, w::Size::Md).clicked() {
                        confirm = true;
                    }
                });
            });
            if cancel || modal.should_close() {
                self.confirm_delete = None;
            } else if !self.delete_review_current(&review) {
                self.refresh_after_delete_mismatch();
                ctx.toast(t!("The library changed. Review your selection and try again."));
            } else if confirm && frame_nr > opened_frame
                && ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard()
            {
                match self.delete_confirmed(&review) {
                    ShotDeleteOutcome::Deleted => ctx.toast(t!("Screenshot deleted")),
                    ShotDeleteOutcome::Stale => {
                        self.refresh_after_delete_mismatch();
                        ctx.toast(t!("The library changed. Review your selection and try again."));
                    }
                    ShotDeleteOutcome::Failed => {
                        self.refresh_after_delete_mismatch();
                        ctx.toast(t!("Couldn't delete screenshot"));
                    }
                }
            }
        }

        // Lightbox preview modal
        if let Some(view_path) = self.viewer.clone() {
            let mut close = ui.input(|i| i.key_pressed(egui::Key::Escape));
            let mut lightbox_delete: Option<ShotEntry> = None;
            let displayed = self.shots.iter().find(|shot| shot.path == view_path).cloned();
            let allow_delete = self.owned_delete_scope().is_some() && self.confirm_delete.is_none();
            let width = (viewport.width() - 48.0).clamp(1.0, 820.0);
            let height = (viewport.height() - 160.0).clamp(1.0, 480.0);
            ui::widgets::modal(ui.ctx(), egui::Id::unique("screenshot-viewer-modal")).show(ui.ctx(), |ui| {
                ui.set_width(width);
                let name = view_path.file_name().unwrap_or_default().to_string_lossy().into_owned();
                ui.add(egui::Label::new(w::text_semibold(&name, 14.5, t.text)).truncate());
                ui.horizontal_wrapped(|ui| {
                        if w::button(ui, &t, Some(icons::X), t!("Close"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            close = true;
                        }
                        if allow_delete && w::button(ui, &t, Some(icons::TRASH), t!("Delete"), w::Kind::Danger, w::Size::Sm).clicked() {
                            lightbox_delete = displayed.clone();
                        }
                        if w::button(ui, &t, Some(icons::COPY), t!("Copy path"), w::Kind::Secondary, w::Size::Sm).clicked() {
                            if let Some(p) = self.share_copy_path(&view_path) {
                                ui.ctx().copy_text(p);
                                ctx.toast(t!("Screenshot path copied"));
                            } else {
                                ctx.toast(t!("The library changed. Review your selection and try again."));
                            }
                        }
                        if w::button(ui, &t, Some(icons::FOLDER), t!("Open folder"), w::Kind::Primary, w::Size::Sm).clicked() {
                            if let Some(dir) = self.share_open_folder(&view_path) {
                                let _ = open::that_detached(dir);
                            } else {
                                ctx.toast(t!("The library changed. Review your selection and try again."));
                            }
                        }
                });
                ui.add_space(4.0);
                ui.add(egui::Label::new(w::text(view_path.display().to_string(), 11.5, t.text_dim)).truncate());
                ui.add_space(6.0);
                let (rect, _) = ui.allocate_exact_size(vec2(width, height), Sense::hover());
                match &self.viewer_tex {
                    Some((p, tex)) if *p == view_path => {
                        let ts = tex.size_vec2();
                        let scale = (rect.width() / ts.x.max(1.0)).min(rect.height() / ts.y.max(1.0)).min(1.0);
                        let sz = ts * scale;
                        let dst = Rect::from_center_size(rect.center(), sz);
                        ui.painter().image(
                            tex.id(),
                            dst,
                            Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
                            Color32::WHITE,
                        );
                    }
                    _ => {
                        if let Some(err) = &self.viewer_err {
                            ui.painter().text(rect.center(), egui::Align2::CENTER_CENTER, err, w::font(13.0), t.danger);
                        } else {
                            ui.put(Rect::from_center_size(rect.center(), vec2(32.0, 32.0)), egui::Spinner::new().size(28.0).color(t.accent));
                        }
                    }
                }
            });
            if !close && self.confirm_delete.is_none() && let Some(shot) = lightbox_delete {
                if let Some(review) = self.begin_delete(&shot, frame_nr) {
                    self.confirm_delete = Some(review);
                } else {
                    self.refresh_after_delete_mismatch();
                    ctx.toast(t!("The library changed. Review your selection and try again."));
                }
            }
            if close {
                self.close_viewer();
            }
        }
    }
}

#[cfg(test)]
mod screenshot_scope_tests {
    use super::*;

    fn base() -> PathBuf {
        if cfg!(windows) { "D:/fixture".into() } else { "/fixture".into() }
    }

    #[test]
    fn wave3_visible_actions_agree_with_gallery_after_a_filter_change() {
        let make = |id, name: &str, kind| ShotEntry {
            app_id: id, name: name.into(), path: base().join(id.to_string()).join(name), modified: 10, stamp: None, kind,
        };
        let rows = [make(42, "a.png", MediaKind::Screenshot), make(42, "b.mp4", MediaKind::Clip),
            make(43, "a.png", MediaKind::Screenshot)];
        for app in [None, Some(42), Some(43)] {
            for kind in [None, Some(MediaKind::Clip), Some(MediaKind::Screenshot)] {
                for order in [ShotSort::Newest, ShotSort::Oldest, ShotSort::Name] {
                    let displayed = filter_entries(&rows, app, kind, order);
                    for entry in &rows {
                        assert_eq!(visible(&rows, app, kind, &entry.path), displayed.contains(entry));
                    }
                    let reversed: Vec<_> = rows.iter().rev().cloned().collect();
                    assert_eq!(displayed, filter_entries(&reversed, app, kind, order));
                }
            }
        }
    }

    #[test]
    fn w53_m28v_local_backup_requires_the_current_visible_media_receipt() {
        let source = fixture_shot();
        let path = &source.path;
        let row = ShotEntry {
            app_id: 42, name: "same-name.png".into(), path: path.clone(), modified: 10,
            stamp: Some(source.stamp), kind: MediaKind::Screenshot,
        };
        let rows = std::slice::from_ref(&row);
        let approve = |file: &Path| {
            assert_eq!(file, path);
            Some(source.stamp)
        };
        assert!(backup_path_is_current(rows, Some(42), Some(MediaKind::Screenshot), path, approve));
        assert!(!backup_path_is_current(rows, Some(42), None, path, |_| None));

        // Refresh returns a new receipt for the same name. The old row no
        // longer authorizes an action even though there is still a file.
        let next = ShotStamp {
            len: source.stamp.len + 1,
            ..source.stamp
        };
        assert!(!backup_path_is_current(rows, Some(42), None, path, |_| Some(next)));
        let refreshed = ShotEntry { stamp: Some(next), ..row.clone() };
        assert!(backup_path_is_current(&[refreshed.clone()], Some(42), None, path, |_| Some(next)));

        for (app, kind) in [(Some(43), None), (None, Some(MediaKind::Clip))] {
            assert!(!backup_path_is_current(rows, app, kind, path, |_| panic!("hidden row")));
        }
        assert!(!backup_path_is_current(&[row, refreshed], None, None, path, |_| panic!("ambiguous row")));
    }

    #[test]
    fn only_the_selected_account_is_addressable() {
        for invalid in [None, Some(0), Some(1u64 << 32)] {
            assert!(Scope::new(invalid, &base(), false).album(|| panic!()).is_none());
            assert!(Scope::new(invalid, &base(), true).album(|| panic!()).is_none());
        }
        assert!(Scope::new(Some(7), Path::new("relative"), false).album(|| panic!()).is_none());
        for id in [7, 19] {
            let scope = Scope::new(Some((1u64 << 32) + id), &base(), false);
            let (_, path) = scope.album(|| panic!()).unwrap();
            assert_eq!(path, base().join(format!("userdata/{id}/760/remote")));
        }
    }

    #[test]
    fn shared_legacy_is_explicit_and_keeps_the_game_filter() {
        let normal = Scope::new(Some(7), &base(), false);
        let local = Scope::new(Some(7), &base(), true);
        assert_ne!(normal, local);
        let (_, folder) = local.album(|| base().join("config")).unwrap();
        let path = folder.join("42/photo.png");
        assert_eq!(path, base().join("config/screenshots/42/photo.png"));
        let shots = [ShotEntry { app_id: 42, name: "photo.png".into(), path: path.clone(), modified: 0, stamp: None, kind: MediaKind::Screenshot }];
        assert!(visible(&shots, game_filter(Some(" 42 ")), None, &path));
        assert!(!visible(&shots, game_filter(Some("43")), None, &path));
        assert!(!visible(&shots, None, None, &base().join("elsewhere/photo.png")));
        assert!(visible(&shots, None, None, &path));
    }

    #[test]
    fn filter_entries_separates_all_screenshots_and_clips_via_media_manager() {
        let shots = [
            ShotEntry { app_id: 42, name: "a.png".into(), path: base().join("42/a.png"), modified: 100, stamp: None, kind: MediaKind::Screenshot },
            ShotEntry { app_id: 42, name: "b.mp4".into(), path: base().join("42/b.mp4"), modified: 200, stamp: None, kind: MediaKind::Clip },
            ShotEntry { app_id: 730, name: "c.jpg".into(), path: base().join("730/c.jpg"), modified: 150, stamp: None, kind: MediaKind::Screenshot },
        ];
        let all = filter_entries(&shots, None, None, ShotSort::Newest);
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].name, "b.mp4");

        let only_shots = filter_entries(&shots, None, Some(MediaKind::Screenshot), ShotSort::Name);
        assert_eq!(only_shots.len(), 2);
        assert!(only_shots.iter().all(|s| s.kind == MediaKind::Screenshot));

        let only_clips = filter_entries(&shots, Some(42), Some(MediaKind::Clip), ShotSort::Newest);
        assert_eq!(only_clips.len(), 1);
        assert_eq!(only_clips[0].name, "b.mp4");
    }

    #[test]
    fn shared_legacy_screenshots_are_strictly_read_only_and_owned_delete_works() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        // This pre-existing filesystem regression is confined to a unique
        // synthetic temp fixture, never any actual album or fixed pathname.
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_owned();
        let dir = root.join("userdata/7/760/remote/42/screenshots");
        let thumbs = dir.join("thumbnails");
        std::fs::create_dir_all(&thumbs).unwrap();
        let shot = dir.join("20261217120000_1.png");
        let thumb = thumbs.join("20261217120000_1.png");
        std::fs::write(&shot, b"fake-png").unwrap();
        std::fs::write(&thumb, b"fake-thumb").unwrap();

        let mut gallery = Screenshots::new(rt.handle().clone(), egui::Context::default());
        gallery.root = root.clone();
        gallery.view_epoch = Some(1);
        let stamp = Screenshots::current_stamp(&root, &shot).unwrap();
        let source = ShotSource { path: shot.clone(), stamp };
        let displayed = ShotEntry {
            app_id: 42,
            name: "20261217120000_1.png".into(),
            path: shot.clone(),
            modified: 100,
            stamp: Some(stamp),
            kind: MediaKind::Screenshot,
        };
        gallery.shots = vec![displayed.clone()];

        // Shared scope MUST refuse deletion even when the exact file exists.
        gallery.scope = Some(Scope::new(Some(7), &root, true));
        assert!(!gallery.can_delete(&source));
        assert!(gallery.begin_delete(&displayed, 3).is_none());
        assert!(shot.exists() && thumb.exists());

        // Owned scope allows validated local share and confirm-gated delete.
        gallery.scope = Some(Scope::new(Some(7), &root, false));
        assert!(gallery.share_copy_path(&shot).is_some());
        assert!(gallery.can_delete(&source));
        let review = gallery.begin_delete(&displayed, 4).unwrap();
        assert_eq!(review.source, source);
        assert_eq!(review.thumbnail.as_ref().map(|s| &s.path), Some(&thumb));
        // Even a real owned ticket loses authority when switching to shared.
        gallery.confirm_delete = Some(review.clone());
        gallery.scope = Some(Scope::new(Some(7), &root, true));
        assert_eq!(gallery.delete_confirmed(&review), ShotDeleteOutcome::Stale);
        assert!(shot.exists() && thumb.exists());

        gallery.scope = Some(Scope::new(Some(7), &root, false));
        let review = gallery.begin_delete(&displayed, 5).unwrap();
        gallery.confirm_delete = Some(review.clone());
        assert_eq!(gallery.delete_confirmed(&review), ShotDeleteOutcome::Deleted);
        assert!(!shot.exists());
        assert!(!thumb.exists());
        assert!(gallery.shots.is_empty());
        assert_eq!(gallery.delete_confirmed(&review), ShotDeleteOutcome::Stale);
    }

    #[test]
    fn old_decodes_cannot_return_after_switch_refresh_or_navigation() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut gallery = Screenshots::new(rt.handle().clone(), ctx.clone());
        let source = fixture_shot();
        gallery.viewer = Some(source.path.clone());
        let lease = gallery.next_lease(source.clone());
        gallery.in_flight.insert(source.path.clone(), lease.clone());
        gallery.put_thumb(source.clone(), None);
        let old = gallery.tx.clone();
        gallery.reset();
        gallery.reset();
        assert!(old.send(DecodeResult::Thumb { lease: lease.clone(), image: Err(String::new()) }).is_err());
        assert!(gallery.viewer.is_none() && gallery.thumbs.is_empty() && gallery.in_flight.is_empty());
        gallery.viewer = Some(source.path.clone());
        gallery.viewer_pending = Some(gallery.next_lease(source));
        gallery.tx.send(DecodeResult::Full { lease, image: Err(String::new()) }).unwrap();
        gallery.drain_decoded(&ctx, &[], |_| true);
        assert!(gallery.viewer_err.is_none() && gallery.viewer_pending.is_some());
    }

    fn fixture_shot() -> ShotSource {
        ShotSource {
            path: base().join("synthetic.png"),
            stamp: ShotStamp {
                len: 8, modified: std::time::UNIX_EPOCH, created: None,
                #[cfg(unix)]
                inode: (1, 2, 3, 4),
            },
        }
    }

    #[test]
    fn w52_desktop_late_thumb_replies_never_replace_the_current_texture() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut gallery = Screenshots::new(rt.handle().clone(), ctx.clone());
        let old = fixture_shot();
        let mut new = old.clone();
        new.stamp.len += 1;
        let stale = gallery.next_lease(old);
        let fresh = gallery.next_lease(new.clone());
        gallery.in_flight.insert(new.path.clone(), fresh.clone());
        let blue = || Ok(egui::ColorImage::filled([2, 2], Color32::BLUE));
        gallery.tx.send(DecodeResult::Thumb { lease: fresh, image: blue() }).unwrap();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            gallery.drain_decoded(ui.ctx(), std::slice::from_ref(&new), |key| key == &new);
        });
        let id = textures.with_frame(&mut out, |frame, output| {
            let id = gallery.use_thumb(&new).unwrap().as_ref().unwrap().id();
            assert!(output.textures_delta.set.iter().any(|(updated, _)| *updated == id));
            assert_eq!(
                frame.image(id).expect("fresh thumbnail must be resident").pixels.as_slice(),
                &[Color32::BLUE; 4],
            );
            id
        });

        for late in [Err("synthetic late failure".to_owned()),
            Ok(egui::ColorImage::filled([2, 2], Color32::RED))]
        {
            gallery.tx.send(DecodeResult::Thumb { lease: stale.clone(), image: late }).unwrap();
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                gallery.drain_decoded(ui.ctx(), std::slice::from_ref(&new), |_| panic!("stale source probed"));
            });
            textures.with_frame(&mut out, |frame, output| {
                assert_eq!(gallery.use_thumb(&new).unwrap().as_ref().unwrap().id(), id);
                assert!(!output.textures_delta.set.iter().any(|(updated, _)| *updated == id));
                assert!(!output.textures_delta.free.contains(&id));
                assert_eq!(
                    frame.image(id).expect("current thumbnail must stay resident").pixels.as_slice(),
                    &[Color32::BLUE; 4],
                );
            });
        }
    }

    #[test]
    fn w52_desktop_scroll_revokes_pending_and_bounds_the_lru() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let ctx = egui::Context::default();
        let mut gallery = Screenshots::new(rt.handle().clone(), ctx.clone());
        let source = fixture_shot();
        let lease = gallery.next_lease(source.clone());
        gallery.in_flight.insert(source.path.clone(), lease.clone());
        gallery.drain_decoded(&ctx, &[], |_| panic!("offscreen source probed"));
        assert!(gallery.in_flight.is_empty());
        gallery.tx.send(DecodeResult::Thumb {
            lease, image: Ok(egui::ColorImage::filled([2, 2], Color32::RED)),
        }).unwrap();
        gallery.drain_decoded(&ctx, std::slice::from_ref(&source), |_| panic!("revoked source probed"));
        assert!(gallery.thumbs.is_empty());
        for n in 0..(SHOT_THUMB_CACHE + 5) {
            let mut key = source.clone();
            key.path = base().join(format!("fixture-{n}.png"));
            gallery.put_thumb(key, None);
        }
        assert_eq!(gallery.thumbs.len(), SHOT_THUMB_CACHE);
        assert_eq!(gallery.thumbs.front().unwrap().0.path, base().join("fixture-5.png"));
    }

    #[test]
    fn w37_shot_stamp_rejects_missing_and_replacement_with_same_visible_time() {
        use std::time::{Duration, UNIX_EPOCH};
        let initial = ShotStamp { len: 12, modified: UNIX_EPOCH + Duration::from_secs(2),
            created: Some(UNIX_EPOCH),
            #[cfg(unix)]
            inode: (1, 2, 3, 4),
        };
        let changed = ShotStamp { len: 13, ..initial };
        let replaced = ShotStamp { created: Some(UNIX_EPOCH + Duration::from_secs(1)),
            #[cfg(unix)]
            inode: (1, 5, 3, 4),
            ..initial };
        assert!(same_shot(Some(initial), Some(initial)));
        assert!(!same_shot(Some(initial), Some(changed)));
        assert!(!same_shot(Some(initial), Some(replaced)));
        assert!(!same_shot(Some(initial), None));
        assert!(!same_shot(None, None));
        let a = egui::Id::new((42u32, base().join("42/same.jpg"), Some(initial)));
        let b = egui::Id::new((43u32, base().join("43/same.jpg"), Some(initial)));
        let c = egui::Id::new((42u32, base().join("42/same.jpg"), Some(replaced)));
        assert_ne!(a, b);
        assert_ne!(a, c);

        // Same path, visible second, and byte count are not sufficient to
        // enter the existing deletion backend. Use an inert submit closure.
        let mut submitted = 0;
        for observed in [None, Some(changed), Some(replaced)] {
            assert_eq!(submit_if_same_shot(initial, observed, || { submitted += 1; true }), None);
        }
        assert_eq!(submitted, 0);
        assert_eq!(submit_if_same_shot(initial, Some(initial), || { submitted += 1; true }), Some(true));
        assert_eq!(submitted, 1);
    }

    #[test]
    fn w52_screenshot_delete_receipt_is_one_shot_and_rejects_replaced_scope_or_stamp() {
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let initial = fixture_shot();
        let replacement = ShotStamp {
            // Name, display seconds and length stay the same, but identity differs.
            created: Some(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1)),
            #[cfg(unix)]
            inode: (1, 8, 3, 4),
            ..initial.stamp
        };
        let root = base();
        let scope = Scope::new(Some(7), &root, false);
        let row = ShotEntry {
            app_id: 42, name: "synthetic.png".into(), path: initial.path.clone(),
            modified: 0, stamp: Some(initial.stamp), kind: MediaKind::Screenshot,
        };
        let review = ShotDeleteReview {
            source: initial.clone(), name: row.name.clone(), scope: scope.clone(),
            generation: 11, view_epoch: 7, filter_app: None, filter_kind: None,
            opened_frame: 20, thumbnail: None,
        };
        let make = || {
            let mut gallery = Screenshots::new(rt.handle().clone(), egui::Context::default());
            gallery.root = root.clone();
            gallery.scope = Some(scope.clone());
            gallery.generation = review.generation;
            gallery.view_epoch = Some(review.view_epoch);
            gallery.shots = vec![row.clone()];
            gallery.confirm_delete = Some(review.clone());
            gallery
        };

        // Replaced between the displayed receipt and the immediate reopen.
        // The pure admission path must consume, but never call a delete.
        let mut gallery = make();
        let armed = gallery.take_delete_review(&review).unwrap();
        assert!(gallery.confirm_delete.is_none());
        assert_eq!(submit_if_same_shot(armed.source.stamp, Some(replacement),
            || panic!("replacement would be deleted")), None::<()>);
        assert!(gallery.take_delete_review(&review).is_none());
        // The exact original identity is admitted once.
        let mut gallery = make();
        let armed = gallery.take_delete_review(&review).unwrap();
        assert_eq!(submit_if_same_shot(armed.source.stamp, Some(initial.stamp), || "synthetic dispatch"),
            Some("synthetic dispatch"));
        assert!(gallery.take_delete_review(&review).is_none());

        // Replaced in the list, absent/duplicate row, scope, owner, epoch,
        // generation, or filter all revoke the ticket before any I/O.
        for invalidate in 0..10 {
            let mut gallery = make();
            match invalidate {
                0 => gallery.shots[0].stamp = Some(replacement),
                1 => gallery.shots[0].stamp = None,
                2 => gallery.shots.clear(),
                3 => gallery.shots.push(row.clone()),
                4 => gallery.scope = Some(Scope::new(Some(7), &root, true)),
                5 => gallery.scope = Some(Scope::new(Some(19), &root, false)),
                6 => gallery.generation += 1,
                7 => gallery.view_epoch = Some(8),
                8 => gallery.filter_app = Some(42), // still visible, but changed review context
                9 => gallery.filter_kind = Some(MediaKind::Screenshot),
                _ => unreachable!(),
            }
            assert!(gallery.take_delete_review(&review).is_none(), "stale review variant {invalidate}");
            assert!(gallery.confirm_delete.is_none());
        }

        let mut gallery = make();
        let mut another = review.clone();
        another.opened_frame += 1;
        gallery.confirm_delete = Some(another);
        assert!(gallery.take_delete_review(&review).is_none(), "old modal cannot submit newer receipt");
        assert!(gallery.confirm_delete.is_none());

        let thumb = sibling_thumbnail_path(&initial.path).unwrap();
        assert_eq!(thumb, root.join("thumbnails/synthetic.png"));
        // The same pure stamp guard is used for a reviewed thumbnail;
        // no actual fixture paths are accessed in this test.
        assert_eq!(submit_if_same_shot(initial.stamp, None, || panic!("absent thumbnail")), None::<()>);
    }

    #[test]
    fn screenshots_manager_is_local_only_and_never_auto_uploads() {
        assert!(!client::ingame::AUTO_UPLOAD_SCREENSHOTS);
        assert!(!client::ingame::may_upload_screenshot(client::ingame::ScreenshotUploadPolicy::LocalOnly));
    }
}
