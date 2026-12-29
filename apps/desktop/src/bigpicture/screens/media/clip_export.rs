//! Steam Media full-clip local copy. No trim, transcode, cloud transfer or library publication.
use super::*;
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::steam_ui::primitives::{SpButtonKind, sp_button};
use sha2::{Digest, Sha256};
use std::ffi::{CString, OsStr};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::FromRawFd;
use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
use std::sync::atomic::{AtomicU8, AtomicU64};

const CHUNK: usize = 256 * 1024;
const MAX_BYTES: u64 = 64 << 30;
const COPY_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const PICK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const PICK_FRESH: Duration = Duration::from_secs(30);
const PULSE_MAX_MS: u64 = 750;
static BUSY: AtomicBool = AtomicBool::new(false);

struct Slot;

impl Slot {
    fn try_acquire() -> Option<Arc<Self>> {
        BUSY.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok().map(|_| Arc::new(Self))
    }
}
impl Drop for Slot {
    fn drop(&mut self) { BUSY.store(false, Ordering::Release); }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Outcome {
    Saved,
    Cancelled,
    Busy,
    SourceChanged,
    BadTarget,
    TargetExists,
    UnsupportedTarget,
    NoSpace,
    CopyFailed,
    TooLarge,
    Unconfirmed,
}

impl Outcome {
    fn message(self) -> &'static str {
        match self {
            Self::Saved => t!("Full clip copy saved"),
            Self::Cancelled => t!("Clip copy cancelled"),
            Self::Busy => t!("Another clip copy is still closing"),
            Self::SourceChanged => t!("Clip source changed before export"),
            Self::BadTarget => t!("Choose a different local folder and a matching file extension"),
            Self::TargetExists => t!("A file already exists at this destination"),
            Self::UnsupportedTarget => t!("This destination does not support a safe local copy"),
            Self::NoSpace => t!("Not enough space or quota at the destination"),
            Self::CopyFailed => t!("Unable to save the clip copy"),
            Self::TooLarge => t!("This clip exceeds the 64 GiB copy limit"),
            Self::Unconfirmed => t!("Could not verify the copy. Check the destination."),
        }
    }
}

struct Permit {
    clock: Instant,
    pulse: AtomicU64,
    state: AtomicU8,
    bytes: AtomicU64,
    staged: AtomicBool,
}

impl Permit {
    const OPEN: u8 = 0;
    const CANCELLED: u8 = 1;
    const CLAIMED: u8 = 2;

    fn new() -> Self {
        Self { clock: Instant::now(), pulse: AtomicU64::new(0),
            state: AtomicU8::new(Self::OPEN), bytes: AtomicU64::new(0), staged: AtomicBool::new(false) }
    }
    fn now(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX).saturating_add(1)
    }
    fn pulse(&self) { self.pulse.store(self.now(), Ordering::Release); }
    fn fresh(now: u64, pulse: u64) -> bool {
        pulse != 0 && now.checked_sub(pulse).is_some_and(|age| age <= PULSE_MAX_MS)
    }
    fn open(&self) -> bool { self.state.load(Ordering::Acquire) == Self::OPEN }
    fn live(&self) -> bool {
        let seen = self.pulse.load(Ordering::Acquire);
        Self::fresh(self.now(), seen) && self.open()
    }
    fn cancel(&self) -> bool {
        self.state.compare_exchange(Self::OPEN, Self::CANCELLED,
            Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
    fn claim_at(&self, now: u64) -> bool {
        Self::fresh(now, self.pulse.load(Ordering::Acquire))
            && self.state.compare_exchange(Self::OPEN, Self::CLAIMED,
            Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
    fn claim(&self) -> bool { self.claim_at(self.now()) }
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    scope: MediaD01Scope,
    steam_root: PathBuf,
    media_root: PathBuf,
    path: PathBuf,
    stamp: FileStamp,
    app: AppId,
}

struct Source {
    key: Key,
    dir: Arc<File>,
}

impl Source {
    fn project(gallery: &Gallery, app: &SteamApp, scope: MediaD01Scope) -> Option<Self> {
        if scope.owner == 0 || scope.login == 0 || scope.visit == 0 || gallery.shared
            || !gallery.same_scope(app, scope.game)
            || scope.owner != app.state.steam_id || scope.login != app.state.launch_epoch
            || scope.online != app.state.online() || app.exiting || app.login.cancelling
            || app.login.signing_in.is_some() { return None; }
        let album = gallery.album.as_ref()?;
        if album.sources.get(album.at) != Some(&EntrySource::Recordings)
            || album.current_kind() != Some(MediaKind::Clip) { return None; }
        let (dir, media_root) = album.entry_dir_handle(album.at)?;
        let path = album.entry_path(album.at)?;
        let name = path.file_name()?;
        let app_id = local::media_manager::recording_in_scope(name, None)?.0?;
        let stamp = album.inspected?;
        (app_id != 0 && (scope.game == 0 || app_id == scope.game)
            && path.parent() == Some(media_root)
            && album.thumb_stamps.get(album.at).copied().flatten() == Some(stamp)
            && stamp.2 != 0).then(|| Self {
            key: Key { scope, steam_root: app.local.steam_root.clone(), media_root: media_root.to_owned(),
                path, stamp, app: app_id },
            dir: Arc::clone(dir),
        })
    }

    fn current(&self, file: &File) -> bool {
        let name = self.key.path.file_name().expect("projected normal recording filename");
        same_open_dir(&self.key.media_root, &self.dir)
            && file.metadata().ok().and_then(|m| entry_stamp(name, &m)) == Some(self.key.stamp)
            && std::fs::symlink_metadata(fd(&self.dir).join(name)).ok()
                .and_then(|m| entry_stamp(name, &m)) == Some(self.key.stamp)
    }
}

fn same_open_dir(path: &Path, dir: &File) -> bool {
    let pair = dir.metadata().ok().zip(open_dir_no_symlinks(path).ok().flatten()
        .and_then(|opened| opened.metadata().ok()));
    pair.is_some_and(|(a, b)| a.is_dir() && b.is_dir() && a.dev() == b.dev() && a.ino() == b.ino())
}

fn target_path_allowed(path: &Path, key: &Key) -> bool {
    let raw = path.as_os_str().as_bytes();
    if !path.is_absolute() || raw.len() > 4095 || raw.iter().any(u8::is_ascii_control)
        || raw.get(1..).is_none_or(|body| body.split(|&b| b == b'/')
            .any(|part| part.is_empty() || part == b"." || part == b".."))
        || path.starts_with(&key.media_root) || path.starts_with(&key.steam_root)
        || ["/proc", "/sys", "/dev"].iter().any(|root| path.starts_with(root)) {
        return false;
    }
    let suffix = |p: &Path| p.extension().and_then(OsStr::to_str).map(str::to_ascii_lowercase);
    let ext = suffix(&key.path);
    is_clip_file(path) && ext.is_some() && suffix(path) == ext
}

struct Target {
    dir: File,
    path: PathBuf,
    leaf: CString,
}

impl Target {
    fn open(path: PathBuf, source: &Source) -> Result<Self, Outcome> {
        if !target_path_allowed(&path, &source.key) { return Err(Outcome::BadTarget); }
        let dir = Self::parent(&path, source)?;
        let name = path.file_name().ok_or(Outcome::BadTarget)?;
        match std::fs::symlink_metadata(fd(&dir).join(name)) {
            Ok(_) => return Err(Outcome::TargetExists), // includes dangling symlinks
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return Err(Outcome::BadTarget),
        }
        let leaf = CString::new(name.as_bytes()).map_err(|_| Outcome::BadTarget)?;
        if !local_stage_fs(&dir) { return Err(Outcome::UnsupportedTarget); }
        Ok(Self { dir, path, leaf })
    }

    fn parent(path: &Path, source: &Source) -> Result<File, Outcome> {
        let containing = path.parent().ok_or(Outcome::BadTarget)?;
        let recording_id = source.dir.metadata().map_err(|_| Outcome::SourceChanged)?;
        let steam_id = open_dir_no_symlinks(&source.key.steam_root).ok().flatten()
            .and_then(|dir| dir.metadata().ok());
        let mut dir = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY)
            .open("/").map_err(|_| Outcome::BadTarget)?;
        for part in containing.components() {
            let name = match part {
                Component::RootDir => continue,
                Component::Normal(name) => name,
                _ => return Err(Outcome::BadTarget),
            };
            // The ancestry check observes the exact same pinned walk as the
            // parent used for publication, not a second pathname open.
            let next = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
                .open(fd(&dir).join(name)).map_err(|_| Outcome::BadTarget)?;
            let m = next.metadata().map_err(|_| Outcome::BadTarget)?;
            let id = (m.dev(), m.ino());
            if id == (recording_id.dev(), recording_id.ino())
                || steam_id.as_ref().is_some_and(|s| id == (s.dev(), s.ino())) {
                return Err(Outcome::BadTarget);
            }
            dir = next;
        }
        Ok(dir)
    }

    fn current(&self, source: &Source) -> bool {
        self.dir.metadata().ok().zip(Self::parent(&self.path, source).ok()
            .and_then(|dir| dir.metadata().ok()))
            .is_some_and(|(a, b)| (a.dev(), a.ino()) == (b.dev(), b.ino()))
    }
}

// Copying to a remote, pseudo or portal-redirected mount must not silently
// turn "local copy" into a transfer. These native local FS types can support
// anonymous staging; the open still must succeed on the actual mount.
fn local_stage_fs(dir: &File) -> bool {
    let mut info = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: the descriptor is live and fstatfs initializes info on success.
    if unsafe { libc::fstatfs(dir.as_raw_fd(), info.as_mut_ptr()) } != 0 { return false; }
    let ty = unsafe { info.assume_init() }.f_type as u32;
    matches!(ty, 0xef53 | 0x58465342 | 0x9123683e | 0xf2f52010 | 0x01021994)
}

fn write_error(error: io::Error) -> Outcome {
    match error.raw_os_error() {
        Some(libc::ENOSPC | libc::EDQUOT) => Outcome::NoSpace,
        Some(libc::EEXIST) => Outcome::TargetExists,
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP | libc::EISDIR | libc::EXDEV) =>
            Outcome::UnsupportedTarget,
        _ => Outcome::CopyFailed,
    }
}

fn anonymous_file(parent: &File) -> Result<File, Outcome> {
    // SAFETY: live directory fd, NUL-terminated ".", and valid mode. Not
    // O_EXCL, which would prevent the anonymous inode from being linked later.
    let raw = unsafe { libc::openat(parent.as_raw_fd(), c".".as_ptr(),
        libc::O_TMPFILE | libc::O_RDWR | libc::O_CLOEXEC, 0o600 as libc::mode_t) };
    if raw < 0 { return Err(write_error(io::Error::last_os_error())); }
    // SAFETY: exclusively takes ownership of the descriptor just created above.
    Ok(unsafe { File::from_raw_fd(raw) })
}

fn copy_exact(
    mut src: impl Read, mut dst: impl Write, total: u64, mut live: impl FnMut() -> bool,
    mut copied: impl FnMut(u64),
) -> Result<String, Outcome> {
    if total == 0 || total > MAX_BYTES { return Err(Outcome::SourceChanged); }
    let mut bytes = 0;
    let mut chunk = vec![0; total.min(CHUNK as u64) as usize];
    let mut hash = Sha256::new();
    while bytes < total {
        if !live() { return Err(Outcome::Cancelled); }
        let want = chunk.len().min((total - bytes).min(CHUNK as u64) as usize);
        let count = src.read(&mut chunk[..want]).map_err(|_| Outcome::SourceChanged)?;
        if count == 0 { return Err(Outcome::SourceChanged); }
        if !live() { return Err(Outcome::Cancelled); }
        dst.write_all(&chunk[..count]).map_err(write_error)?;
        hash.update(&chunk[..count]);
        bytes += count as u64;
        copied(bytes);
    }
    if !live() { return Err(Outcome::Cancelled); }
    if src.read(&mut [0]).map_err(|_| Outcome::SourceChanged)? != 0 {
        return Err(Outcome::SourceChanged);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn lookup(source: &Source, live: &impl Fn() -> bool) -> Result<recording::RecordingAssetReceipt, Outcome> {
    let key = &source.key;
    let mut assets = recording::storage_owned_recording_assets(&key.media_root, key.scope.owner,
        live, |path| path.starts_with(&key.media_root)).map_err(|_| {
            if live() { Outcome::SourceChanged } else { Outcome::Cancelled }
        })?;
    let rec = assets.remove(&key.path).ok_or(Outcome::SourceChanged)?;
    if rec.scope.account != key.scope.owner || rec.scope.app_id != key.app
        || rec.job_id == 0 || rec.duration_ms == 0 || rec.path != key.path {
        return Err(Outcome::SourceChanged);
    }
    Ok(rec)
}

fn commit_once<T>(same_source: bool, same_target: bool, claim: impl FnOnce() -> bool,
    publish: impl FnOnce() -> Result<T, Outcome>) -> Result<T, Outcome> {
    if !same_source { return Err(Outcome::SourceChanged); }
    if !same_target { return Err(Outcome::BadTarget); }
    if !claim() { return Err(Outcome::Cancelled); }
    publish()
}

fn publish(stage: &File, target: &Target, source: &Source) -> Result<(), Outcome> {
    let staged_fd = CString::new(fd(stage).as_os_str().as_bytes()).map_err(|_| Outcome::CopyFailed)?;
    // SAFETY: the proc path refers only to the owned live anonymous fd and
    // leaf is a single C basename beneath the pinned dir. linkat never replaces.
    let rc = unsafe { libc::linkat(libc::AT_FDCWD, staged_fd.as_ptr(), target.dir.as_raw_fd(),
        target.leaf.as_ptr(), libc::AT_SYMLINK_FOLLOW) };
    if rc != 0 { return Err(write_error(io::Error::last_os_error())); }
    let expected = stage.metadata().ok().and_then(|m| FileStamp::read(&m));
    let installed = || target.path.file_name().and_then(|name|
        std::fs::symlink_metadata(fd(&target.dir).join(name)).ok()
            .filter(|m| m.is_file()).and_then(|m| FileStamp::read(&m)));
    // After link the real target may exist even if disk sync/readback fails.
    // Do not unlink anything here or claim that cancellation won.
    if expected.is_none() || installed() != expected || target.dir.sync_all().is_err()
        || !target.current(source) || installed() != expected {
        return Err(Outcome::Unconfirmed);
    }
    Ok(())
}

fn run_copy(source: Source, path: PathBuf, permit: &Permit,
    allow_link: std::sync::mpsc::Receiver<()>, wake: &egui::Context,
) -> Result<(), Outcome> {
    let began = Instant::now();
    let live = || permit.live() && began.elapsed() <= COPY_TIMEOUT;
    if !live() { return Err(Outcome::Cancelled); }
    let receipt = lookup(&source, &live)?;
    let name = source.key.path.file_name().ok_or(Outcome::SourceChanged)?;
    let mut file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(fd(&source.dir).join(name)).map_err(|_| Outcome::SourceChanged)?;
    if !source.current(&file) || !recording::owned_recording_file_current(&receipt, &file) {
        return Err(Outcome::SourceChanged);
    }
    let target = Target::open(path, &source)?;
    if !live() { return Err(Outcome::Cancelled); }
    let mut stage = anonymous_file(&target.dir)?;
    let bytes = source.key.stamp.2;
    let copied = copy_exact(&mut file, &mut stage, bytes, live,
        |n| permit.bytes.store(n, Ordering::Release))?;
    if !copied.eq_ignore_ascii_case(&receipt.sha256) { return Err(Outcome::SourceChanged); }
    stage.sync_all().map_err(write_error)?;
    stage.seek(SeekFrom::Start(0)).map_err(write_error)?;
    let written = copy_exact(&mut stage, io::sink(), bytes, live, |_| {})
        .map_err(|err| if err == Outcome::SourceChanged { Outcome::CopyFailed } else { err })?;
    if written != copied { return Err(Outcome::CopyFailed); }
    if lookup(&source, &live)? != receipt { return Err(Outcome::SourceChanged); }
    // A live frame for the exact original page, after the staging work,
    // must explicitly release the final link. A disappeared/covered page
    // cannot publish merely because its last pre-staging heartbeat was fresh.
    permit.staged.store(true, Ordering::Release);
    wake.request_repaint();
    if allow_link.recv_timeout(Duration::from_millis(1500)).is_err() {
        return Err(Outcome::Cancelled);
    }
    let same_source = source.current(&file) && recording::owned_recording_file_current(&receipt, &file);
    commit_once(same_source, target.current(&source), || live() && permit.claim(),
        || publish(&stage, &target, &source))
}

enum Stage {
    Picking(oneshot::Receiver<Option<(PathBuf, Instant)>>),
    Selected(PathBuf, Instant),
    Copying { outcome: oneshot::Receiver<Outcome>, allow_link: Option<std::sync::mpsc::SyncSender<()>> },
    Finished(Outcome),
}
impl Stage {
    fn phase(&self) -> u8 {
        match self { Self::Picking(_) | Self::Selected(..) => 0, Self::Copying { .. } => 1, Self::Finished(_) => 2 }
    }
}

pub(super) struct Modal {
    source: Source,
    origin: Id,
    instance: u64,
    stage: Stage,
    permit: Arc<Permit>,
    slot: Arc<Slot>,
    fence: MediaD01KeyFence,
    leaving: bool,
}

impl Drop for Modal {
    fn drop(&mut self) { self.permit.cancel(); }
}

impl Modal {
    fn current(&self, gallery: &Gallery, app: &SteamApp, id: AppId, visit: u64) -> bool {
        Source::project(gallery, app, scope(app, id, visit))
            .is_some_and(|live| live.key == self.source.key)
    }

    fn button(&self) -> Id { Id::new(("media-full-clip-copy", self.instance, self.stage.phase())) }

    fn request_back(&mut self) {
        match &self.stage {
            Stage::Finished(_) => self.leaving = true,
            _ if self.permit.cancel() => {
                self.stage = Stage::Finished(Outcome::Cancelled);
                self.leaving = true;
            }
            // The external name is already being published; do not claim
            // Cancel or reap the real terminal receipt prematurely.
            _ => {}
        }
    }
}

fn scope(app: &SteamApp, id: AppId, visit: u64) -> MediaD01Scope {
    MediaD01Scope { owner: app.state.steam_id, login: app.state.launch_epoch,
        visit, online: app.state.online(), game: id }
}

fn window_live(ui: &Ui) -> bool {
    ui.is_enabled() && ui.is_visible() && ui.input(|i| i.raw.focused
        && i.viewport().focused != Some(false) && i.viewport().minimized != Some(true)
        && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
}

pub(super) fn offer(gallery: &Gallery, app: &SteamApp, scope: MediaD01Scope) -> Option<bool> {
    Some(Source::project(gallery, app, scope)?.key.stamp.2 <= MAX_BYTES)
}

pub(super) fn size_limit_reason() -> &'static str { Outcome::TooLarge.message() }

pub(super) fn begin(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId) -> bool {
    if !window_live(ui) || bp.media.clip_export.is_some() { return false; }
    let Some(source) = Source::project(&bp.media, f.app, scope(f.app, id, bp.page_focus_epoch)) else {
        return false;
    };
    if source.key.stamp.2 > MAX_BYTES {
        f.app.toast(f.now, Outcome::TooLarge.message(), "");
        return false;
    }
    let Some(slot) = Slot::try_acquire() else {
        f.app.toast(f.now, Outcome::Busy.message(), "");
        return false;
    };
    let instance = next_media_d01_instance();
    let Some(origin) = bp.media.album.as_ref().map(|album| album.tile_focus_id(album.at)) else {
        return false;
    };
    let filename = source.key.path.file_name().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
    let permit = Arc::new(Permit::new());
    let (tx, rx) = oneshot::channel();
    let wake = ui.ctx().clone();
    let picker_slot = Arc::clone(&slot);
    f.app._rt.spawn(async move {
        // The user explicitly chooses the path in the existing native
        // file chooser. It is not itself authority to overwrite anything.
        let picked = rfd::AsyncFileDialog::new().set_title(t!("Save full clip copy"))
            .set_file_name(filename).save_file().await;
        let _ = tx.send(picked.map(|file| (file.path().to_owned(), Instant::now())));
        drop(picker_slot);
        wake.request_repaint();
    });
    let modal = Modal { source, origin, instance, stage: Stage::Picking(rx), permit, slot,
        fence: MediaD01KeyFence::default(), leaving: false };
    bp.media.pending_focus = None;
    bp.focus.take_press();
    restore_focus(&mut bp.focus, modal.button());
    bp.media.clip_export = Some(modal);
    ui.ctx().request_repaint();
    true
}

pub(super) fn back(gallery: &mut Gallery) -> bool {
    let Some(modal) = gallery.clip_export.as_mut() else { return false; };
    modal.request_back();
    true
}

fn finish(bp: &mut BigPicture, ui: &Ui, origin: Id) {
    bp.media.pending_focus = Some(origin);
    bp.media.trim_child_return_edge = true;
    restore_focus(&mut bp.focus, origin);
    bp.focus.take_press();
    ui.ctx().request_repaint();
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId, area: Rect) -> bool {
    let Some(mut modal) = bp.media.clip_export.take() else { return false };
    if !modal.current(&bp.media, f.app, id, bp.page_focus_epoch) {
        // A replacement of the selected file during the original visible
        // visit is a real failure, not a quiet close. Never project that
        // receipt on another owner or on another visit.
        if window_live(ui) && bp.media.same_scope(f.app, id)
            && modal.source.key.scope == scope(f.app, id, bp.page_focus_epoch)
            && modal.source.key.steam_root == f.app.local.steam_root {
            let outcome = if modal.permit.state.load(Ordering::Acquire) == Permit::CLAIMED
                { Outcome::Unconfirmed } else { Outcome::SourceChanged };
            f.app.toast(f.now, outcome.message(), "");
        }
        finish(bp, ui, shot_focus_id());
        return true;
    }
    bp.media.step = 0;
    bp.media.page_step = 0;
    bp.media.select_index = None;
    let has_window = window_live(ui);
    let pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();

    let new_stage = match &mut modal.stage {
        Stage::Picking(rx) => match rx.try_recv() {
            Ok(Some((path, at))) => Some(Stage::Selected(path, at)),
            Ok(None) => Some(Stage::Finished(Outcome::Cancelled)),
            Err(oneshot::error::TryRecvError::Empty) if modal.permit.clock.elapsed() <= PICK_TIMEOUT => None,
            _ => Some(Stage::Finished(Outcome::CopyFailed)),
        },
        Stage::Selected(_, at) if at.elapsed() > PICK_FRESH => Some(Stage::Finished(Outcome::Cancelled)),
        Stage::Selected(path, _) if has_window && pass && modal.permit.open() => {
            modal.permit.pulse();
            let source = Source { key: modal.source.key.clone(), dir: Arc::clone(&modal.source.dir) };
            let path = path.clone();
            let permit = Arc::clone(&modal.permit);
            let worker_slot = Arc::clone(&modal.slot);
            let wake = ui.ctx().clone();
            let (tx, rx) = oneshot::channel();
            let (grant, permission) = std::sync::mpsc::sync_channel(1);
            f.app._rt.spawn_blocking(move || {
                let result = run_copy(source, path, &permit, permission, &wake).err().unwrap_or(Outcome::Saved);
                let _ = tx.send(result);
                drop(worker_slot);
                wake.request_repaint();
            });
            Some(Stage::Copying { outcome: rx, allow_link: Some(grant) })
        }
        Stage::Copying { outcome, .. } => {
            if has_window && pass { modal.permit.pulse(); }
            match outcome.try_recv() {
                Ok(result) => Some(Stage::Finished(result)),
                Err(oneshot::error::TryRecvError::Empty) => None,
                // A panic might follow the one-shot link. Never infer
                // certainty from a disconnected worker.
                Err(oneshot::error::TryRecvError::Closed) => {
                    Some(Stage::Finished(if modal.permit.state.load(Ordering::Acquire) == Permit::CLAIMED
                        { Outcome::Unconfirmed } else { Outcome::CopyFailed }))
                }
            }
        }
        _ => None,
    };
    if let Some(next) = new_stage {
        modal.stage = next;
        restore_focus(&mut bp.focus, modal.button());
        bp.focus.take_press();
    }
    if modal.leaving {
        if matches!(&modal.stage, Stage::Finished(Outcome::Cancelled)) {
            f.app.toast(f.now, Outcome::Cancelled.message(), "");
        }
        finish(bp, ui, modal.origin);
        return true;
    }

    let scale = super::super::steam_views_scale(bp, ui, f)
        .min(area.width() / 586.0).min(area.height() / 250.0);
    if !area.is_finite() || !area.is_positive() || !scale.is_finite() || scale <= 0.0 {
        finish(bp, ui, shot_focus_id());
        return true;
    }
    let target = Rect::from_center_size(area.center(), vec2(566.0, 230.0) * scale);
    let clip = area.intersect(ui.clip_rect());
    let identity = media_d01_identity(modal.instance, modal.button(), target, clip);
    let (card, chrome, entrance) =
        zoo::paint_d01_entrance_gated(ui, area, target, scale, has_window, identity, true, 1.0);
    let ready = modal.fence.ready(ui, identity, entrance.confirmation_allowed()) && has_window && pass;
    let painter = ui.painter().with_clip_rect(clip.intersect(card));
    paint::line(&painter, pos2(card.center().x, card.top() + 33.0 * scale),
        Align2::CENTER_CENTER, t!("Save full clip copy"), w::font_bold(24.0 * scale),
        SpPalette::HIGH_EMPHASIS, card.width() - 32.0 * scale);
    let claimed = modal.permit.state.load(Ordering::Acquire) == Permit::CLAIMED;
    let status = match &modal.stage {
        Stage::Picking(_) | Stage::Selected(..) => t!("Choose where to save the clip copy").to_owned(),
        Stage::Copying { .. } if claimed => t!("Verifying the saved copy").to_owned(),
        Stage::Copying { .. } => {
            let copied = modal.permit.bytes.load(Ordering::Acquire);
            let total = modal.source.key.stamp.2;
            if copied == total { t!("Checking the copied bytes").to_owned() }
            else { format!("{} · {}%", t!("Copying full clip"), copied.saturating_mul(100) / total.max(1)) }
        }
        Stage::Finished(result) => result.message().to_owned(),
    };
    paint::wrapped(&painter, pos2(card.left() + 24.0 * scale, card.top() + 70.0 * scale),
        &status, w::font(19.0 * scale), steam_skin_views::STEAM_TEXT_SECONDARY, card.width() - 48.0 * scale, 3);
    let button = Rect::from_center_size(pos2(card.center().x, card.bottom() - 38.0 * scale),
        vec2(230.0, 43.0) * scale);
    let terminal = matches!(&modal.stage, Stage::Finished(_));
    let label = if terminal { t!("Close") } else if claimed { t!("Verifying the saved copy") } else { t!("Cancel") };
    bp.preferred = (!claimed || terminal).then(|| modal.button());
    let hit = ui.add_enabled_ui(!claimed || terminal, |ui| sp_button(ui, &mut bp.focus, modal.button(),
        button, clip, None, label, SpButtonKind::Neutral, None, scale)).inner;
    let click = media_d01_affirmative(ui, ready, button, clip, hit.activated, bp.focus.moved);
    let outside = chrome.dismissed_outside && ready;
    drop(entrance);
    let back_key = if has_window && pass { ui.input_mut(|i| {
        let fresh = i.events.iter().any(|e| matches!(e, egui::Event::Key {
            key: egui::Key::B | egui::Key::Escape, pressed: true, repeat: false, modifiers, ..
        } if *modifiers == egui::Modifiers::NONE));
        let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::B);
        let _ = i.consume_key(egui::Modifiers::NONE, egui::Key::Escape);
        fresh
    }) } else { false };
    if click || outside || back_key {
        modal.request_back();
    } else if ready && modal.permit.open() && modal.permit.staged.load(Ordering::Acquire)
        && media_d01_visible(ui, card, clip)
        && let Stage::Copying { allow_link, .. } = &mut modal.stage
        && let Some(grant) = allow_link.take() {
        let _ = grant.try_send(());
    }
    if modal.leaving {
        if matches!(&modal.stage, Stage::Finished(Outcome::Cancelled)) {
            f.app.toast(f.now, Outcome::Cancelled.message(), "");
        }
        finish(bp, ui, modal.origin);
    } else {
        if !ready { bp.focus.take_press(); }
        if !terminal { ui.ctx().request_repaint_after(Duration::from_millis(83)); }
        bp.media.clip_export = Some(modal);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::{Cell, RefCell}, collections::BTreeMap, io::Cursor};

    fn recording_key() -> Key {
        Key {
            scope: MediaD01Scope { owner: 7, login: 8, visit: 9, online: false, game: 42 },
            steam_root: "/steam".into(), media_root: "/managed/recordings".into(),
            path: "/managed/recordings/source.mp4".into(), stamp: FileStamp(1, 2, 3, 4, 5, (6, 7)), app: 42,
        }
    }

    #[test]
    fn media_full_clip_export_only_accepts_distinct_absolute_matching_local_targets() {
        let key = recording_key();
        assert!(target_path_allowed(Path::new("/home/user/clip copy.MP4"), &key));
        for bad in ["/managed/recordings/source.mp4", "/managed/recordings/out/copied.mp4",
            "/steam/clip.mp4", "/home/../bad.mp4", "/home/./bad.mp4", "/home//bad.mp4",
            "/home/bad.mp4/", "clip.mp4", "/home/.hidden.mp4", "/home/clip.mkv",
            "/proc/self/fd/1.mp4", "/dev/clip.mp4", "/home/clip\0.mp4"] {
            assert!(!target_path_allowed(Path::new(bad), &key), "{bad:?}");
        }
    }

    #[test]
    fn media_full_clip_export_copies_every_byte_with_monotonic_progress() {
        let all: Vec<_> = (0..CHUNK * 2 + 37).map(|i| (i % 251) as u8).collect();
        let mut out = Vec::new();
        let mut progress = Vec::new();
        let sha = copy_exact(Cursor::new(&all), &mut out, all.len() as u64,
            || true, |n| progress.push(n)).unwrap();
        assert_eq!(out, all);
        assert_eq!(sha, format!("{:x}", Sha256::digest(&all)));
        assert_eq!(progress, vec![CHUNK as u64, (CHUNK * 2) as u64, all.len() as u64]);
    }

    #[test]
    fn media_full_clip_export_rejects_short_long_and_cancelled_streams() {
        for bad in [1, 3] {
            assert_eq!(copy_exact(Cursor::new([7, 8]), Vec::new(), bad, || true, |_| {}),
                Err(Outcome::SourceChanged));
        }
        let allow = Cell::new(true);
        let mut out = Vec::new();
        assert_eq!(copy_exact(Cursor::new([9, 8, 7]), &mut out, 3, || allow.get(),
            |_| allow.set(false)), Err(Outcome::Cancelled));
        assert_eq!(out, [9, 8, 7]); // anonymous staged bytes, never a visible receipt
    }

    #[test]
    fn media_full_clip_export_cancel_and_claim_are_one_shot() {
        assert!(!Permit::fresh(30, 0));
        assert!(!Permit::fresh(29, 30));
        assert!(Permit::fresh(751, 1));
        assert!(!Permit::fresh(752, 1));
        let permit = Permit::new();
        assert!(!permit.claim_at(2));
        permit.pulse.store(1, Ordering::Release);
        assert!(permit.cancel());
        assert!(!permit.cancel());
        assert!(!permit.claim_at(2));
        let permit = Permit::new();
        permit.pulse.store(1, Ordering::Release);
        assert!(!permit.claim_at(752));
        assert!(permit.claim_at(2));
        assert!(!permit.claim_at(2));
        assert!(!permit.cancel());
    }

    #[test]
    fn media_full_clip_export_failed_stage_write_does_not_credit_bytes() {
        struct Full;
        impl Write for Full {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::Error::from_raw_os_error(libc::ENOSPC))
            }
            fn flush(&mut self) -> io::Result<()> { Ok(()) }
        }
        let progress = Cell::new(0);
        assert_eq!(copy_exact(Cursor::new([1, 2]), Full, 2, || true,
            |n| progress.set(n)), Err(Outcome::NoSpace));
        assert_eq!(progress.get(), 0);
    }

    #[test]
    fn media_full_clip_export_fake_store_stale_owner_target_or_cancel_never_publishes() {
        let written = Cell::new(0);
        for (same_source, same_target, armed, wanted) in [
            (false, true, true, Outcome::SourceChanged),
            (true, false, true, Outcome::BadTarget),
            (true, true, false, Outcome::Cancelled),
        ] {
            assert_eq!(commit_once(same_source, same_target, || armed, || {
                written.set(written.get() + 1);
                Ok(())
            }), Err(wanted));
        }
        assert_eq!(written.get(), 0);
    }

    #[test]
    fn media_full_clip_export_fake_store_readback_and_no_replace() {
        let store = RefCell::new(BTreeMap::from([("already.mp4", vec![1]), ("source.mp4", vec![3, 5, 7])]));
        let export = |target, expected: Vec<u8>| commit_once(true, true, || true, || {
            let mut s = store.borrow_mut();
            let std::collections::btree_map::Entry::Vacant(entry) = s.entry(target) else {
                return Err(Outcome::TargetExists);
            };
            entry.insert(expected.clone());
            if s.get(target) == Some(&expected) { Ok(()) } else { Err(Outcome::Unconfirmed) }
        });
        assert_eq!(export("already.mp4", vec![0]), Err(Outcome::TargetExists));
        assert_eq!(export("chosen.mp4", vec![3, 5, 7]), Ok(()));
        let s = store.borrow();
        assert_eq!(s["already.mp4"], [1]);
        assert_eq!(s["source.mp4"], [3, 5, 7]);
        assert_eq!(s["chosen.mp4"], s["source.mp4"]);
    }
}
