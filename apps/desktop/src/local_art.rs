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

pub(crate) const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PIXELS: u64 = 32 * 1024 * 1024;
pub(crate) const MAX_SIDE: u32 = 8192;
const MAX_DECODE_ALLOC: u64 = 256 * 1024 * 1024;

pub(crate) fn bounded_dimensions(width: u32, height: u32) -> bool {
    width != 0 && height != 0 && width <= MAX_SIDE && height <= MAX_SIDE
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}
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

#[derive(Clone)]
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
    mutation_dirty: bool,
    next_probe: Instant,
    touched: Instant,
    painted: Option<Instant>,
    capacity_hint: Option<(usize, Instant)>,
    prefer_mutation: bool,
    ready: Option<Source>,
    probed: bool,
    waiters: Vec<Wake>,
}
impl Slot {
    fn new(now: Instant) -> Self {
        Self {
            revision: ticket(), request: None, mutation: None, mutation_dirty: false,
            next_probe: now, touched: now, painted: None, capacity_hint: None,
            prefer_mutation: false, ready: None, probed: false, waiters: Vec::new(),
        }
    }
    fn lookup_state(&self) -> LookupState {
        if let Some(source) = &self.ready {
            LookupState::Ready(Some(source.uri.clone()))
        } else if self.probed && self.capacity_hint.is_none() {
            LookupState::Ready(None)
        } else {
            LookupState::Probing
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

    // Only the admitted job may borrow its current slot's prior validated bytes.
    // Clone the immutable Bytes handle and release the registry before disk I/O.
    fn ready_for_probe(&self, job: &Probe) -> Option<Option<Source>> {
        self.accepts_probe(job).then(|| self.slots[&job.key].ready.clone())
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
        let was_probed = self.slots[&job.key].probed;
        let was_available = was_probed && self.slots[&job.key].capacity_hint.is_none();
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
        slot.probed = was_probed || blocked.is_none();
        slot.prefer_mutation = false;
        slot.capacity_hint = None;
        slot.next_probe = now + REVALIDATE;
        if let Some(len) = blocked {
            slot.defer_capacity(len, now);
        }
        // Cold absence is a publication even without bytes. Neither a cold
        // overflow nor a still-blocked retry changes the observable state.
        let available = slot.probed && slot.capacity_hint.is_none();
        let waiters = std::mem::take(&mut slot.waiters);
        if changed || was_available != available {
            waiters
        } else {
            Vec::new()
        }
    }

    fn apply_mutation(&mut self, key: ArtKey, id: u64) {
        // An accepted selection is not a successful write. Keep the previous
        // immutable source usable while the worker validates this operation.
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
        slot.mutation_dirty = false;
        // Permit immediate worker readback or a fresh asynchronous probe.
        slot.prefer_mutation = true;
        slot.next_probe = now;
        Some(std::mem::take(&mut slot.waiters))
    }

    fn settle_mutation(
        &mut self, key: ArtKey, id: u64, root: &Path, readback: MutationReadback, now: Instant,
    ) -> Option<(ChangeStatus, Vec<Wake>, Option<String>)> {
        let mut wakes = self.finish_mutation(key, id, now)?;
        let old = self.slots[&key].ready.as_ref().map(|s| s.uri.clone());
        let mut status = readback.status;
        if let Some(found) = readback.publication {
            let desired = found.as_ref().map(|s| s.uri.clone());
            // Same revision/key checks and byte-capacity accounting as a probe.
            self.slots.get_mut(&key)?.request = Some(id);
            wakes.extend(self.publish(&Probe { key, revision: id, id }, root, found, now));
            if status == ChangeStatus::Applied
                && self.slots[&key].ready.as_ref().map(|s| &s.uri) != desired.as_ref()
            {
                status = ChangeStatus::Failed(ChangeError::Readback);
            }
        }
        let retired = old.filter(|uri| self.source_for(uri).is_none());
        Some((status, wakes, retired))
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

// Internal, exact app-art candidates already selected by a trusted resolver.
// These helpers neither register paths nor accept an external URI. Reuse the
// same platform no-follow open and same-handle/path identity checks as custom
// art, with a smaller caller-supplied bound for the album worker.
pub(crate) fn read_verified_art_source(path: &Path, max_bytes: u64) -> Option<Vec<u8>> {
    if max_bytes == 0 || max_bytes > MAX_BYTES { return None; }
    let file = secure_open(path).ok()?;
    let before = fingerprint(&file).ok()?;
    if before.len > max_bytes { return None; }
    let mut bytes = Vec::with_capacity(before.len as usize);
    (&file).take(max_bytes + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 != before.len || fingerprint(&file).ok()? != before
        || fingerprint(&secure_open(path).ok()?).ok()? != before
    { return None; }
    Some(bytes)
}

pub(crate) fn verified_art_dimensions(path: &Path, max_bytes: u64) -> Option<(u32,u32)> {
    const HEADER_BYTES: u64 = 256 * 1024;
    if max_bytes == 0 || max_bytes > MAX_BYTES { return None; }
    let file = secure_open(path).ok()?;
    let before = fingerprint(&file).ok()?;
    if before.len > max_bytes { return None; }
    let limit = before.len.min(HEADER_BYTES);
    let mut header = Vec::with_capacity(limit as usize);
    (&file).take(limit).read_to_end(&mut header).ok()?;
    if header.len() as u64 != limit || fingerprint(&file).ok()? != before
        || fingerprint(&secure_open(path).ok()?).ok()? != before
    { return None; }
    let reader = image::ImageReader::new(std::io::Cursor::new(header)).with_guessed_format().ok()?;
    match reader.format()? {
        image::ImageFormat::Jpeg | image::ImageFormat::Png | image::ImageFormat::WebP =>
            reader.into_dimensions().ok(),
        _ => None,
    }
}

fn expected_format(ext: &str) -> Option<image::ImageFormat> {
    match ext {
        "png" => Some(image::ImageFormat::Png),
        "jpg" | "jpeg" => Some(image::ImageFormat::Jpeg),
        "webp" => Some(image::ImageFormat::WebP),
        _ => None,
    }
}

fn complete_image_envelope(bytes: &[u8], format: image::ImageFormat) -> bool {
    match format {
        // Reject truncated or trailing-corrupted streams even when a decoder
        // tolerates partial scanlines; full decode still verifies the pixels.
        image::ImageFormat::Png => bytes.ends_with(b"\0\0\0\0IEND\xaeB\x60\x82"),
        image::ImageFormat::Jpeg => bytes.ends_with(b"\xff\xd9"),
        image::ImageFormat::WebP => bytes.get(4..8).and_then(|size| {
            Some(u32::from_le_bytes(size.try_into().ok()?))
        }).is_some_and(|len| u64::from(len) + 8 == bytes.len() as u64),
        _ => false,
    }
}

#[cfg(test)]
thread_local! {
    static ART_PIXEL_DECODES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn decode_validated_dimensions(bytes: &[u8], expected: image::ImageFormat) -> Option<(u32, u32)> {
    if !complete_image_envelope(bytes, expected) {
        return None;
    }
    let reader = || {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format().ok()?;
        if reader.format() != Some(expected) {
            return None;
        }
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_SIDE);
        limits.max_image_height = Some(MAX_SIDE);
        limits.max_alloc = Some(MAX_DECODE_ALLOC);
        reader.limits(limits);
        Some(reader)
    };
    let (width, height) = reader()?.into_dimensions().ok()?;
    if !bounded_dimensions(width, height) {
        return None;
    }
    #[cfg(test)]
    ART_PIXEL_DECODES.set(ART_PIXEL_DECODES.get() + 1);
    let decoded = reader()?.decode().ok()?;
    if (decoded.width(), decoded.height()) != (width, height) {
        return None;
    }
    Some((width, height))
}

// Disk, full bytes, envelope, and bounded pixel-decode validation belong to the
// source worker (never the UI thread). Preserve all original local-only and
// same-file checks on that exact handle.
#[cfg(test)]
fn read_source(root: &Path, app: model::AppId, kind: &str, ext: &str, revision: u64) -> Option<Source> {
    read_source_with_prior(root, app, kind, ext, revision, None)
}

fn read_source_with_prior(
    root: &Path, app: model::AppId, kind: &str, ext: &str, revision: u64, prior: Option<&Source>,
) -> Option<Source> {
    let kind = approved_kind(kind)?;
    let ext = approved_ext(ext)?;
    let expected = expected_format(ext)?;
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
    let identity = Registered { path, app, kind, ext, stamp: before };
    // The verified path, identity and complete bytes must all match.
    // Metadata alone never lends a previous decode to a replacement.
    let (body, size) = if let Some(prior) = prior
        && prior.identity == identity && prior.body.as_ref() == bytes.as_slice()
    {
        (prior.body.clone(), prior.size)
    } else {
        let (w, h) = decode_validated_dimensions(&bytes, expected)?;
        (Bytes::from(bytes), egui::vec2(w as f32, h as f32))
    };
    Some(Source { uri: token(&identity, revision), identity, body, size })
}

struct Probe { key: ArtKey, revision: u64, id: u64 }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangeError {
    InvalidImage,
    Source,
    Storage,
    Incomplete,
    Readback,
    Busy,
    Unavailable,
    Superseded,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangeStatus {
    Pending,
    Applied,
    Failed(ChangeError),
}

// Opaque to callers: this witness is tied to the existing readback and
// current registry generation, not merely a successful write.
struct PreviewWitness {
    revision: u64,
    published_uri: Option<String>,
}

impl PreviewWitness {
    fn matches(&self, slot: &Slot, rendered_uri: Option<&str>) -> bool {
        slot.revision == self.revision && slot.mutation.is_none()
            && slot.capacity_hint.is_none()
            && self.published_uri.as_deref() == rendered_uri
            && slot.ready.as_ref().map(|source| source.uri.as_str()) == rendered_uri
    }
}

#[derive(Clone)]
pub(crate) struct ChangeReceipt {
    key: ArtKey,
    state: Arc<Mutex<(ChangeStatus, Option<PreviewWitness>)>>,
}

impl ChangeReceipt {
    fn pending(key: ArtKey) -> Self {
        Self { key, state: Arc::new(Mutex::new((ChangeStatus::Pending, None))) }
    }

    pub(crate) fn status(&self) -> ChangeStatus {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).0
    }

    fn finish(&self, status: ChangeStatus) {
        self.finish_with_preview(status, None);
    }

    fn finish_with_preview(&self, status: ChangeStatus, witness: Option<PreviewWitness>) {
        let witness = witness.filter(|_| status == ChangeStatus::Applied);
        *self.state.lock().unwrap_or_else(|e| e.into_inner()) = (status, witness);
    }
}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ChangeOperation {
    Import,
    Reset,
}

// Keyed by current owner/login + app + the Properties arrival/visit and kept
// in one viewport only. A gap in the art tab's live frames retires old receipts.
type ChangeBinding = (model::SteamId, u64, model::AppId, u64, u64);

#[derive(Clone)]
struct ChangeRow {
    operation: ChangeOperation,
    receipt: Result<ChangeReceipt, ChangeError>,
    reset_focus_consumed: bool,
}

impl ChangeRow {
    fn status(&self) -> ChangeStatus {
        self.receipt.as_ref().map_or_else(|error| ChangeStatus::Failed(*error), ChangeReceipt::status)
    }
}

#[derive(Clone)]
pub(crate) struct ChangeFeedback {
    scope: ChangeBinding,
    seen_frame: u64,
    rows: [Option<ChangeRow>; 3],
}

impl ChangeFeedback {
    fn key(ctx: &egui::Context) -> egui::Id {
        egui::Id::new(("w52-steam-custom-art-receipts", ctx.viewport_id()))
    }

    fn observe(previous: Option<Self>, scope: ChangeBinding, frame: u64) -> Self {
        if let Some(mut previous) = previous.filter(|p| {
            p.scope == scope && (p.seen_frame == frame || p.seen_frame.checked_add(1) == Some(frame))
        }) {
            previous.seen_frame = frame;
            return previous;
        }
        Self { scope, seen_frame: frame, rows: [None, None, None] }
    }

    pub(crate) fn begin(ctx: &egui::Context, scope: Option<ChangeBinding>) -> Option<Self> {
        let key = Self::key(ctx);
        let frame = ctx.cumulative_frame_nr();
        ctx.data_mut(|d| {
            if let Some(scope) = scope {
                Some(Self::observe(d.get_temp::<Self>(key), scope, frame))
            } else {
                d.remove::<Self>(key);
                None
            }
        })
    }

    pub(crate) fn save(self, ctx: &egui::Context) {
        let key = Self::key(ctx);
        ctx.data_mut(|d| d.insert_temp(key, self));
    }

    fn index(kind: &str) -> Option<usize> {
        match kind {
            "capsule" => Some(0),
            "hero" => Some(1),
            "logo" => Some(2),
            _ => None,
        }
    }

    pub(crate) fn record(
        &mut self, kind: &str, operation: ChangeOperation, receipt: Result<ChangeReceipt, ChangeError>,
    ) {
        let (Some(kind), Some(index)) = (approved_kind(kind), Self::index(kind)) else { return };
        if receipt.as_ref().is_ok_and(|r| r.key != (self.scope.2, kind)) {
            return;
        }
        self.rows[index] = Some(ChangeRow { operation, receipt, reset_focus_consumed: false });
    }

    /// A cancellation cannot replace a newer mutation's in-flight receipt.
    pub(crate) fn retire_picker_feedback(&mut self, expected: ChangeBinding, kind: &str) {
        if self.scope == expected && let Some(index) = Self::index(kind) {
            let row = &mut self.rows[index];
            if row.as_ref().is_some_and(|row| row.status() != ChangeStatus::Pending) {
                *row = None;
            }
        }
    }

    pub(crate) fn status(&self, kind: &str) -> Option<(ChangeOperation, ChangeStatus)> {
        let row = self.rows[Self::index(kind)?].as_ref()?;
        Some((row.operation, row.status()))
    }

    pub(crate) fn applied_matches_preview(&self, kind: &str, uri: Option<&str>) -> bool {
        let Some(row) = Self::index(kind).and_then(|index| self.rows[index].as_ref()) else { return false };
        if (row.operation == ChangeOperation::Import) != uri.is_some() {
            return false;
        }
        let Ok(receipt) = &row.receipt else { return false };
        // Do not expose path, URI, or readback data through the feedback object.
        let registry = match KNOWN.lock() { Ok(registry) => registry, Err(_) => return false };
        let Some(slot) = registry.slots.get(&receipt.key) else { return false };
        let state = match receipt.state.lock() { Ok(state) => state, Err(_) => return false };
        state.0 == ChangeStatus::Applied && state.1.as_ref().is_some_and(|witness| witness.matches(slot, uri))
    }

    pub(crate) fn take_applied_reset(&mut self, kind: &str) -> bool {
        let Some(row) = Self::index(kind).and_then(|index| self.rows[index].as_mut()) else { return false };
        if row.operation != ChangeOperation::Reset || row.reset_focus_consumed
            || row.status() != ChangeStatus::Applied
        {
            return false;
        }
        row.reset_focus_consumed = true;
        true
    }
}

// Only the persistence worker sees the selected bytes. The viewport gets a
// typed outcome, never a file name, URI, raw I/O error, or account data.
pub(crate) enum ChangeWrite {
    Imported { ext: &'static str, bytes: Vec<u8>, alternates_removed: bool },
    Reset,
    Partial,
}

struct MutationReadback {
    status: ChangeStatus,
    // None keeps the previous valid source. Some(None) proves reset/absence.
    publication: Option<Option<Source>>,
}

fn mutation_readback(
    write: Result<ChangeWrite, ChangeError>, reconcile: bool, read: impl FnOnce() -> Option<Source>,
) -> MutationReadback {
    match write {
        Err(error) => MutationReadback {
            status: ChangeStatus::Failed(error),
            publication: if reconcile { read().map(Some) } else { None },
        },
        Ok(ChangeWrite::Partial) => MutationReadback {
            status: ChangeStatus::Failed(ChangeError::Incomplete),
            publication: read().map(Some),
        },
        Ok(ChangeWrite::Reset) => {
            let found = read();
            let status = if found.is_none() {
                ChangeStatus::Applied
            } else {
                ChangeStatus::Failed(ChangeError::Readback)
            };
            MutationReadback { status, publication: Some(found) }
        }
        Ok(ChangeWrite::Imported { ext, bytes, alternates_removed }) => {
            let found = read();
            let verified = found.as_ref().is_some_and(|source|
                source.identity.ext == ext && source.body.as_ref() == bytes.as_slice());
            let status = if !alternates_removed {
                ChangeStatus::Failed(ChangeError::Incomplete)
            } else if verified {
                ChangeStatus::Applied
            } else {
                ChangeStatus::Failed(ChangeError::Readback)
            };
            MutationReadback { status, publication: found.map(Some) }
        }
    }
}

struct Mutation {
    key: ArtKey,
    id: u64,
    wake: Wake,
    receipt: ChangeReceipt,
    apply: Box<dyn FnOnce() -> Result<ChangeWrite, ChangeError> + Send>,
}

fn read_current_source(
    root: &Path, app: model::AppId, kind: &str, revision: u64, prior: Option<&Source>,
) -> Option<Source> {
    ["png", "jpg", "jpeg", "webp"].iter()
        .find_map(|ext| read_source_with_prior(root, app, kind, ext, revision, prior))
}

static PROBES: LazyLock<SyncSender<Probe>> = LazyLock::new(|| {
    let (send, recv) = std::sync::mpsc::sync_channel::<Probe>(32);
    let recv = Arc::new(Mutex::new(recv));
    for i in 0..2 {
        let recv = recv.clone();
        let _ = std::thread::Builder::new().name(format!("aurora-local-art-{i}")).spawn(move || {
            loop {
                let Ok(job) = recv.lock().unwrap().recv() else { break };
                let Some(prior) = KNOWN.lock().unwrap().ready_for_probe(&job) else {
                    continue;
                };
                let root = client::store::config_dir().join("custom-art");
                let (app, kind) = job.key;
                let found = read_current_source(&root, app, kind, job.revision, prior.as_ref());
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
        if let Some(previous) = self.by_key.get_mut(&key) {
            let replaced = std::mem::replace(previous, work);
            replaced.receipt.finish(ChangeStatus::Failed(ChangeError::Superseded));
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
                work.receipt.finish(ChangeStatus::Failed(ChangeError::Superseded));
                work.wake.repaint();
                continue;
            }
            // The one mutation worker owns validation, write, and readback
            // in order. An in-flight write cannot finish after a later reset.
            let result = (work.apply)();
            let reconcile = {
                let mut known = KNOWN.lock().unwrap();
                known.slots.get_mut(&work.key).is_some_and(|slot| {
                    let earlier_changed_store = slot.mutation_dirty;
                    slot.mutation_dirty |= result.is_ok();
                    earlier_changed_store
                })
            };
            let root = client::store::config_dir().join("custom-art");
            let (app, kind) = work.key;
            let readback = mutation_readback(result, reconcile, ||
                read_current_source(&root, app, kind, work.id, None));
            let witness = readback.publication.as_ref().map(|source| PreviewWitness {
                revision: work.id,
                published_uri: source.as_ref().map(|source| source.uri.clone()),
            });
            let finished = KNOWN.lock().unwrap().settle_mutation(
                work.key, work.id, &root, readback, Instant::now(),
            );
            if let Some((status, mut wakes, retired)) = finished {
                let proved = witness.is_some();
                work.receipt.finish_with_preview(status, witness);
                wakes.retain(|w| w.ctx != work.wake.ctx || w.view != work.wake.view);
                for wake in std::iter::once(work.wake).chain(wakes) {
                    if let Some(uri) = &retired {
                        wake.ctx.forget_image(uri);
                    }
                    publish_hero_invalidation(&wake.ctx, (app, kind), status, proved);
                    wake.repaint();
                }
            } else {
                work.receipt.finish(ChangeStatus::Failed(ChangeError::Superseded));
                work.wake.repaint();
            }
        }
    });
    Mutator { queue, available: worker.is_ok() }
});

fn publish_hero_invalidation(ctx: &egui::Context, (app, kind): ArtKey, status: ChangeStatus, proved: bool) {
    if kind == "hero" && status == ChangeStatus::Applied && proved {
        ctx.data_mut(|d| d.insert_temp(egui::Id::new(("home-hero-custom-change", app)), true));
    }
}

/// Consume the app-scoped successfully read-back Hero publication only.
/// Failed/superseded writes do not retire an otherwise valid presentation.
pub(crate) fn take_hero_invalidation(ctx: &egui::Context, app: model::AppId) -> bool {
    ctx.data_mut(|d| d.remove_temp::<bool>(egui::Id::new(("home-hero-custom-change", app)))).unwrap_or(false)
}

pub(crate) fn change(
    ctx: &egui::Context,
    app: model::AppId,
    kind: &str,
    apply: impl FnOnce() -> Result<ChangeWrite, ChangeError> + Send + 'static,
) -> Result<ChangeReceipt, ChangeError> {
    let (Some(kind), true) = (approved_kind(kind), app != 0) else { return Err(ChangeError::Unavailable) };
    if !MUTATIONS.available {
        return Err(ChangeError::Unavailable);
    }
    let key = (app, kind);
    let wake = Wake::from_context(ctx);
    let view = wake.view;
    let receipt = ChangeReceipt::pending(key);
    let mut known = KNOWN.lock().map_err(|_| ChangeError::Unavailable)?;
    let (lock, signal) = &*MUTATIONS.queue;
    let mut queue = lock.lock().map_err(|_| ChangeError::Unavailable)?;
    if queue.order.len() >= MAX_MUTATION_KEYS && !queue.by_key.contains_key(&key) {
        return Err(ChangeError::Busy);
    }
    let id = ticket();
    let superseded_wake = queue.by_key.get(&key).map(|job| job.wake.clone());
    if known.slot(key, Instant::now()).is_none()
        || !queue.push_latest(Mutation { key, id, wake, receipt: receipt.clone(), apply: Box::new(apply) })
    {
        return Err(ChangeError::Busy);
    }
    // Publish admission before the worker can take this exact operation.
    known.apply_mutation(key, id);
    drop(known);
    drop(queue);
    signal.notify_one();
    if let Some(wake) = superseded_wake {
        wake.repaint();
    }
    ctx.request_repaint_of(view);
    Ok(receipt)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum LookupState {
    Probing,
    Ready(Option<String>),
}

pub(crate) fn lookup(app: model::AppId, kind: &str) -> Option<String> {
    match lookup_state(app, kind) {
        LookupState::Ready(uri) => uri,
        LookupState::Probing => None,
    }
}

pub(crate) fn lookup_state(app: model::AppId, kind: &str) -> LookupState {
    let (Some(kind), true) = (approved_kind(kind), app != 0) else {
        return LookupState::Ready(None);
    };
    let wake = PAINT.with(|stack| stack.borrow().last().cloned());
    let key = (app, kind);
    let now = Instant::now();
    let Ok(mut known) = KNOWN.lock() else { return LookupState::Probing };
    let Some(slot) = known.slot(key, now) else {
        drop(known);
        if let Some(w) = wake {
            w.ctx.request_repaint_after_for(QUEUE_BACKOFF, w.view);
        }
        return LookupState::Probing;
    };
    slot.note_lookup(now, wake.is_some());
    let state = slot.lookup_state();
    if slot.mutation.is_some() || slot.request.is_some() {
        if let Some(w) = &wake {
            slot.wait_for(w);
        }
        return state;
    }
    if !known.retry_due(key, now) {
        return state;
    }
    let slot = known.slots.get_mut(&key).expect("slot was allocated above");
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
    state
}

pub(crate) fn is_local_art_uri(uri: &str) -> bool {
    uri.starts_with(PREFIX)
}

pub(crate) fn is_registered_uri(uri: &str) -> bool {
    !is_local_art_uri(uri) || KNOWN.lock().ok().is_some_and(|known| known.source_for(uri).is_some())
        || shortcut_registered(uri).is_some()
}

/// Read-only paint validation: never schedule a source probe, mark demand, or
/// treat a retired custom URI as the default. The caller already owns a view.
pub(crate) fn preview_registration_matches(app: model::AppId, kind: &str, uri: Option<&str>) -> bool {
    let Some(kind) = approved_kind(kind) else { return false };
    app != 0 && KNOWN.lock().ok().is_some_and(|known| {
        let slot = known.slots.get(&(app, kind));
        if slot.is_some_and(|slot| slot.mutation.is_some()) {
            return false;
        }
        match uri {
            Some(uri) => known.source_for(uri).is_some_and(|source|
                (source.identity.app, source.identity.kind) == (app, kind)),
            None => slot.is_some_and(|slot| slot.probed
                && slot.ready.is_none() && slot.capacity_hint.is_none()),
        }
    })
}

// A shortcut cover is not Steam app artwork. The same numeric ID can belong to
// unrelated shortcuts, owners and logins. Only the Library that owns the exact
// row may introduce a source. No loader accepts a path supplied by a URI.
pub(crate) fn shortcut_cover_store() -> Option<PathBuf> {
    #[cfg(windows)]
    { std::env::var_os("LOCALAPPDATA").or_else(|| std::env::var_os("APPDATA"))
        .filter(|v| !v.is_empty()).map(|dir| PathBuf::from(dir).join("aurora").join("custom-covers")) }
    #[cfg(not(windows))]
    { std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").filter(|v| !v.is_empty()).map(|h| PathBuf::from(h).join(".local/share")))
        .map(|dir| dir.join("aurora/custom-covers")) }
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct ShortcutCoverSource {
    // Includes publisher identity (not just app ID), or Aurora's instance key.
    pub entity: String,
    pub revision: u64,
    pub selected: Option<PathBuf>,
    pub user_selected: bool,
    pub store: Option<PathBuf>,
    pub grid: Option<(PathBuf, u32)>,
    pub grid_fallback: bool,
}

const SHORTCUT_BYTES: u64 = 8 * 1024 * 1024;
const SHORTCUT_ROWS: usize = 256;
type ShortcutSession = (u64, u64); // exact Steam owner and login epoch
struct ShortcutImage {
    body: Bytes, size: egui::Vec2, ext: &'static str,
    readers: Mutex<Vec<egui::Context>>,
}
static SHORTCUT_URIS: LazyLock<Mutex<HashMap<String, std::sync::Weak<ShortcutImage>>>> =
    LazyLock::new(Default::default);

fn shortcut_registered(uri: &str) -> Option<Arc<ShortcutImage>> {
    SHORTCUT_URIS.lock().ok()?.get(uri)?.upgrade()
}
struct ShortcutLease { uri: String, image: Arc<ShortcutImage> }
impl Drop for ShortcutLease {
    fn drop(&mut self) {
        if let Ok(mut map) = SHORTCUT_URIS.lock() { map.remove(&self.uri); }
        let readers = self.image.readers.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        for ctx in readers {
            // Both the sized decoder and bounded texture loader forget variants of the base.
            ctx.forget_image(&self.uri);
            ctx.request_repaint();
        }
    }
}
// Only a completed, admitted attempt to read the current saved choice can issue a
// failure receipt. A URI is a separate rendering capability, not a read result.
#[derive(Default)]
pub(crate) struct ShortcutCoverSnapshot {
    pub uri: Option<String>,
    pub failure: Option<u64>,
}
// One bounded set per exact row/source. At most one selected path and
// eight grid candidates are sampled; only validated bytes rejected by the
// decoder enter the cache. Never cache an open, permission, or missing-file failure.
type ShortcutDecodeMiss = (&'static str, [u8; 32]);

struct ShortcutEntry {
    decode_misses: Vec<ShortcutDecodeMiss>,
    failure: Option<u64>,
    source: ShortcutCoverSource,
    id: u64,
    working: bool,
    checked: bool,
    touched: Instant,
    recheck: Instant,
    ready: Option<ShortcutLease>,
}
#[derive(Default)]
struct ShortcutBook { session: Option<ShortcutSession>, slots: HashMap<egui::Id, ShortcutEntry> }
#[derive(Default)]
pub(crate) struct ShortcutCovers(Arc<Mutex<ShortcutBook>>);
struct ShortcutRead {
    book: std::sync::Weak<Mutex<ShortcutBook>>, session: ShortcutSession,
    row: egui::Id, id: u64, source: ShortcutCoverSource, wake: Option<Wake>,
}

#[cfg(test)]
fn read_shortcut_image(source: &ShortcutCoverSource, owner: u64) -> Option<ShortcutImage> {
    sample_shortcut_image(source, owner, &[]).0
}


#[cfg(test)]
thread_local! {
    static SHORTCUT_DECODE_CALLS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn sample_shortcut_image(source: &ShortcutCoverSource, owner: u64, previous: &[ShortcutDecodeMiss])
    -> (Option<ShortcutImage>, bool, Vec<ShortcutDecodeMiss>)
{
    use sha2::{Digest as _, Sha256};
    let owned_dir = source.store.as_ref().map(|root| root.join(local::shortcuts::plugin_shortcut_owner_tag(owner)));
    let grid = source.grid.as_ref().filter(|(root, app)| root.is_absolute() && *app != 0 && owner as u32 != 0)
        .map(|(root, app)| (root.join("userdata").join((owner as u32).to_string()).join("config").join("grid"), *app));
    let grid_names = |app| ["p", ""].into_iter().flat_map(move |suffix|
        ["png", "jpg", "jpeg", "webp"].into_iter().map(move |ext| format!("{app}{suffix}.{ext}")));
    let mut attempted_choice = false;
    let mut misses = Vec::new();
    let mut read = |path: &Path, by_grid: bool| -> Option<ShortcutImage> {
        let raw = path.to_str()?;
        if raw.len() > 4096 || raw.chars().any(char::is_control) || !path.is_absolute()
            || path.components().any(|c| matches!(c, Component::ParentDir)) { return None; }
        #[cfg(windows)]
        if !matches!(path.components().next(), Some(Component::Prefix(p)) if
            matches!(p.kind(), std::path::Prefix::Disk(_))) { return None; }
        let sensitive = ["/proc", "/sys", "/dev", "/etc", "/run"];
        if sensitive.iter().any(|prefix| path.starts_with(prefix)) { return None; }
        let in_private = path.components().any(|c| c.as_os_str().to_str().is_some_and(|v| v.eq_ignore_ascii_case("custom-covers")));
        let in_userdata = path.components().any(|c| c.as_os_str().to_str().is_some_and(|v| v.eq_ignore_ascii_case("userdata")));
        let in_owner_grid = grid.as_ref().is_some_and(|(dir, app)| path.parent() == Some(dir.as_path())
            && grid_names(*app).any(|name| path.file_name().is_some_and(|leaf| leaf == name.as_str())));
        let private = in_private && owned_dir.as_deref().is_some_and(|dir| path.parent() == Some(dir));
        if (in_private && !private) || (in_userdata && !in_owner_grid)
            || (!private && !in_owner_grid && (by_grid || !source.user_selected)) { return None; }
        let ext = approved_ext(&path.extension()?.to_str()?.to_ascii_lowercase())?;
        attempted_choice |= !by_grid && source.user_selected;
        let bytes = read_verified_art_source(path, SHORTCUT_BYTES)?;
        let digest = (private || !previous.is_empty()).then(|| <[u8; 32]>::from(Sha256::digest(&bytes)));
        if private {
            let name: String = digest.as_ref()?[..16].iter().map(|b| format!("{b:02x}")).collect();
            if path.file_stem()?.to_str()? != name { return None; }
        }
        // Reopen and verify the current file before using a negative cache hit.
        // Metadata alone cannot tell a bad image from a same-size repair.
        if let Some(digest) = digest
            && previous.contains(&(ext, digest))
        {
            misses.push((ext, digest));
            return None;
        }
        #[cfg(test)]
        SHORTCUT_DECODE_CALLS.set(SHORTCUT_DECODE_CALLS.get() + 1);
        let decoded = decode_validated_dimensions(&bytes, expected_format(ext)?);
        let Some((w, h)) = decoded else {
            let digest = digest.unwrap_or_else(|| Sha256::digest(&bytes).into());
            misses.push((ext, digest));
            return None;
        };
        Some(ShortcutImage { body: Bytes::from(bytes), size: egui::vec2(w as f32, h as f32), ext, readers: Default::default() })
    };
    let image = source.selected.as_deref().and_then(|path| read(path, false)).or_else(|| {
        if !source.grid_fallback { return None; }
        let (dir, app) = grid.as_ref()?;
        grid_names(*app).find_map(|leaf| read(&dir.join(leaf), true))
    });
    let failed = attempted_choice && image.is_none();
    (image, failed, misses)
}

impl ShortcutRead {
    fn run(self) {
        let Some(book) = self.book.upgrade() else { return };
        let current = |b: &ShortcutBook| b.session == Some(self.session)
            && b.slots.get(&self.row).is_some_and(|s| s.id == self.id && s.working);
        let previous = {
            let Ok(b) = book.lock() else { return };
            if !current(&b) { return; }
            b.slots[&self.row].decode_misses.clone()
        };
        let (image, failed, misses) = sample_shortcut_image(&self.source, self.session.0, &previous);
        {
            let Ok(mut b) = book.lock() else { return };
            if !current(&b) { return; }
            let slots = &mut b.slots;
            let same = slots[&self.row].ready.as_ref().zip(image.as_ref()).is_some_and(|(old,new)|
                old.image.ext == new.ext && old.image.body[..] == new.body[..]);
            let slot = slots.get_mut(&self.row).expect("matched current request");
            slot.decode_misses = misses;
            slot.failure = failed.then(ticket);
            slot.working = false;
            slot.checked = true;
            slot.recheck = Instant::now() + REVALIDATE;
            if !same {
                slot.ready.take();
                if let Some(image) = image {
                    // Bound compressed residency independently from the single worker and its queue.
                    // Evict old leases, never repoint a URI at different bytes.
                    while slots.values().filter_map(|s| s.ready.as_ref()).map(|l| l.image.body.len())
                        .sum::<usize>() + image.body.len() > MAX_CACHED_BYTES
                    {
                        let Some(key) = slots.iter().filter(|(_,s)| s.ready.is_some())
                            .min_by_key(|(_,s)| s.touched).map(|(k,_)| *k) else { break };
                        slots.get_mut(&key).expect("resident slot").ready.take();
                    }
                    let identity = (ticket(), self.id, self.session, self.row);
                    let uri = format!("{PREFIX}{:016x}{:016x}.{}", TOKEN_A.hash_one(identity), TOKEN_B.hash_one(identity), image.ext);
                    let image = Arc::new(image);
                    if let Ok(mut map) = SHORTCUT_URIS.lock() {
                        map.insert(uri.clone(), Arc::downgrade(&image));
                        slots.get_mut(&self.row).expect("matched slot").ready = Some(ShortcutLease { uri, image });
                    }
                }
            }
        }
        if let Some(wake) = self.wake { wake.repaint(); }
    }
}
static SHORTCUT_READS: LazyLock<SyncSender<ShortcutRead>> = LazyLock::new(|| {
    let (tx, rx) = std::sync::mpsc::sync_channel::<ShortcutRead>(16);
    let _ = std::thread::Builder::new().name("shortcut-cover-read".into()).spawn(move ||
        while let Ok(job) = rx.recv() { job.run(); });
    tx
});
impl ShortcutCovers {
    #[cfg(test)]
    pub(crate) fn settled(&self, row: egui::Id) -> bool {
        self.0.lock().is_ok_and(|b| b.slots.get(&row).is_none_or(|s| s.checked && !s.working && s.recheck > Instant::now()))
    }

    pub(crate) fn bind(&self, session: Option<(u64, u64)>) {
        if let Ok(mut b) = self.0.lock() {
            if b.session != session { b.slots.clear(); b.session = session; }
        }
    }
    pub(crate) fn retire(&self, row: egui::Id) {
        if let Ok(mut b) = self.0.lock() { b.slots.remove(&row); }
    }
    pub(crate) fn retain(&self, live: &std::collections::HashSet<egui::Id>) {
        if let Ok(mut b) = self.0.lock() { b.slots.retain(|k,_| live.contains(k)); }
    }
    pub(crate) fn lookup(&self, owner: u64, row: egui::Id, source: ShortcutCoverSource,
        ctx: Option<&egui::Context>) -> Option<ShortcutCoverSnapshot> {
        let wake = PAINT.with(|s| s.borrow().last().cloned()).or_else(|| ctx.map(Wake::from_context));
        let mut b = self.0.lock().ok()?;
        let session = b.session.filter(|&(o,e)| o == owner && o != 0 && e != 0)?;
        if source.selected.is_none() && (!source.grid_fallback || source.grid.is_none()) { b.slots.remove(&row); return None; }
        let now = Instant::now();
        if b.slots.get(&row).is_none_or(|s| s.source != source) {
            if b.slots.len() >= SHORTCUT_ROWS && !b.slots.contains_key(&row) {
                let victim = b.slots.iter().filter(|(_,s)| !s.working)
                    .min_by_key(|(_,s)| s.touched).map(|(k,_)| *k)?;
                b.slots.remove(&victim);
            }
            b.slots.insert(row, ShortcutEntry { source, id: ticket(), failure: None, working: false, checked: false, decode_misses: Vec::new(),
                touched: now, recheck: now, ready: None });
        }
        let slot = b.slots.get_mut(&row)?;
        slot.touched = now;
        let uri = slot.ready.as_ref().map(|l| l.uri.clone());
        if !slot.working && now >= slot.recheck {
            // A queued/backed-off refresh is not a current negative receipt.
            slot.failure = None;
            let job = ShortcutRead { book: Arc::downgrade(&self.0), session, row, id: slot.id,
                source: slot.source.clone(), wake: wake.clone() };
            if SHORTCUT_READS.try_send(job).is_ok() { slot.working = true; }
            else { slot.recheck = now + QUEUE_BACKOFF; }
        }
        let failure = slot.failure;
        let wait = if slot.working { QUEUE_BACKOFF } else { slot.recheck.saturating_duration_since(now) };
        drop(b);
        if let Some(wake) = wake { wake.ctx.request_repaint_after_for(wait, wake.view); }
        Some(ShortcutCoverSnapshot { uri, failure })
    }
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

    fn load(&self, ctx: &egui::Context, uri: &str) -> BytesLoadResult {
        if !uri.starts_with(PREFIX) {
            return Err(LoadError::NotSupported);
        }
        // Serialize observer registration with revocation, then return only immutable bytes.
        if let Ok(map) = SHORTCUT_URIS.lock()
            && let Some(image) = map.get(uri).and_then(std::sync::Weak::upgrade) {
            let mut readers = image.readers.lock().map_err(|_| LoadError::Loading("shortcut cover unavailable".into()))?;
            if !readers.contains(ctx) {
                if readers.len() >= 8 { return Err(LoadError::Loading("shortcut cover context limit".into())); }
                readers.push(ctx.clone());
            }
            let mime = match image.ext { "png" => "image/png", "webp" => "image/webp", _ => "image/jpeg" };
            return Ok(BytesPoll::Ready { size: Some(image.size), bytes: image.body.clone(), mime: Some(mime.into()) });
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
pub(crate) mod preview_test_art {
    use super::*;

    pub(crate) struct PendingProbe(Probe);

    impl PendingProbe {
        pub(crate) fn new(app: model::AppId, kind: &'static str) -> Self {
            let key = (app, kind);
            let mut registry = KNOWN.lock().unwrap();
            assert!(!registry.slots.contains_key(&key));
            let slot = registry.slot(key, Instant::now()).unwrap();
            let id = ticket();
            slot.request = Some(id);
            Self(Probe { key, id, revision: slot.revision })
        }

        pub(crate) fn publish_empty(&self) {
            let wakes = KNOWN.lock().unwrap().publish(
                &self.0, Path::new("w53-in-memory-art"), None, Instant::now(),
            );
            for wake in wakes {
                wake.repaint();
            }
        }
    }

    impl Drop for PendingProbe {
        fn drop(&mut self) {
            let mut registry = KNOWN.lock().unwrap();
            if registry.slots.get(&self.0.key).is_some_and(|slot| slot.revision == self.0.revision) {
                registry.pull_source(self.0.key);
                registry.slots.remove(&self.0.key);
            }
        }
    }

    pub(crate) struct Registration {
        key: ArtKey,
        pub(crate) uri: String,
    }

    impl Registration {
        pub(crate) fn new(app: model::AppId, kind: &'static str, ext: &'static str,
            body: Vec<u8>, [w, h]: [u32; 2]) -> Self
        {
            let key = (app, kind);
            let mut reg = KNOWN.lock().unwrap();
            assert!(!reg.slots.contains_key(&key), "fixture must own an unused art slot");
            let now = Instant::now();
            let slot = reg.slot(key, now).unwrap();
            slot.revision = ticket();
            let job = Probe { key, id: ticket(), revision: slot.revision };
            slot.request = Some(job.id);
            let root = Path::new("w53-in-memory-art");
            let identity = Registered {
                app, kind, ext, path: root.join(app.to_string()).join(format!("{kind}.{ext}")),
                stamp: Fingerprint {
                    len: body.len() as u64, modified: SystemTime::UNIX_EPOCH, created: None,
                    #[cfg(any(unix, windows))]
                    identity: (1, u64::from(app)),
                },
            };
            let uri = token(&identity, job.revision);
            let _ = reg.publish(&job, root, Some(Source {
                identity, uri: uri.clone(), body: Bytes::from(body), size: egui::vec2(w as f32, h as f32),
            }), now);
            assert!(reg.source_for(&uri).is_some());
            Self { key, uri }
        }
    }

    impl Drop for Registration {
        fn drop(&mut self) {
            let mut reg = KNOWN.lock().unwrap();
            if reg.source_for(&self.uri).is_some() {
                let _ = reg.pull_source(self.key);
                reg.slots.remove(&self.key);
            }
        }
    }

    pub(crate) fn quadrant_jpeg(orientation: u16) -> Vec<u8> {
        let rgb = image::RgbImage::from_fn(192, 128, |x, y| {
            image::Rgb(match (x >= 96, y >= 64) {
                (false, false) => [240, 16, 16],
                (true, false) => [16, 240, 16],
                (false, true) => [16, 16, 240],
                (true, true) => [240, 240, 16],
            })
        });
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 95)
            .encode_image(&rgb).unwrap();
        // Minimal little-endian EXIF APP1 containing only Orientation.
        let [lo, hi] = orientation.to_le_bytes();
        let exif = [
            0xff, 0xe1, 0, 34, b'E', b'x', b'i', b'f', 0, 0,
            b'I', b'I', 42, 0, 8, 0, 0, 0, 1, 0,
            0x12, 0x01, 3, 0, 1, 0, 0, 0, lo, hi, 0, 0, 0, 0, 0, 0,
        ];
        jpeg.splice(2..2, exif);
        jpeg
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

    #[test]
    fn m33x_shortcut_admission_owner_hash_grid_format_and_missing() {
        use sha2::{Digest as _, Sha256};
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let owner = model::account_to_steam_id(7231);
        let foreign = model::account_to_steam_id(7232);
        let bytes = png();
        let digest = Sha256::digest(&bytes);
        let hex: String = digest[..16].iter().map(|b| format!("{b:02x}")).collect();
        let store = root.join("custom-covers");
        let owned = store.join(local::shortcuts::plugin_shortcut_owner_tag(owner));
        std::fs::create_dir_all(&owned).unwrap();
        let good = owned.join(format!("{hex}.png"));
        std::fs::write(&good, &bytes).unwrap();
        let mut source = ShortcutCoverSource { entity: "synthetic-row".into(), revision: 1,
            selected: Some(good.clone()), user_selected: false, store: Some(store.clone()),
            grid: Some((root.to_owned(), 71)), grid_fallback: false };
        let image = read_shortcut_image(&source, owner).expect("matching, intact content-addressed file");
        assert_eq!(&image.body[..], bytes.as_slice());
        assert_eq!(image.size, egui::vec2(2.0,2.0));
        source.user_selected = true;
        assert!(read_shortcut_image(&source, foreign).is_none(), "an explicit choice cannot cross owners");

        let wrong = owned.join("00000000000000000000000000000000.png");
        std::fs::write(&wrong, &bytes).unwrap();
        source.selected = Some(wrong);
        assert!(read_shortcut_image(&source, owner).is_none(), "private hash mismatch");
        let loose = root.join("art.png");
        std::fs::write(&loose, &bytes).unwrap();
        source.selected = Some(loose.clone());
        source.user_selected = false;
        assert!(read_shortcut_image(&source, owner).is_none(), "publisher metadata cannot open a loose file");
        source.user_selected = true;
        assert!(read_shortcut_image(&source, owner).is_some(), "explicit, exact loose choice");
        let jpeg = root.join("art.jpg");
        std::fs::write(&jpeg, &bytes).unwrap();
        source.selected = Some(jpeg);
        assert!(read_shortcut_image(&source, owner).is_none(), "PNG bytes behind JPEG extension");
        std::fs::write(&loose, &bytes[..bytes.len()-4]).unwrap();
        source.selected = Some(loose);
        assert!(read_shortcut_image(&source, owner).is_none(), "truncated but superficially valid PNG");
        source.selected = Some(root.join("missing.png"));
        assert!(read_shortcut_image(&source, owner).is_none());

        let grid = root.join("userdata").join((owner as u32).to_string()).join("config").join("grid");
        std::fs::create_dir_all(&grid).unwrap();
        let portrait = grid.join("71p.png");
        std::fs::write(&portrait, &bytes).unwrap();
        source.selected = None;
        assert!(read_shortcut_image(&source, owner).is_none(), "clear does not use grid");
        source.user_selected = false;
        source.grid_fallback = true;
        assert!(read_shortcut_image(&source, owner).is_some(), "current owner and app grid");
        assert!(read_shortcut_image(&source, foreign).is_none(), "same app different owner");
        source.selected = Some(portrait);
        source.grid_fallback = false;
        source.grid = Some((root.to_owned(), 72));
        source.user_selected = true;
        assert!(read_shortcut_image(&source, owner).is_none(), "wrong app in current owner's grid");
    }

    #[test]
    fn m35p_shortcut_failure_requires_an_admitted_current_read_and_recovers() {
        let tmp = tempfile::tempdir().unwrap();
        let owner = model::account_to_steam_id(7314);
        let row = egui::Id::new("m35p-read");
        let session = (owner, 17);
        let path = tmp.path().join("synthetic.png");
        let mut source = ShortcutCoverSource { entity: "before".into(), revision: 1,
            selected: Some(path.clone()), user_selected: true, store: None, grid: None, grid_fallback: false };
        let book = ShortcutCovers::default();
        book.bind(Some(session));
        let arm = |source: &ShortcutCoverSource| {
            let id = ticket();
            book.0.lock().unwrap().slots.insert(row, ShortcutEntry { source: source.clone(), id,
                failure: None, working: true, checked: false, decode_misses: Vec::new(), touched: Instant::now(), recheck: Instant::now(), ready: None });
            ShortcutRead { book: Arc::downgrade(&book.0), session, row, id, source: source.clone(), wake: None }
        };

        let old_job = arm(&source);
        assert!(book.lookup(owner, row, source.clone(), None).unwrap().failure.is_none(), "pending is not failure");
        source.entity = "renamed".into();
        source.revision += 1;
        let current_job = arm(&source);
        old_job.run();
        assert!(book.lookup(owner, row, source.clone(), None).unwrap().failure.is_none(), "retired source completed late");
        current_job.run();
        let missing = book.lookup(owner, row, source.clone(), None).unwrap();
        assert!(missing.uri.is_none() && missing.failure.is_some(), "actually sampled the saved missing file");
        std::fs::write(&path, b"bad image").unwrap();
        arm(&source).run();
        let corrupt = book.lookup(owner, row, source.clone(), None).unwrap();
        assert!(corrupt.uri.is_none() && corrupt.failure.is_some());
        assert_ne!(missing.failure, corrupt.failure, "different completed samples have different receipts");

        std::fs::write(&path, png()).unwrap();
        // Refresh the same cached source (not a new selection).
        let same_id = { let mut b = book.0.lock().unwrap();
            let slot = b.slots.get_mut(&row).unwrap(); slot.working = true; slot.id };
        ShortcutRead { book: Arc::downgrade(&book.0), session, row, id: same_id, source: source.clone(), wake: None }.run();
        let restored = book.lookup(owner, row, source.clone(), None).unwrap();
        assert!(restored.uri.is_some() && restored.failure.is_none());
        book.0.lock().unwrap().slots.get_mut(&row).unwrap().ready.take();
        let evicted = book.lookup(owner, row, source.clone(), None).unwrap();
        assert!(evicted.uri.is_none() && evicted.failure.is_none(), "a dropped capability is not a failed read");

        source.selected = Some(tmp.path().join("absent.png"));
        source.user_selected = false;
        arm(&source).run();
        assert!(book.lookup(owner, row, source.clone(), None).unwrap().failure.is_none(), "not a saved choice");
        source.selected = None;
        source.user_selected = true;
        assert!(book.lookup(owner, row, source.clone(), None).is_none(), "explicit clear");
        source.selected = Some(tmp.path().join("custom-covers").join("different-owner").join("missing.png"));
        assert!(!sample_shortcut_image(&source, owner, &[]).1, "do not expose failures for foreign or unadmitted paths");
    }


    #[test]
    fn m47f_shortcut_bad_bytes_are_cached_without_crossing_row_or_masking_replacement() {
        let temp = tempfile::tempdir().unwrap();
        let owner = model::account_to_steam_id(7433);
        let session = (owner, 3);
        let book = ShortcutCovers::default();
        book.bind(Some(session));
        let [a, b] = [egui::Id::new(("Same title", 1)), egui::Id::new(("Same title", 2))];
        let make = |entity: &str, selected: PathBuf| ShortcutCoverSource {
            entity: entity.into(), revision: 1, selected: Some(selected), user_selected: true,
            store: None, grid: None, grid_fallback: false,
        };
        let path = temp.path().join("first.png");
        let second = temp.path().join("second.png");
        let source = make("synthetic-key-one", path.clone());
        let other = make("synthetic-key-two", second.clone());
        let arm = |row, source: &ShortcutCoverSource| {
            let mut guard = book.0.lock().unwrap();
            let slot = guard.slots.entry(row).or_insert_with(|| {
                let now = Instant::now();
                ShortcutEntry { failure: None, source: source.clone(), id: ticket(), working: false,
                    checked: false, touched: now, recheck: now, ready: None, decode_misses: Vec::new() }
            });
            assert!(slot.source == *source);
            slot.working = true;
            ShortcutRead { book: Arc::downgrade(&book.0), session, row,
                id: slot.id, source: source.clone(), wake: None }
        };
        let snapshot = |row, source: &ShortcutCoverSource| book.lookup(owner, row, source.clone(), None).unwrap();
        let good = png();
        let mut corrupt = good.clone();
        let idat = corrupt.windows(4).position(|w| w == b"IDAT").unwrap();
        corrupt[idat + 4..idat + 7].fill(0);
        assert!(complete_image_envelope(&corrupt, image::ImageFormat::Png));
        assert!(image::load_from_memory_with_format(&corrupt, image::ImageFormat::Png).is_err());
        let variant = |red| {
            let mut buf = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([red, 0, 0, 255])))
                .write_to(&mut buf, image::ImageFormat::Png).unwrap();
            buf.into_inner()
        };
        let other_bytes = variant(77);
        std::fs::write(&second, &other_bytes).unwrap();
        SHORTCUT_DECODE_CALLS.set(0);
        arm(a, &source).run(); // missing
        assert!(snapshot(a, &source).failure.is_some());
        assert_eq!(SHORTCUT_DECODE_CALLS.get(), 0);

        std::fs::write(&path, &corrupt).unwrap();
        arm(a, &source).run();
        let failed = snapshot(a, &source);
        assert!(failed.uri.is_none() && failed.failure.is_some());
        assert_eq!(SHORTCUT_DECODE_CALLS.get(), 1);
        arm(a, &source).run();
        let repeat = snapshot(a, &source);
        assert!(repeat.uri.is_none() && repeat.failure.is_some());
        assert_ne!(failed.failure, repeat.failure, "the current read still has its own receipt");
        assert_eq!(SHORTCUT_DECODE_CALLS.get(), 1, "unchanged corrupt data must not be decoded again");

        // A second same-title row receives only its own bytes; the first row
        // still must not borrow that capability when its own file is broken.
        arm(b, &other).run();
        let b_uri = snapshot(b, &other).uri.unwrap();
        assert_eq!(&shortcut_registered(&b_uri).unwrap().body[..], other_bytes.as_slice());
        assert!(snapshot(a, &source).uri.is_none());

        // A repair with identical size cannot remain a sticky failure.
        assert_eq!(good.len(), corrupt.len());
        std::fs::write(&path, &good).unwrap();
        arm(a, &source).run();
        let repaired = snapshot(a, &source);
        assert!(repaired.failure.is_none());
        let a_uri = repaired.uri.unwrap();
        assert_ne!(a_uri, b_uri);
        assert_eq!(&shortcut_registered(&a_uri).unwrap().body[..], good.as_slice());
        assert_eq!(SHORTCUT_DECODE_CALLS.get(), 3);

        // A later failed read retires only this row's prior immutable URI.
        std::fs::write(&path, corrupt).unwrap();
        arm(a, &source).run();
        assert!(snapshot(a, &source).failure.is_some());
        assert!(shortcut_registered(&a_uri).is_none());
        assert_eq!(&shortcut_registered(&b_uri).unwrap().body[..], other_bytes.as_slice());
    }

    #[test]
    fn m47f_shortcut_cached_codec_failure_preserves_portrait_then_landscape_fallback() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let owner = model::account_to_steam_id(7434);
        let store = root.join("custom-covers");
        let owned = store.join(local::shortcuts::plugin_shortcut_owner_tag(owner));
        let grid = root.join("userdata").join((owner as u32).to_string()).join("config").join("grid");
        std::fs::create_dir_all(&owned).unwrap();
        std::fs::create_dir_all(&grid).unwrap();
        let encoded_size = |width| {
            let mut buf = std::io::Cursor::new(Vec::new());
            image::DynamicImage::new_rgba8(width, 2).write_to(&mut buf, image::ImageFormat::Png).unwrap();
            buf.into_inner()
        };
        let mut corrupt = encoded_size(3);
        let idat = corrupt.windows(4).position(|w| w == b"IDAT").unwrap();
        corrupt[idat + 4..idat + 7].fill(0);
        assert!(complete_image_envelope(&corrupt, image::ImageFormat::Png));
        assert!(image::load_from_memory_with_format(&corrupt, image::ImageFormat::Png).is_err());
        use sha2::{Digest as _, Sha256};
        let hex: String = Sha256::digest(&corrupt)[..16].iter().map(|b| format!("{b:02x}")).collect();
        let selected = owned.join(format!("{hex}.png"));
        let portrait = grid.join("71p.png");
        std::fs::write(&selected, corrupt).unwrap();
        std::fs::write(&portrait, encoded_size(4)).unwrap();
        std::fs::write(grid.join("71.png"), encoded_size(5)).unwrap();
        std::fs::write(grid.join("72p.png"), encoded_size(6)).unwrap();
        let mut source = ShortcutCoverSource { entity: "synthetic-app-71".into(), revision: 1,
            selected: Some(selected), user_selected: false, store: Some(store),
            grid: Some((root.to_owned(), 71)), grid_fallback: true };
        let book = ShortcutCovers::default();
        let row = egui::Id::new("published-app-71");
        let session = (owner, 3);
        book.bind(Some(session));
        let run = |source: &ShortcutCoverSource| {
            let mut guard = book.0.lock().unwrap();
            let slot = guard.slots.entry(row).or_insert_with(|| {
                let now = Instant::now();
                ShortcutEntry { failure: None, source: source.clone(), id: ticket(), working: false,
                    checked: false, touched: now, recheck: now, ready: None, decode_misses: Vec::new() }
            });
            slot.working = true;
            let id = slot.id;
            drop(guard);
            ShortcutRead { book: Arc::downgrade(&book.0), session, row, id, source: source.clone(), wake: None }.run();
            let value = book.lookup(owner, row, source.clone(), None).unwrap();
            assert!(value.failure.is_none(), "publisher and grid do not report a saved-choice failure");
            shortcut_registered(&value.uri.unwrap()).unwrap().size
        };
        SHORTCUT_DECODE_CALLS.set(0);
        assert_eq!(run(&source), egui::vec2(4.0, 2.0));
        assert_eq!(SHORTCUT_DECODE_CALLS.get(), 2);
        assert_eq!(run(&source), egui::vec2(4.0, 2.0));
        assert_eq!(SHORTCUT_DECODE_CALLS.get(), 3, "only the valid portrait decodes on recheck");
        std::fs::remove_file(portrait).unwrap();
        assert_eq!(run(&source), egui::vec2(5.0, 2.0));
        assert_eq!(SHORTCUT_DECODE_CALLS.get(), 4);
        source.grid_fallback = false;
        assert!(read_shortcut_image(&source, owner).is_none(), "explicit override must not reach the grid");
    }

    #[test]
    fn m33x_shortcut_late_worker_does_not_rebind_after_relogin() {
        let book = ShortcutCovers::default();
        let owner = model::account_to_steam_id(7311);
        let row = egui::Id::unique("synthetic-m33x-row");
        let old = (owner, 40);
        let next = (owner, 42);
        let source = ShortcutCoverSource { entity: "fixture".into(), revision: 1, selected: None,
            user_selected: false, store: None, grid: None, grid_fallback: false };
        book.bind(Some(old));
        let id = ticket();
        let make_slot = |id| ShortcutEntry { source: source.clone(), id, failure: None, working: true, checked: false, decode_misses: Vec::new(),
            touched: Instant::now(), recheck: Instant::now(), ready: None };
        book.0.lock().unwrap().slots.insert(row, make_slot(id));
        let stale = ShortcutRead { book: Arc::downgrade(&book.0), session: old, row, id, source: source.clone(), wake: None };
        book.bind(None);
        book.bind(Some(next));
        let fresh_id = ticket();
        book.0.lock().unwrap().slots.insert(row, make_slot(fresh_id));
        stale.run();
        let guard = book.0.lock().unwrap();
        assert_eq!(guard.session, Some(next));
        let current = &guard.slots[&row];
        assert!(current.working && !current.checked && current.ready.is_none());
        assert_eq!(current.id, fresh_id, "old completion must not clear the new request");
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
    fn w53_local_art_cold_probe_reports_probing_and_wakes_on_empty_completion() {
        let root = Path::new("custom-art");
        let mut registry = Registry::default();
        let now = Instant::now();
        let key = (8_101, "capsule");
        let other = (8_102, "capsule");
        let wake = Wake::from_context(&egui::Context::default());
        let job = pending(&mut registry, key, now);
        let foreign = pending(&mut registry, other, now);
        registry.slots.get_mut(&key).unwrap().wait_for(&wake);
        assert_eq!(registry.slots[&key].lookup_state(), LookupState::Probing);
        assert!(registry.publish(&foreign, root, None, now).is_empty());
        assert_eq!(registry.slots[&key].lookup_state(), LookupState::Probing);
        let wakes = registry.publish(&job, root, None, now);
        assert_eq!(wakes.len(), 1);
        assert_eq!(wakes[0].view, wake.view);
        assert!(wakes[0].ctx == wake.ctx);
        assert_eq!(registry.slots[&key].lookup_state(), LookupState::Ready(None));

        let again = pending(&mut registry, key, now + REVALIDATE);
        registry.slots.get_mut(&key).unwrap().wait_for(&wake);
        assert_eq!(registry.slots[&key].lookup_state(), LookupState::Ready(None));
        assert!(registry.publish(&again, root, None, now + REVALIDATE).is_empty());
    }

    #[test]
    fn w52_custom_art_failed_worker_keeps_prior_preview_and_foreign_art_untouched() {
        let root = Path::new("custom-art");
        let key = (91, "capsule");
        let other = (91, "hero");
        let now = Instant::now();
        let wake = Wake::from_context(&egui::Context::default());
        let mut reg = Registry::default();
        let (old, _) = publish_synthetic(&mut reg, root, key, 12, now, &wake);
        let (foreign, _) = publish_synthetic(&mut reg, root, other, 13, now, &wake);
        let id = ticket();
        reg.apply_mutation(key, id);
        assert!(reg.source_for(&old).is_some());
        let readback = mutation_readback(Err(ChangeError::InvalidImage), false, || {
            panic!("validation failure must not read storage for a new source")
        });
        let (receipt, _, retired) = reg.settle_mutation(key, id, root, readback, now).unwrap();
        assert_eq!(receipt, ChangeStatus::Failed(ChangeError::InvalidImage));
        assert!(retired.is_none());
        assert!(reg.source_for(&old).is_some() && reg.source_for(&foreign).is_some());
    }

    #[test]
    fn w52_custom_art_import_then_reset_requires_exact_worker_readback() {
        let root = Path::new("custom-art");
        let key = (94, "capsule");
        let now = Instant::now();
        let wake = Wake::from_context(&egui::Context::default());
        let mut reg = Registry::default();
        let (old, _) = publish_synthetic(&mut reg, root, key, 12, now, &wake);
        let id = ticket();
        let probe = Probe { key, id, revision: id };
        reg.apply_mutation(key, id);
        let found = synthetic(root, &probe, 24);
        let new = found.uri.clone();
        let bytes = found.body.as_ref().to_vec();
        let exact = mutation_readback(
            Ok(ChangeWrite::Imported { ext: "png", bytes, alternates_removed: true }),
            false, || Some(found),
        );
        let (status, _, retired) = reg.settle_mutation(key, id, root, exact, now).unwrap();
        assert_eq!((status, retired), (ChangeStatus::Applied, Some(old)));
        assert!(reg.source_for(&new).is_some());
        let bad = mutation_readback(
            Ok(ChangeWrite::Imported { ext: "png", bytes: vec![9; 24], alternates_removed: true }),
            false, || Some(synthetic(root, &probe, 24)),
        );
        assert_eq!(bad.status, ChangeStatus::Failed(ChangeError::Readback));
        let occupied = mutation_readback(Ok(ChangeWrite::Reset), false, || Some(synthetic(root, &probe, 24)));
        assert_eq!(occupied.status, ChangeStatus::Failed(ChangeError::Readback));
        let clear = ticket();
        reg.apply_mutation(key, clear);
        let obsolete = mutation_readback(Ok(ChangeWrite::Reset), false, || None);
        assert!(reg.settle_mutation(key, id, root, obsolete, now).is_none());
        assert!(reg.source_for(&new).is_some());
        let observed_absent = mutation_readback(Ok(ChangeWrite::Reset), false, || None);
        let (status, _, retired) = reg.settle_mutation(key, clear, root, observed_absent, now).unwrap();
        assert_eq!((status, retired), (ChangeStatus::Applied, Some(new.clone())));
        assert!(reg.source_for(&new).is_none());
    }

    #[test]
    fn w52_custom_art_queue_coalescing_reports_supersession_and_full_is_not_applied() {
        let ctx = egui::Context::default();
        let mut queue = MutationQueue::default();
        let work = |app, id, receipt| Mutation {
            key: (app, "capsule"), id, wake: Wake::from_context(&ctx), receipt,
            apply: Box::new(|| Ok(ChangeWrite::Reset)),
        };
        let original = ChangeReceipt::pending((1, "capsule"));
        assert!(queue.push_latest(work(1, 40, original.clone())));
        for app in 2..=MAX_MUTATION_KEYS as model::AppId {
            assert!(queue.push_latest(work(app, u64::from(app), ChangeReceipt::pending((app, "capsule")))));
        }
        assert!(!queue.push_latest(work(99, 41, ChangeReceipt::pending((99, "capsule")))));
        let latest = ChangeReceipt::pending((1, "capsule"));
        assert!(queue.push_latest(work(1, 42, latest.clone())));
        assert_eq!(original.status(), ChangeStatus::Failed(ChangeError::Superseded));
        assert_eq!(latest.status(), ChangeStatus::Pending);
        assert_eq!(queue.take().unwrap().id, 42);
        assert_eq!(queue.take().unwrap().key, (2, "capsule"));
    }

    #[test]
    fn w52_artwork_preview_witness_rejects_newer_generation_and_unpublished_state() {
        let now = Instant::now();
        let mut slot = Slot::new(now);
        let reset = PreviewWitness { revision: slot.revision, published_uri: None };
        assert!(reset.matches(&slot, None));
        assert!(!reset.matches(&slot, Some("unrelated")));
        slot.mutation = Some(slot.revision);
        assert!(!reset.matches(&slot, None));
        slot.mutation = None;
        slot.capacity_hint = Some((1, now));
        assert!(!reset.matches(&slot, None));
        slot.capacity_hint = None;
        slot.revision = ticket();
        assert!(!reset.matches(&slot, None));
        let import = PreviewWitness { revision: slot.revision, published_uri: Some("pending".into()) };
        assert!(!import.matches(&slot, None));
        assert!(!import.matches(&slot, Some("pending")));
        let key = (42, "logo");
        let job = Probe { key, revision: slot.revision, id: slot.revision };
        let source = synthetic(Path::new("custom-art"), &job, 12);
        let applied = PreviewWitness { revision: slot.revision, published_uri: Some(source.uri.clone()) };
        let uri = source.uri.clone();
        slot.ready = Some(source);
        assert!(applied.matches(&slot, Some(&uri)));
        assert!(!applied.matches(&slot, Some("different-custom-source")));
        assert!(!applied.matches(&slot, None));
        let receipt = ChangeReceipt::pending((42, "logo"));
        receipt.finish_with_preview(ChangeStatus::Failed(ChangeError::Readback), Some(import));
        assert!(receipt.state.lock().unwrap().1.is_none());
    }

    #[test]
    fn w52_custom_art_receipt_never_crosses_account_app_kind_or_visit_and_focus_is_one_shot() {
        let scope = (17, 20, 94, 5, 11);
        let pending = ChangeReceipt::pending((94, "capsule"));
        let mut view = ChangeFeedback::observe(None, scope, 7);
        view.record("logo", ChangeOperation::Import, Ok(pending.clone()));
        view.record("capsule", ChangeOperation::Reset, Ok(ChangeReceipt::pending((95, "capsule"))));
        assert_eq!(view.status("capsule"), None);
        view.record("capsule", ChangeOperation::Reset, Ok(pending.clone()));
        view.record("hero", ChangeOperation::Import, Err(ChangeError::Busy));
        assert!(!view.take_applied_reset("capsule"));
        assert_eq!(view.status("logo"), None);
        assert_eq!(view.status("hero"), Some((ChangeOperation::Import, ChangeStatus::Failed(ChangeError::Busy))));
        pending.finish(ChangeStatus::Applied);
        for foreign in [(18, 20, 94, 5, 11), (17, 21, 94, 5, 11), (17, 20, 95, 5, 11),
            (17, 20, 94, 6, 11), (17, 20, 94, 5, 12)] {
            let mut other = ChangeFeedback::observe(Some(view.clone()), foreign, 8);
            assert_eq!(other.status("capsule"), None);
            assert!(!other.take_applied_reset("capsule"));
        }
        let interrupted = ChangeFeedback::observe(Some(view.clone()), scope, 9);
        assert_eq!(interrupted.status("capsule"), None);
        let mut current = ChangeFeedback::observe(Some(view), scope, 8);
        assert!(current.take_applied_reset("capsule"));
        assert!(!current.take_applied_reset("capsule"));
        assert!(!current.take_applied_reset("hero"));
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
    fn m29yg_hero_invalidation_is_one_shot_app_bound_and_requires_successful_readback() {
        let ctx = egui::Context::default();
        let cleared = mutation_readback(Ok(ChangeWrite::Reset), false, || None);
        assert_eq!(cleared.status,ChangeStatus::Applied);
        publish_hero_invalidation(&ctx,(42,"hero"),cleared.status,cleared.publication.is_some());
        assert!(!take_hero_invalidation(&ctx,43));
        assert!(take_hero_invalidation(&ctx,42));
        assert!(!take_hero_invalidation(&ctx,42));
        publish_hero_invalidation(&ctx,(42,"capsule"),ChangeStatus::Applied,true);
        publish_hero_invalidation(&ctx,(42,"hero"),ChangeStatus::Applied,false);
        publish_hero_invalidation(&ctx,(42,"hero"),ChangeStatus::Failed(ChangeError::Readback),true);
        assert!(!take_hero_invalidation(&ctx,42));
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
            key: (app, "capsule"), id, wake: Wake::from_context(&ctx),
            receipt: ChangeReceipt::pending((app, "capsule")), apply: Box::new(|| Ok(ChangeWrite::Reset)),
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

    fn encoded(format: image::ImageFormat) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        image::DynamicImage::new_rgb8(2, 3).write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    #[test]
    fn w53_local_art_read_source_rejects_truncated_and_corrupt_frames_and_accepts_valid() {
        let app = 896_201;
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("custom-art");
        let dir = root.join(app.to_string());
        std::fs::create_dir_all(&dir).unwrap();

        let valid_png = encoded(image::ImageFormat::Png);
        let valid_jpg = encoded(image::ImageFormat::Jpeg);
        let decoded_jpg = image::load_from_memory_with_format(&valid_jpg, image::ImageFormat::Jpeg)
            .expect("synthetic JPEG fixture must decode before it is truncated or corrupted");
        assert_eq!((decoded_jpg.width(), decoded_jpg.height()), (2, 3));
        let valid_webp = encoded(image::ImageFormat::WebP);

        // Valid samples across all supported extensions register with exact bytes and dimensions.
        for (kind, ext, bytes) in [
            ("capsule", "png", &valid_png),
            ("hero", "jpg", &valid_jpg),
            ("hero", "jpeg", &valid_jpg),
            ("logo", "webp", &valid_webp),
        ] {
            std::fs::write(dir.join(format!("{kind}.{ext}")), bytes).unwrap();
            let source = read_source(&root, app, kind, ext, 1).unwrap();
            assert!(source.uri.starts_with(PREFIX));
            assert_eq!(source.size, egui::vec2(2.0, 3.0));
            assert_eq!(source.body.as_ref(), bytes.as_slice());
        }

        // Truncated tails: headers and into_dimensions() remain valid, but envelopes are incomplete.
        let truncated_png = valid_png[..valid_png.len() - 4].to_vec();
        let truncated_jpg = valid_jpg[..valid_jpg.len() - 2].to_vec();
        let truncated_webp = valid_webp[..valid_webp.len() - 2].to_vec();

        // Corrupt frames: headers, into_dimensions(), and envelopes stay valid, but pixel decode fails.
        let mut corrupt_png = valid_png.clone();
        let idat = corrupt_png.windows(4).position(|w| w == b"IDAT").unwrap();
        corrupt_png[idat + 4..idat + 7].fill(0);

        let mut pos = 2;
        let sos = loop {
            assert_eq!(valid_jpg[pos], 0xff);
            while valid_jpg[pos] == 0xff {
                pos += 1;
            }
            let marker = valid_jpg[pos];
            pos += 1;
            if marker == 0xda {
                break pos - 2;
            }
            let seg_len = u16::from_be_bytes([valid_jpg[pos], valid_jpg[pos + 1]]) as usize;
            assert!(seg_len >= 2);
            pos += seg_len;
        };
        let scan_header_len =
            u16::from_be_bytes([valid_jpg[sos + 2], valid_jpg[sos + 3]]) as usize;
        assert!(scan_header_len >= 8 && valid_jpg[sos + 4] >= 1);
        let mut corrupt_jpg = valid_jpg.clone();
        // Keep valid SOF/DHT/SOS framing and EOI, but point component 0 at undefined
        // Huffman tables (3/3): into_dimensions() still succeeds, while zune-jpeg's
        // non-strict pixel decode stably rejects the missing table in check_tables().
        corrupt_jpg[sos + 6] = 0x33;
        assert!(image::load_from_memory_with_format(&corrupt_jpg, image::ImageFormat::Jpeg).is_err());

        let mut corrupt_webp = valid_webp.clone();
        assert!(corrupt_webp.len() > 25);
        corrupt_webp[25..].fill(0xff);

        assert!(complete_image_envelope(&corrupt_png, image::ImageFormat::Png));
        assert!(complete_image_envelope(&corrupt_jpg, image::ImageFormat::Jpeg));
        assert!(complete_image_envelope(&corrupt_webp, image::ImageFormat::WebP));

        for (ext, bad_bytes) in [
            ("png", truncated_png),
            ("png", corrupt_png),
            ("jpg", truncated_jpg.clone()),
            ("jpeg", truncated_jpg),
            ("jpg", corrupt_jpg.clone()),
            ("jpeg", corrupt_jpg),
            ("webp", truncated_webp),
            ("webp", corrupt_webp),
        ] {
            let dims = image::ImageReader::new(std::io::Cursor::new(&bad_bytes))
                .with_guessed_format().unwrap().into_dimensions().unwrap();
            assert_eq!(dims, (2, 3));
            std::fs::write(dir.join(format!("capsule.{ext}")), &bad_bytes).unwrap();
            assert!(read_source(&root, app, "capsule", ext, 2).is_none());
        }

        // When only a corrupt custom file exists on disk, read_current_source returns None
        // so callers immediately fall back to official default artwork.
        let fallback_app = 896_202;
        let fallback_dir = root.join(fallback_app.to_string());
        std::fs::create_dir_all(&fallback_dir).unwrap();
        std::fs::write(fallback_dir.join("hero.png"), &valid_png[..valid_png.len() - 4]).unwrap();
        assert!(read_current_source(&root, fallback_app, "hero", 3, None).is_none());
    }


    // A synchronous replay of the PROBES worker's read step, rooted only in
    // the test fixture. Registry publication still belongs to the caller.
    fn m49s_read_probe(reg: &Registry, root: &Path, job: &Probe) -> Option<Source> {
        let prior = reg.ready_for_probe(job)?;
        let (app, kind) = job.key;
        read_current_source(root, app, kind, job.revision, prior.as_ref())
    }

    #[test]
    fn m49s_rechecks_preloaded_hero_and_capsule_without_redecoding_unchanged_pixels() {
        let app = 896_301;
        let (_temp, root) = fixture(app);
        let hero_file = root.join(app.to_string()).join("hero.png");
        let hero_bytes = encoded(image::ImageFormat::Png);
        std::fs::write(&hero_file, &hero_bytes).unwrap();
        let mut reg = Registry::default();
        let now = Instant::now();
        let keys = [(app, "capsule"), (app, "hero")];
        let contexts = [egui::Context::default(), egui::Context::default()];
        ART_PIXEL_DECODES.set(0);

        let mut first = Vec::new();
        for (key, ctx) in keys.into_iter().zip(&contexts) {
            let job = pending(&mut reg, key, now);
            reg.slots.get_mut(&key).unwrap().wait_for(&Wake::from_context(ctx));
            let found = m49s_read_probe(&reg, &root, &job).unwrap();
            first.push(found.uri.clone());
            assert_eq!(reg.publish(&job, &root, Some(found), now).len(), 1);
        }
        assert_ne!(first[0], first[1]);
        assert_eq!(ART_PIXEL_DECODES.get(), 2, "cold files need real pixels");

        let time = now + REVALIDATE;
        let budget = reg.cached_bytes;
        for (i, key) in keys.into_iter().enumerate().rev() {
            let job = pending(&mut reg, key, time);
            reg.slots.get_mut(&key).unwrap().wait_for(&Wake::from_context(&contexts[i]));
            let found = m49s_read_probe(&reg, &root, &job).unwrap();
            assert_eq!(found.uri, first[i], "the same generation stays paintable");
            let (body, size) = if key.1 == "hero" {
                (hero_bytes.clone(), egui::vec2(2.0, 3.0))
            } else {
                (png(), egui::vec2(2.0, 2.0))
            };
            assert_eq!(found.body.as_ref(), body.as_slice());
            assert_eq!(found.size, size, "do not lend the other art kind's dimensions");
            assert!(reg.publish(&job, &root, Some(found), time).is_empty());
            assert_eq!(reg.cached_bytes, budget);
        }
        assert_eq!(ART_PIXEL_DECODES.get(), 2, "periodic checks of unchanged art must not re-decode pixels");
    }

    #[test]
    fn m49s_cancel_corrupt_and_reselect_only_publish_the_current_hero() {
        let app = 896_302;
        let (_temp, root) = fixture(app);
        let key = (app, "hero");
        let sibling = (app, "capsule");
        let hero_file = root.join(app.to_string()).join("hero.png");
        let good = encoded(image::ImageFormat::Png);
        std::fs::write(&hero_file, &good).unwrap();
        let mut reg = Registry::default();
        let now = Instant::now();
        let mut uris = Vec::new();
        for key in [key, sibling] {
            let job = pending(&mut reg, key, now);
            let found = m49s_read_probe(&reg, &root, &job).unwrap();
            uris.push(found.uri.clone());
            reg.publish(&job, &root, Some(found), now);
        }
        let time = now + REVALIDATE;
        let old_job = pending(&mut reg, key, time);
        // Model a read that completed just before cancellation but publishes late.
        let completed_old = m49s_read_probe(&reg, &root, &old_job).unwrap();
        let selection = ticket();
        reg.apply_mutation(key, selection);
        assert!(!reg.accepts_probe(&old_job));
        assert!(m49s_read_probe(&reg, &root, &old_job).is_none());
        assert!(reg.finish_mutation(key, selection, time).is_some());
        let retry = pending(&mut reg, key, time);
        let mut corrupt = good.clone();
        let idat = corrupt.windows(4).position(|w| w == b"IDAT").unwrap();
        corrupt[idat + 4..idat + 7].fill(0);
        assert_eq!(good.len(), corrupt.len());
        assert!(complete_image_envelope(&corrupt, image::ImageFormat::Png));
        std::fs::write(&hero_file, corrupt).unwrap();
        let failed = m49s_read_probe(&reg, &root, &retry);
        assert!(failed.is_none(), "changed bytes must never borrow the previous decode");
        reg.publish(&retry, &root, failed, time);
        assert!(reg.source_for(&uris[0]).is_none());
        assert_eq!(reg.source_for(&uris[1]).unwrap().body.as_ref(), png().as_slice());

        let time = time + REVALIDATE;
        let current = pending(&mut reg, key, time);
        assert!(reg.publish(&old_job, &root, Some(completed_old), time).is_empty());
        assert!(reg.source_for(&uris[0]).is_none());
        assert!(reg.accepts_probe(&current), "late publication may not steal the pending slot");
        std::fs::write(&hero_file, &good).unwrap();
        let fresh = m49s_read_probe(&reg, &root, &current).unwrap();
        let uri = fresh.uri.clone();
        assert_ne!(uri, uris[0]);
        assert_ne!(uri, uris[1]);
        reg.publish(&current, &root, Some(fresh), time);
        assert_eq!(reg.source_for(&uri).unwrap().body.as_ref(), good.as_slice());
        assert_eq!(reg.cached_bytes, good.len() + png().len());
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
