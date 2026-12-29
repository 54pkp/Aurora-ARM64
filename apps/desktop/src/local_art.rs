//! A narrow, registered loader for art Aurora owns. The opaque URI is a
//! compatibility token (the existing Steam UI uses file:// to recognize local
//! art), never a path to open. Untrusted URLs cannot register files.
//!
//! Adapted from Aurora MIT rc8 commit 527a93d8892ee52711287db82c084352620f7c71.
//! Copyright (c) 2026 SteamInRust contributors. MIT License; see repository LICENSE.

use egui::load::{Bytes, BytesLoadResult, BytesLoader, BytesPoll, LoadError};
use std::{
    collections::{HashMap, VecDeque, hash_map::RandomState},
    fs::{File, Metadata},
    hash::BuildHasher,
    io::{self, Read},
    path::{Component, Path, PathBuf},
    sync::{Arc, Condvar, LazyLock, Mutex, atomic::{AtomicU64, Ordering}, mpsc::{SyncSender, TrySendError}},
    time::{Duration, Instant, SystemTime},
};

const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;
const MAX_ENTRIES: usize = 512;
const MAX_CACHED_BYTES: usize = 32 * 1024 * 1024;
const REVALIDATE: Duration = Duration::from_secs(5);
const QUEUE_BACKOFF: Duration = Duration::from_millis(160);
const CAPACITY_BACKOFF: Duration = Duration::from_secs(2);
const CAPACITY_RECHECK: Duration = Duration::from_secs(30);
// A paint-scoped lookup is the demand signal this loader owns. Do not pin
// sources forever or treat background/legacy lookups as visible demand.
const PAINT_KEEP: Duration = Duration::from_secs(1);
const PREFIX: &str = "file:///aurora-local-art/";

#[derive(Clone, Hash, PartialEq, Eq)]
struct Registered {
    path: PathBuf,
    app: model::AppId,
    kind: &'static str,
    ext: &'static str,
    stamp: Fingerprint,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct Fingerprint {
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
    #[cfg(any(unix, windows))]
    identity: (u64, u64),
}

type ArtKey = (model::AppId, &'static str);

#[derive(Clone)]
struct Wake {
    ctx: egui::Context,
    view: egui::ViewportId,
}
impl Wake {
    fn from_context(ctx: &egui::Context) -> Self {
        Self { ctx: ctx.clone(), view: ctx.viewport_id() }
    }
    fn repaint(self) {
        self.ctx.request_repaint_of(self.view);
    }
}

// Legacy art URL helpers have no Ui/Context parameter. Scope a wake target
// to the paint pass, not to a process-global strong reference to a window.
thread_local! {
    static PAINT: std::cell::RefCell<Vec<Wake>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct Source {
    identity: Registered,
    uri: String,
    body: Bytes,
    size: egui::Vec2,
}

struct Slot {
    revision: u64,
    request: Option<u64>,
    mutation: Option<u64>,
    next_probe: Instant,
    touched: Instant,
    painted: Option<Instant>,
    capacity_hint: Option<(usize, Instant)>,
    prefer_mutation: bool,
    ready: Option<Source>,
    waiters: Vec<Wake>,
}
impl Slot {
    fn new(now: Instant) -> Self {
        Self {
            revision: ticket(), request: None, mutation: None,
            next_probe: now, touched: now, painted: None, capacity_hint: None,
            prefer_mutation: false, ready: None, waiters: Vec::new(),
        }
    }
    fn note_lookup(&mut self, now: Instant, in_paint: bool) {
        self.touched = now;
        if in_paint {
            self.painted = Some(now);
        }
    }
    fn paint_demand(&self, now: Instant) -> bool {
        self.painted.is_some_and(|last| now.saturating_duration_since(last) < PAINT_KEEP)
    }
    fn defer_capacity(&mut self, len: usize, now: Instant) {
        self.capacity_hint = Some((len, now + CAPACITY_RECHECK));
        self.next_probe = now + CAPACITY_BACKOFF;
    }
    fn idle(&self) -> bool {
        self.request.is_none() && self.mutation.is_none()
    }
    fn wait_for(&mut self, wake: &Wake) {
        if self.waiters.len() < 8 && !self.waiters.iter().any(|w|
            w.view == wake.view && w.ctx == wake.ctx
        ) {
            self.waiters.push(wake.clone());
        }
    }
}

#[derive(Default)]
struct Registry {
    slots: HashMap<ArtKey, Slot>,
    uris: HashMap<String, ArtKey>,
    cached_bytes: usize,
}
impl Registry {
    fn pull_source(&mut self, key: ArtKey) -> Option<usize> {
        if let Some(old) = self.slots.get_mut(&key).and_then(|slot| slot.ready.take()) {
            self.uris.remove(&old.uri);
            let len = old.body.len();
            self.cached_bytes -= len;
            Some(len)
        } else {
            None
        }
    }

    fn evict_slot(&mut self, now: Instant) -> bool {
        let Some((&key, _)) = self.slots.iter().filter(|(_, s)| s.idle())
            .min_by_key(|(key, s)| (s.paint_demand(now), s.touched, **key)) else { return false };
        let _ = self.pull_source(key);
        self.slots.remove(&key);
        true
    }

    fn slot(&mut self, key: ArtKey, now: Instant) -> Option<&mut Slot> {
        if !self.slots.contains_key(&key) && self.slots.len() >= MAX_ENTRIES && !self.evict_slot(now) {
            return None;
        }
        Some(self.slots.entry(key).or_insert_with(|| Slot::new(now)))
    }

    fn source_for(&self, uri: &str) -> Option<&Source> {
        let key = self.uris.get(uri)?;
        let source = self.slots.get(key)?.ready.as_ref()?;
        (source.uri == uri && (source.identity.app, source.identity.kind) == *key)
            .then_some(source)
    }

    fn accepts_probe(&self, job: &Probe) -> bool {
        self.slots.get(&job.key).is_some_and(|s|
            s.revision == job.revision && s.request == Some(job.id) && s.mutation.is_none()
        )
    }

    fn additional_room(&self, key: ArtKey, len: usize) -> usize {
        let replaced = self.slots[&key].ready.as_ref().map_or(0, |s| s.body.len());
        (self.cached_bytes - replaced + len).saturating_sub(MAX_CACHED_BYTES)
    }

    fn can_admit(&self, key: ArtKey, len: usize, now: Instant) -> bool {
        let needed = self.additional_room(key, len);
        needed == 0 || self.slots[&key].prefer_mutation || self.slots.iter()
            .filter(|(other, s)| **other != key && !s.paint_demand(now))
            .filter_map(|(_, s)| s.ready.as_ref())
            .map(|s| s.body.len())
            .sum::<usize>() >= needed
    }

    fn retry_due(&mut self, key: ArtKey, now: Instant) -> bool {
        let slot = &self.slots[&key];
        if now < slot.next_probe {
            return false;
        }
        if let Some((len, recheck)) = slot.capacity_hint {
            if now < recheck && !self.can_admit(key, len, now) {
                // Do not queue a read or schedule a repaint while the same
                // painted residents still fill the budget.
                self.slots.get_mut(&key).unwrap().next_probe = now + CAPACITY_BACKOFF;
                return false;
            }
        }
        true
    }

    fn make_room(&mut self, key: ArtKey, len: usize, now: Instant) -> bool {
        let mut needed = self.additional_room(key, len);
        if needed == 0 {
            return true;
        }
        // Do not sacrifice even one resident for a result that still would not
        // fit. The same fixed-budget visible set cannot be made complete by
        // continuously replacing one of its own compressed sources.
        if !self.can_admit(key, len, now) {
            return false;
        }
        let prefer = self.slots[&key].prefer_mutation;
        let mut victims: Vec<_> = self.slots.iter().filter_map(|(&other, s)| {
            let painted = s.paint_demand(now);
            (other != key && (!painted || prefer) && s.ready.is_some())
                .then_some((painted, s.touched, other))
        }).collect();
        victims.sort_unstable();
        for (_, _, victim) in victims {
            if let Some(bytes) = self.pull_source(victim) {
                self.slots.get_mut(&victim).unwrap().defer_capacity(bytes, now);
                needed = needed.saturating_sub(bytes);
                if needed == 0 {
                    return true;
                }
            }
        }
        // A validated single source is smaller than the total budget.
        debug_assert_eq!(needed, 0);
        false
    }

    fn publish(&mut self, job: &Probe, root: &Path, mut result: Option<Source>, now: Instant) -> Vec<Wake> {
        if !self.accepts_probe(job) {
            return Vec::new();
        }
        // Also validate the result against the original logical source. No pathname
        // from the UI or a loader URI can register a different slot.
        if result.as_ref().is_some_and(|s| {
            let (app, kind) = job.key;
            (s.identity.app, s.identity.kind) != job.key
                || s.identity.path != root.join(app.to_string()).join(format!("{kind}.{}", s.identity.ext))
        }) {
            result = None;
        }
        let mut blocked = None;
        if let Some(source) = &result {
            let len = source.body.len();
            if len > MAX_BYTES as usize {
                result = None;
            } else if !self.make_room(job.key, len, now) {
                blocked = Some(len);
                result = None;
            }
        }
        let changed = self.slots[&job.key].ready.as_ref().map(|s| s.uri.as_str())
            != result.as_ref().map(|s| s.uri.as_str());
        let _ = self.pull_source(job.key);
        if let Some(source) = result {
            self.cached_bytes += source.body.len();
            self.uris.insert(source.uri.clone(), job.key);
            self.slots.get_mut(&job.key).unwrap().ready = Some(source);
        }
        let slot = self.slots.get_mut(&job.key).unwrap();
        slot.request = None;
        slot.prefer_mutation = false;
        slot.capacity_hint = None;
        slot.next_probe = now + REVALIDATE;
        if let Some(len) = blocked {
            slot.defer_capacity(len, now);
        }
        let waiters = std::mem::take(&mut slot.waiters);
        if changed { waiters } else { Vec::new() }
    }

    fn apply_mutation(&mut self, key: ArtKey, id: u64) {
        let _ = self.pull_source(key);
        if let Some(slot) = self.slots.get_mut(&key) {
            slot.revision = id;
            slot.request = None;
            slot.mutation = Some(id);
            slot.capacity_hint = None;
            slot.prefer_mutation = false;
        }
    }

    fn finish_mutation(&mut self, key: ArtKey, id: u64, now: Instant) -> Option<Vec<Wake>> {
        let slot = self.slots.get_mut(&key)?;
        if slot.mutation != Some(id) || slot.revision != id {
            return None;
        }
        slot.mutation = None;
        // An explicit change/reset retires the old URI immediately and does
        // not wait for the passive capacity cooldown.
        slot.prefer_mutation = true;
        slot.next_probe = now;
        Some(std::mem::take(&mut slot.waiters))
    }
}

static KNOWN: LazyLock<Mutex<Registry>> = LazyLock::new(Default::default);
static TOKEN_A: LazyLock<RandomState> = LazyLock::new(RandomState::new);
static TOKEN_B: LazyLock<RandomState> = LazyLock::new(RandomState::new);
static SEQUENCE: AtomicU64 = AtomicU64::new(1);

fn ticket() -> u64 {
    SEQUENCE.fetch_add(1, Ordering::Relaxed)
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "untrusted artwork")
}

fn approved_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "capsule" => Some("capsule"),
        "hero" => Some("hero"),
        "logo" => Some("logo"),
        _ => None,
    }
}

fn approved_ext(ext: &str) -> Option<&'static str> {
    match ext {
        "png" => Some("png"),
        "jpeg" => Some("jpeg"),
        "jpg" => Some("jpg"),
        "webp" => Some("webp"),
        _ => None,
    }
}

fn matches_magic(ext: &str, header: &[u8]) -> bool {
    match ext {
        "png" => header.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => header.starts_with(b"\xff\xd8\xff"),
        "webp" => header.len() >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP",
        _ => false,
    }
}

fn fingerprint(file: &File) -> io::Result<Fingerprint> {
    let meta: Metadata = file.metadata()?;
    if !meta.is_file() || local::is_symlink_or_reparse(&meta)
        || meta.len() == 0 || meta.len() > MAX_BYTES
    {
        return Err(invalid());
    }
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;
    #[cfg(unix)]
    if meta.nlink() != 1 {
        return Err(invalid());
    }
    Ok(Fingerprint {
        len: meta.len(),
        modified: meta.modified()?,
        created: meta.created().ok(),
        #[cfg(unix)]
        identity: (meta.dev(), meta.ino()),
        #[cfg(windows)]
        identity: windows_identity(file)?,
    })
}

// Walk every directory descriptor on the production Linux path. A symlink
// substituted between checks cannot retarget an open to a different parent.
#[cfg(target_os = "linux")]
fn secure_open(path: &Path) -> io::Result<File> {
    use std::ffi::CString;
    use std::os::{fd::{AsRawFd, FromRawFd}, unix::ffi::OsStrExt};

    let mut parts = path.components().peekable();
    if parts.next() != Some(Component::RootDir) {
        return Err(invalid());
    }
    let mut dir = File::open("/")?;
    while let Some(Component::Normal(name)) = parts.next() {
        let name = CString::new(name.as_bytes()).map_err(|_| invalid())?;
        let last = parts.peek().is_none();
        let flags = libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC |
            if last { libc::O_NONBLOCK } else { libc::O_DIRECTORY };
        // SAFETY: the directory descriptor and CString outlive this call;
        // O_CREAT is not passed and an owned descriptor is returned on success.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let next = unsafe { File::from_raw_fd(fd) };
        if last {
            return Ok(next);
        }
        dir = next;
    }
    Err(invalid())
}

#[cfg(windows)]
#[repr(C)]
struct HandleFileInfo {
    attributes: u32, creation: [u32; 2], access: [u32; 2], write: [u32; 2],
    volume: u32, size_high: u32, size_low: u32, links: u32, index_high: u32, index_low: u32,
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetDriveTypeW(root: *const u16) -> u32;
    fn GetFileInformationByHandle(handle: *mut std::ffi::c_void, info: *mut HandleFileInfo) -> i32;
    fn GetFinalPathNameByHandleW(handle: *mut std::ffi::c_void, path: *mut u16, len: u32, flags: u32) -> u32;
}

#[cfg(windows)]
fn windows_identity(file: &File) -> io::Result<(u64, u64)> {
    use std::os::windows::io::AsRawHandle;
    let mut info = std::mem::MaybeUninit::<HandleFileInfo>::uninit();
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), info.as_mut_ptr()) } == 0 {
        return Err(invalid());
    }
    // The Win32 call initializes the complete BY_HANDLE_FILE_INFORMATION on success.
    let info = unsafe { info.assume_init() };
    if info.links != 1 {
        return Err(invalid());
    }
    Ok((u64::from(info.volume), (u64::from(info.index_high) << 32) | u64::from(info.index_low)))
}

#[cfg(windows)]
fn secure_open(path: &Path) -> io::Result<File> {
    use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
    use std::path::Prefix;

    // Reject UNC, extended/device names and mapped network drives before
    // querying the filesystem. The configured Aurora root must be local.
    let Some(Component::Prefix(prefix)) = path.components().next() else { return Err(invalid()) };
    let Prefix::Disk(letter) = prefix.kind() else { return Err(invalid()) };
    if !path.is_absolute() || path.components().skip(2).any(|part| !matches!(part, Component::Normal(_))) {
        return Err(invalid());
    }
    let drive = [letter as u16, b':' as u16, b'\\' as u16, 0];
    if !matches!(unsafe { GetDriveTypeW(drive.as_ptr()) }, 2 | 3 | 6) {
        return Err(invalid());
    }
    for dir in path.ancestors().skip(1) {
        let meta = dir.symlink_metadata()?;
        if !meta.is_dir() || local::is_symlink_or_reparse(&meta) {
            return Err(invalid());
        }
    }
    let file = std::fs::OpenOptions::new()
        .read(true).custom_flags(0x0020_0000) // FILE_FLAG_OPEN_REPARSE_POINT
        .open(path)?;
    // Check the actual opened handle, not a second pathname lookup.
    let handle = file.as_raw_handle();
    let needed = unsafe { GetFinalPathNameByHandleW(handle, std::ptr::null_mut(), 0, 0) };
    if needed == 0 || needed > 32768 {
        return Err(invalid());
    }
    let mut actual = vec![0_u16; needed as usize + 1];
    let n = unsafe { GetFinalPathNameByHandleW(handle, actual.as_mut_ptr(), actual.len() as u32, 0) };
    if n == 0 || n as usize >= actual.len() {
        return Err(invalid());
    }
    let expected: Vec<u16> = r"\\?\".encode_utf16().chain(path.as_os_str().encode_wide()).collect();
    if !String::from_utf16_lossy(&actual[..n as usize])
        .eq_ignore_ascii_case(&String::from_utf16_lossy(&expected))
    {
        return Err(invalid());
    }
    Ok(file)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn secure_open(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(invalid());
    }
    for part in path.ancestors() {
        if local::is_symlink_or_reparse(&part.symlink_metadata()?) {
            return Err(invalid());
        }
    }
    File::open(path)
}

fn token(entry: &Registered, revision: u64) -> String {
    let identity = (entry, revision);
    format!("{PREFIX}{:016x}{:016x}.{}",
        TOKEN_A.hash_one(identity), TOKEN_B.hash_one(identity), entry.ext)
}

// Disk, full bytes, and decoder header validation belong to the source worker.
// Preserve all original local-only and same-file checks on that exact handle.
fn read_source(root: &Path, app: model::AppId, kind: &str, ext: &str, revision: u64) -> Option<Source> {
    let kind = approved_kind(kind)?;
    let ext = approved_ext(ext)?;
    if app == 0 || !root.is_absolute() || root.file_name()?.to_str()? != "custom-art" {
        return None;
    }
    let path = root.join(app.to_string()).join(format!("{kind}.{ext}"));
    let file = secure_open(&path).ok()?;
    let before = fingerprint(&file).ok()?;
    let mut header = [0; 12];
    (&file).read_exact(&mut header).ok()?;
    if !matches_magic(ext, &header) {
        return None;
    }
    let mut bytes = Vec::with_capacity(before.len as usize);
    bytes.extend_from_slice(&header);
    (&file).take(MAX_BYTES + 1 - header.len() as u64).read_to_end(&mut bytes).ok()?;
    let after = fingerprint(&file).ok()?;
    if before != after || bytes.len() as u64 != before.len
        || fingerprint(&secure_open(&path).ok()?).ok()? != before
    {
        return None;
    }
    let dims = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format().ok()?.into_dimensions().ok()?;
    if dims.0 == 0 || dims.1 == 0 || dims.0 > 8192 || dims.1 > 8192
        || u64::from(dims.0) * u64::from(dims.1) > MAX_PIXELS
    {
        return None;
    }
    let identity = Registered { path, app, kind, ext, stamp: before };
    Some(Source {
        uri: token(&identity, revision), identity, body: Bytes::from(bytes),
        size: egui::vec2(dims.0 as f32, dims.1 as f32),
    })
}

struct Probe { key: ArtKey, revision: u64, id: u64 }
struct Mutation { key: ArtKey, id: u64, wake: Wake, apply: Box<dyn FnOnce() + Send> }

static PROBES: LazyLock<SyncSender<Probe>> = LazyLock::new(|| {
    let (send, recv) = std::sync::mpsc::sync_channel::<Probe>(32);
    let recv = Arc::new(Mutex::new(recv));
    for i in 0..2 {
        let recv = recv.clone();
        let _ = std::thread::Builder::new().name(format!("aurora-local-art-{i}")).spawn(move || {
            loop {
                let Ok(job) = recv.lock().unwrap().recv() else { break };
                if !KNOWN.lock().unwrap().accepts_probe(&job) {
                    continue;
                }
                let root = client::store::config_dir().join("custom-art");
                let (app, kind) = job.key;
                let found = ["png", "jpg", "jpeg", "webp"].iter()
                    .find_map(|ext| read_source(&root, app, kind, ext, job.revision));
                let wakes = KNOWN.lock().unwrap().publish(&job, &root, found, Instant::now());
                for wake in wakes {
                    wake.repaint();
                }
            }
        });
    }
    send
});

const MAX_MUTATION_KEYS: usize = 8;

#[derive(Default)]
struct MutationQueue {
    order: VecDeque<ArtKey>,
    by_key: HashMap<ArtKey, Mutation>,
}
impl MutationQueue {
    fn push_latest(&mut self, work: Mutation) -> bool {
        let key = work.key;
        if self.by_key.contains_key(&key) {
            self.by_key.insert(key, work);
            return true;
        }
        if self.order.len() >= MAX_MUTATION_KEYS {
            return false;
        }
        self.order.push_back(key);
        self.by_key.insert(key, work);
        true
    }

    fn take(&mut self) -> Option<Mutation> {
        let key = self.order.pop_front()?;
        self.by_key.remove(&key)
    }
}

struct Mutator {
    queue: Arc<(Mutex<MutationQueue>, Condvar)>,
    available: bool,
}

static MUTATIONS: LazyLock<Mutator> = LazyLock::new(|| {
    let queue = Arc::new((Mutex::new(MutationQueue::default()), Condvar::new()));
    let inbox = queue.clone();
    let worker = std::thread::Builder::new().name("aurora-custom-art-change".into()).spawn(move || {
        loop {
            let work = {
                let (lock, signal) = &*inbox;
                let mut pending = lock.lock().unwrap();
                loop {
                    if let Some(work) = pending.take() {
                        break work;
                    }
                    pending = signal.wait(pending).unwrap();
                }
            };
            let current = KNOWN.lock().unwrap().slots.get(&work.key)
                .is_some_and(|s| s.mutation == Some(work.id));
            if !current {
                continue;
            }
            // Preserve the existing guarded persistence helpers. Serial writes
            // plus latest-per-slot queueing keep a late selection from replacing a reset.
            (work.apply)();
            let wakes = KNOWN.lock().unwrap().finish_mutation(work.key, work.id, Instant::now());
            if let Some(mut wakes) = wakes {
                work.wake.ctx.forget_all_images();
                wakes.retain(|w| w.ctx != work.wake.ctx || w.view != work.wake.view);
                work.wake.repaint();
                for wake in wakes {
                    wake.repaint();
                }
            }
        }
    });
    Mutator { queue, available: worker.is_ok() }
});

pub(crate) fn change(ctx: &egui::Context, app: model::AppId, kind: &str, apply: impl FnOnce() + Send + 'static) {
    let (Some(kind), true) = (approved_kind(kind), app != 0) else { return };
    if !MUTATIONS.available {
        return;
    }
    let key = (app, kind);
    let wake = Wake::from_context(ctx);
    let view = wake.view;
    let mut known = KNOWN.lock().unwrap();
    if known.slot(key, Instant::now()).is_none() {
        return;
    }
    let id = ticket();
    let (lock, signal) = &*MUTATIONS.queue;
    let mut queue = lock.lock().unwrap();
    if queue.push_latest(Mutation { key, id, wake, apply: Box::new(apply) }) {
        // Commit acceptance while holding both locks, before the worker can take it.
        known.apply_mutation(key, id);
        drop(known);
        drop(queue);
        signal.notify_one();
        ctx.request_repaint_of(view);
    }
}

pub(crate) fn lookup(app: model::AppId, kind: &str) -> Option<String> {
    let kind = approved_kind(kind)?;
    if app == 0 {
        return None;
    }
    let wake = PAINT.with(|stack| stack.borrow().last().cloned());
    let key = (app, kind);
    let now = Instant::now();
    let mut known = KNOWN.lock().ok()?;
    let slot = known.slot(key, now)?;
    slot.note_lookup(now, wake.is_some());
    let uri = slot.ready.as_ref().map(|s| s.uri.clone());
    if slot.mutation.is_some() || slot.request.is_some() {
        if let Some(w) = &wake {
            slot.wait_for(w);
        }
        return uri;
    }
    if !known.retry_due(key, now) {
        return uri;
    }
    let slot = known.slots.get_mut(&key)?;
    let id = ticket();
    let probe = Probe { key, revision: slot.revision, id };
    let retry = match PROBES.try_send(probe) {
        Ok(()) => {
            slot.request = Some(id);
            if let Some(w) = &wake {
                slot.wait_for(w);
            }
            None
        }
        Err(TrySendError::Full(_)) => Some(QUEUE_BACKOFF),
        Err(TrySendError::Disconnected(_)) => Some(REVALIDATE),
    };
    if let Some(retry) = retry {
        slot.next_probe = now + retry;
        drop(known);
        if let Some(w) = wake {
            w.ctx.request_repaint_after_for(retry, w.view);
        }
    }
    uri
}

pub(crate) fn is_registered_uri(uri: &str) -> bool {
    !uri.starts_with(PREFIX) || KNOWN.lock().ok().is_some_and(|known| known.source_for(uri).is_some())
}

pub(crate) fn install(ctx: &egui::Context) {
    let loader = LocalArt;
    if !ctx.is_loader_installed(loader.id()) {
        ctx.add_bytes_loader(Arc::new(loader));
        ctx.on_begin_pass("aurora-local-art-begin", Arc::new(|ui| {
            PAINT.with(|stack| stack.borrow_mut().push(Wake::from_context(ui.ctx())));
        }));
        ctx.on_end_pass("aurora-local-art-end", Arc::new(|ui| {
            PAINT.with(|stack| {
                let mut stack = stack.borrow_mut();
                let view = ui.ctx().viewport_id();
                if let Some(index) = stack.iter().rposition(|w| w.view == view && &w.ctx == ui.ctx()) {
                    stack.remove(index);
                }
            });
        }));
    }
}

struct LocalArt;

impl BytesLoader for LocalArt {
    fn id(&self) -> &str { egui::generate_loader_id!(LocalArt) }

    fn load(&self, _: &egui::Context, uri: &str) -> BytesLoadResult {
        if !uri.starts_with(PREFIX) {
            return Err(LoadError::NotSupported);
        }
        let known = KNOWN.lock().map_err(|_| LoadError::Loading("local artwork unavailable".into()))?;
        let source = known.source_for(uri)
            .ok_or_else(|| LoadError::Loading("HTTP 404 local artwork unavailable".into()))?;
        let mime = match source.identity.ext { "png" => "image/png", "webp" => "image/webp", _ => "image/jpeg" };
        Ok(BytesPoll::Ready { size: Some(source.size), bytes: source.body.clone(), mime: Some(mime.into()) })
    }

    // Keep small, bounded compressed sources across texture uploads. A newer
    // Change/Reset revokes the actual registration independently of egui.
    fn forget(&self, _: &str) {}
    fn forget_all(&self) {}
    fn byte_size(&self) -> usize {
        KNOWN.lock().map_or(0, |known| known.cached_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png() -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgba8(2, 2).write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    fn fixture(app: model::AppId) -> (tempfile::TempDir, PathBuf) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("custom-art");
        let path = root.join(app.to_string());
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("capsule.png"), png()).unwrap();
        (temp, root)
    }

    fn pending(reg: &mut Registry, key: ArtKey, now: Instant) -> Probe {
        let slot = reg.slot(key, now).unwrap();
        let id = ticket();
        slot.request = Some(id);
        Probe { key, id, revision: slot.revision }
    }

    fn synthetic(root: &Path, job: &Probe, len: usize) -> Source {
        let (app, kind) = job.key;
        let stamp = Fingerprint {
            len: len as u64,
            modified: std::time::UNIX_EPOCH,
            created: None,
            #[cfg(any(unix, windows))]
            identity: (1, u64::from(app)),
        };
        let identity = Registered {
            path: root.join(app.to_string()).join(format!("{kind}.png")),
            app, kind, ext: "png", stamp,
        };
        Source {
            uri: token(&identity, job.revision), identity,
            body: Bytes::from(vec![0; len]), size: egui::vec2(2.0, 2.0),
        }
    }

    fn publish_synthetic(
        reg: &mut Registry, root: &Path, key: ArtKey, len: usize, now: Instant, wake: &Wake,
    ) -> (String, usize) {
        let job = pending(reg, key, now);
        reg.slots.get_mut(&key).unwrap().wait_for(wake);
        let source = synthetic(root, &job, len);
        let uri = source.uri.clone();
        (uri, reg.publish(&job, root, Some(source), now).len())
    }

    #[test]
    fn w52_local_art_three_large_covers_do_not_rotate_visible_residents() {
        const LEN: usize = 12 * 1024 * 1024;
        let root = Path::new("custom-art");
        let [a, b, c] = [(101, "capsule"), (102, "capsule"), (103, "capsule")];
        let mut reg = Registry::default();
        let now = Instant::now();
        let wake = Wake::from_context(&egui::Context::default());
        for key in [a, b, c] {
            reg.slot(key, now).unwrap().note_lookup(now, true);
        }
        let (a_uri, a_wake) = publish_synthetic(&mut reg, root, a, LEN, now, &wake);
        let (b_uri, b_wake) = publish_synthetic(&mut reg, root, b, LEN, now, &wake);
        let (c_uri, c_wake) = publish_synthetic(&mut reg, root, c, LEN, now, &wake);
        assert_eq!((a_wake, b_wake, c_wake), (1, 1, 0));
        assert_eq!(reg.cached_bytes, 2 * LEN);
        assert!(reg.source_for(&c_uri).is_none());
        assert_eq!(reg.slots[&c].next_probe, now + CAPACITY_BACKOFF);
        assert_eq!(reg.slots[&c].capacity_hint, Some((LEN, now + CAPACITY_RECHECK)));

        let mut extra_probes = 0;
        for step in 1..=60 {
            let frame = now + Duration::from_millis(step * 100);
            for key in [a, b, c] {
                reg.slots.get_mut(&key).unwrap().note_lookup(frame, true);
            }
            if reg.retry_due(c, frame) { extra_probes += 1; }
            assert!(reg.source_for(&a_uri).is_some());
            assert!(reg.source_for(&b_uri).is_some());
            assert_eq!(reg.cached_bytes, 2 * LEN);
        }
        assert_eq!(extra_probes, 0);

        // On genuine new demand, previously offscreen bytes can be reclaimed.
        let scrolled = now + Duration::from_secs(8);
        for key in [b, c] {
            reg.slots.get_mut(&key).unwrap().note_lookup(scrolled, true);
        }
        assert!(reg.retry_due(c, scrolled));
        let (c_uri, c_wake) = publish_synthetic(&mut reg, root, c, LEN, scrolled, &wake);
        assert_eq!(c_wake, 1);
        assert!(reg.source_for(&a_uri).is_none());
        assert!(reg.source_for(&b_uri).is_some());
        assert!(reg.source_for(&c_uri).is_some());
        assert_eq!(reg.cached_bytes, 2 * LEN);
        assert_eq!(reg.slots[&a].next_probe, scrolled + CAPACITY_BACKOFF);
    }

    #[test]
    fn w52_local_art_cold_lru_and_explicit_change_respect_capacity() {
        const LEN: usize = 12 * 1024 * 1024;
        let root = Path::new("custom-art");
        let [a, b, c] = [(104, "capsule"), (105, "capsule"), (106, "capsule")];
        let now = Instant::now();
        let mut reg = Registry::default();
        let wake = Wake::from_context(&egui::Context::default());
        reg.slot(a, now).unwrap().note_lookup(now, true);
        let (a_uri, _) = publish_synthetic(&mut reg, root, a, LEN, now, &wake);
        let later = now + Duration::from_millis(1);
        // b is newer than a by LRU, but was not requested while painting.
        reg.slot(b, later).unwrap().note_lookup(later, false);
        let (b_uri, _) = publish_synthetic(&mut reg, root, b, LEN, later, &wake);
        reg.slot(c, later).unwrap().note_lookup(later, true);
        let (c_uri, _) = publish_synthetic(&mut reg, root, c, LEN, later, &wake);
        assert!(reg.source_for(&a_uri).is_some());
        assert!(reg.source_for(&b_uri).is_none());
        assert!(reg.source_for(&c_uri).is_some());
        assert!(!reg.retry_due(b, later));

        let retired = pending(&mut reg, b, later);
        let change = ticket();
        reg.apply_mutation(b, change);
        assert!(!reg.accepts_probe(&retired));
        assert!(reg.finish_mutation(b, change, later).is_some());
        assert!(reg.retry_due(b, later));
        let (new_b, count) = publish_synthetic(&mut reg, root, b, LEN, later, &wake);
        assert_ne!(b_uri, new_b);
        assert_eq!(count, 1);
        assert!(reg.source_for(&new_b).is_some());
        assert!(reg.source_for(&b_uri).is_none());
        assert_eq!(reg.cached_bytes, 2 * LEN);
        assert!(!reg.slots[&b].prefer_mutation);
    }

    #[test]
    fn w52_local_art_revalidation_only_wakes_for_publication_changes() {
        let root = Path::new("custom-art");
        let key = (107, "capsule");
        let now = Instant::now();
        let mut reg = Registry::default();
        let wake = Wake::from_context(&egui::Context::default());
        let (uri, count) = publish_synthetic(&mut reg, root, key, 256, now, &wake);
        assert_eq!(count, 1);
        let time = now + REVALIDATE;
        let (same, count) = publish_synthetic(&mut reg, root, key, 256, time, &wake);
        assert_eq!((same, count), (uri.clone(), 0));
        assert!(reg.source_for(&uri).is_some());
        for (delay, expected) in [(2, 1), (3, 0)] {
            let time = now + REVALIDATE * delay;
            let job = pending(&mut reg, key, time);
            reg.slots.get_mut(&key).unwrap().wait_for(&wake);
            assert_eq!(reg.publish(&job, root, None, time).len(), expected);
            assert!(reg.source_for(&uri).is_none());
        }
    }

    #[test]
    fn w28_local_art_misses_do_not_block_and_warm_source_does_not_reopen() {
        let key = (896_101, "capsule");
        let (_tmp, root) = fixture(key.0);
        let mut reg = Registry::default();
        let now = Instant::now();
        let probe = pending(&mut reg, key, now);
        let (entered, in_flight) = std::sync::mpsc::channel();
        let (allow, slow) = std::sync::mpsc::channel();
        let revision = probe.revision;
        let base = root.clone();
        let worker = std::thread::spawn(move || {
            entered.send(()).unwrap();
            slow.recv().unwrap();
            read_source(&base, key.0, key.1, "png", revision)
        });
        in_flight.recv().unwrap();
        let wake = Wake::from_context(&egui::Context::default());
        // Repeated paints while synthetic I/O is suspended only add one waiter.
        for _ in 0..10 {
            let slot = reg.slots.get_mut(&key).unwrap();
            assert!(slot.ready.is_none());
            assert_eq!(slot.request, Some(probe.id));
            slot.wait_for(&wake);
        }
        allow.send(()).unwrap();
        let source = worker.join().unwrap().unwrap();
        let uri = source.uri.clone();
        assert_eq!(reg.publish(&probe, &root, Some(source), now).len(), 1);
        assert_eq!(reg.source_for(&uri).unwrap().size, egui::vec2(2.0, 2.0));
        std::fs::write(root.join(key.0.to_string()).join("capsule.png"), b"replacement").unwrap();
        // Warm source returns the checked immutable bytes. A later probe of the
        // same file no longer advertises its old revision.
        assert_eq!(reg.source_for(&uri).unwrap().body.as_ref(), png().as_slice());
        let newer = pending(&mut reg, key, now + REVALIDATE);
        reg.publish(&newer, &root, read_source(&root, key.0, key.1, "png", newer.revision), now);
        assert!(reg.source_for(&uri).is_none());
    }

    #[test]
    fn w28_local_art_reselect_reset_and_foreign_slot_discard_late_result() {
        let key = (896_102, "capsule");
        let (_tmp, root) = fixture(key.0);
        let now = Instant::now();
        let mut reg = Registry::default();
        let old = pending(&mut reg, key, now);
        let source = read_source(&root, key.0, key.1, "png", old.revision).unwrap();
        let uri = source.uri.clone();
        let change = ticket();
        let clear = ticket();
        reg.apply_mutation(key, change);
        reg.apply_mutation(key, clear);
        assert!(reg.finish_mutation(key, change, now).is_none());
        assert!(reg.publish(&old, &root, Some(source), now).is_empty());
        assert!(reg.source_for(&uri).is_none());
        assert!(reg.finish_mutation(key, clear, now).is_some());
        let foreign = pending(&mut reg, (896_103, "capsule"), now);
        reg.publish(&foreign, &root, read_source(&root, key.0, key.1, "png", foreign.revision), now);
        assert!(reg.slots[&foreign.key].ready.is_none());
        // The same AppID in another configured root is still a foreign source.
        let (_other_tmp, other_root) = fixture(key.0);
        let rival = pending(&mut reg, key, now);
        reg.publish(&rival, &root, read_source(&other_root, key.0, key.1, "png", rival.revision), now);
        assert!(reg.slots[&key].ready.is_none());
        let newest = pending(&mut reg, key, now);
        let new = read_source(&root, key.0, key.1, "png", newest.revision).unwrap();
        assert_ne!(new.uri, uri);
        reg.publish(&newest, &root, Some(new), now);
        assert_eq!(reg.uris.len(), 1);
        assert!(reg.source_for(&uri).is_none());
    }

    #[test]
    fn w28_local_art_mutation_queue_coalesces_newest_slot_even_at_capacity() {
        let ctx = egui::Context::default();
        let mut queue = MutationQueue::default();
        let request = |app, id| Mutation {
            key: (app, "capsule"), id, wake: Wake::from_context(&ctx), apply: Box::new(|| {}),
        };
        for app in 1..=MAX_MUTATION_KEYS as model::AppId {
            assert!(queue.push_latest(request(app, u64::from(app))));
        }
        assert!(!queue.push_latest(request(100, 100)));
        assert!(queue.push_latest(request(1, 101)));
        assert_eq!(queue.order.len(), MAX_MUTATION_KEYS);
        assert_eq!(queue.take().unwrap().id, 101);
        assert_eq!(queue.take().unwrap().id, 2);
    }

    #[test]
    fn w28_local_art_only_exact_owned_slots_and_valid_files() {
        let app = 896_104;
        let (temp, root) = fixture(app);
        let path = root.join(app.to_string());
        let result = read_source(&root, app, "capsule", "png", 1).unwrap();
        assert!(result.uri.starts_with(PREFIX));
        assert!(!result.uri.contains("capsule"));
        assert!(read_source(&root, app, "../capsule", "png", 1).is_none());
        assert!(read_source(&root, app, "hero", "../png", 1).is_none());
        assert!(read_source(temp.path(), app, "hero", "png", 1).is_none());
        assert!(read_source(&root, 0, "capsule", "png", 1).is_none());
        std::fs::write(path.join("hero.png"), b"not a registered image").unwrap();
        assert!(read_source(&root, app, "hero", "png", 1).is_none());
        let huge = File::create(path.join("logo.png")).unwrap();
        huge.set_len(MAX_BYTES + 1).unwrap();
        assert!(read_source(&root, app, "logo", "png", 1).is_none());
        let ctx = egui::Context::default();
        install(&ctx);
        for raw in ["file:///tmp/capsule.png", "file://attacker/share/a.png", "file:///aurora-local-art/guess.png"] {
            assert!(ctx.try_load_bytes(raw).is_err());
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn w28_local_art_rejects_links_and_path_component_escape() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("custom-art");
        let outside = temp.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("capsule.png"), png()).unwrap();
        symlink(&outside, root.join("896105")).unwrap();
        assert!(read_source(&root, 896105, "capsule", "png", 1).is_none());
        let slot = root.join("896106");
        std::fs::create_dir(&slot).unwrap();
        symlink(outside.join("capsule.png"), slot.join("capsule.png")).unwrap();
        assert!(read_source(&root, 896106, "capsule", "png", 1).is_none());
        std::fs::hard_link(outside.join("capsule.png"), slot.join("hero.png")).unwrap();
        assert!(read_source(&root, 896106, "hero", "png", 1).is_none());
    }
}
