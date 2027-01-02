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

// One global exclusive lane, with a phase owned by this particular lease.
// An old released selection must never clear the BUSY bit of a later lease.
struct Slot {
    busy: &'static AtomicBool,
    phase: AtomicU8,
}

impl Slot {
    const SELECTING: u8 = 0;
    const COPYING: u8 = 1;
    const RELEASED: u8 = 2;

    fn try_acquire() -> Option<Arc<Self>> { Self::try_acquire_in(&BUSY) }

    fn try_acquire_in(busy: &'static AtomicBool) -> Option<Arc<Self>> {
        busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok().map(|_| Arc::new(Self { busy, phase: AtomicU8::new(Self::SELECTING) }))
    }

    fn selecting(&self) -> bool { self.phase.load(Ordering::Acquire) == Self::SELECTING }

    fn claim_copy(&self) -> bool {
        self.phase.compare_exchange(Self::SELECTING, Self::COPYING,
            Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn release_selecting(&self) -> bool {
        if self.phase.compare_exchange(Self::SELECTING, Self::RELEASED,
            Ordering::AcqRel, Ordering::Acquire).is_err() { return false; }
        self.busy.store(false, Ordering::Release);
        true
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        if self.phase.swap(Self::RELEASED, Ordering::AcqRel) != Self::RELEASED {
            self.busy.store(false, Ordering::Release);
        }
    }
}

// All selection stages, including the actual blocking worker entry, use the
// same absolute monotonic deadline. A recently delivered result is not a new
// selection permit following suspension or a delayed UI frame.
#[derive(Clone, Copy)]
struct PickWindow {
    opened: Instant,
    deadline: Instant,
}

impl PickWindow {
    fn new(opened: Instant) -> Self { Self { opened, deadline: opened + PICK_TIMEOUT } }
    fn live(self, now: Instant) -> bool { now >= self.opened && now < self.deadline }
    fn accepts(self, at: Instant, now: Instant) -> bool {
        self.live(at) && self.live(now)
            && now.checked_duration_since(at).is_some_and(|age| age <= PICK_FRESH)
    }
}

type PickReply = Result<Option<(PathBuf, Instant)>, Outcome>;

struct Selection {
    window: PickWindow,
    slot: Arc<Slot>,
    picker: tokio::task::JoinHandle<()>,
    deadline_task: tokio::task::JoinHandle<()>,
}

impl Selection {
    fn start(rt: &tokio::runtime::Runtime, slot: Arc<Slot>, window: PickWindow,
        choose: impl std::future::Future<Output=Option<PathBuf>> + Send + 'static,
        wake: egui::Context) -> (Self, oneshot::Receiver<PickReply>) {
        let (tx, rx) = oneshot::channel();
        let picker_slot = Arc::downgrade(&slot); // never the exclusive owner
        let deadline = tokio::time::Instant::from_std(window.deadline);
        let picker_wake = wake.clone();
        let picker = rt.spawn(async move {
            let result = if !window.live(Instant::now()) {
                Err(Outcome::CopyFailed)
            } else if !picker_slot.upgrade().is_some_and(|slot| slot.selecting()) {
                Err(Outcome::Cancelled)
            } else {
                let picked = tokio::time::timeout_at(deadline, choose).await;
                let at = Instant::now();
                match picked {
                    Ok(Some(path)) if window.live(at) => Ok(Some((path, at))),
                    Ok(None) if window.live(at) => Ok(None),
                    _ => Err(Outcome::CopyFailed),
                }
            };
            let selected = matches!(&result, Ok(Some(_)));
            let delivered = tx.send(result).is_ok();
            if (!selected || !delivered) && let Some(slot) = picker_slot.upgrade() {
                slot.release_selecting();
            }
            picker_wake.request_repaint();
        });
        // Independent of the picker future: a pending or already-resolved
        // chooser cannot keep an unclaimed selection busy past its deadline,
        // even if the UI has not drawn another frame. No strong Slot capture.
        let deadline_slot = Arc::downgrade(&slot);
        let abort = picker.abort_handle();
        let deadline_task = rt.spawn(async move {
            tokio::time::sleep_until(deadline).await;
            abort.abort();
            if let Some(slot) = deadline_slot.upgrade() { slot.release_selecting(); }
            wake.request_repaint();
        });
        (Self { window, slot, picker, deadline_task }, rx)
    }

    fn promote(&self, at: Instant, now: Instant) -> Option<(PickWindow, Arc<Slot>)> {
        if !self.window.accepts(at, now) || !self.slot.claim_copy() { return None; }
        Some((self.window, Arc::clone(&self.slot)))
    }
}
impl Drop for Selection {
    fn drop(&mut self) {
        // Stop waiting for this native chooser. RFD/its portal may not close
        // the external window immediately; no future result has authority.
        self.picker.abort();
        self.deadline_task.abort();
        self.slot.release_selecting(); // no-op after Copying has claimed it
    }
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
    fn retryable(self) -> bool {
        // A post-publication verification failure can leave a real output.
        // Do not offer retry until the user has checked that destination.
        matches!(self, Self::BadTarget | Self::TargetExists | Self::UnsupportedTarget
            | Self::NoSpace | Self::CopyFailed)
    }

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

// This ticket authorizes a local copy, not a Steam transfer. Transport
// changes never replace the authenticated visit, file or publication permit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CopyScope {
    owner: u64,
    login: u64,
    visit: u64,
    game: AppId,
}

impl CopyScope {
    fn live(self, gallery: &Gallery, app: &SteamApp) -> bool {
        self.owner != 0 && self.login != 0 && self.visit != 0 && !gallery.shared
            && gallery.same_scope(app, self.game) && self.owner == app.state.steam_id
            && self.login == app.state.launch_epoch && !app.exiting
            && !app.login.cancelling && app.login.signing_in.is_none()
    }
}

impl From<MediaD01Scope> for CopyScope {
    fn from(scope: MediaD01Scope) -> Self {
        Self { owner: scope.owner, login: scope.login, visit: scope.visit, game: scope.game }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    scope: CopyScope,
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
    fn project(gallery: &Gallery, app: &SteamApp, scope: CopyScope) -> Option<Self> {
        if !scope.live(gallery, app) { return None; }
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
        let read = src.read(&mut chunk[..want]);
        // Cancellation during a read wins over its bytes, EOF or error.
        if !live() { return Err(Outcome::Cancelled); }
        let count = read.map_err(|_| Outcome::SourceChanged)?;
        if count == 0 { return Err(Outcome::SourceChanged); }
        dst.write_all(&chunk[..count]).map_err(write_error)?;
        hash.update(&chunk[..count]);
        bytes += count as u64;
        copied(bytes);
    }
    if !live() { return Err(Outcome::Cancelled); }
    let extra = src.read(&mut [0]);
    // EOF is part of verification, not a successful copy until this final
    // read has returned and the original cancellation permit is still live.
    if !live() { return Err(Outcome::Cancelled); }
    if extra.map_err(|_| Outcome::SourceChanged)? != 0 {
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
    Picking(oneshot::Receiver<PickReply>),
    Selected(PathBuf, Instant),
    Copying { outcome: oneshot::Receiver<Outcome>, allow_link: Option<std::sync::mpsc::SyncSender<()>> },
    Finished(Outcome),
}
impl Stage {
    fn phase(&self) -> u8 {
        match self { Self::Picking(_) | Self::Selected(..) => 0, Self::Copying { .. } => 1, Self::Finished(_) => 2 }
    }

    fn copy_candidate(&self, action: &ModalAction, live_pass: bool, permit_open: bool)
        -> Option<(&Path, Instant)>
    {
        match self {
            Self::Selected(path, at) if *action == ModalAction::Stay && live_pass && permit_open =>
                Some((path, *at)),
            _ => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum ModalAction { Stay, Back, FreshPicker }

fn modal_action(back: bool, retry: bool, result: Option<Outcome>) -> ModalAction {
    if back { ModalAction::Back }
    else if retry && result.is_some_and(Outcome::retryable) { ModalAction::FreshPicker }
    else { ModalAction::Stay }
}

fn changed_source_receipt(same_scope: bool, same_selected_clip: bool, claimed: bool) -> Option<Outcome> {
    (same_scope && same_selected_clip).then_some(
        if claimed { Outcome::Unconfirmed } else { Outcome::SourceChanged },
    )
}

// Keep status scrolling scoped to the actual presentation phase and locale.
// Percent changes within Copying retain their anchor; the verification text
// must not inherit the old progress row's offset or drag capture.
fn copy_status(stage: &Stage, claimed: bool, copied: u64, total: u64) -> (String, (u8, &'static str)) {
    let (message, phase) = match stage {
        Stage::Picking(_) | Stage::Selected(..) => (t!("Choose where to save the clip copy"), 0),
        Stage::Copying { .. } if claimed => (t!("Verifying the saved copy"), 3),
        Stage::Copying { .. } if copied == total => (t!("Checking the copied bytes"), 2),
        Stage::Copying { .. } => {
            let label = t!("Copying full clip");
            return (format!("{} · {}%", label, copied.saturating_mul(100) / total.max(1)), (1, label));
        }
        Stage::Finished(result) => (result.message(), 4),
    };
    (message.to_owned(), (phase, message))
}

fn status_scroll_key(identity: Id, phase: (u8, &str)) -> Id {
    identity.with(("clip-status", phase))
}

fn previous_status_scroll(previous: Option<(Id, f32)>, key: Id) -> f32 {
    previous.filter(|(old, _)| *old == key).map_or(0.0, |(_, offset)| offset)
}

fn status_offset(visible_height: f32, text_height: f32, previous: f32, delta: f32) -> (f32, f32) {
    if !visible_height.is_finite() || visible_height <= 0.0
        || !text_height.is_finite() || text_height <= 0.0 {
        return (0.0, 0.0);
    }
    let overflow = (text_height - visible_height).max(0.0);
    let previous = if previous.is_finite() { previous.clamp(0.0, overflow) } else { 0.0 };
    let delta = if delta.is_finite() { delta } else { 0.0 };
    ((previous + delta).clamp(0.0, overflow), overflow)
}

fn terminal_text_seen(seen: &mut Option<(Id, f32)>, identity: Id, height: f32,
    start: f32, end: f32) -> bool
{
    if !height.is_finite() || height <= 0.0 || !start.is_finite() || !end.is_finite()
        || start < 0.0 || end <= start {
        return false;
    }
    let previous = seen.filter(|(key, _)| *key == identity).map_or(0.0, |(_, end)| end);
    let covered = if start <= previous { previous.max(end.min(height)) } else { previous };
    *seen = Some((identity, covered));
    covered >= height
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Exit { Close, Cancelled }

impl Stage {
    fn back_exit(&self, permit: &Permit) -> Option<Exit> {
        if matches!(self, Self::Finished(_)) { Some(Exit::Close) }
        else if permit.cancel() { Some(Exit::Cancelled) }
        else { None } // Already publishing: await the worker's real receipt.
    }
}

// A navigation hand-off contains the original worker's receiver, not a
// second worker, destination, directory handle, slot, heartbeat or write ticket.
enum ReturnedOutcome {
    Waiting(oneshot::Receiver<Outcome>),
    Known(Outcome),
}

pub(super) struct ClaimedReturn {
    source: Key,
    job: u64,
    expires: Instant,
    outcome: ReturnedOutcome,
    shown_in: Option<u64>,
    // A terminal is acknowledged only from the exact latest terminal
    // projection. A progress row or a previous Options menu is not one.
    terminal_menu: Option<u64>,
}

impl ClaimedReturn {
    fn detach(key: &Key, job: u64, permit: &Permit, stage: &mut Stage,
        presented: bool, now: Instant) -> Option<Self>
    {
        // Race retirement against the worker's original CAS. If cancellation
        // won it is impossible for a write to acquire authority after this.
        if permit.cancel() || permit.state.load(Ordering::Acquire) != Permit::CLAIMED
            || job == 0 || presented {
            return None;
        }
        let outcome = match std::mem::replace(stage, Stage::Finished(Outcome::Cancelled)) {
            Stage::Copying { outcome, .. } => ReturnedOutcome::Waiting(outcome),
            Stage::Finished(result) => ReturnedOutcome::Known(result),
            _ => return None,
        };
        Some(Self { source: key.clone(), job, expires: now + Duration::from_secs(10 * 60),
            outcome, shown_in: None, terminal_menu: None })
    }

    pub(super) fn session(&self, owner: u64, login: u64, root: &Path, now: Instant) -> bool {
        now < self.expires && owner != 0 && login != 0 && self.source.scope.owner == owner
            && self.source.scope.login == login && self.source.steam_root == root
    }

    pub(super) fn carry(&self, now: Instant) -> bool {
        now < self.expires && self.shown_in.is_none()
    }

    fn matches_recording(&self, current: &Key, now: Instant) -> bool {
        // Only the read side may ignore the visit. Never relax Key/CopyScope
        // equality at either of the original worker authorization boundaries.
        let origin = &self.source;
        self.session(current.scope.owner, current.scope.login, &current.steam_root, now)
            && current.scope.visit != 0 && current.scope.game == origin.scope.game
            && current.app == origin.app && current.media_root == origin.media_root
            && current.path == origin.path && current.stamp == origin.stamp
    }

    fn status(&mut self, current: &Key, menu: u64, now: Instant,
        still_current: impl FnOnce() -> bool) -> Option<(u64, Option<Outcome>)> {
        self.terminal_menu = None;
        if !self.matches_recording(current, now)
            || self.shown_in.is_some_and(|shown| shown != menu) || !still_current() {
            return None;
        }
        if let ReturnedOutcome::Waiting(rx) = &mut self.outcome {
            match rx.try_recv() {
                Ok(outcome) => self.outcome = ReturnedOutcome::Known(outcome),
                Err(oneshot::error::TryRecvError::Closed) =>
                    self.outcome = ReturnedOutcome::Known(Outcome::Unconfirmed),
                Err(oneshot::error::TryRecvError::Empty) => return Some((self.job, None)),
            }
        }
        match &self.outcome {
            ReturnedOutcome::Known(outcome) => {
                self.terminal_menu = Some(menu);
                Some((self.job, Some(*outcome)))
            }
            ReturnedOutcome::Waiting(_) => None,
        }
    }

    pub(super) fn notice(&mut self, job: u64, menu: u64) {
        if job == self.job && self.terminal_menu == Some(menu)
            && self.shown_in.is_none_or(|shown| shown == menu)
            && matches!(self.outcome, ReturnedOutcome::Known(_)) {
            self.shown_in = Some(menu);
        }
    }
}

fn install_modal(gallery: &mut Gallery, modal: Modal) {
    // A successfully opened newer chooser supersedes the old Options result
    // for this recording, even if the new chooser is then cancelled. Do not
    // consume a returned job belonging to another recording.
    if gallery.clip_receipt.as_ref().is_some_and(|old|
        old.matches_recording(&modal.source.key, Instant::now())) {
        gallery.clip_receipt = None;
    }
    gallery.clip_export = Some(modal);
}

pub(super) fn retire_modal(gallery: &mut Gallery) -> bool {
    let Some(mut modal) = gallery.clip_export.take() else { return false; };
    if let Some(receipt) = modal.take_return() { gallery.clip_receipt = Some(receipt); }
    true
}

pub(super) fn prune(gallery: &mut Gallery, app: &SteamApp) {
    if gallery.clip_receipt.as_ref().is_some_and(|r| app.demo || app.exiting
        || app.login.cancelling || app.login.signing_in.is_some()
        || app.state.phase != client::state::Phase::LoggedIn
        || !r.session(app.state.steam_id, app.state.launch_epoch, &app.local.steam_root, Instant::now())
        || r.shown_in.is_some_and(|menu| gallery.steam_overlay != Some(SteamMediaOverlay::Options)
            || gallery.d01_instance != menu)) {
        gallery.clip_receipt = None;
    }
}

// This is a read-only Options row. It cannot acquire a Slot or create a
// picker, and is absent from shelves, other cards and unrelated pages.
pub(super) fn return_row(gallery: &mut Gallery, app: &SteamApp, scope: MediaD01Scope, ui: &Ui)
    -> Option<(u64, &'static str)> {
    gallery.clip_receipt.as_ref()?;
    if !window_live(ui) { return None; }
    gallery.d01_prepared_card(scope)?;
    let source = Source::project(gallery, app, scope.into())?;
    let album = gallery.album.as_ref()?;
    let (job, outcome) = gallery.clip_receipt.as_mut()?.status(&source.key, gallery.d01_instance,
        Instant::now(), || album.publication_clip_current())?;
    Some((job, outcome.map_or_else(|| t!("Verifying the saved copy"), Outcome::message)))
}

pub(super) struct Modal {
    source: Source,
    origin: Id,
    instance: u64,
    stage: Stage,
    permit: Arc<Permit>,
    selection: Option<Selection>,
    fence: MediaD01KeyFence,
    leaving: Option<Exit>,
    status_scroll: Option<(Id, f32)>,
    terminal_presented: bool,
    terminal_seen: Option<(Id, f32)>,
    terminal_candidate: Option<(Id, u64, f32, f32, f32)>,
}

impl Drop for Modal {
    fn drop(&mut self) {
        self.permit.cancel();
        drop(self.selection.take()); // immediate selection-only cancellation on scope loss
    }
}

impl Modal {
    fn take_return(&mut self) -> Option<ClaimedReturn> {
        ClaimedReturn::detach(&self.source.key, self.instance, &self.permit, &mut self.stage,
            self.terminal_presented, Instant::now())
    }

    fn current(&self, gallery: &Gallery, app: &SteamApp, id: AppId, visit: u64) -> bool {
        Source::project(gallery, app, scope(&app.state, id, visit))
            .is_some_and(|live| live.key == self.source.key)
    }

    fn button(&self) -> Id { Id::new(("media-full-clip-copy", self.instance, self.stage.phase())) }

    fn request_back(&mut self) {
        if self.leaving.is_some() { return; }
        self.leaving = self.stage.back_exit(&self.permit);
        if self.leaving == Some(Exit::Cancelled) {
            drop(self.selection.take()); // never owns or aborts a Copying worker
            self.stage = Stage::Finished(Outcome::Cancelled);
        }
    }
}

fn scope(state: &client::State, id: AppId, visit: u64) -> CopyScope {
    CopyScope { owner: state.steam_id, login: state.launch_epoch, visit, game: id }
}

fn window_live(ui: &Ui) -> bool {
    ui.is_enabled() && ui.is_visible() && ui.input(|i| i.raw.focused
        && i.viewport().focused != Some(false) && i.viewport().minimized != Some(true)
        && !i.events.iter().any(|e| matches!(e, egui::Event::WindowFocused(false))))
}

pub(super) fn offer(gallery: &Gallery, app: &SteamApp, scope: MediaD01Scope) -> Option<bool> {
    Some(Source::project(gallery, app, scope.into())?.key.stamp.2 <= MAX_BYTES)
}

pub(super) fn size_limit_reason() -> &'static str { Outcome::TooLarge.message() }

pub(super) fn begin(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, id: AppId) -> bool {
    if !window_live(ui) || bp.media.clip_export.is_some() { return false; }
    let Some(source) = Source::project(&bp.media, f.app, scope(&f.app.state, id, bp.page_focus_epoch)) else {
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
    let window = PickWindow::new(permit.clock);
    let choose = async move {
        // The user explicitly chooses the path in the existing native
        // file chooser. It is not itself authority to overwrite anything.
        rfd::AsyncFileDialog::new().set_title(t!("Save full clip copy"))
            .set_file_name(filename).save_file().await.map(|file| file.path().to_owned())
    };
    let (selection, rx) = Selection::start(&f.app._rt, slot, window, choose, ui.ctx().clone());
    let modal = Modal { source, origin, instance, stage: Stage::Picking(rx), permit,
        selection: Some(selection), fence: MediaD01KeyFence::default(), leaving: None,
        status_scroll: None, terminal_presented: false, terminal_seen: None, terminal_candidate: None };
    bp.media.pending_focus = None;
    bp.focus.take_press();
    restore_focus(&mut bp.focus, modal.button());
    install_modal(&mut bp.media, modal);
    ui.ctx().request_repaint();
    true
}

pub(super) fn back(gallery: &mut Gallery) -> bool {
    let Some(modal) = gallery.clip_export.as_mut() else { return false; };
    modal.request_back();
    true
}

// All ordinary exits use the same read-only handoff as navigation retirement.
fn finish_leaving(bp: &mut BigPicture, ui: &Ui, f: &mut Frame, modal: &mut Modal, exit: Exit) {
    if exit == Exit::Cancelled {
        f.app.toast(f.now, Outcome::Cancelled.message(), "");
    } else if let Some(receipt) = modal.take_return() {
        bp.media.clip_receipt = Some(receipt);
    }
    finish(bp, ui, modal.origin);
}

fn finish(bp: &mut BigPicture, ui: &Ui, origin: Id) {
    bp.media.pending_focus = Some(origin);
    bp.media.trim_child_return_edge = true;
    restore_focus(&mut bp.focus, origin);
    bp.focus.take_press();
    ui.ctx().request_repaint();
}

fn poll_pick(rx: &mut oneshot::Receiver<PickReply>, window: Option<PickWindow>,
    now: Instant) -> Option<Stage> {
    // Expiry prevails even over an already-buffered successful response.
    let Some(window) = window.filter(|window| window.live(now)) else {
        return Some(Stage::Finished(Outcome::CopyFailed));
    };
    match rx.try_recv() {
        Ok(Ok(Some((path, at)))) if window.accepts(at, now) => Some(Stage::Selected(path, at)),
        Ok(Ok(Some(_))) | Ok(Ok(None)) => Some(Stage::Finished(Outcome::Cancelled)),
        Ok(Err(error)) => Some(Stage::Finished(error)),
        Err(oneshot::error::TryRecvError::Empty) => None,
        Err(oneshot::error::TryRecvError::Closed) => Some(Stage::Finished(Outcome::CopyFailed)),
    }
}

pub(super) fn page(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, id: AppId, area: Rect) -> bool {
    let Some(mut modal) = bp.media.clip_export.take() else { return false };
    if !modal.current(&bp.media, f.app, id, bp.page_focus_epoch) {
        // A same-clip replacement can report failure to the original visit.
        // A different selection must not inherit the old toast or focus.
        let same_scope = window_live(ui) && modal.source.key.scope.live(&bp.media, f.app)
            && modal.source.key.scope == scope(&f.app.state, id, bp.page_focus_epoch)
            && modal.source.key.steam_root == f.app.local.steam_root;
        let same_selected_clip = bp.media.album.as_ref()
            .and_then(|album| album.entry_path(album.at)).as_deref() == Some(modal.source.key.path.as_path());
        let _ = modal.permit.cancel();
        let claimed = modal.permit.state.load(Ordering::Acquire) == Permit::CLAIMED;
        if same_scope && same_selected_clip {
            if !modal.terminal_presented
                && let Some(outcome) = changed_source_receipt(same_scope, same_selected_clip, claimed)
            {
                f.app.toast(f.now, outcome.message(), "");
                finish(bp, ui, shot_focus_id());
            } else {
                bp.media.trim_child_return_edge = true;
                bp.focus.take_press();
                ui.ctx().request_repaint();
            }
        } else if let Some(receipt) = modal.take_return() {
            // Never publish a claimed job's status into a changed selection.
            bp.media.clip_receipt = Some(receipt);
            bp.media.trim_child_return_edge = true;
            bp.focus.take_press();
            ui.ctx().request_repaint();
        } else {
            bp.media.trim_child_return_edge = true;
            bp.focus.take_press();
            ui.ctx().request_repaint();
        }
        return true;
    }
    bp.media.step = 0;
    bp.media.page_step = 0;
    bp.media.select_index = None;
    let has_window = window_live(ui);
    let pass = ui.ctx().current_pass_index() == 0 && !ui.ctx().will_discard();

    let was_selected = matches!(&modal.stage, Stage::Selected(..));
    let selection_window = modal.selection.as_ref().map(|selection| selection.window);
    let new_stage = match &mut modal.stage {
        Stage::Picking(rx) => poll_pick(rx, selection_window, Instant::now()),
        Stage::Selected(_, at) if !selection_window.is_some_and(|window|
            window.accepts(*at, Instant::now())) => Some(Stage::Finished(Outcome::Cancelled)),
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
        if next.phase() != 0 {
            // Cancels the picker and deadline watcher. If promoted, the
            // worker alone retains the busy lease through its actual exit.
            drop(modal.selection.take());
        }
        modal.stage = next;
        restore_focus(&mut bp.focus, modal.button());
        bp.focus.take_press();
    }
    if let Some(exit) = modal.leaving {
        finish_leaving(bp, ui, f, &mut modal, exit);
        return true;
    }

    let scale = super::super::steam_views_scale(bp, ui, f)
        .min(area.width() / 586.0).min(area.height() / 250.0);
    if !area.is_finite() || !area.is_positive() || !scale.is_finite() || scale <= 0.0 {
        if let Some(receipt) = modal.take_return() { bp.media.clip_receipt = Some(receipt); }
        finish(bp, ui, shot_focus_id());
        return true;
    }
    let target = Rect::from_center_size(area.center(), vec2(566.0, 230.0) * scale);
    let clip = area.intersect(ui.clip_rect());
    let terminal_result = match &modal.stage {
        Stage::Finished(result) => Some(*result),
        _ => None,
    };
    let text_scale = bp.settings.ensure_accessibility_loaded().ui_text_scale_factor();
    let identity = media_d01_identity(modal.instance, modal.button().with((
        terminal_result.map(|result| (result as u8, result.message())), text_scale.to_bits(),
        ui.ctx().pixels_per_point().to_bits(),
    )), target, clip);
    let (card, chrome, entrance) = zoo::paint_d01_entrance_gated(
        ui, area, target, scale, has_window, identity, modal.stage.phase() == 0, 1.0,
    );
    let ready = modal.fence.ready(ui, identity, entrance.confirmation_allowed()) && has_window && pass;
    let frame_nr = ui.ctx().cumulative_frame_nr();
    if let Some((key, frame, height, start, end)) = modal.terminal_candidate.take()
        && ready && key == identity && frame.checked_add(1) == Some(frame_nr)
    {
        modal.terminal_presented |= terminal_text_seen(&mut modal.terminal_seen,
            identity, height, start, end);
    }
    let painter = ui.painter().with_clip_rect(clip.intersect(card));
    paint::line(&painter, pos2(card.center().x, card.top() + 33.0 * scale),
        Align2::CENTER_CENTER, t!("Save full clip copy"), w::font_bold(24.0 * scale),
        SpPalette::HIGH_EMPHASIS, card.width() - 32.0 * scale);
    let claimed = modal.permit.state.load(Ordering::Acquire) == Permit::CLAIMED;
    let (status, status_phase) = copy_status(&modal.stage, claimed,
        modal.permit.bytes.load(Ordering::Acquire), modal.source.key.stamp.2);
    let status_key = status_scroll_key(identity, status_phase);
    let button = Rect::from_center_size(pos2(card.center().x, card.bottom() - 38.0 * scale),
        vec2(230.0, 43.0) * scale);
    // Reserve the footer even for long translations at 150%, and measure
    // overflow against the actual visible body rather than the nominal card.
    let status_body = Rect::from_min_max(
        pos2(card.left() + 24.0 * scale, card.top() + 70.0 * scale),
        pos2(card.right() - 24.0 * scale, button.top() - 8.0 * scale),
    );
    let status_area = status_body.intersect(painter.clip_rect());
    if status_area.is_positive() {
        let ink = steam_skin_views::STEAM_TEXT_SECONDARY;
        let galley = painter.layout(status, w::font(19.0 * scale * text_scale),
            ink, (status_body.width() - 6.0 * scale).max(1.0));
        let previous = previous_status_scroll(modal.status_scroll, status_key);
        let (_, overflow) = status_offset(status_area.height(), galley.size().y, previous, 0.0);
        let delta = if overflow > 0.0 && ready {
            let drag = ui.interact(status_area, status_key.with("status-scroll"), egui::Sense::drag());
            let wheel = if drag.hovered() {
                ui.input_mut(|input| std::mem::take(&mut input.smooth_scroll_delta.y))
            } else { 0.0 };
            f.stick_scroll - wheel - drag.drag_delta().y
        } else { 0.0 };
        let (offset, overflow) = status_offset(status_area.height(), galley.size().y, previous, delta);
        modal.status_scroll = Some((status_key, offset));
        let status_painter = painter.with_clip_rect(status_area);
        let text_pos = pos2(status_body.left(), status_area.top() - offset);
        let text_rect = galley.rect.translate(text_pos.to_vec2());
        // The real text, not a positive clipped body, is the presentation witness.
        // Scroll coverage must be contiguous from the beginning; a jump to the
        // bottom cannot acknowledge hidden middle lines. Reset coverage on any
        // geometry, locale or result identity change. Never relax copy authority.
        if terminal_result.is_some() && has_window && pass && ui.opacity() >= 0.99
            && !ui.ctx().will_discard() && media_d01_visible(ui, status_area, clip)
            && text_rect.left() >= status_area.left() && text_rect.right() <= status_area.right()
        {
            let start = (status_area.top() - text_rect.top()).max(0.0);
            let end = (status_area.bottom() - text_rect.top()).min(text_rect.height());
            modal.terminal_candidate = Some((identity, frame_nr, text_rect.height(), start, end));
        }
        status_painter.galley(text_pos, galley, ink);
        if overflow > 0.0 {
            let height = status_area.height() * (status_area.height() / (status_area.height() + overflow));
            let top = status_area.top() + (offset / overflow) * (status_area.height() - height);
            status_painter.rect_filled(Rect::from_min_size(
                pos2(status_area.right() - 2.0 * scale, top), vec2(2.0 * scale, height)),
                egui::CornerRadius::ZERO, ink);
        }
    } else {
        modal.status_scroll = None;
    }

    let terminal = terminal_result.is_some();
    let offset = vec2(121.0 * scale, 0.0);
    let retry_rect = button.translate(offset);
    let input_clip = clip.intersect(card);
    let show_retry = terminal_result.is_some_and(Outcome::retryable)
        && media_d01_visible(ui, retry_rect, input_clip)
        && media_d01_visible(ui, button.translate(-offset), input_clip);
    let button = if show_retry { button.translate(-offset) } else { button };
    let retry_id = modal.button().with(("retry", identity));
    let label = if terminal { t!("Close") } else if claimed { t!("Verifying the saved copy") } else { t!("Cancel") };
    bp.preferred = (!claimed || terminal).then(|| modal.button());
    let hit = ui.add_enabled_ui(!claimed || terminal, |ui| sp_button(ui, &mut bp.focus, modal.button(),
        button, input_clip, None, label, SpButtonKind::Neutral, None, scale)).inner;
    let click = media_d01_affirmative(ui, ready, button, input_clip, hit.activated, bp.focus.moved);
    let retry = if show_retry {
        let hit = sp_button(ui, &mut bp.focus, retry_id, retry_rect, input_clip, None,
            t!("Retry"), SpButtonKind::Neutral, None, scale);
        media_d01_affirmative(ui, ready, retry_rect, input_clip, hit.activated, bp.focus.moved)
    } else { false };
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
    let action = modal_action(click || outside || back_key, retry, terminal_result);
    if action == ModalAction::Back {
        modal.request_back();
    } else if action == ModalAction::FreshPicker {
        // begin projects the current exact clip again and opens a fresh
        // chooser/slot/permit. No previous path or confirmation is reused.
        if begin(bp, ui, f, id) { return true; }
    } else if let Some((path, selected_at)) = modal.stage.copy_candidate(
        &action, was_selected && has_window && pass && !ui.ctx().will_discard(), modal.permit.open())
    {
        // The copy must not start on the same pass as dismissal (even
        // though the final link permit would still protect publication).
        // Promotion rechecks picker expiry and revocation independently.
        modal.stage = if let Some((window, worker_slot)) = modal.selection.as_ref()
            .and_then(|selection| selection.promote(selected_at, Instant::now()))
        {
            modal.permit.pulse();
            let source = Source { key: modal.source.key.clone(), dir: Arc::clone(&modal.source.dir) };
            let path = path.to_path_buf();
            let permit = Arc::clone(&modal.permit);
            let wake = ui.ctx().clone();
            let (tx, rx) = oneshot::channel();
            let (grant, permission) = std::sync::mpsc::sync_channel(1);
            f.app._rt.spawn_blocking(move || {
                // A delayed blocking executor must not start IO for an
                // expired selecting ticket. Once started, the original
                // independent copy timeout and publication gates apply.
                let result = if window.accepts(selected_at, Instant::now()) {
                    run_copy(source, path, &permit, permission, &wake).err().unwrap_or(Outcome::Saved)
                } else { Outcome::Cancelled };
                // Advertise the terminal result only once the old
                // worker is finished and its exclusive slot is released.
                drop(worker_slot);
                let _ = tx.send(result);
                wake.request_repaint();
            });
            Stage::Copying { outcome: rx, allow_link: Some(grant) }
        } else {
            Stage::Finished(Outcome::Cancelled)
        };
        // The promoted worker alone retains the exclusive slot.
        drop(modal.selection.take());
        restore_focus(&mut bp.focus, modal.button());
        bp.focus.take_press();
        ui.ctx().request_repaint();
    } else if ready && modal.permit.open() && modal.permit.staged.load(Ordering::Acquire)
        && media_d01_visible(ui, card, clip)
        && let Stage::Copying { allow_link, .. } = &mut modal.stage
        && let Some(grant) = allow_link.take() {
        let _ = grant.try_send(());
    }
    if let Some(exit) = modal.leaving {
        finish_leaving(bp, ui, f, &mut modal, exit);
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
            scope: CopyScope { owner: 7, login: 8, visit: 9, game: 42 },
            steam_root: "/steam".into(), media_root: "/managed/recordings".into(),
            path: "/managed/recordings/source.mp4".into(), stamp: FileStamp(1, 2, 3, 4, 5, (6, 7)), app: 42,
        }
    }

    #[test]
    fn w53_claimed_copy_receipt_survives_original_return_only() {
        let now = Instant::now();
        for sent in [Some(Outcome::Saved), Some(Outcome::Unconfirmed), Some(Outcome::TargetExists), None] {
            let key = recording_key();
            let permit = Arc::new(Permit::new());
            permit.pulse();
            let mut calls = 0;
            assert_eq!(commit_once(true, true, || permit.claim(), || { calls += 1; Ok(()) }), Ok(()));
            let (tx, rx) = oneshot::channel();
            // Exercise the production page-arrival reset. The anonymous
            // descriptor is inert: this test opens no directory or media.
            let source = Source { key: key.clone(), dir: Arc::new(super::super::tests::inert_gallery_handle()) };
            let modal = Modal { source, origin: Id::new("origin"), instance: 11,
                stage: Stage::Copying { outcome: rx, allow_link: None },
                permit: Arc::clone(&permit), selection: None, fence: Default::default(),
                leaving: None, status_scroll: None, terminal_presented: false, terminal_seen: None, terminal_candidate: None };
            let mut gallery = Gallery { clip_export: Some(modal), ..Default::default() };
            gallery.retire_for_page_navigation();
            assert!(gallery.clip_export.is_none());
            gallery.retire_for_page_navigation(); // B cannot consume A's pending proof
            let mut receipt = gallery.clip_receipt.take().unwrap();
            assert!(!permit.open());
            assert!(receipt.carry(now));
            let mut back = key.clone();
            back.scope.visit += 2;
            let mut wrong = back.clone();
            wrong.scope.game += 1;
            assert_eq!(receipt.status(&wrong, 3, now, || panic!("do not touch another game")), None);
            assert_eq!(receipt.status(&back, 3, now, || false), None);
            assert_eq!(receipt.status(&back, 3, now, || true), Some((11, None)));
            if let Some(expected) = sent { tx.send(expected).unwrap(); } else { drop(tx); }
            for n in 0..7 {
                let mut other = back.clone();
                match n {
                    0 => other.scope.owner += 1, 1 => other.scope.login += 1,
                    2 => other.steam_root.push("other"), 3 => other.media_root.push("other"),
                    4 => other.app += 1, 5 => other.path.set_file_name("other.mp4"),
                    _ => other.stamp.1 += 1,
                }
                assert_eq!(receipt.status(&other, 4, now, || panic!("wrong source")), None);
            }
            let expected = sent.unwrap_or(Outcome::Unconfirmed);
            assert_eq!(receipt.status(&back, 4, now, || true), Some((11, Some(expected))));
            receipt.notice(10, 4); // stale presentation of a different job
            assert!(receipt.carry(now));
            receipt.notice(11, 4);
            assert_eq!(receipt.status(&back, 4, now, || true), Some((11, Some(expected))));
            assert_eq!(receipt.status(&back, 5, now, || true), None);
            assert!(!receipt.carry(now));
            assert_eq!(receipt.status(&back, 4, receipt.expires, || panic!("expired")), None);
            assert!(!permit.claim());
            assert_eq!(calls, 1);
        }
        let permit = Permit::new();
        permit.pulse();
        let mut stage = Stage::Finished(Outcome::Cancelled);
        assert!(ClaimedReturn::detach(&recording_key(), 3, &permit, &mut stage, false, now).is_none());
        assert!(!permit.claim()); // revoked before CLAIM: nothing can publish or reappear
    }

    #[test]
    fn full_clip_export_retry_requires_known_failure_and_fresh_activation() {
        for (outcome, retries) in [
            (Outcome::Saved, false), (Outcome::Cancelled, false), (Outcome::Busy, false),
            (Outcome::SourceChanged, false), (Outcome::BadTarget, true),
            (Outcome::TargetExists, true), (Outcome::UnsupportedTarget, true),
            (Outcome::NoSpace, true), (Outcome::CopyFailed, true),
            (Outcome::TooLarge, false), (Outcome::Unconfirmed, false),
        ] {
            assert_eq!(modal_action(false, false, Some(outcome)), ModalAction::Stay);
            assert_eq!(modal_action(false, true, Some(outcome)),
                if retries { ModalAction::FreshPicker } else { ModalAction::Stay });
            assert_eq!(modal_action(true, true, Some(outcome)), ModalAction::Back);
        }
        assert_eq!(modal_action(false, true, None), ModalAction::Stay);
    }

    #[test]
    fn w53_local_copy_keeps_identity_across_link_changes_but_not_another_visit() {
        let opened = MediaD01Scope { owner: 7, login: 8, visit: 9, online: true, game: 42 };
        let key = recording_key();
        let projected = |scope| Key { scope: CopyScope::from(scope), ..key.clone() };
        let offline = MediaD01Scope { online: false, ..opened };
        let mut state = client::State::default();
        state.steam_id = opened.owner;
        state.launch_epoch = opened.login;
        for link in [client::Link::Online, client::Link::Offline, client::Link::Reconnecting { attempt: 1, retry_in: 5 }] {
            state.link = link;
            assert_eq!(scope(&state, opened.game, opened.visit), projected(opened).scope);
        }
        assert!(projected(opened) == projected(offline));
        for changed in [
            MediaD01Scope { owner: 70, ..offline }, MediaD01Scope { login: 80, ..offline },
            MediaD01Scope { visit: 90, ..offline }, MediaD01Scope { game: 43, ..offline },
        ] {
            assert!(projected(opened) != projected(changed));
            assert_eq!(changed_source_receipt(key.scope == changed.into(), true, true), None);
        }
        let mut replaced = projected(offline);
        replaced.stamp.1 += 1;
        assert!(replaced != key);
        assert_eq!(changed_source_receipt(replaced.scope == key.scope, replaced.path == key.path, true),
            Some(Outcome::Unconfirmed));
    }

    #[test]
    fn w53_picker_cancel_card_close_is_not_another_cancellation() {
        let now = Instant::now();
        let permit = Permit::new();
        let (tx, mut rx) = oneshot::channel();
        tx.send(Ok(None)).unwrap();
        let cancelled = poll_pick(&mut rx, Some(PickWindow::new(now)), now).unwrap();
        assert!(matches!(cancelled, Stage::Finished(Outcome::Cancelled)));
        assert_eq!(cancelled.back_exit(&permit), Some(Exit::Close));
        assert!(permit.open());
        let selected = Stage::Selected("synthetic.mp4".into(), now);
        assert_eq!(selected.back_exit(&permit), Some(Exit::Cancelled));
        assert_eq!(selected.back_exit(&permit), None);
        let claimed = Permit::new();
        claimed.pulse();
        assert!(claimed.claim());
        assert_eq!(selected.back_exit(&claimed), None);
    }

    #[test]
    fn full_clip_export_retired_selection_cannot_report_to_another_clip() {
        for scope in [false, true] {
            for selection in [false, true] {
                for claimed in [false, true] {
                    assert_eq!(changed_source_receipt(scope, selection, claimed), match (scope, selection, claimed) {
                        (true, true, true) => Some(Outcome::Unconfirmed),
                        (true, true, false) => Some(Outcome::SourceChanged),
                        _ => None,
                    });
                }
            }
        }
    }

    #[test]
    fn full_clip_export_status_scroll_uses_actual_visible_height() {
        for visible in [12.0_f32, 40.0, 72.0, 100.0] {
            for text in [0.0, 10.0, 50.0, 95.0, 175.0, 480.0] {
                let overflow = (text - visible).max(0.0_f32);
                assert_eq!(status_offset(visible, text, 0.0, 1_000.0), (overflow, overflow));
                assert_eq!(status_offset(visible, text, overflow, -1_000.0), (0.0, overflow));
                assert_eq!(status_offset(visible, text, f32::NAN, f32::INFINITY), (0.0, overflow));
            }
        }
        assert_eq!(status_offset(f32::NAN, 120.0, 30.0, 20.0), (0.0, 0.0));
        assert_eq!(status_offset(0.0, 120.0, 30.0, 20.0), (0.0, 0.0));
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

    #[test]
    fn w52_clip_picker_absolute_deadline_precedes_buffered_or_fresh_late_result() {
        let opened=Instant::now();
        let window=PickWindow::new(opened);
        let end=window.deadline;
        let before=end-Duration::from_millis(1);
        assert!(window.accepts(before,before));
        assert!(!window.accepts(before,end));
        assert!(!window.accepts(end,end));
        assert!(!window.accepts(end+Duration::from_secs(1),end+Duration::from_secs(1)));
        assert!(!window.accepts(opened-Duration::from_millis(1),opened));
        assert!(!window.accepts(before,before-Duration::from_millis(1)));
        assert!(window.accepts(opened,opened+PICK_FRESH));
        assert!(!window.accepts(opened,opened+PICK_FRESH+Duration::from_millis(1)));

        let synthetic=PathBuf::from("synthetic-picker-result.mp4"); // no file IO
        let (pending_tx,mut pending_rx)=oneshot::channel();
        assert!(poll_pick(&mut pending_rx,Some(window),before).is_none());
        assert!(matches!(poll_pick(&mut pending_rx,Some(window),end),
            Some(Stage::Finished(Outcome::CopyFailed)))); // pending future timeout, not just ready reply
        drop(pending_rx);
        assert!(pending_tx.send(Ok(Some((synthetic.clone(),end)))).is_err());

        let (tx,mut rx)=oneshot::channel();
        assert!(poll_pick(&mut rx,Some(window),before).is_none());
        tx.send(Ok(Some((synthetic.clone(),before)))).unwrap();
        assert!(matches!(poll_pick(&mut rx,Some(window),end),
            Some(Stage::Finished(Outcome::CopyFailed)))); // buffered result during suspension
        let (tx,mut rx)=oneshot::channel();
        let late=end+Duration::from_secs(1);
        tx.send(Ok(Some((synthetic.clone(),late)))).unwrap();
        assert!(matches!(poll_pick(&mut rx,Some(window),late),
            Some(Stage::Finished(Outcome::CopyFailed)))); // fresh timestamp still late
        let (tx,mut rx)=oneshot::channel();
        tx.send(Ok(Some((synthetic.clone(),before)))).unwrap();
        assert!(matches!(poll_pick(&mut rx,Some(window),before),
            Some(Stage::Selected(path,at)) if path==synthetic&&at==before));
        assert!(matches!(poll_pick(&mut rx,Some(window),before),
            Some(Stage::Finished(Outcome::CopyFailed)))); // single receive
    }

    #[test]
    fn w53_buffered_destination_is_not_admitted_on_the_cancel_pass() {
        let opened = Instant::now();
        let picked = opened + Duration::from_millis(1);
        let path = PathBuf::from("synthetic-destination.mp4");
        let (tx, mut rx) = oneshot::channel();
        tx.send(Ok(Some((path.clone(), picked)))).unwrap();
        let selected = poll_pick(&mut rx, Some(PickWindow::new(opened)), picked).unwrap();

        // The exact selector used by page before promotion and worker spawn.
        // A competing retry/confirm cannot win against the dismiss edge.
        let cancel = modal_action(true, true, None);
        assert_eq!(selected.copy_candidate(&cancel, true, true), None);
        let stay = modal_action(false, false, None);
        assert_eq!(selected.copy_candidate(&stay, false, true), None);
        assert_eq!(selected.copy_candidate(&stay, true, false), None);
        assert_eq!(selected.copy_candidate(&stay, true, true), Some((path.as_path(), picked)));
    }

    #[test]
    fn w52_clip_picker_pending_retirement_aborts_future_and_releases_only_old_lease() {
        // Independent static lane; never the production global BUSY.
        static TEST_BUSY: AtomicBool=AtomicBool::new(false);
        struct Dropped(Option<oneshot::Sender<()>>);
        impl Drop for Dropped {
            fn drop(&mut self) { if let Some(tx)=self.0.take(){let _=tx.send(());} }
        }
        let rt=tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let (begun_tx,begun_rx)=oneshot::channel();
        let (drop_tx,drop_rx)=oneshot::channel();
        let slot=Slot::try_acquire_in(&TEST_BUSY).unwrap();
        let old=Arc::clone(&slot); // stale observer cannot clear a replacement's BUSY
        let window=PickWindow::new(Instant::now());
        let choose=async move {
            let _dropped=Dropped(Some(drop_tx));
            let _=begun_tx.send(());
            std::future::pending::<Option<PathBuf>>().await
        };
        let (selection,mut rx)=Selection::start(&rt,slot,window,choose,egui::Context::default());
        rt.block_on(begun_rx).unwrap();
        assert!(Slot::try_acquire_in(&TEST_BUSY).is_none());

        // B cancellation and Gallery's scope/cover/visit retirement both drop
        // precisely Selection, while Modal's existing permit is cancelled.
        let mut selection=Some(selection);
        let permit=Permit::new();
        assert!(permit.cancel());
        drop(selection.take());
        assert!(selection.is_none());
        let next=Slot::try_acquire_in(&TEST_BUSY).expect("no pending-picker lock leak");
        assert!(!old.claim_copy());
        assert!(!old.release_selecting());
        drop(old);
        assert!(Slot::try_acquire_in(&TEST_BUSY).is_none());
        rt.block_on(drop_rx).unwrap(); // actual pending future was dropped, no native dialog
        assert!(matches!(rx.try_recv(),Err(oneshot::error::TryRecvError::Closed)));
        drop(next);
        assert!(!TEST_BUSY.load(Ordering::Acquire));
    }

    #[test]
    fn w52_clip_picker_deadline_releases_live_selection_and_copy_claim_stays_busy() {
        static TIMEOUT_BUSY:AtomicBool=AtomicBool::new(false);
        static COPY_BUSY:AtomicBool=AtomicBool::new(false);
        let rt=tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        // An already expired absolute window exercises the actual timeout and
        // independent watchdog without sleep, disk, a dialog or a wall clock wait.
        let boundary=Instant::now();
        let expired=PickWindow{opened:boundary,deadline:boundary};
        let slot=Slot::try_acquire_in(&TIMEOUT_BUSY).unwrap();
        let (selection,rx)=Selection::start(&rt,slot,expired,
            std::future::pending::<Option<PathBuf>>(),egui::Context::default());
        let result=rt.block_on(rx);
        assert!(!matches!(result,Ok(Ok(Some(_)))));
        assert!(!TIMEOUT_BUSY.load(Ordering::Acquire)); // UI selection still held
        let new=Slot::try_acquire_in(&TIMEOUT_BUSY).unwrap();
        drop(selection); // retiring the old generation cannot free the new one
        assert!(Slot::try_acquire_in(&TIMEOUT_BUSY).is_none());
        drop(new);

        let slot=Slot::try_acquire_in(&COPY_BUSY).unwrap();
        let window=PickWindow::new(Instant::now());
        let (selection,rx)=Selection::start(&rt,slot,window,
            std::future::ready(Some(PathBuf::from("synthetic-selected.mp4"))),egui::Context::default());
        let (_,at)=rt.block_on(rx).unwrap().unwrap().unwrap();
        let (_,worker_slot)=selection.promote(at,Instant::now()).expect("normal selection transfers once");
        assert!(selection.promote(at,Instant::now()).is_none());
        assert!(!selection.slot.release_selecting()); // late watchdog/old cancellation cannot clear worker
        let permit=Permit::new();
        permit.pulse.store(1,Ordering::Release);
        assert!(permit.claim_at(2));
        assert!(!permit.cancel()); // actual CLAIMED publication remains irrevocable
        drop(selection); // B/owner switch cannot release a Copying worker
        assert!(Slot::try_acquire_in(&COPY_BUSY).is_none());
        drop(worker_slot);
        assert!(!COPY_BUSY.load(Ordering::Acquire));
    }

    // Allocate the unpolled generator separately from the call that drives it.
    // The actual host/page lives across the await, in the pinned allocation.
    // Replay borrows that slot. The real constructors may still have internal
    // by-value temporaries; the fixed stage markers bracket those calls.
    #[inline(never)]
    fn m39a_clip_frame_storage<T>(
        make: impl FnOnce() -> T,
        visit: impl FnOnce(&mut T),
    ) -> std::pin::Pin<Box<impl std::future::Future<Output = ()>>> {
        Box::pin(async move {
            let mut fixture = make();
            std::future::ready(()).await;
            visit(&mut fixture);
        })
    }

    #[inline(never)]
    fn m39a_with_clip_fixture<T>(make: impl FnOnce() -> T, visit: impl FnOnce(&mut T)) {
        use std::future::Future;
        use std::task::{Context, Waker};

        let mut storage = m39a_clip_frame_storage(make, visit);
        // The only await is ready. No executor, worker thread, or stack override.
        assert!(storage.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
    }

    #[test]
    fn w53_m39a_clip_fixture_borrows_pinned_storage_on_the_test_thread() {
        use std::cell::Cell;
        use std::future::Future;
        use std::task::{Context, Waker};

        let thread = std::thread::current().id();
        let host_address = Cell::new(0usize);
        let page_count = Cell::new(0usize);
        let mut storage = m39a_clip_frame_storage(|| [0u8; 8192], |host| {
            assert_eq!(std::thread::current().id(), thread);
            host_address.set(host.as_ptr() as usize);
            for case in [1u8, 2] {
                m39a_with_clip_fixture(|| [0u8; 4096], |page| {
                    assert_eq!(std::thread::current().id(), thread);
                    assert_eq!(host[0], case - 1); // same host across fresh pages
                    assert_eq!(page[0], 0);
                    page[0] = case;
                    host[0] = page[0];
                    page_count.set(page_count.get() + 1);
                });
            }
        });
        let generator = storage.as_ref().get_ref();
        let start = std::ptr::from_ref(generator) as usize;
        let end = start + std::mem::size_of_val(generator);
        assert!(storage.as_mut().poll(&mut Context::from_waker(Waker::noop())).is_ready());
        assert_eq!(page_count.get(), 2);
        // A temporary owner on the poller's stack cannot satisfy this test.
        assert!(host_address.get() >= start && host_address.get() + 8192 <= end);
    }

    #[inline(never)]
    fn m39a_prepare_clip_view(bp: &mut BigPicture, app: &SteamApp, owner: u64, login: u64,
        visit: u64, game: AppId, orig_stamp: FileStamp, other_stamp: FileStamp, text_scale_pct: u8)
    {
        let mut acc = crate::bigpicture::system::accessibility::AccessibilityConfig::default();
        acc.ui_text_scale_pct = text_scale_pct;
        bp.settings.set_accessibility_for_test(acc);
        bp.page_focus_epoch = visit;
        bp.media.scope = Some((owner, game, app.local.steam_root.clone()));
        bp.media.scope_login_epoch = login;
        bp.media.shared = false;
        bp.media.album = Some(Album {
            dir: None,
            path: PathBuf::new(),
            game_shots: vec![],
            incomplete_game_shots: false,
            recording_read: RecordingRead::Complete,
            recordings_dir: Some(Arc::new(super::super::tests::inert_gallery_handle())),
            recordings_path: Some(PathBuf::from("/managed/recordings")),
            names: vec![
                "aurora_clip_42_1700000100.mp4".into(),
                "aurora_clip_42_1700000200.mp4".into(),
            ],
            thumb_stamps: vec![Some(orig_stamp), Some(other_stamp)],
            modified: vec![SystemTime::UNIX_EPOCH, SystemTime::UNIX_EPOCH],
            display_times: vec![],
            sizes: vec![],
            durations: vec![],
            sources: vec![EntrySource::Recordings, EntrySource::Recordings],
            at: 0,
            label: "aurora_clip_42_1700000100.mp4".into(),
            inspected: Some(orig_stamp),
            selected_id: Some(FileIdentity(1, 2)),
        });
    }

    #[inline(never)]
    fn m37n_clip_frame(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        bp: &mut BigPicture, app: &mut SteamApp, game: AppId, area: Rect, now: &mut f64) -> bool
    {
        *now += 1.0 / 60.0;
        let mut handled = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(area),
                time: Some(*now),
                focused: true,
                ..Default::default()
            },
            |ui| {
                let mut actions = Vec::new();
                let mut f = Frame {
                    app,
                    actions: &mut actions,
                    t: ui::Theme::default(),
                    s: 1.0,
                    view: area,
                    pad: 24.0,
                    now: *now,
                    x: false,
                    y: false,
                    lt: false,
                    rt: false,
                    lb: false,
                    rb: false,
                    start: false,
                    stick_scroll: 0.0,
                };
                bp.focus.begin(ui, None, false);
                handled = page(bp, ui, &mut f, game, area);
            },
        );
        textures.finish(&mut out);
        handled
    }

    // Copying and the following claim keep exactly the same permit and sender
    // until both neutral frames and the same-path replacement have observed it.
    #[inline(never)]
    fn m37n_clip_claimed(bp: &mut BigPicture, app: &mut SteamApp, game: AppId, visit: u64,
        replaced_stamp: FileStamp, instance: &mut u64, step: &mut dyn FnMut(&mut BigPicture, &mut SteamApp) -> bool)
    {
        // 1. Copying phase (phase == 1) must not replay entrance motion and
        //    must release allow_link on live neutral frames.
        let source = Source::project(&bp.media, app, scope(&app.state, game, visit)).unwrap();
        let permit = Arc::new(Permit::new());
        permit.pulse();
        permit.staged.store(true, Ordering::Release);
        let (_tx, rx) = oneshot::channel();
        let (grant, permission) = std::sync::mpsc::sync_channel(1);
        *instance += 1;
        bp.media.clip_export = Some(Modal {
            source,
            origin: Id::new("origin-copying"),
            instance: *instance,
            stage: Stage::Copying { outcome: rx, allow_link: Some(grant) },
            permit: Arc::clone(&permit),
            selection: None,
            fence: MediaD01KeyFence::default(),
            leaving: None,
            status_scroll: None,
            terminal_presented: false, terminal_seen: None, terminal_candidate: None,
        });
        assert!(step(bp, app));
        assert!(step(bp, app));
        assert!(permission.try_recv().is_ok(), "phase==1 copying must grant allow_link without entrance replay");
        assert!(bp.media.clip_export.is_some());

        // 2. CLAIMED + same-path in-place replacement (stamp changes) must emit
        //    Outcome::Unconfirmed toast, leave clip_receipt None, and restore focus to shot_focus_id().
        permit.pulse();
        assert!(permit.claim());
        bp.focus.current = Some(Id::new("clip-export-claimed-button"));
        bp.media.pending_focus = None;
        bp.media.trim_child_return_edge = false;
        app.toasts.clear();
        {
            let album = bp.media.album.as_mut().unwrap();
            album.inspected = Some(replaced_stamp);
            album.thumb_stamps[0] = Some(replaced_stamp);
        }
        assert!(step(bp, app));
        assert!(bp.media.clip_export.is_none());
        assert!(bp.media.clip_receipt.is_none(), "same-path replacement must not retain unmatchable ClaimedReturn");
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].title, Outcome::Unconfirmed.message());
        assert_eq!(bp.focus.current, Some(shot_focus_id()));
        assert_eq!(bp.media.pending_focus, Some(shot_focus_id()));
        assert!(bp.media.trim_child_return_edge);
    }

    #[inline(never)]
    fn m37n_clip_unclaimed(bp: &mut BigPicture, app: &mut SteamApp, game: AppId, visit: u64,
        orig_stamp: FileStamp, replaced_stamp: FileStamp, instance: &mut u64,
        step: &mut dyn FnMut(&mut BigPicture, &mut SteamApp) -> bool)
    {
        // 3. Same-path replacement while unclaimed must cancel permit, emit
        //    Outcome::SourceChanged toast, leave clip_receipt None, and restore shot_focus_id().
        {
            let album = bp.media.album.as_mut().unwrap();
            album.inspected = Some(orig_stamp);
            album.thumb_stamps[0] = Some(orig_stamp);
        }
        let source = Source::project(&bp.media, app, scope(&app.state, game, visit)).unwrap();
        let unclaimed = Arc::new(Permit::new());
        unclaimed.pulse();
        let (_tx, rx) = oneshot::channel();
        *instance += 1;
        bp.media.clip_export = Some(Modal {
            source,
            origin: Id::new("origin-unclaimed"),
            instance: *instance,
            stage: Stage::Copying { outcome: rx, allow_link: None },
            permit: Arc::clone(&unclaimed),
            selection: None,
            fence: MediaD01KeyFence::default(),
            leaving: None,
            status_scroll: None,
            terminal_presented: false, terminal_seen: None, terminal_candidate: None,
        });
        bp.focus.current = Some(Id::new("clip-export-unclaimed-button"));
        bp.media.pending_focus = None;
        app.toasts.clear();
        {
            let album = bp.media.album.as_mut().unwrap();
            album.inspected = Some(replaced_stamp);
            album.thumb_stamps[0] = Some(replaced_stamp);
        }
        assert!(step(bp, app));
        assert!(bp.media.clip_export.is_none());
        assert!(bp.media.clip_receipt.is_none());
        assert!(!unclaimed.claim());
        assert_eq!(app.toasts.len(), 1);
        assert_eq!(app.toasts[0].title, Outcome::SourceChanged.message());
        assert_eq!(bp.focus.current, Some(shot_focus_id()));
        assert_eq!(bp.media.pending_focus, Some(shot_focus_id()));
    }

    #[inline(never)]
    fn m37n_clip_presented(bp: &mut BigPicture, app: &mut SteamApp, game: AppId, visit: u64,
        orig_stamp: FileStamp, replaced_stamp: FileStamp, instance: &mut u64,
        step: &mut dyn FnMut(&mut BigPicture, &mut SteamApp) -> bool)
    {
        // 4. Same-path replacement after terminal_presented must not duplicate toast or retain receipt.
        {
            let album = bp.media.album.as_mut().unwrap();
            album.inspected = Some(orig_stamp);
            album.thumb_stamps[0] = Some(orig_stamp);
        }
        let source = Source::project(&bp.media, app, scope(&app.state, game, visit)).unwrap();
        let presented_permit = Arc::new(Permit::new());
        presented_permit.pulse();
        assert!(presented_permit.claim());
        *instance += 1;
        bp.media.clip_export = Some(Modal {
            source,
            origin: Id::new("origin-presented"),
            instance: *instance,
            stage: Stage::Finished(Outcome::Saved),
            permit: presented_permit,
            selection: None,
            fence: MediaD01KeyFence::default(),
            leaving: None,
            status_scroll: None,
            terminal_presented: true, terminal_seen: None, terminal_candidate: None,
        });
        app.toasts.clear();
        {
            let album = bp.media.album.as_mut().unwrap();
            album.inspected = Some(replaced_stamp);
            album.thumb_stamps[0] = Some(replaced_stamp);
        }
        assert!(step(bp, app));
        assert!(bp.media.clip_export.is_none());
        assert!(bp.media.clip_receipt.is_none());
        assert!(app.toasts.is_empty());
    }

    #[inline(never)]
    fn m37n_clip_switched(bp: &mut BigPicture, app: &mut SteamApp, game: AppId, visit: u64,
        orig_stamp: FileStamp, other_stamp: FileStamp, instance: &mut u64,
        step: &mut dyn FnMut(&mut BigPicture, &mut SteamApp) -> bool)
    {
        // 5. Switching to a different clip path after CLAIMED must preserve clip_receipt
        //    without leaking Unconfirmed toast or overwriting the new clip's focus.
        {
            let album = bp.media.album.as_mut().unwrap();
            album.at = 0;
            album.inspected = Some(orig_stamp);
            album.thumb_stamps[0] = Some(orig_stamp);
        }
        let source = Source::project(&bp.media, app, scope(&app.state, game, visit)).unwrap();
        let switched_permit = Arc::new(Permit::new());
        switched_permit.pulse();
        assert!(switched_permit.claim());
        let (_tx, rx) = oneshot::channel();
        *instance += 1;
        bp.media.clip_export = Some(Modal {
            source,
            origin: Id::new("origin-switched"),
            instance: *instance,
            stage: Stage::Copying { outcome: rx, allow_link: None },
            permit: switched_permit,
            selection: None,
            fence: MediaD01KeyFence::default(),
            leaving: None,
            status_scroll: None,
            terminal_presented: false, terminal_seen: None, terminal_candidate: None,
        });
        {
            let album = bp.media.album.as_mut().unwrap();
            album.at = 1;
            album.inspected = Some(other_stamp);
        }
        let other_focus = Id::new("other-clip-focus");
        bp.focus.current = Some(other_focus);
        bp.media.pending_focus = None;
        app.toasts.clear();
        assert!(step(bp, app));
        assert!(bp.media.clip_export.is_none());
        assert!(bp.media.clip_receipt.is_some(), "switching to another clip must retain ClaimedReturn");
        assert!(app.toasts.is_empty());
        assert_eq!(bp.focus.current, Some(other_focus));
        assert!(bp.media.pending_focus.is_none());
    }

    #[test]
    fn w53_m30ze_clip_export_same_path_replacement_after_claim_reports_unconfirmed_and_restores_focus() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, false);

        eprintln!("[clip-stack] host:begin");
        m39a_with_clip_fixture(
            || SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None),
            |app| {
                eprintln!("[clip-stack] host:ready");
                m39a_clip_replay(&ctx, &mut textures, app);
            },
        );
    }

    #[inline(never)]
    fn m39a_clip_replay(ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        app: &mut SteamApp)
    {
        let owner = 76561197960265729_u64;
        let login = 8_u64;
        let visit = 9_u64;
        let game = 42_u32;
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let orig_stamp = FileStamp(1, 2, 1024, 4, 5, (6, 7));
        let replaced_stamp = FileStamp(1, 2, 2048, 4, 6, (6, 8));
        let other_stamp = FileStamp(1, 3, 4096, 4, 7, (6, 9));
        app.demo = false;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.steam_id = owner;
        app.state.launch_epoch = login;
        app.local.steam_root = PathBuf::from("/steam");

        let mut now = 1.0_f64;
        let mut instance = 100_u64;
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English] {
            for text_scale_pct in [100_u8, 150_u8] {
                crate::builtin::with_language(lang, || {
                    eprintln!("[clip-stack] page:begin");
                    m39a_with_clip_fixture(BigPicture::default, |bp| {
                        eprintln!("[clip-stack] page:ready");
                        m39a_prepare_clip_view(bp, app, owner, login, visit, game,
                            orig_stamp, other_stamp, text_scale_pct);
                        let mut first = true;
                        let mut step = |bp: &mut BigPicture, app: &mut SteamApp| {
                            let mark = std::mem::take(&mut first);
                            if mark { eprintln!("[clip-stack] first-frame:begin"); }
                            let handled = m37n_clip_frame(ctx, textures, bp, app, game, area, &mut now);
                            if mark { eprintln!("[clip-stack] first-frame:finished"); }
                            handled
                        };
                        m37n_clip_claimed(bp, app, game, visit, replaced_stamp, &mut instance, &mut step);
                        m37n_clip_unclaimed(bp, app, game, visit, orig_stamp, replaced_stamp, &mut instance, &mut step);
                        m37n_clip_presented(bp, app, game, visit, orig_stamp, replaced_stamp, &mut instance, &mut step);
                        m37n_clip_switched(bp, app, game, visit, orig_stamp, other_stamp, &mut instance, &mut step);
                    });
                });
            }
        }
    }

    #[test]
    fn w53_m32h_clip_finished_same_pass_back_carries_unseen_receipt() {
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        crate::bigpicture::paint::set_reduced_motion_ctx(&ctx, false);

        eprintln!("[clip-receipt-stack] host:begin");
        m39a_with_clip_fixture(
            || SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None),
            |app| {
                eprintln!("[clip-receipt-stack] host:ready");
                m39l_clip_receipt_replay(&ctx, &mut textures, app);
            },
        );
    }

    #[inline(never)]
    fn m39l_clip_receipt_replay(
        ctx: &egui::Context,
        textures: &mut crate::test_textures::FrameTextures,
        app: &mut SteamApp,
    ) {
        let owner = 76561197960265729_u64;
        let login = 8_u64;
        let visit = 9_u64;
        let game = 42_u32;
        let area = Rect::from_min_size(pos2(0.0, 0.0), vec2(1280.0, 720.0));
        let orig_stamp = FileStamp(1, 2, 1024, 4, 5, (6, 7));
        let other_stamp = FileStamp(1, 3, 4096, 4, 7, (6, 9));
        app.demo = false;
        app.state.phase = client::state::Phase::LoggedIn;
        app.state.steam_id = owner;
        app.state.launch_epoch = login;
        app.local.steam_root = PathBuf::from("/steam");

        let mut now = 1.0_f64;
        let mut instance = 100_u64;
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::Russian,
            i18n::Lang::French, i18n::Lang::Spanish] {
            for text_scale_pct in [100_u8, 150_u8] {
                crate::builtin::with_language(lang, || {
                    eprintln!("[clip-receipt-stack] page:begin");
                    m39a_with_clip_fixture(BigPicture::default, |bp| {
                        eprintln!("[clip-receipt-stack] page:ready");
                        m39a_prepare_clip_view(bp, app, owner, login, visit, game,
                            orig_stamp, other_stamp, text_scale_pct);
                        let mut first = true;
                        let mut step = |bp: &mut BigPicture, app: &mut SteamApp, key, clip| {
                            let mark = std::mem::take(&mut first);
                            if mark { eprintln!("[clip-receipt-stack] first-frame:begin"); }
                            let handled = m39l_clip_receipt_frame(
                                ctx, textures, bp, app, game, area, &mut now, key, clip);
                            if mark { eprintln!("[clip-receipt-stack] first-frame:finished"); }
                            handled
                        };
                        m39l_clip_receipt_unseen(bp, app, game, visit, area, &mut instance, &mut step);
                        m39l_clip_receipt_clipped(bp, app, game, visit, area, &mut instance, &mut step);
                        m39l_clip_receipt_seen(bp, app, game, visit, area, &mut instance, &mut step);
                        m39l_clip_receipt_cancel(bp, app, game, visit, area, &mut instance, &mut step);
                    });
                });
            }
        }
    }

    #[inline(never)]
    fn m39l_clip_receipt_frame(
        ctx: &egui::Context, textures: &mut crate::test_textures::FrameTextures,
        bp: &mut BigPicture, app: &mut SteamApp, game: AppId, area: Rect,
        now: &mut f64, key: Option<egui::Key>, clip: Rect,
    ) -> bool {
        *now += 1.0 / 60.0;
        let mut handled = false;
        let mut out = ctx.run_ui(
            egui::RawInput {
                screen_rect: Some(area),
                time: Some(*now),
                focused: true,
                events: key.into_iter().flat_map(|key| [true, false].map(|pressed|
                    egui::Event::Key { key, physical_key: None, pressed,
                        repeat: false, modifiers: egui::Modifiers::NONE })).collect(),
                ..Default::default()
            },
            |ui| {
                ui.set_clip_rect(ui.clip_rect().intersect(clip));
                let mut actions = Vec::new();
                let mut f = Frame {
                    app,
                    actions: &mut actions,
                    t: ui::Theme::default(),
                    s: 1.0,
                    view: area,
                    pad: 24.0,
                    now: *now,
                    x: false,
                    y: false,
                    lt: false,
                    rt: false,
                    lb: false,
                    rb: false,
                    start: false,
                    stick_scroll: 0.0,
                };
                bp.focus.begin(ui, None, false);
                handled = page(bp, ui, &mut f, game, area);
            },
        );
        textures.finish(&mut out);
        handled
    }

    #[inline(never)]
    fn m39l_clip_receipt_unseen(
        bp: &mut BigPicture, app: &mut SteamApp, game: AppId, visit: u64,
        area: Rect, instance: &mut u64,
        step: &mut dyn FnMut(&mut BigPicture, &mut SteamApp, Option<egui::Key>, Rect) -> bool,
    ) {
        // Actual page poll + B/Escape on first Finished frame:
        // the result has no stable ready identity. No real file is opened.
        for outcome in [Outcome::Saved, Outcome::Unconfirmed, Outcome::TargetExists] {
            for key in [egui::Key::B, egui::Key::Escape] {
                let source = Source::project(&bp.media, app, scope(&app.state, game, visit)).unwrap();
                let original = source.key.clone();
                let permit = Arc::new(Permit::new());
                permit.pulse();
                let mut publishes = 0;
                assert_eq!(commit_once(true, true, || permit.claim(), || {
                    publishes += 1;
                    Ok(())
                }), Ok(()));
                let (tx, rx) = oneshot::channel();
                *instance += 1;
                let origin = Id::new(("unseen-original", *instance));
                bp.media.clip_export = Some(Modal {
                    source, origin, instance: *instance,
                    stage: Stage::Copying { outcome: rx, allow_link: None },
                    permit: Arc::clone(&permit), selection: None, fence: Default::default(),
                    leaving: None, status_scroll: None, terminal_presented: false,
                    terminal_seen: None, terminal_candidate: None,
                });
                tx.send(outcome).unwrap();
                assert!(step(bp, app, Some(key), area));
                assert!(bp.media.clip_export.is_none());
                assert_eq!(bp.media.pending_focus, Some(origin));
                assert_eq!(bp.focus.current, Some(origin));
                assert!(bp.media.trim_child_return_edge);
                let mut receipt = bp.media.clip_receipt.take().expect("unseen terminal must carry");
                let now = Instant::now();
                let mut wrong = original.clone();
                wrong.scope.owner += 1;
                assert_eq!(receipt.status(&wrong, 11, now, || panic!("wrong owner")), None);
                wrong = original.clone();
                wrong.path.push("other");
                assert_eq!(receipt.status(&wrong, 11, now, || panic!("wrong clip")), None);
                assert_eq!(receipt.status(&original, 11, now, || true), Some((*instance, Some(outcome))));
                receipt.notice(*instance, 11);
                assert_eq!(receipt.status(&original, 12, now, || panic!("already shown")), None);
                assert!(!receipt.carry(now));
                assert_eq!(publishes, 1);
                assert!(!permit.claim());
            }
        }
    }

    #[inline(never)]
    fn m39l_clip_receipt_clipped(
        bp: &mut BigPicture, app: &mut SteamApp, game: AppId, visit: u64,
        area: Rect, instance: &mut u64,
        step: &mut dyn FnMut(&mut BigPicture, &mut SteamApp, Option<egui::Key>, Rect) -> bool,
    ) {
        // Already-latched ordinary Back before page paint exercises the
        // other exit branch. A narrow body fragment never acknowledges text.
        let source = Source::project(&bp.media, app, scope(&app.state, game, visit)).unwrap();
        let permit = Arc::new(Permit::new());
        permit.pulse();
        assert!(permit.claim());
        *instance += 1;
        let origin = Id::new(("clipped-original", *instance));
        bp.media.clip_export = Some(Modal {
            source, origin, instance: *instance, stage: Stage::Finished(Outcome::Unconfirmed),
            permit, selection: None, fence: Default::default(), leaving: None,
            status_scroll: None, terminal_presented: false, terminal_seen: None, terminal_candidate: None,
        });
        let narrow = Rect::from_min_max(pos2(area.center().x, area.top()),
            pos2(area.center().x + 1.0, area.bottom()));
        for _ in 0..8 {
            assert!(step(bp, app, None, narrow));
            assert!(!bp.media.clip_export.as_ref().unwrap().terminal_presented);
        }
        assert!(back(&mut bp.media));
        assert!(step(bp, app, None, narrow));
        assert!(bp.media.clip_export.is_none());
        assert!(bp.media.clip_receipt.take().is_some());
        assert_eq!(bp.focus.current, Some(origin));
    }

    #[inline(never)]
    fn m39l_clip_receipt_seen(
        bp: &mut BigPicture, app: &mut SteamApp, game: AppId, visit: u64,
        area: Rect, instance: &mut u64,
        step: &mut dyn FnMut(&mut BigPicture, &mut SteamApp, Option<egui::Key>, Rect) -> bool,
    ) {
        // Full, stable terminal paint acknowledges a normal Close.
        let source = Source::project(&bp.media, app, scope(&app.state, game, visit)).unwrap();
        let permit = Arc::new(Permit::new());
        permit.pulse();
        assert!(permit.claim());
        *instance += 1;
        let origin = Id::new(("seen-original", *instance));
        bp.media.clip_export = Some(Modal {
            source, origin, instance: *instance, stage: Stage::Finished(Outcome::Saved),
            permit, selection: None, fence: Default::default(), leaving: None,
            status_scroll: None, terminal_presented: false, terminal_seen: None, terminal_candidate: None,
        });
        for _ in 0..48 {
            assert!(step(bp, app, None, area));
            if bp.media.clip_export.as_ref().unwrap().terminal_presented { break; }
        }
        assert!(bp.media.clip_export.as_ref().unwrap().terminal_presented);
        assert!(step(bp, app, Some(egui::Key::Escape), area));
        assert!(bp.media.clip_export.is_none());
        assert!(bp.media.clip_receipt.is_none());
        assert_eq!(bp.focus.current, Some(origin));
    }

    #[inline(never)]
    fn m39l_clip_receipt_cancel(
        bp: &mut BigPicture, app: &mut SteamApp, game: AppId, visit: u64,
        area: Rect, instance: &mut u64,
        step: &mut dyn FnMut(&mut BigPicture, &mut SteamApp, Option<egui::Key>, Rect) -> bool,
    ) {
        // Cancel before claim: the actual page's early exit remains
        // Cancelled; never creates a claimed receipt or starts copy.
        let source = Source::project(&bp.media, app, scope(&app.state, game, visit)).unwrap();
        let mut old_key = source.key.clone();
        old_key.scope.visit += 1;
        let old_permit = Permit::new();
        old_permit.pulse();
        assert!(old_permit.claim());
        let (old_tx, old_rx) = oneshot::channel();
        let mut old_stage = Stage::Copying { outcome: old_rx, allow_link: None };
        *instance += 1;
        bp.media.clip_receipt = ClaimedReturn::detach(
            &old_key, *instance, &old_permit, &mut old_stage, false, Instant::now());
        assert!(bp.media.clip_receipt.is_some());

        let permit = Arc::new(Permit::new());
        permit.pulse();
        let (_tx, rx) = oneshot::channel();
        *instance += 1;
        let origin = Id::new(("cancel-original", *instance));
        install_modal(&mut bp.media, Modal {
            source, origin, instance: *instance, stage: Stage::Copying { outcome: rx, allow_link: None },
            permit: Arc::clone(&permit), selection: None, fence: Default::default(), leaving: None,
            status_scroll: None, terminal_presented: false, terminal_seen: None, terminal_candidate: None,
        });
        assert!(old_tx.send(Outcome::Saved).is_err(), "the old success must have no receiver");
        app.toasts.clear();
        assert!(back(&mut bp.media));
        assert!(step(bp, app, None, area));
        assert!(bp.media.clip_export.is_none());
        assert!(bp.media.clip_receipt.is_none());
        assert!(!permit.claim());
        assert_eq!(app.toasts.last().unwrap().title, Outcome::Cancelled.message());
        assert_eq!(bp.focus.current, Some(origin));
    }

    #[test]
    fn m53l_same_source_same_name_cancel_then_reselect_isolates_late_copy() {
        // Only an empty synthetic handle exists in the test temp directory;
        // all target publications below are in-memory fake-store results.
        static LANE: AtomicBool = AtomicBool::new(false);
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        let root = std::env::temp_dir();
        let target = root.join("m53l-synthetic-same-name.mp4");
        let mut key = recording_key();
        key.steam_root = root.join("m53l-synthetic-steam");
        key.media_root = root.join("m53l-synthetic-recordings");
        key.path = key.media_root.join("source.mp4");
        let source = |visit| Source {
            key: Key { scope: CopyScope { visit, ..key.scope }, ..key.clone() },
            dir: Arc::new(tempfile::tempfile_in(&root).unwrap()),
        };
        let make_modal = |source, instance, stage, permit, selection| Modal {
            source, origin: Id::new(("m53l-copy-origin", instance)), instance, stage, permit,
            selection, fence: Default::default(), leaving: None, status_scroll: None,
            terminal_presented: false, terminal_seen: None, terminal_candidate: None,
        };
        for earlier_saved in [false, true] {
            let mut gallery = Gallery::default();
            let mut store = BTreeMap::from([(key.path.clone(), vec![3_u8, 5, 7])]);

            // A prior claimed operation completes and releases its slot
            // before its terminal result reaches the original view.
            let old_slot = Slot::try_acquire_in(&LANE).unwrap();
            assert!(old_slot.claim_copy());
            let old = Arc::new(Permit::new());
            old.pulse();
            let old_outcome = commit_once(true, true, || old.claim(), || {
                if earlier_saved {
                    store.insert(target.clone(), vec![3, 5, 7]);
                    Ok(())
                } else { Err(Outcome::CopyFailed) }
            }).err().unwrap_or(Outcome::Saved);
            let (late_tx, late_rx) = oneshot::channel();
            install_modal(&mut gallery, make_modal(source(9), 11, Stage::Copying {
                outcome: late_rx, allow_link: None,
            }, Arc::clone(&old), None));
            assert!(retire_modal(&mut gallery));
            assert_eq!(gallery.clip_receipt.as_mut().unwrap().status(
                &key, 1, Instant::now(), || true), Some((11, None)));
            drop(old_slot);
            let prior = store.clone();

            let select = |visit, job| {
                let slot = Slot::try_acquire_in(&LANE).expect("fresh chooser lane");
                let window = PickWindow::new(Instant::now());
                let (selection, mut rx) = Selection::start(&rt, slot, window,
                    std::future::ready(Some(target.clone())), egui::Context::default());
                let stage = rt.block_on(async {
                    for _ in 0..1024 {
                        if let Some(stage) = poll_pick(&mut rx, Some(window), Instant::now()) {
                            return stage;
                        }
                        tokio::task::yield_now().await;
                    }
                    panic!("synthetic ready chooser did not deliver");
                });
                assert!(matches!(&stage, Stage::Selected(path, _) if path == &target));
                make_modal(source(visit), job, stage, Arc::new(Permit::new()), Some(selection))
            };

            // Same source/stamp, same destination name, fresh visit. The
            // earlier receiver cannot be read by the new chooser even if it
            // now delivers a real terminal result.
            install_modal(&mut gallery, select(10, 12));
            assert!(gallery.clip_receipt.is_none());
            assert!(late_tx.send(old_outcome).is_err());
            let cancelled = gallery.clip_export.as_mut().unwrap();
            let cancel = modal_action(true, true, None);
            assert_eq!(cancelled.stage.copy_candidate(&cancel, true, true), None);
            let cancel_permit = Arc::clone(&cancelled.permit);
            cancelled.request_back();
            assert_eq!(cancelled.leaving, Some(Exit::Cancelled));
            assert!(matches!(cancelled.stage, Stage::Finished(Outcome::Cancelled)));
            assert!(cancelled.selection.is_none() && !LANE.load(Ordering::Acquire));
            cancel_permit.pulse(); // tardy heartbeat cannot renew a cancelled permit
            assert_eq!(commit_once(true, true, || cancel_permit.claim(),
                || panic!("cancelled selection reached publication")), Err::<(), _>(Outcome::Cancelled));
            assert!(retire_modal(&mut gallery));
            assert!(gallery.clip_receipt.is_none());
            assert_eq!(store, prior, "cancelling cannot alter any existing media");

            // Third selection of the same destination. A fresh permit owns
            // progress and commit; neither the earlier bytes nor receipt can
            // follow it. The fake sink preserves a pre-existing target and
            // reports that failure instead of replacing it.
            install_modal(&mut gallery, select(11, 13));
            let current = gallery.clip_export.as_mut().unwrap();
            let stay = modal_action(false, false, None);
            let (path, at) = current.stage.copy_candidate(&stay, true, current.permit.open()).unwrap();
            assert_eq!(path, target.as_path());
            let (_, slot) = current.selection.as_ref().unwrap().promote(at, Instant::now()).unwrap();
            drop(current.selection.take());
            let fresh = Arc::clone(&current.permit);
            old.bytes.store(99, Ordering::Release);
            cancel_permit.bytes.store(88, Ordering::Release);
            assert_eq!(fresh.bytes.load(Ordering::Acquire), 0);
            fresh.pulse();
            let result = commit_once(true, true, || fresh.claim(), || {
                let std::collections::btree_map::Entry::Vacant(entry) = store.entry(target.clone()) else {
                    return Err(Outcome::TargetExists);
                };
                entry.insert(vec![3, 5, 7]);
                Ok(())
            }).err().unwrap_or(Outcome::Saved);
            let expected = if earlier_saved { Outcome::TargetExists } else { Outcome::Saved };
            assert_eq!(result, expected);
            let (tx, rx) = oneshot::channel();
            current.stage = Stage::Copying { outcome: rx, allow_link: None };
            let returned_key = current.source.key.clone();
            drop(slot);
            assert!(retire_modal(&mut gallery));
            let receipt = gallery.clip_receipt.as_mut().unwrap();
            assert_eq!(receipt.status(&returned_key, 2, Instant::now(), || true), Some((13, None)));
            receipt.notice(11, 1); // obsolete receipt cannot acknowledge a new copy
            tx.send(result).unwrap();
            assert_eq!(receipt.status(&returned_key, 2, Instant::now(), || true), Some((13, Some(expected))));
            assert_eq!(modal_action(false, true, Some(expected)),
                if earlier_saved { ModalAction::FreshPicker } else { ModalAction::Stay });
            receipt.notice(12, 1);
            assert!(receipt.carry(Instant::now()));
            receipt.notice(13, 2);
            assert!(!receipt.carry(Instant::now()));
            assert_eq!(store.get(&key.path), Some(&vec![3, 5, 7]));
            assert_eq!(store.get(&target), Some(&vec![3, 5, 7]));
            assert!(!LANE.load(Ordering::Acquire));
        }
    }

    #[test]
    fn w53_m43a_fresh_clip_copy_does_not_inherit_prior_readback() {
        let key = recording_key();
        let old_job = 11;
        let new_job = 12;
        let source = || Source { key: key.clone(),
            dir: Arc::new(super::super::tests::inert_gallery_handle()) };
        let make_modal = |source, instance, stage, permit| Modal {
            source, origin: Id::new(("m43a-clip-copy", instance)), instance, stage, permit,
            selection: None, fence: Default::default(), leaving: None, status_scroll: None,
            terminal_presented: false, terminal_seen: None, terminal_candidate: None,
        };
        for old_outcome in [Outcome::Saved, Outcome::TargetExists, Outcome::Unconfirmed] {
            let mut gallery = Gallery::default();
            let permit = Arc::new(Permit::new());
            permit.pulse();
            assert!(permit.claim());
            let (old_tx, old_rx) = oneshot::channel();
            install_modal(&mut gallery, make_modal(source(), old_job,
                Stage::Copying { outcome: old_rx, allow_link: None }, permit));
            assert!(retire_modal(&mut gallery));

            // Same filename, but a different identity must not consume the
            // original worker's receipt or project it to the new recording.
            let mut different = source();
            different.key.stamp.1 += 1;
            let different_key = different.key.clone();
            install_modal(&mut gallery, make_modal(different, new_job,
                Stage::Finished(Outcome::Cancelled), Arc::new(Permit::new())));
            assert!(retire_modal(&mut gallery));
            let receipt = gallery.clip_receipt.as_mut().unwrap();
            assert_eq!(receipt.status(&different_key, 1, Instant::now(),
                || panic!("different recording")), None);
            assert_eq!(receipt.status(&key, 1, Instant::now(), || true), Some((old_job, None)));
            old_tx.send(old_outcome).unwrap(); // truly late to the original view

            // The next attempt for the original recording supersedes that
            // buffered result. Its own first completion still travels back.
            let mut reopened = source();
            reopened.key.scope.visit += 1;
            let back = reopened.key.clone();
            let permit = Arc::new(Permit::new());
            permit.pulse();
            assert!(permit.claim());
            let (fresh_tx, fresh_rx) = oneshot::channel();
            install_modal(&mut gallery, make_modal(reopened, new_job + 1,
                Stage::Copying { outcome: fresh_rx, allow_link: None }, permit));
            assert!(gallery.clip_receipt.is_none());
            fresh_tx.send(Outcome::Saved).unwrap();
            assert!(retire_modal(&mut gallery));
            let receipt = gallery.clip_receipt.as_mut().unwrap();
            assert_eq!(receipt.status(&back, 2, Instant::now(), || true),
                Some((new_job + 1, Some(Outcome::Saved))));
            receipt.notice(old_job, 1); // stale paint cannot acknowledge the new job
            assert!(receipt.carry(Instant::now()));
            receipt.notice(new_job + 1, 2);
            assert!(!receipt.carry(Instant::now()));
        }
    }

    #[test]
    fn m56w_clip_return_terminal_requires_its_own_menu_projection() {
        let key = recording_key();
        let now = Instant::now();
        for sent in [Some(Outcome::Saved), Some(Outcome::TargetExists),
            Some(Outcome::NoSpace), Some(Outcome::Unconfirmed), None] {
            let permit = Permit::new();
            permit.pulse();
            assert!(permit.claim());
            let (tx, rx) = oneshot::channel();
            let mut stage = Stage::Copying { outcome: rx, allow_link: None };
            let mut receipt = ClaimedReturn::detach(&key, 41, &permit, &mut stage, false, now).unwrap();
            assert_eq!(receipt.status(&key, 10, now, || true), Some((41, None)));
            receipt.notice(41, 10);
            assert!(receipt.carry(now));
            if let Some(result) = sent { tx.send(result).unwrap(); } else { drop(tx); }
            let mut wrong = key.clone();
            wrong.stamp.1 += 1; // same filename, replacement clip
            assert_eq!(receipt.status(&wrong, 11, now, || panic!("wrong clip polled")), None);
            assert!(matches!(receipt.outcome, ReturnedOutcome::Waiting(_)));
            let result = sent.unwrap_or(Outcome::Unconfirmed);
            assert_eq!(receipt.status(&key, 12, now, || true), Some((41, Some(result))));
            // The progress paint from menu 10 cannot consume menu 12's result.
            receipt.notice(41, 10);
            receipt.notice(40, 12); // same menu, previous job
            assert!(receipt.carry(now), "old progress/menu acknowledged a different terminal projection");
            assert_eq!(receipt.status(&key, 12, now, || true), Some((41, Some(result))));
            // Another selected clip rejected after the projection also
            // invalidates the previous notice, without reading its content.
            assert_eq!(receipt.status(&wrong, 13, now, || panic!("wrong clip polled")), None);
            receipt.notice(41, 12);
            assert!(receipt.carry(now));
            assert_eq!(receipt.status(&key, 14, now, || true), Some((41, Some(result))));
            receipt.notice(41, 14);
            assert!(!receipt.carry(now));
            receipt.notice(41, 12);
            assert_eq!(receipt.status(&key, 14, now, || true), Some((41, Some(result))));
            assert_eq!(receipt.status(&key, 12, now, || panic!("already shown")), None);
            assert!(!permit.claim() && !permit.cancel());
        }
    }

    #[test]
    fn m56w_clip_progress_scroll_does_not_follow_verification_phase() {
        let (_tx, rx) = oneshot::channel();
        let stage = Stage::Copying { outcome: rx, allow_link: None };
        let identity = Id::new("same-synthetic-clip-job-and-geometry");
        let ctx = egui::Context::default();
        let mut checks = Vec::new();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let p = ui.painter();
            let (progress, phase) = copy_status(&stage, false, 10, 100);
            let (next, next_phase) = copy_status(&stage, false, 20, 100);
            let (checking, check_phase) = copy_status(&stage, false, 100, 100);
            let (verifying, verify_phase) = copy_status(&stage, true, 100, 100);
            let old_key = status_scroll_key(identity, phase);
            let h = p.layout(progress.clone(), egui::FontId::proportional(26.0),
                egui::Color32::WHITE, 58.0).size().y;
            let (offset, _) = status_offset(16.0, h, 0.0, 10000.0);
            let old = Some((old_key, offset));
            let next_key = status_scroll_key(identity,next_phase);
            let check_key = status_scroll_key(identity,check_phase);
            let verify_key = status_scroll_key(identity,verify_phase);
            checks.push((progress != next, checking != verifying, offset,
                previous_status_scroll(old,next_key), previous_status_scroll(old,check_key),
                previous_status_scroll(old,verify_key),
                next_key == old_key, check_key != old_key, verify_key != check_key));
            // Render the actual new locale/phase text from the measured start;
            // old percentage drag/scroll must not move this different message.
            let g = p.layout(checking, egui::FontId::proportional(26.0),
                egui::Color32::WHITE, 58.0);
            p.galley(pos2(0.0,-previous_status_scroll(old,check_key)),g,egui::Color32::WHITE);
        });
        crate::test_textures::finish_frame(&ctx,&mut output);
        let (changed, distinct, offset, next, checking, verifying, same_phase, other_phase, other_verify) = checks[0];
        assert!(changed && distinct && offset > 0.0 && same_phase);
        assert_eq!(next, offset, "only percentage movement preserves the current scroll");
        assert!(other_phase && other_verify);
        assert_eq!((checking,verifying),(0.0,0.0), "verification text starts at its own beginning");
    }

    #[test]
    fn w53_m44b_clip_back_and_reopen_keeps_late_failure_with_original_stamp() {
        for sent in [Some(Outcome::TargetExists), Some(Outcome::NoSpace), None] {
            let source = recording_key();
            let permit = Permit::new();
            permit.pulse();
            assert!(permit.claim_at(permit.pulse.load(Ordering::Acquire)));
            let (tx, rx) = oneshot::channel();
            let mut stage = Stage::Copying { outcome: rx, allow_link: None };

            // B after claim is not a cancellation. Leaving the view can
            // transfer only the original receiver, not publication authority.
            assert_eq!(stage.back_exit(&permit), None);
            let now = Instant::now();
            let mut receipt = ClaimedReturn::detach(&source, 11, &permit, &mut stage, false, now)
                .expect("claimed original still owns its unread result");
            assert!(matches!(stage, Stage::Finished(Outcome::Cancelled)));
            assert!(ClaimedReturn::detach(&source, 11, &permit, &mut stage, true, now).is_none());
            assert!(!permit.claim());
            assert!(!permit.cancel());

            let mut returned = source.clone();
            returned.scope.visit += 2;
            let mut replacement = returned.clone();
            replacement.stamp.1 += 1;
            assert_eq!(replacement.path, returned.path);
            assert_eq!(receipt.status(&returned, 20, now, || true), Some((11, None)));
            receipt.notice(11, 20); // painting progress must not acknowledge the terminal
            assert!(receipt.carry(now));

            if let Some(outcome) = sent { tx.send(outcome).unwrap(); } else { drop(tx); }
            assert_eq!(receipt.status(&replacement, 21, now,
                || panic!("same path with a different stamp must not read the old job")), None);
            assert_eq!(receipt.status(&returned, 22, now, || false), None);
            assert!(matches!(&receipt.outcome, ReturnedOutcome::Waiting(_)),
                "a buffered terminal remains unread until the original stamp is live again");

            let expected = sent.unwrap_or(Outcome::Unconfirmed);
            assert_eq!(receipt.status(&returned, 23, now, || true), Some((11, Some(expected))));
            receipt.notice(12, 23);
            assert!(receipt.carry(now));
            receipt.notice(11, 23);
            assert!(!receipt.carry(now));
            assert_eq!(receipt.status(&returned, 24, now, || panic!("already shown")), None);
        }
    }

    #[test]
    fn w53_m32h_clip_terminal_text_requires_contiguous_visible_coverage() {
        let mut seen = None;
        let id = Id::new("terminal");
        assert!(!terminal_text_seen(&mut seen, id, 90.0, 0.0, 5.0));
        assert!(!terminal_text_seen(&mut seen, id, 90.0, 60.0, 90.0));
        assert!(!terminal_text_seen(&mut seen, id, 90.0, 0.0, 40.0));
        assert!(!terminal_text_seen(&mut seen, id, 90.0, 35.0, 75.0));
        assert!(terminal_text_seen(&mut seen, id, 90.0, 75.0, 90.0));
        assert!(!terminal_text_seen(&mut seen, id.with("new-locale"), 90.0, 75.0, 90.0));
        assert!(terminal_text_seen(&mut seen, id.with("new-locale"), 90.0, 0.0, 90.0));
    }

    fn m55k_assert_cancel_during_read(cancel_on: usize) {
        // Only in-memory synthetic bytes: cancellation may arrive while the
        // final EOF verification, or an earlier file read, is in flight.
        struct CancelRead<'a> {
            live: &'a Cell<bool>,
            calls: usize,
            cancel_on: usize,
            response: u8,
        }
        impl Read for CancelRead<'_> {
            fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
                self.calls += 1;
                if self.calls == self.cancel_on {
                    self.live.set(false);
                    return match self.response {
                        0 => Ok(0),
                        1 => { dst[0] = 19; Ok(1) }
                        _ => Err(io::Error::new(io::ErrorKind::UnexpectedEof, "synthetic read changed")),
                    };
                }
                dst[0] = 7;
                Ok(1)
            }
        }
        {
            for response in 0..3 {
                let live = Cell::new(true);
                let mut reader = CancelRead { live: &live, calls: 0, cancel_on, response };
                let mut output = Vec::new();
                let mut progress = Vec::new();
                assert_eq!(copy_exact(&mut reader, &mut output, 3, || live.get(),
                    |n| progress.push(n)), Err(Outcome::Cancelled),
                    "cancel on read {cancel_on} response {response}");
                assert_eq!(reader.calls, cancel_on);
                if cancel_on == 1 {
                    assert!(output.is_empty() && progress.is_empty());
                } else {
                    assert_eq!(output, [7, 7, 7]); // staged only; no publication
                    assert_eq!(progress, [1, 2, 3]);
                }
            }
        }
    }

    #[test]
    fn m55k_copy_cancel_during_first_read_wins() {
        m55k_assert_cancel_during_read(1);
    }

    #[test]
    fn m55k_copy_cancel_during_read_is_not_source_change_or_complete() {
        m55k_assert_cancel_during_read(4);
    }

    #[test]
    fn m55k_copy_exact_short_reads_remain_opaque_and_unconfirmed() {
        struct ShortReads<'a>(&'a [u8]);
        impl Read for ShortReads<'_> {
            fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
                let n = dst.len().min(self.0.len()).min(2);
                dst[..n].copy_from_slice(&self.0[..n]);
                self.0 = &self.0[n..];
                Ok(n)
            }
        }
        // Arbitrary synthetic byte boundary; no decoder, trim or timecode
        // interpretation in this production full-copy stage.
        let payload = [0xd1, 0, 9, 8, 7, 6, 5];
        let mut staged = Vec::new();
        let mut progress = Vec::new();
        assert_eq!(copy_exact(ShortReads(&payload), &mut staged, payload.len() as u64,
            || true, |n| progress.push(n)).unwrap(),
            format!("{:x}", Sha256::digest(payload)));
        assert_eq!(staged, payload);
        assert_eq!(progress, [2, 4, 6, 7]);
        for advertised in [6, 8] {
            assert_eq!(copy_exact(ShortReads(&payload), Vec::new(), advertised,
                || true, |_| {}), Err(Outcome::SourceChanged));
        }
        let permit = Permit::new();
        permit.pulse();
        assert!(permit.cancel()); // cancelling after staging still rejects final confirmation
        assert_eq!(commit_once(true, true, || permit.claim(),
            || panic!("staging is not publication")), Err::<(), _>(Outcome::Cancelled));
    }
}
