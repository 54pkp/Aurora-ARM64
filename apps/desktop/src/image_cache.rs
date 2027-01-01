//! A disk cache for every picture the app shows (store art, library art,
//! avatars, item icons, screenshots).
//!
//! It's an egui bytes loader registered in front of the normal HTTP one, so
//! all existing image code uses it without changes. A picture is downloaded
//! once, then read from disk on later starts (and offline). After a few days
//! it's revalidated in the background (ETag / Last-Modified) while the saved
//! copy keeps showing. Downloads run a few at a time, the folder is capped,
//! and the oldest pictures go first. Pictures that don't exist (a 404, e.g.
//! a game without library art) are remembered too, so the fallback art
//! shows at once on later starts instead of after another failed request.
//!
//! In memory, a picture is kept only as its GPU texture (no decoded or
//! downloaded copy), and only while it's on screen: a texture unused for
//! [`UNUSED_FOR`] is dropped and comes back from the disk cache when needed.

use egui::load::{Bytes, BytesLoadResult, BytesLoader, BytesPoll, LoadError, TextureLoader as _};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak};
use std::time::{Duration, SystemTime};

/// Pictures older than this are checked again (in the background).
const FRESH_FOR: Duration = Duration::from_secs(3 * 24 * 60 * 60);
/// Cache size limit; trimmed back to 80% of it, oldest first.
const MAX_BYTES: u64 = 512 * 1024 * 1024;
/// Downloads at once (Steam's CDN drops connections when flooded).
const PARALLEL: usize = 8;
/// Bound the whole admitted lifecycle, not only HTTP after the disk probe.
/// Deferred sources do not keep entries, tasks, or per-request staging data.
const MAX_LOAD_JOBS: usize = 64;
const DISK_PARALLEL: usize = 4;
const LOAD_RETRY: Duration = Duration::from_millis(96);
/// High watermark for simultaneously retained GPU texture bytes (96 MiB).
const MAX_TEXTURE_BYTES: usize = 96 * 1024 * 1024;
/// Low watermark target when trimming over [`MAX_TEXTURE_BYTES`] (72 MiB)
/// so eviction does not thrash right at the high-watermark edge.
const TARGET_TEXTURE_BYTES: usize = 72 * 1024 * 1024;
/// Cap on simultaneously retained GPU texture handles so rapid browsing /
/// repeated menu open-close sessions cannot accumulate unbounded texture handles.
const MAX_TEXTURE_ENTRIES: usize = 384;
/// Low watermark target when trimming over [`MAX_TEXTURE_ENTRIES`].
const TARGET_TEXTURE_ENTRIES: usize = 288;
/// Textures not drawn (or prefetched) for this long are unloaded.
/// 90 seconds keeps library covers warm across QAM/Menu/Detail visits (>5s)
/// while bounded LRU watermarks and [`trim_for_game_launch`] cap GPU memory.
const UNUSED_FOR: Duration = Duration::from_secs(90);
/// Failed in-memory entries expire after this TTL so transient errors can retry,
/// and the failed-entry set is capped to avoid unbounded growth in long sessions.
const FAILED_TTL: Duration = Duration::from_secs(120);
const MAX_FAILED_ENTRIES: usize = 2048;
/// Cap retained in-memory `Entry::Ready` bytes and count (e.g. animated WebP/GIF)
/// so long sessions do not grow unboundedly.
const MAX_READY_BYTES: usize = 32 * 1024 * 1024;
const MAX_READY_ENTRIES: usize = 512;
/// Oversize results cannot become Ready at this budget. Track them separately
/// from time-based transport failures; keys are fixed-size, and eviction is LRU.
const MAX_OVERSIZE_ENTRIES: usize = 1024;
const OVERSIZE_ERROR: &str = "image exceeds 32 MiB Ready byte budget";
static WRITES_SINCE_TRIM: AtomicUsize = AtomicUsize::new(0);
static TRIM_RUNNING: AtomicBool = AtomicBool::new(false);
static NEXT_STAGE: AtomicU64 = AtomicU64::new(0);
#[derive(Default)]
struct DiskLoads {
    owners: HashMap<PathBuf, Weak<()>>,
    clearing: HashSet<PathBuf>,
}

impl DiskLoads {
    fn clearing_path(&self, path: &Path) -> bool {
        self.clearing.iter().any(|dir| path.starts_with(dir))
    }

    fn overlapping_clear(&self, dir: &Path) -> bool {
        self.clearing.iter().any(|other| dir.starts_with(other) || other.starts_with(dir))
    }
}

static DISK_LOADS: std::sync::LazyLock<Mutex<DiskLoads>> =
    std::sync::LazyLock::new(|| Mutex::new(DiskLoads::default()));
static DISK_LOADS_CHANGED: std::sync::Condvar = std::sync::Condvar::new();

fn wait_for_disk_change(state: MutexGuard<'_, DiskLoads>) -> MutexGuard<'_, DiskLoads> {
    DISK_LOADS_CHANGED.wait(state).unwrap_or_else(|e| e.into_inner())
}

/// Read probes are already on the blocking pool. A post-fence cold read
/// must not see files which the clear has not finished removing. No UI
/// admission or independent directory waits on the clearing directory.
fn wait_for_disk_read(path: &Path) {
    let mut state = lock_unpoisoned(&DISK_LOADS);
    while state.clearing_path(path) {
        state = wait_for_disk_change(state);
    }
}

type LiveLoads = Arc<Mutex<HashMap<String, Weak<()>>>>;

fn owns_fetch<K: std::hash::Hash + Eq + ?Sized, Q: std::borrow::Borrow<K> + std::hash::Hash + Eq>(
    map: &HashMap<Q, Weak<()>>, key: &K, token: &Arc<()>,
) -> bool {
    map.get(key).is_some_and(|weak| Weak::ptr_eq(weak, &Arc::downgrade(token)))
}

struct FetchTicket {
    uri: String,
    disk: Option<PathBuf>,
    live: LiveLoads,
    token: Arc<()>,
}

impl FetchTicket {
    fn register(live: &LiveLoads, uri: &str, disk: Option<PathBuf>) -> Arc<Self> {
        let token = Arc::new(());
        let mut map = lock_unpoisoned(live);
        map.insert(uri.to_owned(), Arc::downgrade(&token));
        if let Some(path) = &disk {
            lock_unpoisoned(&DISK_LOADS).owners.insert(path.clone(), Arc::downgrade(&token));
        }
        Arc::new(Self { uri: uri.into(), disk, live: Arc::clone(live), token })
    }

    fn active(&self) -> bool {
        owns_fetch(&lock_unpoisoned(&self.live), self.uri.as_str(), &self.token)
    }

    /// Called only by blocking workers. A new generation may register while
    /// deletion is paused, but it cannot stage or commit into that directory
    /// until the fence is complete. An already-retired owner rejects immediately.
    fn wait_for_disk_write(&self, path: &Path) -> bool {
        if self.disk.as_deref() != Some(path) {
            return false;
        }
        let mut disk = lock_unpoisoned(&DISK_LOADS);
        loop {
            if !owns_fetch(&disk.owners, path, &self.token) {
                return false;
            }
            if !disk.clearing_path(path) {
                return true;
            }
            // Never hold the context's live/entries locks across this wait.
            disk = wait_for_disk_change(disk);
        }
    }

    fn commit_disk<T>(&self, path: &Path, commit: impl FnOnce() -> T) -> Option<T> {
        if !self.wait_for_disk_write(path) {
            return None;
        }
        let live = lock_unpoisoned(&self.live);
        if !owns_fetch(&live, self.uri.as_str(), &self.token) {
            return None;
        }
        let disk = lock_unpoisoned(&DISK_LOADS);
        // A subsequent clear retires this owner before releasing the state
        // lock, so an intervening clear or replacement cannot resurrect it.
        if disk.clearing_path(path) || !owns_fetch(&disk.owners, path, &self.token) {
            return None;
        }
        // Release both guards only after publication; forget and a replacement
        // source generation cannot race past this final disk boundary.
        let result = commit();
        drop(disk);
        drop(live);
        Some(result)
    }
}

impl Drop for FetchTicket {
    fn drop(&mut self) {
        let mut live = lock_unpoisoned(&self.live);
        if owns_fetch(&live, self.uri.as_str(), &self.token) {
            live.remove(&self.uri);
        }
        if let Some(path) = &self.disk {
            let mut disk = lock_unpoisoned(&DISK_LOADS);
            if owns_fetch(&disk.owners, path.as_path(), &self.token) {
                disk.owners.remove(path);
            }
        }
    }
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn maybe_schedule_trim(rt: &tokio::runtime::Handle, dir: &PathBuf) {
    if WRITES_SINCE_TRIM.fetch_add(1, Ordering::Relaxed) >= 64
        && !TRIM_RUNNING.swap(true, Ordering::AcqRel)
    {
        WRITES_SINCE_TRIM.store(0, Ordering::Relaxed);
        let trim_dir = dir.clone();
        rt.spawn_blocking(move || {
            trim(&trim_dir);
            TRIM_RUNNING.store(false, Ordering::Release);
        });
    }
}

const MAX_BYTES_WAITERS: usize = 4;

use crate::sized_images::CompletionWake as BytesWake;

#[derive(Clone)]
enum Entry {
    Pending(Vec<BytesWake>),
    Ready(Bytes, Option<String>, std::time::Instant, ArtworkHeader),
    /// `disk_cached`: true for persistent 403/404/410 `.missing` markers; false
    /// for transient failures that should auto-retry after `FAILED_TTL`.
    Failed { err: String, at: std::time::Instant, disk_cached: bool },
}

#[derive(Serialize, Deserialize, Default)]
struct Meta {
    mime: Option<String>,
    etag: Option<String>,
    last_modified: Option<String>,
}

#[derive(Clone, Copy)]
struct OversizeMemo {
    saved: bool,
    at: std::time::Instant,
}

/// One record per exact loader URI, including the cache-only namespace. An
/// oversize cache-only file must not prevent a normal URL from fetching a
/// smaller replacement. A saved valid image may coexist with this memo.
#[derive(Default)]
struct OversizeCache {
    entries: HashMap<[u8; 32], OversizeMemo>,
}

impl OversizeCache {
    fn key(uri: &str) -> [u8; 32] {
        Sha256::digest(uri.as_bytes()).into()
    }

    fn lookup(&mut self, uri: &str, now: std::time::Instant) -> Option<bool> {
        let memo = self.entries.get_mut(&Self::key(uri))?;
        memo.at = now;
        Some(memo.saved)
    }

    fn record(&mut self, uri: &str, saved: bool, now: std::time::Instant) {
        let key = Self::key(uri);
        if !self.entries.contains_key(&key) && self.entries.len() >= MAX_OVERSIZE_ENTRIES {
            if let Some(oldest) = self.entries.iter()
                .min_by_key(|(key, memo)| (memo.at, **key))
                .map(|(key, _)| *key)
            {
                self.entries.remove(&oldest);
            }
        }
        self.entries.insert(key, OversizeMemo { saved, at: now });
    }

    fn forget(&mut self, uri: &str) {
        self.entries.remove(&Self::key(uri));
    }
}

fn remember_oversize(
    map: &mut HashMap<String, Entry>,
    oversize: &mut OversizeCache,
    uri: &str,
    saved: bool,
    now: std::time::Instant,
) {
    // Do not replace or evict an already usable old result on revalidation.
    let ready = matches!(map.get(uri), Some(Entry::Ready(bytes, _, _, _)) if bytes.len() <= MAX_READY_BYTES);
    oversize.record(uri, saved || ready, now);
    if !ready {
        map.remove(uri);
    }
}

pub struct ImageCache {
    dir: PathBuf,
    rt: tokio::runtime::Handle,
    http: Option<reqwest::Client>,
    trusted_http: TrustedHttpsClient,
    slots: Arc<tokio::sync::Semaphore>,
    disk_slots: Arc<tokio::sync::Semaphore>,
    admitted: Arc<tokio::sync::Semaphore>,
    entries: Arc<Mutex<HashMap<String, Entry>>>,
    /// Always lock after entries; forget/publication share the same fence.
    oversize: Arc<Mutex<OversizeCache>>,
    /// Monotonic generation bumped on `forget_all()` (including `trim_for_game_launch`)
    /// so in-flight async tasks from before the trim cannot repopulate RAM or wake egui.
    generation: Arc<AtomicU64>,
    live_loads: LiveLoads,
}

/// Private, cache-only view of existing legitimate artwork. A miss must never reach HTTP.
pub(crate) const CACHED_ART_PREFIX: &str = "aurora-cached-art:";

/// Where pictures are kept: `<cache dir>/images`.
pub fn dir() -> PathBuf {
    if let Some(root) = client::store::preview_root() {
        return root.join("images");
    }
    directories::ProjectDirs::from("dev", "SteamInRust", "SteamInRust").map(|d| d.cache_dir().join("images")).unwrap_or_else(|| PathBuf::from("cache/images"))
}

/// Total size of the saved pictures.
pub fn size() -> u64 {
    std::fs::read_dir(dir()).map(|r| r.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
}

/// Delete every saved picture (Settings → Storage).
pub fn clear(ctx: &egui::Context) {
    let d = dir();
    // Invalidate local pending publication before removing the disk files.
    ctx.forget_all_images();
    with_retired_disk_loads(&d, || {
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::create_dir_all(&d);
    });
}

/// Keep the directory fence active until recursive I/O finishes, including
/// unwinding, while permitting synchronous registration in all contexts.
struct DiskClearFence(PathBuf);

impl DiskClearFence {
    fn begin(dir: &Path) -> Self {
        let mut disk = lock_unpoisoned(&DISK_LOADS);
        // Overlapping recursive clears are serialized; disjoint directories
        // need no shared I/O exclusion. This wait is on the clear worker only.
        while disk.overlapping_clear(dir) {
            disk = wait_for_disk_change(disk);
        }
        disk.owners.retain(|path, _| !path.starts_with(dir));
        disk.clearing.insert(dir.to_owned());
        Self(dir.to_owned())
    }
}

impl Drop for DiskClearFence {
    fn drop(&mut self) {
        lock_unpoisoned(&DISK_LOADS).clearing.remove(&self.0);
        DISK_LOADS_CHANGED.notify_all();
    }
}

/// Multiple contexts share cache paths. Old owners are retired at the
/// fence's start. New owners can register immediately; only their blocking
/// disk work waits for the end of their own directory's clear.
fn with_retired_disk_loads<T>(dir: &Path, clear: impl FnOnce() -> T) -> T {
    let _fence = DiskClearFence::begin(dir);
    clear()
}

/// Release in-memory GPU textures, decoded images, and cached bytes before
/// launching a game so VRAM/RAM is handed back to the game without touching
/// the on-disk cache.
#[allow(dead_code)]
pub fn trim_for_game_launch(ctx: &egui::Context) {
    ctx.forget_all_images();
}

// A terminal error also stops lower-priority loaders from trying the network.
// Leave embedded assets and in-memory image URIs to the regular loaders.
struct PreviewImages;

impl BytesLoader for PreviewImages {
    fn id(&self) -> &str {
        egui::generate_loader_id!(PreviewImages)
    }

    fn load(&self, _: &egui::Context, uri: &str) -> BytesLoadResult {
        if uri.split_once(':').is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http")) {
            return Err(LoadError::Loading("Remote images unavailable in offline preview".into()));
        }
        Err(LoadError::NotSupported)
    }

    fn forget(&self, _: &str) {}
    fn forget_all(&self) {}
    fn byte_size(&self) -> usize {
        0
    }
}

impl ImageCache {
    pub fn install(ctx: &egui::Context, rt: tokio::runtime::Handle) {
        crate::local_art::install(ctx); // Only registered Aurora custom art, including offline preview.
        if client::store::preview_root().is_some() {
            ctx.add_bytes_loader(Arc::new(PreviewImages));
            crate::sized_images::SizedLoader::install(ctx);
            return;
        }
        let dir = dir();
        let _ = std::fs::create_dir_all(&dir);
        static HTTP: std::sync::LazyLock<Option<reqwest::Client>> = std::sync::LazyLock::new(build_http_client);
        static TRUSTED_HTTP: std::sync::LazyLock<TrustedHttpsClient> = std::sync::LazyLock::new(build_trusted_https_client);
        static TRIMMED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
        let http = HTTP.clone();
        let trusted_http = TRUSTED_HTTP.clone();
        // A second egui context shares the disk cache and the connection pool.
        TRIMMED.get_or_init(|| {
            let trim_dir = dir.clone();
            rt.spawn_blocking(move || trim(&trim_dir));
        });
        ctx.add_bytes_loader(Arc::new(Self {
            dir,
            rt,
            http,
            trusted_http,
            slots: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
            disk_slots: Arc::new(tokio::sync::Semaphore::new(DISK_PARALLEL)),
            admitted: Arc::new(tokio::sync::Semaphore::new(MAX_LOAD_JOBS)),
            entries: Default::default(),
            oversize: Default::default(),
            generation: Arc::new(AtomicU64::new(0)),
            live_loads: Default::default(),
        }));
        // Once a picture is a texture, drop its downloaded and decoded copies
        // (the disk cache has it), and unload textures that are off screen.
        ctx.options_mut(|o| o.reduce_texture_memory = true);
        install_bounded_texture_loader(ctx);
        // Still pictures decoded at the size they're drawn at (sized_images.rs).
        crate::sized_images::SizedLoader::install(ctx);
    }

    /// Release in-memory textures and decoded images on game launch while preserving disk cache.
    #[allow(dead_code)]
    pub fn trim_for_game_launch(ctx: &egui::Context) {
        trim_for_game_launch(ctx);
    }

    fn key(uri: &str) -> String {
        const LUT: &[u8; 16] = b"0123456789abcdef";
        let digest = Sha256::digest(uri.as_bytes());
        let mut hex = [0u8; 32];
        for (i, &b) in digest[..16].iter().enumerate() {
            hex[i * 2] = LUT[(b >> 4) as usize];
            hex[i * 2 + 1] = LUT[(b & 0x0f) as usize];
        }
        // SAFETY: LUT contains only ASCII hex bytes.
        unsafe { String::from_utf8_unchecked(hex.to_vec()) }
    }

    fn load_with_mode(&self, ctx: &egui::Context, uri: &str, visible: bool, demand_uri: &str) -> BytesLoadResult {
        if let Some((slot, sources)) = localized_art_sources(uri) {
            // Cache successful bytes and failures under the actual URL, never
            // under the locale alias (fallback must not poison the primary).
            return load_first_art_checked(&sources, |source| self.load_with_mode(ctx, source, visible, demand_uri), |source, bytes| {
                let header = ready_art_header(&lock_unpoisoned(&self.entries), source, bytes);
                if header.is_none() && visible { ctx.request_repaint_after(LOAD_RETRY); }
                header.map(|header| header.accepts(slot))
            });
        }
        let cached = uri.strip_prefix(CACHED_ART_PREFIX);
        let source = cached.unwrap_or(uri);
        let cache_only = cached.is_some();
        if !(source.starts_with("https://") || source.starts_with("http://")) {
            return Err(LoadError::NotSupported);
        }
        let (trusted_cdn, load_epoch, ticket, path, admission, suppress_remote) = {
            let now = std::time::Instant::now();
            let mut map = lock_unpoisoned(&self.entries);
            let mut oversize = lock_unpoisoned(&self.oversize);
            let mut expired_failed = false;
            if let Some(e) = map.get_mut(uri) {
                match e {
                    Entry::Pending(waiters) => {
                        if lock_unpoisoned(&self.live_loads).get(uri).and_then(Weak::upgrade).is_some() {
                            if visible {
                                BytesWake::new(ctx, demand_uri).join(waiters, MAX_BYTES_WAITERS);
                            }
                            return Ok(BytesPoll::Pending { size: None });
                        }
                        // A retired/aborted task cannot leave a permanent Pending.
                        expired_failed = true;
                    }
                    Entry::Ready(bytes, mime, at, _) => {
                        *at = now;
                        return Ok(BytesPoll::Ready { size: None, bytes: bytes.clone(), mime: mime.clone() });
                    }
                    Entry::Failed { err, at, disk_cached } => {
                        let ttl = if *disk_cached { FRESH_FOR } else { FAILED_TTL };
                        let elapsed = now.saturating_duration_since(*at);
                        if elapsed < ttl {
                            if !*disk_cached && visible {
                                ctx.request_repaint_after(ttl.saturating_sub(elapsed).max(Duration::from_millis(100)));
                            }
                            return Err(LoadError::Loading(err.clone()));
                        }
                        expired_failed = true;
                    }
                }
            }
            if expired_failed {
                map.remove(uri);
            }
            // A previous oversized body is not a transient failure. No timer,
            // repaint, new request or admission on repeated visible misses.
            let suppress_remote = match oversize.lookup(uri, now) {
                Some(false) => return Err(LoadError::Loading(OVERSIZE_ERROR.into())),
                Some(true) => true, // still allow the last valid disk copy
                None => false,
            };
            let Ok(admission) = Arc::clone(&self.admitted).try_acquire_owned() else {
                // No Pending entry or task for an unadmitted URI. Visible
                // demand can retry; already Ready/Pending is still a cache hit.
                if visible {
                    ctx.request_repaint_after(LOAD_RETRY);
                }
                return Ok(BytesPoll::Pending { size: None });
            };
            let parsed = match validate_image_url(source) {
                Ok(u) => u,
                Err(err) => {
                    tracing::warn!("image_cache: blocked image URL: {err}");
                    insert_cache_entry(
                        &mut map,
                        &mut oversize,
                        uri.to_string(),
                        Entry::Failed { err: err.clone(), at: now, disk_cached: false },
                        now,
                    );
                    return Err(LoadError::Loading(err));
                }
            };
            let epoch = self.generation.load(Ordering::Acquire);
            let path = self.dir.join(Self::key(source));
            let ticket = FetchTicket::register(&self.live_loads, uri, (!cache_only && !suppress_remote).then(|| path.clone()));
            let waiters = if visible { vec![BytesWake::new(ctx, demand_uri)] } else { Vec::new() };
            map.insert(uri.to_string(), Entry::Pending(waiters));
            (is_trusted_https_steam_cdn_url(&parsed), epoch, ticket, path, admission, suppress_remote)
        };
        let uri = uri.to_string();
        let cache_dir = self.dir.clone();
        let (http, trusted_proxy) = if trusted_cdn {
            (self.trusted_http.client.clone(), self.trusted_http.proxy.clone())
        } else {
            (self.http.clone(), None)
        };
        let (slots, disk_slots, entries, oversize, generation, rt_handle) = (
            self.slots.clone(),
            self.disk_slots.clone(),
            self.entries.clone(),
            self.oversize.clone(),
            self.generation.clone(),
            self.rt.clone(),
        );
        self.rt.spawn(async move {
            let _admission = admission; // survives forget until this task actually stops
            let mut revalidate_waiters: Vec<BytesWake> = Vec::new();
            let finish = |e: Entry, extra: &[BytesWake]| -> Vec<BytesWake> {
                let mut map = lock_unpoisoned(&entries);
                if generation.load(Ordering::Acquire) != load_epoch || !ticket.active() {
                    return Vec::new();
                }
                let mut waiters = match map.get_mut(&uri) {
                    Some(Entry::Pending(waiters)) => std::mem::take(waiters),
                    _ => Vec::new(),
                };
                for wake in extra {
                    wake.clone().join(&mut waiters, usize::MAX);
                }
                insert_cache_entry(&mut map, &mut lock_unpoisoned(&oversize), uri.clone(), e, std::time::Instant::now());
                drop(map);
                for wake in &waiters {
                    wake.repaint();
                }
                waiters
            };
            let too_large = |saved: bool, extra: &[BytesWake]| {
                let mut map = lock_unpoisoned(&entries);
                if generation.load(Ordering::Acquire) != load_epoch || !ticket.active() {
                    return;
                }
                let mut waiters = match map.get_mut(&uri) {
                    Some(Entry::Pending(waiters)) => std::mem::take(waiters),
                    _ => Vec::new(),
                };
                for wake in extra {
                    wake.clone().join(&mut waiters, usize::MAX);
                }
                remember_oversize(&mut map, &mut lock_unpoisoned(&oversize), &uri, saved, std::time::Instant::now());
                drop(map);
                for wake in &waiters {
                    wake.repaint();
                }
            };
            if generation.load(Ordering::Acquire) != load_epoch || !ticket.active() {
                return;
            }
            // 1. Check disk cache off the async worker threads so bursts of cached
            // pictures never stall network / Steam CM tasks.
            let probe_path = path.clone();
            enum DiskHit {
                Fresh(Vec<u8>, Option<String>, ArtworkHeader),
                Stale(Vec<u8>, Meta, ArtworkHeader),
                KnownMissing(String),
                Oversize,
                Miss,
                Retired,
            }
            let Ok(disk_slot) = disk_slots.acquire_owned().await else { return };
            if generation.load(Ordering::Acquire) != load_epoch || !ticket.active() { return; }
            let disk_ticket = Arc::downgrade(&ticket);
            let disk_generation = generation.clone();
            let disk = tokio::task::spawn_blocking(move || {
                let _disk_slot = disk_slot;
                // The blocking pool can queue even after admission. A retired
                // card's probe need not wait for clearing or reopen the disk.
                let active = || disk_generation.load(Ordering::Acquire) == load_epoch
                    && disk_ticket.upgrade().is_some_and(|ticket| ticket.active());
                if !active() { return DiskHit::Retired; }
                // A cold registration never waits on the UI thread. Any
                // same-directory clear delays the actual blocking read here.
                wait_for_disk_read(&probe_path);
                if !active() { return DiskHit::Retired; }
                use std::io::Read as _;
                if let Ok(mut file) = std::fs::File::open(&probe_path) {
                    // Check freshness on the open image, not a second lookup
                    // of a name that a different context may have replaced.
                    let fresh = cache_only || file.metadata()
                        .and_then(|meta| meta.modified())
                        .ok().and_then(|at| SystemTime::now().duration_since(at).ok())
                        .is_some_and(|elapsed| elapsed < FRESH_FOR);
                    if file.metadata().ok().is_some_and(|meta| meta.len() > MAX_READY_BYTES as u64) {
                        return DiskHit::Oversize;
                    }
                    let mut bytes = Vec::new();
                    let mut chunk = [0u8; 64 * 1024];
                    loop {
                        match file.read(&mut chunk) {
                            Ok(0) => break,
                            Ok(count) => match append_image_chunk(&mut bytes, &chunk[..count]) {
                                Ok(()) => {},
                                Err(ImageBodyError::Oversize) => return DiskHit::Oversize,
                                Err(ImageBodyError::Transport(_) | ImageBodyError::Retired) => return DiskHit::Miss,
                            },
                            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => return DiskHit::Miss,
                        }
                    }
                    let meta = read_meta(&probe_path);
                    let header = ArtworkHeader::inspect(&bytes);
                    if fresh {
                        DiskHit::Fresh(bytes, meta.mime, header)
                    } else {
                        DiskHit::Stale(bytes, meta, header)
                    }
                } else {
                    let missing = probe_path.with_extension("missing");
                    if age(&missing).is_some_and(|a| a < FRESH_FOR) {
                        let status = std::fs::read_to_string(&missing).unwrap_or_default();
                        DiskHit::KnownMissing(status)
                    } else {
                        DiskHit::Miss
                    }
                }
            })
            .await
            .unwrap_or(DiskHit::Miss);

            let (has_saved, meta) = match disk {
                DiskHit::Retired => return,
                DiskHit::Fresh(bytes, mime, header) => {
                    finish(Entry::Ready(Bytes::from(bytes), mime, std::time::Instant::now(), header), &[]);
                    return;
                }
                DiskHit::KnownMissing(_) if suppress_remote => {
                    too_large(false, &[]);
                    return;
                }
                DiskHit::KnownMissing(status) => {
                    finish(Entry::Failed { err: format!("HTTP {}", status.trim()), at: std::time::Instant::now(), disk_cached: true }, &[]);
                    return;
                }
                DiskHit::Stale(bytes, meta, header) => {
                    let mime = meta.mime.clone();
                    revalidate_waiters = finish(Entry::Ready(Bytes::from(bytes), mime, std::time::Instant::now(), header), &[]);
                    if suppress_remote { return; }
                    (true, meta)
                }
                DiskHit::Oversize if cache_only || suppress_remote => {
                    too_large(false, &[]);
                    return;
                }
                DiskHit::Miss if suppress_remote => {
                    too_large(false, &[]);
                    return;
                }
                DiskHit::Miss if cache_only => {
                    finish(Entry::Failed { err: "Artwork not in local cache".into(), at: std::time::Instant::now(), disk_cached: false }, &[]);
                    return;
                }
                DiskHit::Miss | DiskHit::Oversize => (false, Meta::default()),
            };
            // 2. Download, or revalidate an old copy.
            if generation.load(Ordering::Acquire) != load_epoch || !ticket.active() {
                return;
            }
            let _slot = slots.acquire().await;
            if generation.load(Ordering::Acquire) != load_epoch || !ticket.active() {
                return;
            }
            let Some(http) = http else {
                let error = if trusted_cdn {
                    "trusted image client unavailable"
                } else {
                    "restricted image client unavailable"
                };
                // Preserve already-served disk artwork but never issue a request
                // through a client whose DNS/redirect restrictions failed to build.
                if !has_saved {
                    finish(Entry::Failed { err: error.into(), at: std::time::Instant::now(), disk_cached: false }, &revalidate_waiters);
                }
                return;
            };
            let mut req = http.get(&uri);
            if has_saved {
                if let Some(etag) = &meta.etag {
                    req = req.header(reqwest::header::IF_NONE_MATCH, etag);
                }
                if let Some(lm) = &meta.last_modified {
                    req = req.header(reqwest::header::IF_MODIFIED_SINCE, lm);
                }
            }
            match req.send().await {
                Ok(resp) if !image_response_peer_allowed(
                    trusted_cdn, resp.url(), resp.remote_addr(), trusted_proxy.as_deref(),
                ) => {
                    // Do not include destination/proxy URLs or credentials in diagnostics.
                    tracing::warn!("image_cache: blocked response from unexpected image peer");
                    if !has_saved {
                        finish(Entry::Failed { err: "blocked non-public image host".into(), at: std::time::Instant::now(), disk_cached: false }, &revalidate_waiters);
                    }
                }
                Ok(resp) if resp.status() == reqwest::StatusCode::NOT_MODIFIED => {
                    // Still current: mark it fresh again.
                    let touch_path = path.clone();
                    let permit = Arc::clone(&ticket);
                    let _ = tokio::task::spawn_blocking(move || permit.commit_disk(&touch_path, || {
                        if let Ok(f) = std::fs::File::options().append(true).open(&touch_path) {
                            let _ = f.set_modified(SystemTime::now());
                        }
                    }))
                    .await;
                }
                Ok(resp) if resp.status().is_success() => {
                    if generation.load(Ordering::Acquire) != load_epoch {
                        return;
                    }
                    let header = |name| resp.headers().get(name).and_then(|v: &reqwest::header::HeaderValue| v.to_str().ok()).map(String::from);
                    let meta = Meta { mime: header(reqwest::header::CONTENT_TYPE), etag: header(reqwest::header::ETAG), last_modified: header(reqwest::header::LAST_MODIFIED) };
                    match read_image_bytes_while(resp, || generation.load(Ordering::Acquire) == load_epoch && ticket.active()).await {
                        Ok(bytes) => {
                            let shared = Bytes::from(bytes);
                            let mime = meta.mime.clone();
                            let write_path = path.clone();
                            let permit = Arc::clone(&ticket);
                            let disk_bytes = shared.clone();
                            let publication = tokio::task::spawn_blocking(move || {
                                if !permit.active() { return None; }
                                let header = ArtworkHeader::inspect(&disk_bytes);
                                // Staging must not happen inside a clear that
                                // the new owner registered during. A retired
                                // disk owner still may serve its own live RAM.
                                if !permit.wait_for_disk_write(&write_path) {
                                    return Some((false, header));
                                }
                                if !permit.active() { return None; }
                                if let Some(parent) = write_path.parent() {
                                    let _ = std::fs::create_dir_all(parent);
                                }
                                // A stale result never writes the replacement's staging name.
                                let seq = NEXT_STAGE.fetch_add(1, Ordering::Relaxed);
                                let tmp = write_path.with_extension(format!("part-{}-{seq}", std::process::id()));
                                let staged = std::fs::write(&tmp, &disk_bytes[..]).is_ok();
                                let committed = staged && permit.commit_disk(&write_path, || {
                                    if std::fs::rename(&tmp, &write_path).is_err() { return false; }
                                    if let Ok(meta) = serde_json::to_string(&meta) {
                                        let _ = std::fs::write(write_path.with_extension("json"), meta);
                                    }
                                    true
                                }) == Some(true);
                                if !committed { let _ = std::fs::remove_file(tmp); }
                                Some((committed, header))
                            }).await.ok().flatten();
                            if let Some((stored, header)) = publication {
                                if stored { maybe_schedule_trim(&rt_handle, &cache_dir); }
                                finish(Entry::Ready(shared, mime, std::time::Instant::now(), header), &revalidate_waiters);
                            } else if !has_saved {
                                finish(Entry::Failed { err: "image preparation retired".into(), at: std::time::Instant::now(), disk_cached: false }, &revalidate_waiters);
                            }
                        }
                        Err(ImageBodyError::Oversize) => too_large(has_saved, &revalidate_waiters),
                        Err(ImageBodyError::Retired) => {},
                        Err(ImageBodyError::Transport(e)) if !has_saved => {
                            finish(Entry::Failed { err: e, at: std::time::Instant::now(), disk_cached: false }, &revalidate_waiters);
                        }
                        Err(_) => {}
                    }
                }
                Ok(resp) if !has_saved => {
                    let status = resp.status();
                    // Remember pictures that don't exist (not server hiccups).
                    let disk_cached = matches!(status.as_u16(), 403 | 404 | 410);
                    if disk_cached {
                        let marker_path = path.clone();
                        let missing = path.with_extension("missing");
                        let text = status.to_string();
                        let permit = Arc::clone(&ticket);
                        let stored = tokio::task::spawn_blocking(move || permit.commit_disk(&marker_path, || {
                            if let Some(parent) = missing.parent() {
                                let _ = std::fs::create_dir_all(parent);
                            }
                            std::fs::write(&missing, text).is_ok()
                        })).await.ok().flatten() == Some(true);
                        if stored { maybe_schedule_trim(&rt_handle, &cache_dir); }
                    }
                    finish(Entry::Failed { err: format!("HTTP {status}"), at: std::time::Instant::now(), disk_cached }, &revalidate_waiters);
                }
                Err(e) if !has_saved => {
                    finish(Entry::Failed { err: e.to_string(), at: std::time::Instant::now(), disk_cached: false }, &revalidate_waiters);
                }
                // Offline or the server hiccuped: keep showing the saved copy.
                _ => {}
            }
        });
        Ok(BytesPoll::Pending { size: None })
    }

    #[cfg(test)]
    pub(crate) fn test_offline(dir: PathBuf, rt: tokio::runtime::Handle) -> Arc<Self> {
        Arc::new(Self {
            dir,
            rt,
            http: None,
            trusted_http: TrustedHttpsClient { client: None, proxy: None },
            slots: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
            disk_slots: Arc::new(tokio::sync::Semaphore::new(DISK_PARALLEL)),
            admitted: Arc::new(tokio::sync::Semaphore::new(MAX_LOAD_JOBS)),
            entries: Default::default(),
            oversize: Default::default(),
            generation: Arc::new(AtomicU64::new(0)),
            live_loads: Default::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn test_source_key(uri: &str) -> String {
        localized_art_sources(uri)
            .and_then(|(_, mut sources)| (!sources.is_empty()).then(|| sources.remove(0)))
            .unwrap_or_else(|| uri.to_owned())
    }

    #[cfg(test)]
    pub(crate) fn test_seed_disk(&self, uri: &str, bytes: &[u8]) -> String {
        let target = Self::test_source_key(uri);
        let source = target.strip_prefix(CACHED_ART_PREFIX).unwrap_or(&target);
        std::fs::write(self.dir.join(Self::key(source)), bytes).unwrap();
        target
    }

    #[cfg(test)]
    pub(crate) fn test_is_pending(&self, uri: &str) -> bool {
        let key = Self::test_source_key(uri);
        matches!(lock_unpoisoned(&self.entries).get(&key), Some(Entry::Pending(_)))
    }

    #[cfg(test)]
    pub(crate) fn test_is_ready(&self, uri: &str) -> bool {
        let key = Self::test_source_key(uri);
        matches!(lock_unpoisoned(&self.entries).get(&key), Some(Entry::Ready(..)))
    }

    #[cfg(test)]
    pub(crate) fn test_is_failed(&self, uri: &str) -> bool {
        let key = Self::test_source_key(uri);
        matches!(lock_unpoisoned(&self.entries).get(&key), Some(Entry::Failed { .. }))
    }

    #[cfg(test)]
    pub(crate) fn test_home_waiter(&self, uri: &str, ctx: &egui::Context, view: egui::ViewportId, visit: &crate::sized_images::HomeStockVisit) -> bool {
        let key = Self::test_source_key(uri);
        matches!(lock_unpoisoned(&self.entries).get(&key), Some(Entry::Pending(waiters))
            if waiters.iter().any(|w| w.live_home(ctx, view, visit)))
    }

    #[cfg(test)]
    pub(crate) fn test_waiter_count(&self, uri: &str) -> usize {
        let key = Self::test_source_key(uri);
        match lock_unpoisoned(&self.entries).get(&key) {
            Some(Entry::Pending(waiters)) => waiters.len(),
            _ => 0,
        }
    }

    #[cfg(test)]
    pub(crate) fn test_admitted_in_flight(&self) -> usize {
        MAX_LOAD_JOBS - self.admitted.available_permits()
    }
}

fn read_meta(path: &PathBuf) -> Meta {
    std::fs::read_to_string(path.with_extension("json")).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

fn age(path: &PathBuf) -> Option<Duration> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok())
}

fn insert_cache_entry(
    map: &mut HashMap<String, Entry>,
    oversize: &mut OversizeCache,
    uri: String,
    entry: Entry,
    now: std::time::Instant,
) {
    // A last-line defense against any future producer bypassing the reader.
    if matches!(&entry, Entry::Ready(bytes, _, _, _) if bytes.len() > MAX_READY_BYTES) {
        remember_oversize(map, oversize, &uri, false, now);
        return;
    }
    if matches!(entry, Entry::Failed { .. }) {
        let failed_count = map.values().filter(|v| matches!(v, Entry::Failed { .. })).count();
        if failed_count >= MAX_FAILED_ENTRIES {
            map.retain(|_, v| {
                !matches!(v, Entry::Failed { at, disk_cached, .. }
                    if now.saturating_duration_since(*at) >= if *disk_cached { FRESH_FOR } else { FAILED_TTL })
            });
            let remaining_failed = map.values().filter(|v| matches!(v, Entry::Failed { .. })).count();
            if remaining_failed >= MAX_FAILED_ENTRIES {
                let mut oldest: Vec<(std::time::Instant, String)> = map
                    .iter()
                    .filter_map(|(k, v)| match v {
                        Entry::Failed { at, .. } => Some((*at, k.clone())),
                        _ => None,
                    })
                    .collect();
                oldest.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let drop_n = remaining_failed.saturating_sub(MAX_FAILED_ENTRIES / 2);
                for (_, k) in oldest.into_iter().take(drop_n) {
                    map.remove(&k);
                }
            }
        }
    }
    map.insert(uri.clone(), entry);
    evict_ready_lru(map, Some(&uri), MAX_READY_BYTES, MAX_READY_ENTRIES);
}

fn evict_ready_lru(
    map: &mut HashMap<String, Entry>,
    keep_uri: Option<&str>,
    max_bytes: usize,
    max_entries: usize,
) {
    map.retain(|_, entry| !matches!(entry, Entry::Ready(bytes, _, _, _) if bytes.len() > max_bytes));
    let mut ready_bytes = 0usize;
    let mut ready_count = 0usize;
    for v in map.values() {
        if let Entry::Ready(b, _, _, _) = v {
            ready_bytes = ready_bytes.saturating_add(b.len());
            ready_count += 1;
        }
    }
    if ready_bytes <= max_bytes && ready_count <= max_entries {
        return;
    }
    let target_bytes = if ready_bytes > max_bytes { max_bytes / 2 } else { max_bytes };
    let target_entries = if ready_count > max_entries { max_entries / 2 } else { max_entries };
    let mut oldest: Vec<(std::time::Instant, usize, String)> = map
        .iter()
        .filter_map(|(k, v)| match v {
            Entry::Ready(b, _, at, _) if keep_uri != Some(k.as_str()) => Some((*at, b.len(), k.clone())),
            _ => None,
        })
        .collect();
    oldest.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    for (_, len, k) in oldest {
        if ready_bytes <= target_bytes && ready_count <= target_entries {
            break;
        }
        if map.remove(&k).is_some() {
            ready_bytes = ready_bytes.saturating_sub(len);
            ready_count = ready_count.saturating_sub(1);
        }
    }
}

fn localized_art_sources(uri: &str) -> Option<(&'static str, Vec<String>)> {
    let cached = uri.strip_prefix(CACHED_ART_PREFIX);
    let (slot, mut sources) = model::art::candidate_urls_with_slot(cached.unwrap_or(uri))?;
    if cached.is_some() {
        for url in &mut sources {
            url.insert_str(0, CACHED_ART_PREFIX);
        }
    }
    Some((slot, sources))
}

/// Header observation belongs to the exact encoded byte generation. Do it
/// once on the blocking worker, not again at 120 Hz for every sized cover.
#[derive(Clone, Copy, Default)]
struct ArtworkHeader {
    recognized: bool,
    dimensions: Option<(u32, u32)>,
}

impl ArtworkHeader {
    fn inspect(bytes: &[u8]) -> Self {
        let Ok(format) = image::guess_format(bytes) else { return Self::default() };
        Self {
            recognized: true,
            dimensions: image::ImageReader::with_format(std::io::Cursor::new(bytes), format)
                .into_dimensions().ok(),
        }
    }

    fn accepts(self, slot: &str) -> bool {
        self.recognized && (!matches!(slot, "library_600x900.jpg" | "header.jpg")
            || self.dimensions.is_some_and(|(w, h)| w != 0 && h != 0 && w <= 8192 && h <= 8192
                && match slot {
                    "header.jpg" => w > h && h <= 4096,
                    _ => w < h,
                }))
    }
}

#[cfg(test)]
fn accepts_artwork(slot: &str, bytes: &[u8]) -> bool {
    ArtworkHeader::inspect(bytes).accepts(slot)
}

fn ready_art_header(map: &HashMap<String, Entry>, uri: &str, bytes: &Bytes) -> Option<ArtworkHeader> {
    let Entry::Ready(current, _, _, header) = map.get(uri)? else { return None };
    // Both Arcs are live: no copying, hashing, or scanning megabytes on UI.
    std::ptr::eq(current.as_ref(), bytes.as_ref()).then_some(*header)
}

#[cfg(test)]
fn load_first_art(slot: &str, sources: &[String], load: impl FnMut(&str) -> BytesLoadResult) -> BytesLoadResult {
    load_first_art_checked(sources, load, |_, bytes| Some(accepts_artwork(slot, bytes)))
}

fn load_first_art_checked(
    sources: &[String],
    mut load: impl FnMut(&str) -> BytesLoadResult,
    mut validate: impl FnMut(&str, &Bytes) -> Option<bool>,
) -> BytesLoadResult {
    let mut last_missing = LoadError::NotSupported;
    let mut retryable = None;
    for url in sources {
        match load(url) {
            Ok(result @ BytesPoll::Ready { .. }) => {
                let BytesPoll::Ready { ref bytes, .. } = result else { unreachable!() };
                match validate(url, bytes) {
                    Some(true) => return Ok(result),
                    Some(false) => {
                        // An error document or wrong-shaped body is a miss.
                        retryable.get_or_insert_with(|| LoadError::Loading("invalid artwork bytes".into()));
                    }
                    // A concurrent replacement/eviction cannot lend its header
                    // to old bytes or send an old image into the decoder.
                    None => return Ok(BytesPoll::Pending { size: None }),
                }
            }
            // Wait for a preferred in-flight candidate before trying lower priority.
            Ok(result) => return Ok(result),
            Err(LoadError::Loading(ref detail)) if detail.strip_prefix("HTTP ")
                .and_then(|status| status.split_whitespace().next())
                .is_some_and(|code| matches!(code, "403" | "404" | "410")) =>
            {
                last_missing = LoadError::Loading(detail.clone());
            }
            Err(err) => { retryable.get_or_insert(err); }
        }
    }
    // A permanent miss on the final candidate must not mask a retryable
    // failure on the preferred asset.
    Err(retryable.unwrap_or(last_missing))
}

impl BytesLoader for ImageCache {
    fn id(&self) -> &str {
        egui::generate_loader_id!(ImageCache)
    }

    fn load(&self, ctx: &egui::Context, uri: &str) -> BytesLoadResult {
        let visible = !crate::sized_images::is_warm_bytes_demand(ctx, uri);
        self.load_with_mode(ctx, uri, visible, uri)
    }

    fn forget(&self, uri: &str) {
        let mut entries = lock_unpoisoned(&self.entries);
        let mut oversize = lock_unpoisoned(&self.oversize);
        let mut live = lock_unpoisoned(&self.live_loads);
        let retire = |source: &str, entries: &mut HashMap<String, Entry>, oversize: &mut OversizeCache, live: &mut HashMap<String, Weak<()>>, retain_miss: bool| {
            live.remove(source);
            // The successful still decode calls BytesLoader::forget to release
            // bytes, including an alias's fallback sources. Keep its oversize
            // memo; otherwise releasing old valid pixels would immediately
            // re-arm a rejected remote payload. Explicit forget of a failed
            // exact URI, or forget_all, may recheck.
            if !retain_miss && !matches!(entries.get(source), Some(Entry::Ready(..))) {
                oversize.forget(source);
            }
            if !retain_miss || !matches!(entries.get(source), Some(Entry::Failed { .. })) {
                entries.remove(source);
            }
        };
        if let Some((_, sources)) = localized_art_sources(uri) {
            for source in sources {
                retire(&source, &mut entries, &mut oversize, &mut live, true);
            }
        } else {
            retire(uri, &mut entries, &mut oversize, &mut live, false);
        }
    }

    fn forget_all(&self) {
        let mut map = lock_unpoisoned(&self.entries);
        let mut oversize = lock_unpoisoned(&self.oversize);
        let mut live = lock_unpoisoned(&self.live_loads);
        self.generation.fetch_add(1, Ordering::AcqRel);
        live.clear();
        map.clear();
        oversize.entries.clear();
    }

    fn byte_size(&self) -> usize {
        lock_unpoisoned(&self.entries)
            .values()
            .map(|e| if let Entry::Ready(b, _, _, _) = e { b.len() } else { 0 })
            .sum()
    }
}

#[derive(Clone, Debug)]
struct TextureUse {
    last_used: std::time::Instant,
    last_pass: u64,
    last_seq: u64,
    linear_id: Option<egui::TextureId>,
    handles: HashSet<egui::TextureId>,
}

#[derive(Default)]
struct TextureLru {
    used: crate::sized_images::CoverEntries<TextureUse>,
    current_pass: u64,
    touch_seq: u64,
}

impl TextureLru {
    fn touch(&mut self, uri: &str, now: std::time::Instant) {
        let pass = self.current_pass;
        self.touch_seq = self.touch_seq.saturating_add(1);
        let seq = self.touch_seq;
        match self.used.get_mut(uri) {
            Some(entry) => {
                entry.last_used = now;
                entry.last_pass = pass;
                entry.last_seq = seq;
            }
            None => {
                self.used.insert(uri.to_owned(), TextureUse { last_used: now, last_pass: pass, last_seq: seq, linear_id: None, handles: HashSet::new() });
            }
        }
    }

    fn touch_ready(
        &mut self,
        uri: &str,
        now: std::time::Instant,
        options: egui::TextureOptions,
        id: egui::TextureId,
    ) {
        self.touch(uri, now);
        let entry = self.used.get_mut(uri).expect("touched entry");
        entry.handles.insert(id);
        if options == egui::TextureOptions::LINEAR {
            entry.linear_id = Some(id);
        }
    }

    // A use by a mesh is the same lifetime/budget event as a cache hit.
    // In particular, a miss may neither resurrect a URI nor pin its replacement.
    fn lend_linear(&mut self, uri: &str, id: egui::TextureId, now: std::time::Instant) -> bool {
        if self.used.get(uri).and_then(|entry| entry.linear_id) != Some(id) {
            return false;
        }
        self.touch(uri, now);
        true
    }

    fn remove_if_unused(&mut self, uri: &str, active_pass: u64) -> Option<usize> {
        if !self.used.get(uri).is_some_and(|u| u.last_pass < active_pass) { return None; }
        self.used.remove(uri).map(|u| u.handles.len().max(1))
    }

    // DefaultTextureLoader holds multiple option/SVG bucket handles per URI.
    // Count actual live handles, not just its primary string groups.
    fn handle_count(&self) -> usize {
        self.used.values().map(|u| u.handles.len().max(1)).sum()
    }

    fn prune_released(&mut self, manager: &egui::epaint::textures::TextureManager) {
        self.used.retain(|_, entry| {
            let had_handles = !entry.handles.is_empty();
            entry.handles.retain(|id| manager.meta(*id).is_some());
            if entry.linear_id.is_some_and(|id| !entry.handles.contains(&id)) {
                entry.linear_id = None;
            }
            !had_handles || !entry.handles.is_empty()
        });
    }

    /// One snapshot of all tracked, live option/size variants. Only use its
    /// per-URI costs if they reconcile with the underlying loader's total.
    fn reconciled_costs(
        &self,
        manager: &egui::epaint::textures::TextureManager,
        total: usize,
    ) -> Option<HashMap<&str, usize>> {
        let mut seen = HashSet::new();
        let mut costs = HashMap::with_capacity(self.used.len());
        let mut sum = 0usize;
        for (uri, entry) in self.used.iter() {
            let mut group = 0usize;
            for &id in &entry.handles {
                if !seen.insert(id) {
                    return None;
                }
                group = group.checked_add(manager.meta(id)?.bytes_used())?;
            }
            sum = sum.checked_add(group)?;
            costs.insert(uri.as_str(), group);
        }
        (sum == total).then_some(costs)
    }

    fn remove(&mut self, uri: &str) -> bool {
        self.used.remove(uri).is_some()
    }

    fn clear(&mut self) {
        self.used.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.used.len()
    }

    /// Collect textures idle longer than `unused_for` (and not used in the active pass)
    /// in deterministic LRU order and advance the pass counter.
    fn finish_pass_and_take_expired(
        &mut self,
        now: std::time::Instant,
        pass_index: u64,
        unused_for: Duration,
    ) -> (u64, Vec<String>) {
        let active_pass = self.current_pass;
        self.current_pass = pass_index.saturating_add(1);
        let mut stale: Vec<(std::time::Instant, u64, u64, String)> = self
            .used
            .iter()
            .filter(|(_, u)| u.last_pass < active_pass && now.saturating_duration_since(u.last_used) > unused_for)
            .map(|(uri, u)| (u.last_used, u.last_pass, u.last_seq, uri.clone()))
            .collect();
        stale.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
        });
        let stale_uris: Vec<String> = stale.into_iter().map(|(_, _, _, uri)| uri).collect();
        for uri in &stale_uris {
            self.used.remove(uri);
        }
        (active_pass, stale_uris)
    }

    /// Return evictable textures (not drawn in `active_pass`) ordered least-recently-used first,
    /// breaking identical-timestamp ties deterministically by touch sequence and URI.
    fn lru_candidates(&self, active_pass: u64) -> Vec<String> {
        let mut candidates: Vec<(std::time::Instant, u64, u64, String)> = self
            .used
            .iter()
            .filter(|(_, u)| u.last_pass < active_pass)
            .map(|(uri, u)| (u.last_used, u.last_pass, u.last_seq, uri.clone()))
            .collect();
        candidates.sort_unstable_by(|a, b| {
            a.0.cmp(&b.0)
                .then_with(|| a.1.cmp(&b.1))
                .then_with(|| a.2.cmp(&b.2))
                .then_with(|| a.3.cmp(&b.3))
        });
        candidates.into_iter().map(|(_, _, _, uri)| uri).collect()
    }
}

type TextureManager = egui::epaint::textures::TextureManager;

struct ScrollTexture {
    handle: egui::TextureHandle,
    source_size: egui::Vec2,
}

struct RetiredScrollTexture {
    bytes: usize,
    released_on: Option<u64>,
}

#[derive(Default)]
struct RetiredUsage {
    bytes: usize,
    entries: usize,
}

impl RetiredUsage {
    fn add(&mut self, bytes: usize) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries = self.entries.saturating_add(1);
    }
}

enum ScrollLoad {
    Image(egui::load::TexturePoll),
    DeferredUpload(egui::Vec2),
}

impl ScrollLoad {
    fn into_poll(self) -> egui::load::TexturePoll {
        match self {
            Self::Image(poll) => poll,
            Self::DeferredUpload(size) => egui::load::TexturePoll::Pending { size: Some(size) },
        }
    }
}

#[derive(Default)]
struct ScrollTextures {
    live: HashMap<String, ScrollTexture>,
    retired: HashMap<egui::TextureId, RetiredScrollTexture>,
}

impl ScrollTextures {
    fn bytes(&self) -> usize {
        self.live.values().map(|e| e.handle.byte_size()).sum()
    }

    fn retire(&mut self, uri: &str) -> Option<egui::TextureId> {
        let entry = self.live.remove(uri)?;
        let id = entry.handle.id();
        self.retire_handle(entry.handle);
        Some(id)
    }

    fn retire_all(&mut self) {
        for (_, entry) in std::mem::take(&mut self.live) {
            self.retire_handle(entry.handle);
        }
    }

    fn retire_handle(&mut self, handle: egui::TextureHandle) {
        self.retired.insert(handle.id(), RetiredScrollTexture {
            bytes: handle.byte_size(),
            released_on: None,
        });
        // Other references may still hold the ID. Even after metadata is
        // removed the renderer consumes the queued free at a frame boundary.
        drop(handle);
    }

    fn retired_usage(
        &mut self, manager: &TextureManager, pass: u64, include_queued_frees: bool,
    ) -> RetiredUsage {
        let mut usage = RetiredUsage::default();
        self.retired.retain(|id, entry| {
            if let Some(meta) = manager.meta(*id) {
                entry.bytes = meta.bytes_used();
                entry.released_on = None;
                usage.add(entry.bytes);
                true
            } else {
                let pending_frame_free = *entry.released_on.get_or_insert(pass) == pass;
                if pending_frame_free && include_queued_frees {
                    usage.add(entry.bytes);
                }
                pending_frame_free
            }
        });
        usage
    }
}

/// The standard texture cache, plus bounded LRU unloading: textures unused for
/// [`UNUSED_FOR`] or exceeding [`MAX_TEXTURE_BYTES`] / [`MAX_TEXTURE_ENTRIES`]
/// are dropped cleanly without touching textures drawn in the current pass.
#[derive(Default)]
struct UnloadUnused {
    inner: egui::load::DefaultTextureLoader,
    // Only linear sized portrait covers need pre-upload admission. Other
    // textures keep egui's native handling (including SVG buckets).
    scroll: Mutex<ScrollTextures>,
    scroll_pressure: AtomicUsize,
    /// When and on which pass each loaded texture was last asked for.
    lru: Mutex<TextureLru>,
    last_sweep: Mutex<Option<std::time::Instant>>,
    manager: Option<Weak<egui::epaint::mutex::RwLock<egui::epaint::textures::TextureManager>>>,
}

fn bounded_texture_loader_key() -> egui::Id {
    egui::Id::unique("aurora-bounded-texture-loader")
}

pub(crate) fn install_bounded_texture_loader(ctx: &egui::Context) {
    let cache = Arc::new(UnloadUnused {
        manager: Some(Arc::downgrade(&ctx.tex_manager())), ..Default::default()
    });
    ctx.data_mut(|d| d.insert_temp(bounded_texture_loader_key(), cache.clone()));
    ctx.add_texture_loader(cache);
}

/// Borrow a still image for the current painting pass without a load, retry,
/// extra handle, texture copy, or separate budget. The LRU must own this exact
/// LINEAR URI/ID and will not evict a successful borrower in this pass.
pub(crate) fn retain_linear_still_for_pass(
    ctx: &egui::Context,
    uri: &str,
    id: egui::TextureId,
) -> bool {
    if let Some(cache) = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())) {
        // Require a live, context-local handle. A sized cover may have been
        // borrowed from a neighboring size; the owning URI still pays its cost.
        let manager = ctx.tex_manager();
        let manager = manager.read();
        let Some(meta) = manager.meta(id) else { return false };
        let owner = meta.name.as_str();
        let request = crate::sized_images::scroll_cover(uri);
        if owner != uri && request.and_then(|cover| cover.nearby(owner)).is_none() {
            return false;
        }
        if request.is_some_and(|cover| !crate::local_art::is_registered_uri(cover.source)) {
            return false;
        }
        return lock_unpoisoned(&cache.lru).lend_linear(owner, id, std::time::Instant::now());
    }
    // The offline preview doesn't install the bounded network image cache.
    // Its regular egui loader still owns a real texture identified by its URI.
    let manager = ctx.tex_manager();
    let manager = manager.read();
    match manager.meta(id) {
        Some(meta) => meta.name == uri,
        // Older synthetic paint fixtures return fake IDs and never allocate.
        // The bounded production-cache branch above never accepts those IDs.
        None => cfg!(test),
    }
}

impl egui::load::TextureLoader for UnloadUnused {
    fn id(&self) -> &str {
        egui::generate_loader_id!(UnloadUnused)
    }

    fn load(&self, ctx: &egui::Context, uri: &str, texture_options: egui::TextureOptions, size_hint: egui::SizeHint) -> egui::load::TextureLoadResult {
        let cover = (texture_options == egui::TextureOptions::LINEAR)
            .then(|| crate::sized_images::scroll_cover(uri)).flatten();
        if let Some(cover) = cover {
            if !crate::local_art::is_registered_uri(cover.source) {
                return Err(LoadError::Loading("local artwork registration retired".into()));
            }
            // Exact live sizes remain first priority. Reuse a modestly larger
            // uploaded texture without an additional decode or GPU allocation.
            if let Some(texture) = self.borrow_scroll_cover(ctx, uri, cover, true) {
                return Ok(egui::load::TexturePoll::Ready { texture });
            }
            // The request can reverse before the old bucket gets painted. If
            // it finished decoding, upload under its existing owner URI so
            // both buckets still share one real GPU texture.
            if let Some(owner) = crate::sized_images::existing_scroll_raster(cover, uri) {
                use egui::load::TexturePoll;
                match self.load_scroll(ctx, &owner, size_hint) {
                    Ok(ScrollLoad::Image(TexturePoll::Ready { texture })) => {
                        lock_unpoisoned(&self.lru).touch_ready(
                            &owner, std::time::Instant::now(), texture_options, texture.id,
                        );
                        return Ok(TexturePoll::Ready { texture });
                    }
                    Ok(wait @ ScrollLoad::DeferredUpload(_)) => {
                        // Upload pressure cannot be solved by decoding the same
                        // source again at the request URI. Keep the owner demand
                        // and only bridge to a currently live same-source cover.
                        return Ok(self.borrow_scroll_cover(ctx, uri, cover, false)
                            .map_or_else(|| wait.into_poll(), |texture| TexturePoll::Ready { texture }));
                    }
                    // The candidate could have changed since the raster lookup.
                    // Its image-stage result does not replace the exact request.
                    _ => {}
                }
            }
        }
        let result = if cover.is_some() {
            self.load_scroll(ctx, uri, size_hint).map(ScrollLoad::into_poll)
        } else {
            self.inner.load(ctx, uri, texture_options, size_hint)
        };
        if let Ok(egui::load::TexturePoll::Ready { texture }) = &result {
            lock_unpoisoned(&self.lru).touch_ready(uri, std::time::Instant::now(), texture_options, texture.id);
        } else if let Some(cover) = cover && matches!(result, Ok(egui::load::TexturePoll::Pending { .. })) {
            // Repaint remains armed by the exact request. The old texture only
            // bridges Pending; never mask terminal or animation-fallback errors.
            if let Some(texture) = self.borrow_scroll_cover(ctx, uri, cover, false) {
                return Ok(egui::load::TexturePoll::Ready { texture });
            }
        }
        result
    }

    fn forget(&self, uri: &str) {
        lock_unpoisoned(&self.lru).remove(uri);
        let _ = self.forget_owned(uri);
    }

    fn forget_all(&self) {
        lock_unpoisoned(&self.lru).clear();
        *lock_unpoisoned(&self.last_sweep) = None;
        self.scroll_pressure.store(0, Ordering::Relaxed);
        lock_unpoisoned(&self.scroll).retire_all();
        self.inner.forget_all();
    }

    fn end_pass(&self, pass_index: u64) {
        self.inner.end_pass(pass_index);
        self.sweep(pass_index, std::time::Instant::now());
    }

    fn byte_size(&self) -> usize {
        self.inner.byte_size().saturating_add(lock_unpoisoned(&self.scroll).bytes())
    }
}

impl UnloadUnused {
    fn forget_owned(&self, uri: &str) -> Option<egui::TextureId> {
        let retired = lock_unpoisoned(&self.scroll).retire(uri);
        self.inner.forget(uri);
        retired
    }

    fn load_scroll(
        &self, ctx: &egui::Context, uri: &str, hint: egui::SizeHint,
    ) -> Result<ScrollLoad, LoadError> {
        use egui::load::{ImagePoll, SizedTexture, TexturePoll};

        let cached = |scroll: &ScrollTextures| scroll.live.get(uri).map(|entry| {
            TexturePoll::Ready { texture: SizedTexture::new(entry.handle.id(), entry.source_size) }
        });
        if let Some(texture) = cached(&lock_unpoisoned(&self.scroll)) {
            return Ok(ScrollLoad::Image(texture));
        }
        let image = match ctx.try_load_image(uri, hint)? {
            ImagePoll::Pending { size } => return Ok(ScrollLoad::Image(TexturePoll::Pending { size })),
            ImagePoll::Ready { image } => image,
        };
        let source_size = image.source_size;
        let bytes = image.pixels.len().saturating_mul(4);
        let inner_bytes = self.inner.byte_size();
        let (pass, entries) = {
            let lru = lock_unpoisoned(&self.lru);
            (lru.current_pass, lru.handle_count())
        };
        let mut scroll = lock_unpoisoned(&self.scroll);
        if let Some(texture) = cached(&scroll) {
            return Ok(ScrollLoad::Image(texture));
        }
        let retired = scroll.retired_usage(&ctx.tex_manager().read(), pass, true);
        let occupied = inner_bytes.saturating_add(scroll.bytes()).saturating_add(retired.bytes);
        if occupied.saturating_add(bytes) > MAX_TEXTURE_BYTES
            || entries.saturating_add(retired.entries) >= MAX_TEXTURE_ENTRIES
        {
            drop(scroll);
            self.scroll_pressure.fetch_max(bytes.max(1), Ordering::Relaxed);
            // Leave the decoded raster in SizedLoader. A deferred upload is
            // Pending, so the visible old bucket can still serve this image.
            ctx.request_repaint_after(LOAD_RETRY);
            return Ok(ScrollLoad::DeferredUpload(source_size));
        }
        let handle = ctx.load_texture(uri, image, egui::TextureOptions::LINEAR);
        let texture = SizedTexture::new(handle.id(), source_size);
        scroll.live.insert(uri.to_owned(), ScrollTexture { handle, source_size });
        drop(scroll);

        if ctx.options(|options| options.reduce_texture_memory) {
            let loaders = ctx.loaders();
            loaders.include.forget(uri);
            for loader in loaders.bytes.lock().iter().rev() {
                loader.forget(uri);
            }
            for loader in loaders.image.lock().iter().rev() {
                loader.forget(uri);
            }
        }
        Ok(ScrollLoad::Image(TexturePoll::Ready { texture }))
    }

    fn borrow_scroll_cover(
        &self, ctx: &egui::Context, uri: &str, cover: crate::sized_images::ScrollCover<'_>,
        sufficient: bool,
    ) -> Option<egui::load::SizedTexture> {
        if !crate::local_art::is_registered_uri(cover.source) {
            return None;
        }
        let manager = ctx.tex_manager();
        let manager = manager.read();
        let mut lru = lock_unpoisoned(&self.lru);
        if let Some(id) = lru.used.get(uri).and_then(|entry| entry.linear_id)
            && let Some(meta) = manager.meta(id).filter(|meta| meta.name == uri)
        {
            let size = egui::vec2(meta.size[0] as f32, meta.size[1] as f32);
            return lru.lend_linear(uri, id, std::time::Instant::now())
                .then_some(egui::load::SizedTexture::new(id, size));
        }
        // An old exact ID can disappear between prune passes. A different
        // still-live owner remains eligible under the normal source checks.
        let (owner, id, size) = lru.used.candidates(cover.source).filter_map(|(owner, entry)| {
            let bucket = cover.nearby(owner)?;
            let id = entry.linear_id?;
            let meta = manager.meta(id)?;
            if meta.name != *owner || (sufficient && !cover.fits(bucket, meta.size))
            {
                return None;
            }
            let area = meta.size[0].saturating_mul(meta.size[1]);
            let rank = if sufficient { area } else { usize::MAX - area };
            Some(((rank, owner), id, egui::vec2(meta.size[0] as f32, meta.size[1] as f32)))
        }).min_by(|a, b| a.0.cmp(&b.0))
            .map(|((_, owner), id, size)| (owner.clone(), id, size))?;
        // Refresh the real owner without making an alias entry or adding a
        // handle. Budget, current-pass protection and forget stay on owner.
        lru.lend_linear(&owner, id, std::time::Instant::now())
            .then_some(egui::load::SizedTexture::new(id, size))
    }

    fn sweep_retired_usage(
        &self, manager: Option<&egui::epaint::mutex::RwLock<TextureManager>>, pass: u64,
    ) -> RetiredUsage {
        manager.map_or_else(RetiredUsage::default, |manager| {
            let mut scroll = lock_unpoisoned(&self.scroll);
            // Sweep targets the footprint after this pass reaches the renderer.
            // Actual admission still pays for queued frees until the next pass.
            scroll.retired_usage(&manager.read(), pass, false)
        })
    }

    fn sweep(&self, pass_index: u64, now: std::time::Instant) {
        // Check the post-pass footprint outside the LRU lock; retirement with
        // an external handle still occupies both budgets.
        let requested = self.scroll_pressure.swap(0, Ordering::Relaxed);
        let manager = self.manager.as_ref().and_then(Weak::upgrade);
        let mut retired = self.sweep_retired_usage(manager.as_deref(), pass_index);
        let mut live_bytes = self.byte_size();
        let over_bytes = live_bytes.saturating_add(retired.bytes) > MAX_TEXTURE_BYTES
            || requested != 0;
        let target_bytes = TARGET_TEXTURE_BYTES.min(MAX_TEXTURE_BYTES.saturating_sub(requested));
        let (active_pass, stale) = {
            // The inner loader may have released stale size buckets in
            // end_pass. Prune with the real texture manager before counting.
            let manager = manager.as_ref().map(|m| m.read());
            let mut lru = lock_unpoisoned(&self.lru);
            if let Some(manager) = manager.as_ref() { lru.prune_released(manager); }
            let mut last = lock_unpoisoned(&self.last_sweep);
            let over_entries = lru.handle_count().saturating_add(retired.entries) > MAX_TEXTURE_ENTRIES;
            let due = last.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1));
            if !due && !over_entries && !over_bytes {
                lru.current_pass = pass_index.saturating_add(1);
                return;
            }
            *last = Some(now);
            lru.finish_pass_and_take_expired(now, pass_index, UNUSED_FOR)
        };
        if !stale.is_empty() {
            for uri in stale {
                let _ = self.forget_owned(&uri);
            }
            // Stamp frees from the stale path too, even without budget pressure.
            retired = self.sweep_retired_usage(manager.as_deref(), pass_index);
            live_bytes = self.byte_size();
        }
        let (candidates, mut lru_len, mut accounted) = {
            let manager = manager.as_ref().map(|m| m.read());
            let lru = lock_unpoisoned(&self.lru);
            let count = lru.handle_count();
            if count.saturating_add(retired.entries) <= MAX_TEXTURE_ENTRIES
                && live_bytes.saturating_add(retired.bytes) <= MAX_TEXTURE_BYTES
                && requested == 0
            {
                return;
            }
            // Reconcile only the owned live textures, never the retired budget.
            let costs = manager.as_ref().and_then(|m| lru.reconciled_costs(m, live_bytes));
            let candidates: Vec<_> = lru.lru_candidates(active_pass).into_iter()
                .map(|uri| {
                    let freed = costs.as_ref().and_then(|costs| costs.get(uri.as_str()).copied());
                    (uri, freed)
                })
                .collect();
            (candidates, count, costs.is_some())
        };
        // Avoid rescanning the loaders for every URI. Check the actual measured
        // footprint before stopping, including still-held retired scroll IDs.
        for (uri, freed) in candidates {
            if lru_len.saturating_add(retired.entries) <= TARGET_TEXTURE_ENTRIES
                && (!accounted || live_bytes.saturating_add(retired.bytes) <= target_bytes)
            {
                live_bytes = self.byte_size();
                retired = self.sweep_retired_usage(manager.as_deref(), pass_index);
                if lru_len.saturating_add(retired.entries) <= TARGET_TEXTURE_ENTRIES
                    && live_bytes.saturating_add(retired.bytes) <= target_bytes
                {
                    break;
                }
                accounted = false;
            }
            let removed = lock_unpoisoned(&self.lru).remove_if_unused(&uri, active_pass);
            if let Some(count) = removed {
                lru_len = lru_len.saturating_sub(count);
                if let Some(id) = self.forget_owned(&uri)
                    && let Some(manager) = manager.as_ref()
                    && let Some(meta) = manager.read().meta(id)
                {
                    // This owner went away, but someone else still holds the
                    // texture. Its cost moved from live to retired, not to zero.
                    retired.add(meta.bytes_used());
                }
                if let Some(freed) = freed.filter(|_| accounted) {
                    live_bytes = live_bytes.saturating_sub(freed);
                }
            }
        }
        // The frees just queued here belong to this output, not the next one.
        self.sweep_retired_usage(manager.as_deref(), pass_index);
    }
}

/// Delete expired `.missing` markers and the oldest pictures until the folder
/// is under 80% of the limit.
fn trim(dir: &PathBuf) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
    for e in read.flatten() {
        let path = e.path();
        match path.extension().and_then(|s| s.to_str()) {
            Some("missing") => {
                if age(&path).is_some_and(|a| a >= FRESH_FOR) {
                    let _ = std::fs::remove_file(&path);
                }
            }
            None => {
                if let Ok(m) = e.metadata()
                    && let Ok(mod_t) = m.modified()
                {
                    files.push((mod_t, m.len(), path));
                }
            }
            _ => {}
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= MAX_BYTES {
        return;
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    for (_, len, path) in files {
        if total <= MAX_BYTES / 10 * 8 {
            break;
        }
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_file(path.with_extension("json"));
        total = total.saturating_sub(len);
    }
}

fn is_public_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_documentation()
        || ip.is_unspecified()
        || a == 0
        || (a == 100 && (b & 0b1100_0000) == 64)
        || (a == 198 && (b & 0b1111_1110) == 18)
        || a >= 240)
}

fn is_public_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_public_ipv4(v4),
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_public_ipv4(v4);
            }
            let segs = v6.segments();
            !((segs[0] & 0xfe00) == 0xfc00
                || (segs[0] & 0xffc0) == 0xfe80
                || (segs[0] == 0x2001 && segs[1] == 0x0db8))
        }
    }
}

fn is_allowed_trusted_cdn_ipv4(ip: std::net::Ipv4Addr) -> bool {
    let [a, _, _, _] = ip.octets();
    !(ip.is_loopback()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_multicast()
        || ip.is_unspecified()
        || a == 0
        || a >= 240)
}

fn is_allowed_trusted_cdn_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => is_allowed_trusted_cdn_ipv4(v4),
        std::net::IpAddr::V6(v6) => {
            if v6.is_loopback() || v6.is_unspecified() || v6.is_multicast() {
                return false;
            }
            if let Some(v4) = v6.to_ipv4_mapped().or_else(|| v6.to_ipv4()) {
                return is_allowed_trusted_cdn_ipv4(v4);
            }
            let segs = v6.segments();
            (segs[0] & 0xffc0) != 0xfe80
        }
    }
}

fn validate_parsed_image_url(url: &reqwest::Url) -> Result<(), String> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err("unsupported image scheme".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("image URLs cannot carry credentials".into());
    }
    let Some(host) = url.host_str() else {
        return Err("image URL missing host".into());
    };
    let clean = host.trim_end_matches('.');
    let unbracketed = clean.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(clean);
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        if !is_public_ip(ip) {
            return Err("blocked non-public IP address".into());
        }
        return Ok(());
    }
    let lower = unbracketed.to_ascii_lowercase();
    if lower.is_empty()
        || lower == "localhost"
        || lower.ends_with(".localhost")
        || lower.ends_with(".local")
        || lower.ends_with(".internal")
    {
        return Err("blocked local image hostname".into());
    }
    Ok(())
}

fn resolve_public_addrs(host: &str) -> Result<Vec<std::net::SocketAddr>, String> {
    use std::net::ToSocketAddrs;
    let mut out = Vec::new();
    for addr in (host, 0).to_socket_addrs().map_err(|e| e.to_string())? {
        if !is_public_ip(addr.ip()) {
            tracing::warn!("image_cache: blocked non-public DNS resolution for {host} -> {}", addr.ip());
            return Err("blocked non-public DNS resolution".into());
        }
        out.push(addr);
    }
    if out.is_empty() {
        return Err("DNS returned no addresses".into());
    }
    Ok(out)
}

/// Resolver for trusted HTTPS Steam CDN hosts: allows non-public IPs such as
/// TUN `fake-ip` pools (`198.18.0.0/15`, `fc00::/18`) because TLS certificate
/// validation binds the connection to the Steam CDN hostname. Non-trusted
/// hosts still go through `resolve_public_addrs` as defense in depth.
fn resolve_trusted_cdn_addrs(host: &str) -> Result<Vec<std::net::SocketAddr>, String> {
    if !is_trusted_steam_cdn_host(host) {
        return resolve_public_addrs(host);
    }
    use std::net::ToSocketAddrs;
    let mut out = Vec::new();
    for addr in (host, 0).to_socket_addrs().map_err(|e| e.to_string())? {
        if !is_allowed_trusted_cdn_ip(addr.ip()) {
            tracing::warn!("image_cache: blocked disallowed DNS resolution for trusted CDN {host} -> {}", addr.ip());
            return Err("blocked disallowed DNS resolution".into());
        }
        out.push(addr);
    }
    if out.is_empty() {
        return Err("DNS returned no addresses".into());
    }
    Ok(out)
}

struct PublicDnsResolver;

impl reqwest::dns::Resolve for PublicDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = tokio::task::spawn_blocking(move || resolve_public_addrs(&host))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .map_err(|e| Box::new(std::io::Error::new(std::io::ErrorKind::PermissionDenied, e)) as Box<dyn std::error::Error + Send + Sync>)?;
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

struct TrustedSteamCdnDnsResolver;

impl reqwest::dns::Resolve for TrustedSteamCdnDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = tokio::task::spawn_blocking(move || resolve_trusted_cdn_addrs(&host))
                .await
                .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?
                .map_err(|e| Box::new(std::io::Error::new(std::io::ErrorKind::PermissionDenied, e)) as Box<dyn std::error::Error + Send + Sync>)?;
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

fn is_trusted_steam_cdn_host(host: &str) -> bool {
    let h = host.trim_end_matches('.').to_ascii_lowercase();
    if h.is_empty() || h.starts_with('.') || h.contains("..") {
        return false;
    }
    matches!(
        h.as_str(),
        "steamusercontent-a.akamaihd.net"
            | "steamuserimages-a.akamaihd.net"
            | "steamcdn-a.akamaihd.net"
            | "steamvideo-a.akamaihd.net"
            | "media.steampowered.com"
            | "cdn.steampowered.com"
            | "video.steampowered.com"
            | "steamcommunity.com"
    ) || h.ends_with(".steamusercontent.com")
        || h.ends_with(".steamstatic.com")
}

fn is_trusted_https_steam_cdn_url(url: &reqwest::Url) -> bool {
    url.scheme() == "https"
        && url.port_or_known_default() == Some(443)
        && url.host_str().is_some_and(is_trusted_steam_cdn_host)
}

/// The exact literal loopback HTTP(S) proxy selected when the trusted client
/// is built. No environment reread at response time; do not infer a proxy
/// from an arbitrary non-public remote address. The URL is never logged.
#[derive(Clone)]
struct TrustedProxyPolicy {
    url: reqwest::Url,
    peer: std::net::SocketAddr,
    no_proxy: Vec<String>,
}

impl TrustedProxyPolicy {
    fn from_env() -> Option<Self> {
        if std::env::var_os("REQUEST_METHOD").is_some() {
            return None; // match Reqwest's CGI environment proxy safety gate
        }
        let first = |names: &[&str]| names.iter().find_map(|n| std::env::var(n).ok());
        let https = first(&["HTTPS_PROXY", "https_proxy"]);
        let all = first(&["ALL_PROXY", "all_proxy"]);
        let no = first(&["NO_PROXY", "no_proxy"]);
        Self::from_values(https.as_deref(), all.as_deref(), no.as_deref())
    }

    fn from_values(https: Option<&str>, all: Option<&str>, no: Option<&str>) -> Option<Self> {
        // Reqwest 0.13's HTTPS route uses HTTPS_PROXY then ALL_PROXY, never
        // HTTP_PROXY alone. If an explicitly supplied HTTPS value is not a
        // recognized literal loopback proxy, retain the normal client path
        // without granting an exception from some other inactive variable.
        let raw = https.filter(|s| !s.is_empty()).or(all)?;
        if raw.is_empty() || raw.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
            return None;
        }
        let url = if raw.contains("://") {
            reqwest::Url::parse(raw).ok()?
        } else {
            reqwest::Url::parse(&format!("http://{raw}")).ok()?
        };
        if !matches!(url.scheme(), "http" | "https")
            || !url.username().is_empty() || url.password().is_some()
            || url.path() != "/" || url.query().is_some() || url.fragment().is_some() {
            return None;
        }
        let host = url.host_str()?;
        let ip = host.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(host)
            .parse::<std::net::IpAddr>().ok()?;
        if !ip.is_loopback() {
            return None;
        }
        let port = url.port_or_known_default()?;
        if port == 0 { return None; }
        let no_proxy = no.unwrap_or_default().split(',').map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| s.to_ascii_lowercase()).collect();
        Some(Self { url, peer: std::net::SocketAddr::new(ip, port), no_proxy })
    }

    fn bypasses(&self, host: &str) -> bool {
        // The only destinations eligible for this policy are DNS hostnames
        // in the trusted Steam HTTPS allowlist. Reqwest NO_PROXY IP/CIDR
        // entries therefore cannot match; domain and wildcard rules can.
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        self.no_proxy.iter().any(|entry| {
            if entry == "*" { return true; }
            let domain = entry.trim_start_matches('.').trim_end_matches('.');
            !domain.is_empty() && (host == domain
                || host.strip_suffix(domain).is_some_and(|prefix| prefix.ends_with('.')))
        })
    }

    fn applies_to(&self, destination: &reqwest::Url) -> bool {
        validate_parsed_image_url(destination).is_ok()
            && is_trusted_https_steam_cdn_url(destination)
            && destination.host_str().is_some_and(|host| !self.bypasses(host))
    }
}

#[derive(Clone)]
struct TrustedHttpsClient {
    // Building a restricted client must not silently fall back to an unrestricted
    // default client (which would lose DNS, TLS-only and redirect guards).
    client: Option<reqwest::Client>,
    proxy: Option<Arc<TrustedProxyPolicy>>,
}

fn image_response_peer_allowed(
    started_trusted: bool,
    destination: &reqwest::Url,
    remote: Option<std::net::SocketAddr>,
    configured_proxy: Option<&TrustedProxyPolicy>,
) -> bool {
    if validate_parsed_image_url(destination).is_err() {
        return false;
    }
    let trusted_destination = is_trusted_https_steam_cdn_url(destination);
    if started_trusted && !trusted_destination {
        return false; // defense in depth for a redirect that escaped policy
    }
    let Some(peer) = remote else {
        return false; // an unknown peer cannot attest a public/direct or proxy route
    };
    if started_trusted
        && let Some(proxy) = configured_proxy
        && proxy.applies_to(destination)
    {
        // Proxy::custom below uses this same frozen predicate for every
        // destination, including redirects. Active proxy routes require the
        // exact configured IP AND port, even if a different peer is public.
        return peer == proxy.peer;
    }
    // Keep the established DNS/TLS-bound Steam TUN fake-IP compatibility
    // and ordinary (non-Steam) public-only behavior. No proxy exception.
    if trusted_destination {
        is_allowed_trusted_cdn_ip(peer.ip())
    } else {
        is_public_ip(peer.ip())
    }
}

fn validate_trusted_redirect(url: &reqwest::Url) -> Result<(), String> {
    validate_parsed_image_url(url)?;
    if !is_trusted_https_steam_cdn_url(url) {
        return Err("refusing redirect off trusted HTTPS Steam CDN".into());
    }
    Ok(())
}

fn build_http_client() -> Option<reqwest::Client> {
    build_restricted_http_client(reqwest::Client::builder())
}

fn build_restricted_http_client(builder: reqwest::ClientBuilder) -> Option<reqwest::Client> {
    let redirect = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            tracing::warn!("image_cache: blocked redirect (too many redirects)");
            return attempt.error("too many redirects");
        }
        if let Err(err) = validate_parsed_image_url(attempt.url()) {
            tracing::warn!("image_cache: blocked redirect: {err}");
            return attempt.error(err);
        }
        if let Some(origin) = attempt.previous().first() {
            if origin.scheme() == "https" && attempt.url().scheme() != "https" {
                tracing::warn!("image_cache: blocked HTTPS-to-HTTP redirect");
                return attempt.error("refusing HTTPS-to-HTTP image redirect");
            }
            if origin.host_str().is_some_and(is_trusted_steam_cdn_host)
                && !attempt.url().host_str().is_some_and(is_trusted_steam_cdn_host)
            {
                tracing::warn!("image_cache: blocked redirect off Steam CDN");
                return attempt.error("refusing redirect off Steam CDN");
            }
        }
        attempt.follow()
    });
    match builder
        .user_agent(concat!("Aurora/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .redirect(redirect)
        .dns_resolver(Arc::new(PublicDnsResolver))
        .build()
    {
        Ok(client) => Some(client),
        Err(_) => {
            // Do not log errors containing proxy URLs or other configuration secrets.
            tracing::warn!("image_cache: restricted image client unavailable; refusing regular network image requests");
            None
        }
    }
}

fn build_trusted_https_client() -> TrustedHttpsClient {
    let redirect = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 5 {
            tracing::warn!("image_cache: blocked Steam CDN redirect (too many redirects)");
            return attempt.error("too many redirects");
        }
        if let Err(err) = validate_trusted_redirect(attempt.url()) {
            tracing::warn!("image_cache: blocked Steam CDN redirect: {err}");
            return attempt.error(err);
        }
        attempt.follow()
    });
    let proxy = TrustedProxyPolicy::from_env().map(Arc::new);
    let mut builder = reqwest::Client::builder()
        .user_agent(concat!("Aurora/", env!("CARGO_PKG_VERSION")))
        .timeout(Duration::from_secs(30))
        .https_only(true)
        .redirect(redirect)
        .dns_resolver(Arc::new(TrustedSteamCdnDnsResolver));
    if let Some(policy) = &proxy {
        let policy = policy.clone();
        // Explicit custom proxy also disables automatic/system proxy selection.
        // The response guard and request selection share the very same Arc;
        // a NO_PROXY redirect is direct and cannot claim the loopback exception.
        builder = builder.no_proxy().proxy(reqwest::Proxy::custom(move |destination| {
            policy.applies_to(destination).then(|| policy.url.clone())
        }));
    }
    // Without an eligible literal proxy preserve Reqwest's existing behavior,
    // but no private/loopback peer exemption is granted.
    let client = builder.build().ok();
    let proxy = if client.is_some() { proxy } else { None };
    TrustedHttpsClient { client, proxy }
}

fn validate_image_url(uri: &str) -> Result<reqwest::Url, String> {
    if uri.bytes().any(|b| b < 0x20 || b == 0x7f) || uri.contains('\\') {
        return Err("invalid character in image URL".into());
    }
    let url = reqwest::Url::parse(uri).map_err(|e| e.to_string())?;
    validate_parsed_image_url(&url)?;
    Ok(url)
}

#[derive(Debug, PartialEq, Eq)]
enum ImageBodyError {
    Oversize,
    Transport(String),
    Retired,
}

fn declared_image_capacity(length: Option<u64>) -> Result<usize, ImageBodyError> {
    if length.is_some_and(|len| len > MAX_READY_BYTES as u64) {
        return Err(ImageBodyError::Oversize);
    }
    Ok(length.unwrap_or(0) as usize)
}

fn image_chunk_end(current: usize, chunk: usize) -> Result<usize, ImageBodyError> {
    current.checked_add(chunk).filter(|&end| end <= MAX_READY_BYTES).ok_or(ImageBodyError::Oversize)
}

fn append_image_chunk(buf: &mut Vec<u8>, chunk: &[u8]) -> Result<(), ImageBodyError> {
    let end = image_chunk_end(buf.len(), chunk.len())?;
    if end > buf.capacity() {
        // Vec's implicit exponential growth may allocate above the budget
        // even when length is allowed. Request bounded growth explicitly.
        let target = end.max(buf.capacity().saturating_mul(2)).min(MAX_READY_BYTES);
        buf.try_reserve_exact(target - buf.len()).map_err(|_| ImageBodyError::Transport("image buffer allocation unavailable".into()))?;
    }
    buf.extend_from_slice(chunk);
    Ok(())
}

async fn read_image_bytes_while(
    mut resp: reqwest::Response,
    active: impl Fn() -> bool,
) -> Result<Vec<u8>, ImageBodyError> {
    // One encoded body can never be larger than its actual Ready admission
    // budget. Reject known length before allocation or reading any chunks;
    // absent/compressed/untrusted lengths still get the streaming bound.
    if !active() { return Err(ImageBodyError::Retired); }
    let cap = declared_image_capacity(resp.content_length())?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(cap).map_err(|_| ImageBodyError::Transport("image buffer allocation unavailable".into()))?;
    loop {
        if !active() { return Err(ImageBodyError::Retired); }
        let Some(chunk) = resp.chunk().await.map_err(|e| ImageBodyError::Transport(e.to_string()))? else { break };
        if !active() { return Err(ImageBodyError::Retired); }
        append_image_chunk(&mut buf, &chunk)?;
    }
    if !active() { return Err(ImageBodyError::Retired); }
    Ok(buf)
}

#[cfg(test)]
async fn read_image_bytes(resp: reqwest::Response) -> Result<Vec<u8>, ImageBodyError> {
    read_image_bytes_while(resp, || true).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn rejects_ssrf_private_loopback_and_link_local_urls() {
        for bad in [
            "http://127.0.0.1/a.png",
            "https://127.0.1.1:8080/a.png",
            "http://[::1]/a.png",
            "http://[::ffff:127.0.0.1]/a.png",
            "http://localhost/a.png",
            "https://sub.localhost/a.png",
            "http://169.254.169.254/latest/meta-data/",
            "http://[fe80::1]/a.png",
            "http://10.0.0.1/a.png",
            "http://172.16.0.1/a.png",
            "http://192.168.1.1/a.png",
            "http://[fc00::1]/a.png",
            "http://[fd12:3456::1]/a.png",
            "http://0.0.0.0/a.png",
        ] {
            assert!(validate_image_url(bad).is_err(), "must reject SSRF url {bad}");
        }
        assert!(validate_image_url("https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/440/header.jpg").is_ok());
    }

    #[tokio::test]
    async fn blocks_redirect_ssrf_and_caps_streaming_body_at_32_mib() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = sock.read(&mut req);
            let too_large = MAX_READY_BYTES + 1024 * 1024;
            let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {too_large}\r\nConnection: close\r\n\r\n");
            let _ = sock.write_all(header.as_bytes());
            let block = vec![0u8; 1024 * 1024];
            for _ in 0..(MAX_READY_BYTES / block.len() + 1) {
                if sock.write_all(&block).is_err() {
                    break;
                }
            }
        });
        let raw_client = reqwest::Client::new();
        let resp = raw_client.get(format!("http://{addr}/bomb.png")).send().await.unwrap();
        assert_eq!(read_image_bytes(resp).await.unwrap_err(), ImageBodyError::Oversize, "declared image > 32 MiB");
        tokio::task::spawn_blocking(move || srv.join().unwrap()).await.unwrap();

        // Also test a chunked body without Content-Length exceeding 32 MiB.
        let chunked = TcpListener::bind("127.0.0.1:0").unwrap();
        let caddr = chunked.local_addr().unwrap();
        let csrv = std::thread::spawn(move || {
            let (mut sock, _) = chunked.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = sock.read(&mut req);
            let _ = sock.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n");
            let chunk_hdr = format!("{:x}\r\n", 1024 * 1024);
            let block = vec![b'a'; 1024 * 1024];
            for _ in 0..(MAX_READY_BYTES / block.len() + 1) {
                if sock.write_all(chunk_hdr.as_bytes()).is_err()
                    || sock.write_all(&block).is_err()
                    || sock.write_all(b"\r\n").is_err()
                {
                    break;
                }
            }
            let _ = sock.write_all(b"0\r\n\r\n");
        });
        let resp = raw_client.get(format!("http://{caddr}/chunked.png")).send().await.unwrap();
        assert_eq!(read_image_bytes(resp).await.unwrap_err(), ImageBodyError::Oversize, "chunked image > 32 MiB");
        drop(raw_client);
        tokio::task::spawn_blocking(move || csrv.join().unwrap()).await.unwrap();

        // ImageCache HTTP client redirect policy must reject loopback/private redirects.
        let redir = TcpListener::bind("127.0.0.1:0").unwrap();
        let raddr = redir.local_addr().unwrap();
        let rsrv = std::thread::spawn(move || {
            let (mut sock, _) = redir.accept().unwrap();
            let mut req = [0u8; 1024];
            let _ = sock.read(&mut req);
            let _ = sock.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://169.254.169.254/latest\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        });
        let cache_http = build_http_client().expect("restricted client must build");
        let err = cache_http.get(format!("http://{raddr}/redir")).send().await.unwrap_err();
        assert!(err.is_redirect(), "redirect to link-local IP must be blocked, got {err}");
        tokio::task::spawn_blocking(move || rsrv.join().unwrap()).await.unwrap();

        assert!(validate_image_url("http://2130706433/a.png").is_err());
        assert!(validate_image_url("http://0177.0.0.1/a.png").is_err());
        assert!(resolve_public_addrs("127.0.0.1").is_err());
        assert!(resolve_public_addrs("169.254.169.254").is_err());
        assert!(resolve_public_addrs("198.18.0.1").is_err());
        assert!(resolve_trusted_cdn_addrs("127.0.0.1").is_err());
        assert!(resolve_trusted_cdn_addrs("198.18.0.1").is_err());
    }

    #[test]
    fn w52_image_body_uses_ready_budget_for_declaration_and_stream_boundaries() {
        assert_eq!(MAX_READY_BYTES, 32 * 1024 * 1024);
        for len in [0, 1, MAX_READY_BYTES as u64 - 1, MAX_READY_BYTES as u64] {
            assert_eq!(declared_image_capacity(Some(len)), Ok(len as usize));
        }
        assert_eq!(declared_image_capacity(None), Ok(0));
        for len in [MAX_READY_BYTES as u64 + 1, 33 * 1024 * 1024, 64 * 1024 * 1024, u64::MAX] {
            assert_eq!(declared_image_capacity(Some(len)), Err(ImageBodyError::Oversize));
        }
        let mut size = 0;
        for part in [MAX_READY_BYTES / 3, MAX_READY_BYTES / 3, MAX_READY_BYTES - 2 * (MAX_READY_BYTES / 3)] {
            size = image_chunk_end(size, part).unwrap();
        }
        assert_eq!(size, MAX_READY_BYTES);
        assert_eq!(image_chunk_end(size, 0), Ok(size));
        assert_eq!(image_chunk_end(size, 1), Err(ImageBodyError::Oversize));
        assert_eq!(image_chunk_end(usize::MAX, 1), Err(ImageBodyError::Oversize));
        assert_eq!(image_chunk_end(0, MAX_READY_BYTES + 1), Err(ImageBodyError::Oversize));
        // Actual tiny, purely synthetic chunks exercise the append boundary;
        // large logical lengths above require no allocation.
        let mut bytes = Vec::new();
        for part in [&b"abc"[..], &b"d"[..], &b"efghij"[..]] {
            append_image_chunk(&mut bytes, part).unwrap();
        }
        assert_eq!(bytes.as_slice(), b"abcdefghij");
        assert!(bytes.capacity() <= MAX_READY_BYTES);
    }

    #[test]
    fn w52_oversize_lru_is_sticky_separate_bounded_and_preserves_valid_ready() {
        let now = std::time::Instant::now();
        let mut map = HashMap::new();
        let mut memo = OversizeCache::default();
        let old = Bytes::from(vec![7; 100]);
        let uri = "https://example.invalid/w52-cover";
        map.insert(uri.into(), Entry::Ready(old.clone(), None, now, ArtworkHeader::default()));
        remember_oversize(&mut map, &mut memo, uri, true, now);
        assert!(matches!(map.get(uri), Some(Entry::Ready(bytes, _, _, _)) if std::ptr::eq(bytes.as_ref(), old.as_ref())));
        assert_eq!(memo.lookup(uri, now + FAILED_TTL * 100), Some(true));
        let cache_only = format!("{CACHED_ART_PREFIX}{uri}");
        map.insert(cache_only.clone(), Entry::Pending(Vec::new()));
        remember_oversize(&mut map, &mut memo, &cache_only, false, now);
        assert!(!map.contains_key(&cache_only));
        assert_eq!(memo.lookup(&cache_only, now + FAILED_TTL * 101), Some(false));
        assert_eq!(memo.lookup(uri, now + FAILED_TTL * 101), Some(true));
        // Whole-body rejection is independent of the transient failure cache.
        let mut bounded = OversizeCache::default();
        for i in 0..MAX_OVERSIZE_ENTRIES {
            bounded.record(&format!("synthetic:{i}"), false, now + Duration::from_millis(i as u64));
        }
        let recent = now + Duration::from_secs(60);
        assert_eq!(bounded.lookup("synthetic:0", recent), Some(false));
        bounded.record("synthetic:new", false, recent);
        assert_eq!(bounded.entries.len(), MAX_OVERSIZE_ENTRIES);
        assert_eq!(bounded.lookup("synthetic:1", recent), None);
        assert_eq!(bounded.lookup("synthetic:0", recent), Some(false));
        bounded.forget("synthetic:0");
        assert_eq!(bounded.lookup("synthetic:0", recent), None);
        assert!(matches!(map.get(uri), Some(Entry::Ready(..))));
        assert_eq!(map.values().filter(|v| matches!(v, Entry::Failed { .. })).count(), 0);
    }

    #[test]
    fn w52_oversize_visible_miss_has_no_admission_until_invalidation_and_old_art_stays_ready() {
        // This current-thread runtime is never driven; no disk or HTTP work
        // occurs, and both clients deliberately absent.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let ctx = egui::Context::default();
        let cache = ImageCache {
            dir: PathBuf::from("w52-oversize-inert-no-disk"),
            rt: rt.handle().clone(), http: None,
            trusted_http: TrustedHttpsClient { client: None, proxy: None },
            slots: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
            disk_slots: Arc::new(tokio::sync::Semaphore::new(DISK_PARALLEL)),
            admitted: Arc::new(tokio::sync::Semaphore::new(MAX_LOAD_JOBS)),
            entries: Default::default(), oversize: Default::default(),
            generation: Arc::new(AtomicU64::new(0)), live_loads: Default::default(),
        };
        let now = std::time::Instant::now();
        let miss = "https://example.invalid/w52-big";
        let saved = "https://example.invalid/w52-old";
        let old = Bytes::from(vec![4; 32]);
        {
            let mut map = lock_unpoisoned(&cache.entries);
            let mut memo = lock_unpoisoned(&cache.oversize);
            map.insert(miss.into(), Entry::Pending(Vec::new()));
            remember_oversize(&mut map, &mut memo, miss, false, now);
            map.insert(saved.into(), Entry::Ready(old.clone(), None, now, ArtworkHeader::default()));
            remember_oversize(&mut map, &mut memo, saved, true, now);
        }
        for _ in 0..100 {
            assert!(matches!(cache.load(&ctx, miss), Err(LoadError::Loading(err)) if err == OVERSIZE_ERROR));
            assert!(matches!(cache.load(&ctx, saved), Ok(BytesPoll::Ready {bytes, ..}) if std::ptr::eq(bytes.as_ref(), old.as_ref())));
        }
        assert_eq!(cache.admitted.available_permits(), MAX_LOAD_JOBS);
        assert_eq!(cache.byte_size(), old.len());
        // Successful still-decode release keeps the rejected replacement memo.
        cache.forget(saved);
        assert_eq!(lock_unpoisoned(&cache.oversize).lookup(saved, now), Some(true));
        assert!(matches!(cache.load(&ctx, saved), Ok(BytesPoll::Pending {..})));
        // No write ticket for the suppressed remote path: only disk read may start.
        let path = cache.dir.join(ImageCache::key(saved));
        assert!(!lock_unpoisoned(&DISK_LOADS).owners.contains_key(&path));
        // Explicit failed-source forget allows a new probe/request.
        cache.forget(miss);
        assert_eq!(lock_unpoisoned(&cache.oversize).lookup(miss, now), None);
        assert!(matches!(cache.load(&ctx, miss), Ok(BytesPoll::Pending {..})));
        let path = cache.dir.join(ImageCache::key(miss));
        assert!(lock_unpoisoned(&DISK_LOADS).owners.contains_key(&path));
        cache.forget_all();
        assert!(lock_unpoisoned(&cache.entries).is_empty());
        assert!(lock_unpoisoned(&cache.oversize).entries.is_empty());
        drop(rt);
        assert_eq!(cache.admitted.available_permits(), MAX_LOAD_JOBS);
    }

    #[test]
    fn regular_image_builder_failure_never_falls_back() {
        // Invalid header construction deterministically poisons the builder;
        // exercise the same restricted construction path as production.
        let invalid = reqwest::Client::builder().user_agent("invalid\nheader");
        assert!(build_restricted_http_client(invalid).is_none());
        assert!(build_http_client().is_some());
    }

    #[tokio::test]
    async fn unavailable_regular_image_client_refuses_missing_and_keeps_disk_artwork() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = ImageCache {
            dir: tmp.path().to_path_buf(),
            rt: tokio::runtime::Handle::current(),
            http: build_restricted_http_client(reqwest::Client::builder().user_agent("invalid\nheader")),
            trusted_http: TrustedHttpsClient { client: None, proxy: None },
            slots: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
            disk_slots: Arc::new(tokio::sync::Semaphore::new(DISK_PARALLEL)),
            admitted: Arc::new(tokio::sync::Semaphore::new(MAX_LOAD_JOBS)),
            entries: Default::default(),
            oversize: Default::default(),
            generation: Arc::new(AtomicU64::new(0)),
            live_loads: Default::default(),
        };
        assert!(cache.http.is_none(), "test must never attempt external requests");
        let ctx = egui::Context::default();
        let missing = "https://example.invalid/missing.png";
        let saved = "https://example.invalid/saved.png";
        std::fs::write(tmp.path().join(ImageCache::key(saved)), b"cached artwork").unwrap();

        assert!(matches!(cache.load(&ctx, missing), Ok(BytesPoll::Pending { .. })));
        assert!(matches!(cache.load(&ctx, saved), Ok(BytesPoll::Pending { .. })));
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                {
                    let map = lock_unpoisoned(&cache.entries);
                    if !matches!(map.get(missing), Some(Entry::Pending(_))) &&
                       !matches!(map.get(saved), Some(Entry::Pending(_))) {
                        assert!(matches!(map.get(missing), Some(Entry::Failed { err, disk_cached: false, .. })
                            if err == "restricted image client unavailable"));
                        assert!(matches!(map.get(saved), Some(Entry::Ready(bytes, _, _, _))
                            if bytes.as_ref() == b"cached artwork"));
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("image tasks must resolve without a network client");
    }

    #[test]
    fn trusted_https_steam_cdn_classification() {
        for trusted in [
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/440/header.jpg",
            "https://shared.fastly.steamstatic.com:443/store_item_assets/steam/apps/440/header.jpg",
            "https://avatars.fastly.steamstatic.com/abc_medium.jpg",
            "https://images.steamusercontent.com/ugc/1/shot.png",
            "https://steamuserimages-a.akamaihd.net/ugc/1/shot.png",
            "https://steamcdn-a.akamaihd.net/steam/apps/440/header.jpg",
            "https://media.steampowered.com/steamcommunity/public/images/apps/440/a.jpg",
            "https://video.akamai.steamstatic.com/store_trailers/1/hls_master.m3u8",
        ] {
            let url = reqwest::Url::parse(trusted).unwrap();
            assert!(is_trusted_https_steam_cdn_url(&url), "expected trusted HTTPS Steam CDN: {trusted}");
        }
        for untrusted in [
            "http://shared.fastly.steamstatic.com/header.jpg",
            "https://shared.fastly.steamstatic.com:8443/header.jpg",
            "https://evil-steamstatic.com/header.jpg",
            "https://steamstatic.com.evil.com/header.jpg",
            "https://example.com/header.jpg",
            "https://198.18.0.1/header.jpg",
            "https://127.0.0.1/header.jpg",
        ] {
            let url = reqwest::Url::parse(untrusted).unwrap();
            assert!(!is_trusted_https_steam_cdn_url(&url), "must not treat as trusted HTTPS Steam CDN: {untrusted}");
        }
        assert!(!is_trusted_steam_cdn_host(".steamstatic.com"));
        assert!(!is_trusted_steam_cdn_host("foo..steamstatic.com"));
        assert!(!is_trusted_steam_cdn_host(""));

        for allowed_ip in ["1.1.1.1", "198.18.0.1", "100.64.0.1", "10.0.0.1", "192.168.1.1", "fc00::1", "fd12::1"] {
            let ip: std::net::IpAddr = allowed_ip.parse().unwrap();
            assert!(is_allowed_trusted_cdn_ip(ip), "expected allowed trusted CDN IP: {allowed_ip}");
        }
        for blocked_ip in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "169.254.169.254", "fe80::1", "0.0.0.0", "::", "224.0.0.1", "255.255.255.255"] {
            let ip: std::net::IpAddr = blocked_ip.parse().unwrap();
            assert!(!is_allowed_trusted_cdn_ip(ip), "must reject disallowed trusted CDN IP: {blocked_ip}");
        }
    }

    #[test]
    fn configured_steam_https_loopback_proxy_peer_must_match_exactly() {
        let dest = reqwest::Url::parse("https://avatars.steamstatic.com/test.png").unwrap();
        let p = TrustedProxyPolicy::from_values(Some("http://127.0.0.1:27891"), None, None).unwrap();
        let matching = "127.0.0.1:27891".parse().unwrap();
        assert!(p.applies_to(&dest));
        assert!(image_response_peer_allowed(true, &dest, Some(matching), Some(&p)));
        for peer in ["127.0.0.1:27890", "127.0.0.2:27891", "[::1]:27891",
                     "10.0.0.1:27891", "1.1.1.1:443", "169.254.169.254:27891"] {
            assert!(!image_response_peer_allowed(true, &dest, Some(peer.parse().unwrap()), Some(&p)), "{peer}");
        }
        assert!(!image_response_peer_allowed(true, &dest, None, Some(&p)));
        assert!(!image_response_peer_allowed(true, &dest, Some(matching), None));
        assert!(!image_response_peer_allowed(false, &dest, Some(matching), Some(&p)));
        let ipv6 = TrustedProxyPolicy::from_values(Some("http://[::1]:29876"), None, None).unwrap();
        assert!(image_response_peer_allowed(true, &dest, Some("[::1]:29876".parse().unwrap()), Some(&ipv6)));
        assert!(!image_response_peer_allowed(true, &dest, Some("[::1]:29877".parse().unwrap()), Some(&ipv6)));
    }

    #[test]
    fn trusted_proxy_selection_honors_precedence_and_rejects_unverified_proxy_config() {
        let url = reqwest::Url::parse("https://avatars.steamstatic.com/a.png").unwrap();
        let p = TrustedProxyPolicy::from_values(Some("127.0.0.1:8721"), Some("http://127.0.0.1:8722"), None).unwrap();
        assert_eq!(p.peer, "127.0.0.1:8721".parse::<std::net::SocketAddr>().unwrap());
        let all = TrustedProxyPolicy::from_values(None, Some("http://127.0.0.1:8722"), None).unwrap();
        assert!(all.applies_to(&url));
        assert_eq!(all.peer, "127.0.0.1:8722".parse::<std::net::SocketAddr>().unwrap());
        assert!(TrustedProxyPolicy::from_values(None, None, None).is_none());
        for invalid in ["http://localhost:8721", "http://10.0.0.8:8721", "http://127.0.0.1:0",
                        "socks5://127.0.0.1:8721", "http://user:pass@127.0.0.1:8721",
                        "http://127.0.0.1:8721/other", "http://127.0.0.1:8721?x=y",
                        "http://127.0.0.1:8721\n"] {
            assert!(TrustedProxyPolicy::from_values(Some(invalid), Some("http://127.0.0.1:8722"), None).is_none());
        }
    }

    #[test]
    fn trusted_proxy_no_proxy_is_same_request_and_response_policy_even_after_redirect() {
        let from = reqwest::Url::parse("https://shared.fastly.steamstatic.com/a.jpg").unwrap();
        let to = reqwest::Url::parse("https://avatars.steamstatic.com/b.jpg").unwrap();
        let p = TrustedProxyPolicy::from_values(Some("http://127.0.0.1:1234"), None,
            Some("localhost, .AVATARS.steamstatic.com, 127.0.0.0/8")).unwrap();
        let peer = Some("127.0.0.1:1234".parse().unwrap());
        assert!(p.applies_to(&from));
        assert!(image_response_peer_allowed(true, &from, peer, Some(&p)));
        assert!(validate_trusted_redirect(&to).is_ok());
        assert!(!p.applies_to(&to));
        assert!(!image_response_peer_allowed(true, &to, peer, Some(&p)));
        assert!(image_response_peer_allowed(true, &to, Some("1.1.1.1:443".parse().unwrap()), Some(&p)));
        // Established same-host TLS/TUN fake-IP behavior on direct route preserved.
        assert!(image_response_peer_allowed(true, &to, Some("198.18.0.1:443".parse().unwrap()), Some(&p)));
        assert!(!image_response_peer_allowed(false, &reqwest::Url::parse("https://example.com/a.png").unwrap(),
            Some("198.18.0.1:443".parse().unwrap()), Some(&p)));
        let wildcard = TrustedProxyPolicy::from_values(Some("127.0.0.1:1234"), None, Some("*")).unwrap();
        assert!(!wildcard.applies_to(&from));
        assert!(!image_response_peer_allowed(true, &from, peer, Some(&wildcard)));
        let wrong_suffix = TrustedProxyPolicy::from_values(Some("127.0.0.1:1234"), None, Some("tar.steamstatic.com")).unwrap();
        assert!(wrong_suffix.applies_to(&to));
    }

    #[test]
    fn configured_proxy_does_not_waive_destination_or_redirect_ssrf_guards() {
        let p = TrustedProxyPolicy::from_values(Some("http://127.0.0.1:4499"), None, None).unwrap();
        let peer = Some("127.0.0.1:4499".parse().unwrap());
        for bad in [
            "http://127.0.0.1/a.png", "https://127.0.0.1/a.png",
            "https://[::1]/a.png", "https://localhost/a.png",
            "https://10.0.0.1/a.png", "https://169.254.169.254/a.png",
            "https://[fc00::1]/a.png", "https://example.com/a.png",
            "https://avatars.steamstatic.com.evil.invalid/a.png",
            "http://avatars.steamstatic.com/a.png",
            "https://avatars.steamstatic.com:444/a.png",
            "https://user:secret@avatars.steamstatic.com/a.png",
        ] {
            let dest = reqwest::Url::parse(bad).unwrap();
            assert!(!p.applies_to(&dest));
            assert!(validate_trusted_redirect(&dest).is_err());
            assert!(!image_response_peer_allowed(true, &dest, peer, Some(&p)));
            assert!(!image_response_peer_allowed(false, &dest, peer, Some(&p)));
        }
        let other = reqwest::Url::parse("https://example.com/a.png").unwrap();
        assert!(image_response_peer_allowed(false, &other, Some("1.1.1.1:443".parse().unwrap()), Some(&p)));
        for peer in ["10.0.0.1:443", "127.0.0.1:4499", "169.254.169.254:443", "[::1]:4499"] {
            assert!(!image_response_peer_allowed(false, &other, Some(peer.parse().unwrap()), Some(&p)));
        }
    }

    #[test]
    fn w36_admission_is_bounded_and_generation_retirement_never_frees_running_budget_early() {
        // A current-thread runtime is never driven: admitted futures cannot
        // perform disk/network work, but actual load admission does run.
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let ctx = egui::Context::default();
        let cache = ImageCache {
            dir: PathBuf::from("w36-synthetic-admission-no-disk"),
            rt: rt.handle().clone(), http: None,
            trusted_http: TrustedHttpsClient { client: None, proxy: None },
            slots: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
            disk_slots: Arc::new(tokio::sync::Semaphore::new(DISK_PARALLEL)),
            admitted: Arc::new(tokio::sync::Semaphore::new(MAX_LOAD_JOBS)),
            entries: Default::default(), oversize: Default::default(), generation: Arc::new(AtomicU64::new(0)),
            live_loads: Default::default(),
        };
        let src = |i| format!("https://example.test/w36-fixture/{i}.jpg");
        for i in 0..MAX_LOAD_JOBS*3 {
            assert!(matches!(cache.load(&ctx,&src(i)).unwrap(),BytesPoll::Pending{..}));
        }
        assert_eq!(lock_unpoisoned(&cache.entries).len(),MAX_LOAD_JOBS);
        assert_eq!(lock_unpoisoned(&cache.live_loads).len(),MAX_LOAD_JOBS);
        assert_eq!(cache.admitted.available_permits(),0);
        // Same URI across multiple size demands is one admission.
        for _ in 0..20 { assert!(matches!(cache.load(&ctx,&src(0)).unwrap(),BytesPoll::Pending{..})); }
        assert_eq!(lock_unpoisoned(&cache.entries).len(),MAX_LOAD_JOBS);
        // Saturation never hides an already-ready source or retries a known miss.
        let ready=src(MAX_LOAD_JOBS*3+1);
        let missing=src(MAX_LOAD_JOBS*3+2);
        let bytes=Bytes::from(vec![1u8]);
        let now=std::time::Instant::now();
        {
            let mut map=lock_unpoisoned(&cache.entries);
            map.insert(ready.clone(),Entry::Ready(bytes.clone(),None,now,ArtworkHeader::default()));
            map.insert(missing.clone(),Entry::Failed{err:"HTTP 404 fixture".into(),at:now,disk_cached:true});
        }
        assert!(matches!(cache.load(&ctx,&ready).unwrap(),BytesPoll::Ready{bytes:b,..}
            if std::ptr::eq(b.as_ref(),bytes.as_ref())));
        assert!(matches!(cache.load(&ctx,&missing),Err(LoadError::Loading(e)) if e=="HTTP 404 fixture"));
        assert_eq!(cache.admitted.available_permits(),0);
        cache.forget_all();
        assert!(lock_unpoisoned(&cache.entries).is_empty());
        assert!(matches!(cache.load(&ctx,&src(0)).unwrap(),BytesPoll::Pending{..}));
        assert!(lock_unpoisoned(&cache.entries).is_empty(),"old admitted jobs still own capacity");
        assert_eq!(cache.admitted.available_permits(),0);
        assert_eq!(cache.disk_slots.available_permits(),DISK_PARALLEL);
        drop(rt);
        assert_eq!(cache.admitted.available_permits(),MAX_LOAD_JOBS);
    }

    #[test]
    fn w36_same_source_across_sizes_reuses_header_but_replacement_cannot_lend_old_generation() {
        fn fixture(w:u32,h:u32)->Bytes {
            let mut out=std::io::Cursor::new(Vec::new());
            image::RgbImage::new(w,h).write_to(&mut out,image::ImageFormat::Png).unwrap();
            Bytes::from(out.into_inner())
        }
        let primary="synthetic:portrait-2x".to_owned();
        let fallback="synthetic:portrait-1x".to_owned();
        let sources=vec![primary.clone(),fallback.clone()];
        let bad=fixture(4,2);
        let good=fixture(2,3);
        let now=std::time::Instant::now();
        let mut map=HashMap::new();
        // Only these two encoded generations need header inspection.
        map.insert(primary.clone(),Entry::Ready(bad.clone(),None,now,ArtworkHeader::inspect(&bad)));
        map.insert(fallback.clone(),Entry::Ready(good.clone(),None,now,ArtworkHeader::inspect(&good)));
        for _ in 0..120 {
            let result=load_first_art_checked(&sources,|url| {
                let Entry::Ready(bytes,_,_,_)=map.get(url).unwrap() else {unreachable!()};
                Ok(BytesPoll::Ready{bytes:bytes.clone(),mime:None,size:None})
            },|url,bytes|ready_art_header(&map,url,bytes).map(|h|h.accepts("library_600x900.jpg"))).unwrap();
            assert!(matches!(result,BytesPoll::Ready{bytes,..} if std::ptr::eq(bytes.as_ref(),good.as_ref())));
        }
        let replacement=fixture(2,4);
        map.insert(primary.clone(),Entry::Ready(replacement.clone(),None,now,ArtworkHeader::inspect(&replacement)));
        assert!(ready_art_header(&map,&primary,&bad).is_none());
        assert!(ready_art_header(&map,&primary,&replacement).unwrap().accepts("library_600x900.jpg"));
        let result=load_first_art_checked(&sources,|url| {
            assert_eq!(url,primary.as_str(),"valid preferred 2x wins without probing fallback");
            Ok(BytesPoll::Ready{bytes:replacement.clone(),mime:None,size:None})
        },|url,bytes|ready_art_header(&map,url,bytes).map(|h|h.accepts("library_600x900.jpg"))).unwrap();
        assert!(matches!(result,BytesPoll::Ready{bytes,..} if std::ptr::eq(bytes.as_ref(),replacement.as_ref())));
        let result=load_first_art_checked(&sources,|_|Ok(BytesPoll::Ready{bytes:bad.clone(),mime:None,size:None}),
            |url,bytes|ready_art_header(&map,url,bytes).map(|h|h.accepts("library_600x900.jpg"))).unwrap();
        assert!(matches!(result,BytesPoll::Pending{..}),"racing old bytes must not fall through or publish");
    }

    #[test]
    fn w36_clear_fence_retires_cross_context_disk_tickets_only_for_the_named_cache() {
        let one:LiveLoads=Default::default();
        let two:LiveLoads=Default::default();
        let root=PathBuf::from("w36-cache-clear-fixture");
        let removed=root.join("cover");
        let elsewhere=PathBuf::from("w36-unrelated-cache").join("cover");
        let old=FetchTicket::register(&one,"synthetic:old",Some(removed.clone()));
        let other=FetchTicket::register(&two,"synthetic:other",Some(elsewhere.clone()));
        // No filesystem operations, just the actual disk-clear fence.
        with_retired_disk_loads(&root,||());
        assert_eq!(old.commit_disk(&removed,||panic!("retired disk write")),None::<()>);
        assert_eq!(other.commit_disk(&elsewhere,||1),Some(1));
        let fresh=FetchTicket::register(&two,"synthetic:new",Some(removed.clone()));
        assert_eq!(fresh.commit_disk(&removed,||2),Some(2));
        assert_eq!(old.commit_disk(&removed,||3),None);
    }

    #[test]
    fn clear_fence_does_not_block_unrelated_ui_load() {
        // No filesystem access: the clear body is a paused synthetic gate.
        // The actual unrelated ImageCache::load uses an undriven runtime and
        // absent HTTP clients, so its synchronous registration is exercised
        // but its disk/network task can never run.
        use std::sync::mpsc;
        let root = PathBuf::from("m29k-clear-fence-fixture");
        let other_dir = PathBuf::from("m29k-unrelated-cache-fixture");
        let uri = "https://example.invalid/m29k/cover.png";
        let path = root.join(ImageCache::key(uri));
        let old_live: LiveLoads = Default::default();
        let new_live: LiveLoads = Default::default();
        let old = FetchTicket::register(&old_live, uri, Some(path.clone()));
        let published = AtomicUsize::new(1); // fake pre-clear disk generation
        let (entered_tx, entered_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let (unrelated_tx, unrelated_rx) = mpsc::channel();
        let (retired_tx, retired_rx) = mpsc::channel();
        let (registered_tx, registered_rx) = mpsc::channel();
        let (committed_tx, committed_rx) = mpsc::channel();
        let (read_started_tx, read_started_rx) = mpsc::channel();
        let (read_done_tx, read_done_rx) = mpsc::channel();
        let (stage_started_tx, stage_started_rx) = mpsc::channel();
        let (stage_done_tx, stage_done_rx) = mpsc::channel();
        std::thread::scope(|scope| {
            let clear_root = root.clone();
            let publication = &published;
            let clearing = scope.spawn(move || with_retired_disk_loads(&clear_root, || {
                entered_tx.send(()).unwrap();
                // Bounded even if an assertion or the old global-lock bug
                // would otherwise prevent the test from releasing the gate.
                release_rx.recv_timeout(Duration::from_secs(15)).unwrap();
                publication.store(0, Ordering::Release); // synthetic deletion
            }));
            entered_rx.recv_timeout(Duration::from_secs(3)).unwrap();

            let unrelated = scope.spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
                let ctx = egui::Context::default();
                let cache = ImageCache {
                    dir: other_dir,
                    rt: rt.handle().clone(), http: None,
                    trusted_http: TrustedHttpsClient { client: None, proxy: None },
                    slots: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
                    disk_slots: Arc::new(tokio::sync::Semaphore::new(DISK_PARALLEL)),
                    admitted: Arc::new(tokio::sync::Semaphore::new(MAX_LOAD_JOBS)),
                    entries: Default::default(), oversize: Default::default(),
                    generation: Arc::new(AtomicU64::new(0)), live_loads: Default::default(),
                };
                let returned = matches!(cache.load(&ctx, uri), Ok(BytesPoll::Pending { .. }))
                    && matches!(lock_unpoisoned(&cache.entries).get(uri), Some(Entry::Pending(_)))
                    && lock_unpoisoned(&DISK_LOADS).owners.contains_key(&cache.dir.join(ImageCache::key(uri)));
                unrelated_tx.send(returned).unwrap();
                cache.forget_all();
                drop(rt);
            });
            let old_path = path.clone();
            let retired = scope.spawn(move || {
                let result = old.commit_disk(&old_path, || panic!("retired owner must not write"));
                retired_tx.send(result == None::<()>).unwrap();
                old
            });
            let fresh_path = path.clone();
            let publication = &published;
            let fresh_writer = scope.spawn(move || {
                let fresh = FetchTicket::register(&new_live, uri, Some(fresh_path.clone()));
                registered_tx.send(()).unwrap();
                // Direct publication (also used for missing markers and
                // revalidation touches) must wait without a staging call.
                let result = fresh.commit_disk(&fresh_path, || {
                    assert_eq!(publication.load(Ordering::Acquire), 0);
                    publication.store(2, Ordering::Release);
                }).is_some();
                committed_tx.send(result).unwrap();
                fresh
            });
            let read_path = path.clone();
            let reader = scope.spawn(move || {
                read_started_tx.send(()).unwrap();
                wait_for_disk_read(&read_path);
                read_done_tx.send(()).unwrap();
            });

            let stage_path = root.join("synthetic-stage");
            let stager = scope.spawn(move || {
                let live: LiveLoads = Default::default();
                let ticket = FetchTicket::register(&live, "synthetic:stage", Some(stage_path.clone()));
                stage_started_tx.send(()).unwrap();
                stage_done_tx.send(ticket.wait_for_disk_write(&stage_path)).unwrap();
            });

            // Capture all observations before releasing the pause. Always
            // release before asserting, even if the old implementation stalls.
            let early_ui = unrelated_rx.recv_timeout(Duration::from_secs(2));
            let early_old = retired_rx.recv_timeout(Duration::from_secs(2));
            let early_registered = registered_rx.recv_timeout(Duration::from_secs(2));
            let early_read_started = read_started_rx.recv_timeout(Duration::from_secs(2));
            let early_stage_started = stage_started_rx.recv_timeout(Duration::from_secs(2));
            let early_commit = committed_rx.recv_timeout(Duration::from_millis(100));
            let early_read_done = read_done_rx.recv_timeout(Duration::from_millis(100));
            let early_stage_done = stage_done_rx.recv_timeout(Duration::from_millis(100));
            let before_clear = published.load(Ordering::Acquire);
            release_tx.send(()).unwrap();

            clearing.join().unwrap();
            unrelated.join().unwrap();
            let old = retired.join().unwrap();
            let fresh = fresh_writer.join().unwrap();
            reader.join().unwrap();
            stager.join().unwrap();
            assert!(matches!(early_ui, Ok(true)), "cold unrelated UI load blocked behind recursive clear");
            assert!(matches!(early_old, Ok(true)), "retired disk ticket did not reject before clear finished");
            assert!(early_registered.is_ok(), "new same-path registration blocked UI");
            assert!(early_read_started.is_ok());
            assert!(early_stage_started.is_ok());
            assert!(matches!(early_commit, Err(mpsc::RecvTimeoutError::Timeout)), "new generation committed inside clear");
            assert!(matches!(early_read_done, Err(mpsc::RecvTimeoutError::Timeout)), "post-fence read crossed active clear");
            assert!(matches!(early_stage_done, Err(mpsc::RecvTimeoutError::Timeout)), "new generation staged inside clear");
            assert_eq!(before_clear, 1);
            assert_eq!(committed_rx.recv_timeout(Duration::from_secs(1)).unwrap(), true);
            assert!(read_done_rx.recv_timeout(Duration::from_secs(1)).is_ok());
            assert_eq!(stage_done_rx.recv_timeout(Duration::from_secs(1)).unwrap(), true);
            assert_eq!(published.load(Ordering::Acquire), 2, "clear must not delete the new generation");
            assert_eq!(old.commit_disk(&path, || panic!("old owner resurrected")), None::<()>);
            drop(old);
            assert_eq!(fresh.commit_disk(&path, || 3), Some(3), "old ticket drop cannot retire replacement");
        });
    }

    #[test]
    fn clear_fence_unwind_releases_directory_without_reviving_old_owner() {
        let root = PathBuf::from("m29k-clear-unwind-fixture");
        let uri = "synthetic:unwind";
        let path = root.join("cover");
        let live: LiveLoads = Default::default();
        let old = FetchTicket::register(&live, uri, Some(path.clone()));
        let was_active = AtomicBool::new(false);
        let result = std::panic::catch_unwind(|| with_retired_disk_loads(&root, || {
            was_active.store(lock_unpoisoned(&DISK_LOADS).clearing_path(&path), Ordering::Release);
            panic!("synthetic clear failure");
        }));
        assert!(result.is_err());
        assert!(was_active.load(Ordering::Acquire));
        assert!(!lock_unpoisoned(&DISK_LOADS).clearing_path(&path));
        assert_eq!(old.commit_disk(&path, || panic!("old owner revived")), None::<()>);
        let fresh = FetchTicket::register(&live, uri, Some(path.clone()));
        assert_eq!(fresh.commit_disk(&path, || 7), Some(7));
    }

    #[test]
    fn ready_cache_evicts_lru_by_bytes_and_entry_cap() {
        let base = std::time::Instant::now();
        let mut map = HashMap::new();
        // Insert 5 entries of 100 bytes each (500 bytes total) at increasing timestamps.
        for i in 0..5usize {
            let at = base + Duration::from_millis((i as u64) * 10);
            map.insert(
                format!("https://cdn.example/{i}.png"),
                Entry::Ready(Bytes::from(vec![0u8; 100]), None, at, ArtworkHeader::default()),
            );
        }
        // Touch entry 0 so it becomes most-recently-used.
        if let Some(Entry::Ready(_, _, at, _)) = map.get_mut("https://cdn.example/0.png") {
            *at = base + Duration::from_millis(100);
        }
        // Byte cap 450 -> trims down to <= 225 bytes (2 entries), preserving newest (0) and keep_uri (4).
        evict_ready_lru(&mut map, Some("https://cdn.example/4.png"), 450, 100);
        assert!(map.contains_key("https://cdn.example/0.png"), "most-recently-used entry should survive");
        assert!(map.contains_key("https://cdn.example/4.png"), "kept entry should survive");
        assert!(!map.contains_key("https://cdn.example/1.png"), "oldest LRU entry should be evicted");
        assert!(!map.contains_key("https://cdn.example/2.png"), "second-oldest LRU entry should be evicted");
        assert!(!map.contains_key("https://cdn.example/3.png"), "third-oldest LRU entry should be evicted");

        // Entry-count cap test with tiny 1-byte entries.
        let mut tiny = HashMap::new();
        for i in 0..6usize {
            let at = base + Duration::from_millis(i as u64);
            tiny.insert(format!("https://cdn.example/t{i}.png"), Entry::Ready(Bytes::from(vec![1u8]), None, at, ArtworkHeader::default()));
        }
        evict_ready_lru(&mut tiny, Some("https://cdn.example/t5.png"), 1024 * 1024, 4);
        assert!(tiny.len() <= 2, "expected count eviction down to <= max_entries/2, got {}", tiny.len());
        assert!(tiny.contains_key("https://cdn.example/t5.png"));
        assert!(tiny.contains_key("https://cdn.example/t4.png"));
    }

    #[test]
    fn localized_art_waits_for_preferred_then_falls_back_using_real_url_keys() {
        let primary = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/440/zh/header.jpg";
        let request = format!("{primary}?aurora_art=schinese,en/header.jpg");
        let (slot, sources) = localized_art_sources(&request).unwrap();
        assert_eq!(slot, "header.jpg");
        assert_eq!(sources.len(), 4);
        assert_eq!(sources[0], primary);
        assert!(sources[1].ends_with("/en/header.jpg"));
        assert!(sources[3].ends_with("/steam/apps/440/header.jpg"));
        assert_ne!(ImageCache::key(&sources[0]), ImageCache::key(&sources[1]));

        let mut tried = Vec::new();
        let pending = load_first_art(slot, &sources, |url| {
            tried.push(url.to_string());
            Ok(BytesPoll::Pending { size: None })
        }).unwrap();
        assert!(matches!(pending, BytesPoll::Pending { .. }));
        assert_eq!(tried, sources[..1]);
        let fixture_png = || {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbImage::new(3, 2).write_to(&mut out, image::ImageFormat::Png).unwrap();
            BytesPoll::Ready { bytes: Bytes::from(out.into_inner()), mime: None, size: None }
        };
        for winner in [1, 3] {
            tried.clear();
            let selected = load_first_art(slot, &sources, |url| {
                tried.push(url.to_string());
                if url == sources[winner] {
                    Ok(fixture_png())
                } else {
                    Err(LoadError::Loading("HTTP 404 fixture".into()))
                }
            }).unwrap();
            assert!(matches!(selected, BytesPoll::Ready { .. }));
            assert_eq!(tried, sources[..=winner]);
        }
        let failed = load_first_art(slot, &sources, |url| Err(LoadError::Loading(
            if url == sources[0] { "network timeout" } else { "HTTP 404 fixture" }.into()
        )));
        assert!(matches!(failed, Err(LoadError::Loading(reason)) if reason == "network timeout"));
    }

    #[test]
    fn localized_art_preserves_cache_only_and_rejects_unscoped_fallbacks() {
        let primary = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/440/zh/library_hero.jpg";
        let url = format!("{CACHED_ART_PREFIX}{primary}?aurora_art=schinese,en/library_hero.jpg");
        assert!(localized_art_sources(&url).unwrap().1.iter().all(|url| url.starts_with(CACHED_ART_PREFIX)));
        for bad in ["en/header.jpg", "../../library_hero.jpg", "//unknown.test/library_hero.jpg", "https://unknown.test/library_hero.jpg", "a/library_hero.jpg,b/library_hero.jpg,c/library_hero.jpg,d/library_hero.jpg,e/library_hero.jpg,f/library_hero.jpg"] {
            assert!(localized_art_sources(&format!("{primary}?aurora_art=schinese,{bad}")).is_none());
        }
    }

    #[test]
    fn localized_header_skips_vertical_square_and_false_signature() {
        let request = model::art::header_for_locale(4_012_052_102, "schinese", true);
        let (slot, sources) = localized_art_sources(&request).unwrap();
        assert_eq!(slot, "header.jpg");
        assert_eq!(sources.len(), 2);
        fn fixture(width: u32, height: u32) -> BytesPoll {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbImage::new(width, height).write_to(&mut out, image::ImageFormat::Png).unwrap();
            BytesPoll::Ready { bytes: Bytes::from(out.into_inner()), mime: None, size: None }
        }
        let mut tried = Vec::new();
        let result = load_first_art(slot, &sources, |url| {
            tried.push(url.to_owned());
            Ok(if url == sources[0] { fixture(2, 3) } else { fixture(3, 2) })
        }).unwrap();
        assert_eq!(tried, sources);
        assert!(matches!(result, BytesPoll::Ready { bytes, .. } if accepts_artwork(slot, &bytes[..])));
        for (width, height) in [(2, 3), (3, 3)] {
            assert!(load_first_art(slot, &sources, |_| Ok(fixture(width, height))).is_err());
        }
        assert!(!accepts_artwork(slot, b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn localized_art_portrait_candidates_skip_wrong_shape_before_pregenerated_fallback() {
        let primary = "https://shared.akamai.steamstatic.com/store_item_assets/steam/apps/440/zh/library_capsule_schinese_2x.webp";
        let request = format!("{CACHED_ART_PREFIX}{primary}?aurora_art=schinese,en/library_600x900.jpg");
        let (slot, sources) = localized_art_sources(&request).unwrap();
        assert_eq!(slot, "library_600x900.jpg");
        assert!(sources.iter().all(|url| url.starts_with(CACHED_ART_PREFIX)));
        assert!(sources.iter().all(|url| !url.contains("/header")));
        assert!(sources[4].ends_with("/440/portrait.png?v=2"));
        assert!(sources[5].ends_with("/440/portrait.png?v=2"));

        fn fixture(width: u32, height: u32) -> BytesPoll {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbImage::new(width, height).write_to(&mut out, image::ImageFormat::Png).unwrap();
            BytesPoll::Ready { bytes: Bytes::from(out.into_inner()), mime: None, size: None }
        }
        let mut tried = Vec::new();
        let selected = load_first_art(slot, &sources, |url| {
            let i = tried.len();
            tried.push(url.to_owned());
            match i {
                0 => Ok(fixture(3, 2)), // localized body is actually wide
                1 => Ok(fixture(2, 2)), // English body is square
                4 => Ok(fixture(2, 3)), // modern pregenerated portrait succeeds
                _ => Err(LoadError::Loading("HTTP 404 fixture".into())),
            }
        }).unwrap();
        assert_eq!(tried, sources[..=4]);
        assert!(matches!(selected, BytesPoll::Ready { bytes, .. } if accepts_artwork(slot, &bytes[..])));
        assert!(load_first_art(slot, &sources, |_| Ok(fixture(3, 2))).is_err());
    }

    #[test]
    fn failed_cache_entries_stay_bounded_across_long_sessions() {
        let base = std::time::Instant::now();
        let mut map = HashMap::new();
        let mut oversize = OversizeCache::default();
        for i in 0..(MAX_FAILED_ENTRIES + 50) {
            let now = base + Duration::from_millis(i as u64);
            insert_cache_entry(
                &mut map,
                &mut oversize,
                format!("https://cdn.example/missing-{i}.jpg"),
                Entry::Failed { err: "HTTP 404".into(), at: now, disk_cached: false },
                now,
            );
        }
        assert!(map.len() <= MAX_FAILED_ENTRIES, "failed entries must stay capped, got {}", map.len());
        assert!(map.contains_key(&format!("https://cdn.example/missing-{}.jpg", MAX_FAILED_ENTRIES + 49)));
    }

    // Identical synthetic pixels share one CPU Arc. Each real loader texture
    // still has its own ID and is charged to the real byte/entry watermarks.
    struct StillPixels {
        uri_prefix: &'static str,
        pixels: Arc<egui::ColorImage>,
    }

    impl egui::load::ImageLoader for StillPixels {
        fn id(&self) -> &str { "w28-budget-fixture" }

        fn load(
            &self, _: &egui::Context, uri: &str, _: egui::load::SizeHint,
        ) -> egui::load::ImageLoadResult {
            if uri.starts_with(self.uri_prefix) {
                Ok(egui::load::ImagePoll::Ready { image: self.pixels.clone() })
            } else {
                Err(egui::load::LoadError::NotSupported)
            }
        }

        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { self.pixels.pixels.len() * 4 }
    }

    fn still_texture_fixture(
        uri_prefix: &'static str,
        size: [usize; 2],
    ) -> (egui::Context, Arc<UnloadUnused>) {
        let ctx = egui::Context::default();
        ctx.add_image_loader(Arc::new(StillPixels {
            uri_prefix,
            pixels: Arc::new(egui::ColorImage::filled(size, egui::Color32::WHITE)),
        }));
        install_bounded_texture_loader(&ctx);
        let cache = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())).unwrap();
        (ctx, cache)
    }

    fn w28_cache_fixture() -> (egui::Context, Arc<UnloadUnused>) {
        still_texture_fixture("fixture:w28/", [512, 128])
    }

    fn w28_fixture_texture(ctx: &egui::Context, uri: &str, options: egui::TextureOptions) -> egui::TextureId {
        match ctx.try_load_texture(uri, options, Default::default()).unwrap() {
            egui::load::TexturePoll::Ready { texture } => texture.id,
            _ => panic!("unexpected pending in synthetic pixels"),
        }
    }

    #[test]
    fn w28_still_lease_ages_out_when_not_drawn_and_never_pins_same_uri_replacement() {
        let (ctx, cache) = w28_cache_fixture();
        let a = "fixture:w28/A";
        let b = "fixture:w28/B";
        let now = std::time::Instant::now();
        let aid = w28_fixture_texture(&ctx, a, egui::TextureOptions::LINEAR);
        let bid = w28_fixture_texture(&ctx, b, egui::TextureOptions::LINEAR);
        let alt = w28_fixture_texture(&ctx, a, egui::TextureOptions::NEAREST);
        cache.sweep(0, now);
        cache.sweep(1, now + Duration::from_secs(1));

        assert!(!retain_linear_still_for_pass(&ctx, a, alt));
        assert!(!retain_linear_still_for_pass(&ctx, b, aid));
        assert!(retain_linear_still_for_pass(&ctx, a, aid));
        cache.sweep(2, now + Duration::from_secs(92));
        assert!(ctx.tex_manager().read().meta(aid).is_some());
        assert!(ctx.tex_manager().read().meta(bid).is_none());

        ctx.forget_image(a);
        let replacement = w28_fixture_texture(&ctx, a, egui::TextureOptions::LINEAR);
        assert_ne!(aid, replacement);
        assert!(!retain_linear_still_for_pass(&ctx, a, aid));
        assert!(retain_linear_still_for_pass(&ctx, a, replacement));
        ctx.forget_all_images();
        assert!(!retain_linear_still_for_pass(&ctx, a, replacement));
        assert_eq!(lock_unpoisoned(&cache.lru).len(), 0);
    }

    const SCROLL_ART: &str = "https://fixture.invalid/game/cover.webp?owner=one";
    struct ScrollPixels(std::sync::atomic::AtomicUsize);

    impl egui::load::ImageLoader for ScrollPixels {
        fn id(&self) -> &str { "w52-art-decode-scroll-fixture" }
        fn load(&self, _: &egui::Context, uri: &str, _: egui::SizeHint) -> egui::load::ImageLoadResult {
            let Some(cover) = crate::sized_images::scroll_cover(uri) else {
                return Err(LoadError::NotSupported);
            };
            self.0.fetch_add(1, Ordering::Relaxed);
            if cover.source != SCROLL_ART {
                return Err(LoadError::Loading("HTTP 404 fixture".into()));
            }
            if cover.w >= 192 {
                return Err(LoadError::Loading(ui::widgets::USE_ORIGINAL_IMAGE.into()));
            }
            if cover.w == 128 {
                return Ok(egui::load::ImagePoll::Pending { size: None });
            }
            Ok(egui::load::ImagePoll::Ready { image: Arc::new(egui::ColorImage::filled(
                [cover.w as usize, cover.h as usize], egui::Color32::WHITE,
            )) })
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    #[test]
    fn w52_scroll_texture_keeps_one_owner_and_never_masks_errors() {
        let ctx = egui::Context::default();
        let calls = Arc::new(ScrollPixels(Default::default()));
        ctx.add_image_loader(calls.clone());
        install_bounded_texture_loader(&ctx);
        let cache = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())).unwrap();
        let url = |source, w, h| ui::widgets::sized_url(source, egui::vec2(w, h), true);
        let old = url(SCROLL_ART, 96.0, 160.0);
        let smaller = url(SCROLL_ART, 64.0, 128.0);
        let larger = url(SCROLL_ART, 128.0, 192.0);
        let animated = url(SCROLL_ART, 192.0, 256.0);
        let changed = url("https://fixture.invalid/game/cover.webp?owner=two", 64.0, 128.0);
        let load = |uri: &str| cache.load(&ctx, uri, egui::TextureOptions::LINEAR, Default::default());
        let ready_id = |result: egui::load::TextureLoadResult| match result.unwrap() {
            egui::load::TexturePoll::Ready { texture } => texture.id,
            _ => panic!("expected a live texture"),
        };

        let id = ready_id(load(&old));
        let bytes = cache.byte_size();
        assert_eq!(ready_id(load(&smaller)), id);
        assert_eq!(calls.0.load(Ordering::Relaxed), 1, "prior size key needed a second request");
        assert_eq!(cache.byte_size(), bytes, "reverse scaling must not allocate a second handle");
        assert_eq!(ready_id(load(&larger)), id, "keep drawing while the true larger size is pending");
        assert_eq!(calls.0.load(Ordering::Relaxed), 2);
        assert!(retain_linear_still_for_pass(&ctx, &larger, id));
        assert!(!retain_linear_still_for_pass(&ctx, &changed, id));
        assert!(matches!(load(&changed), Err(LoadError::Loading(reason)) if reason.starts_with("HTTP 404")));
        assert!(matches!(load(&animated), Err(LoadError::Loading(reason)) if reason == ui::widgets::USE_ORIGINAL_IMAGE));
        assert_eq!(lock_unpoisoned(&cache.lru).handle_count(), 1);
        ctx.forget_all_images();
        assert!(!retain_linear_still_for_pass(&ctx, &smaller, id));
        assert_eq!(cache.byte_size(), 0);
    }

    #[test]
    fn m29i_cover_texture_queries_are_source_bounded_and_retire_real_owners() {
        let ctx = egui::Context::default();
        let calls = Arc::new(ScrollPixels(Default::default()));
        ctx.add_image_loader(calls.clone());
        install_bounded_texture_loader(&ctx);
        let cache = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())).unwrap();
        let url = |source: &str, w, h| ui::widgets::sized_url(source, egui::vec2(w, h), true);
        let old = url(SCROLL_ART, 96.0, 160.0);
        let smaller = url(SCROLL_ART, 64.0, 128.0);
        let larger = url(SCROLL_ART, 128.0, 192.0);
        let animated = url(SCROLL_ART, 192.0, 256.0);
        let foreign = url("https://fixture.invalid/game/cover.webp?owner=two", 64.0, 128.0);
        let load = |uri: &str| cache.load(&ctx, uri, egui::TextureOptions::LINEAR, Default::default());
        let ready_id = |result: egui::load::TextureLoadResult| match result.unwrap() {
            egui::load::TexturePoll::Ready { texture } => texture.id,
            _ => panic!("expected a live texture"),
        };
        // Real texture-manager metadata, entirely synthetic 1-pixel images.
        let mut handles = Vec::new();
        let now = std::time::Instant::now();
        for n in 0..256 {
            let source = format!("https://fixture.invalid/unrelated/{n}.png");
            let uri = url(&source, 64.0, 128.0);
            let handle = ctx.load_texture(uri.clone(), egui::ColorImage::filled([1, 1], egui::Color32::WHITE),
                egui::TextureOptions::LINEAR);
            lock_unpoisoned(&cache.lru).touch_ready(&uri, now, egui::TextureOptions::LINEAR, handle.id());
            handles.push(handle);
        }
        let id = ready_id(load(&old));
        let visits = || lock_unpoisoned(&cache.lru).used.take_candidate_visits();
        assert_eq!(visits(), 0);
        assert_eq!(ready_id(load(&old)), id);
        assert_eq!(visits(), 0);
        assert_eq!(ready_id(load(&smaller)), id);
        assert_eq!(visits(), 1);
        assert_eq!(ready_id(load(&larger)), id, "Pending bridges from old bucket");
        assert_eq!(visits(), 2, "sufficient lookup and Pending fallback each visit one real owner");
        assert!(matches!(load(&animated), Err(LoadError::Loading(reason)) if reason == ui::widgets::USE_ORIGINAL_IMAGE));
        assert_eq!(visits(), 1);
        assert!(matches!(load(&foreign), Err(LoadError::Loading(reason)) if reason.starts_with("HTTP 404")));
        assert_eq!(visits(), 0);
        assert_eq!(calls.0.load(Ordering::Relaxed), 4);

        // Competing owner of a genuinely different size. Confirm both smallest
        // sufficient and largest Pending-fallback rankings are unchanged.
        let newer = ctx.load_texture(larger.clone(),
            egui::ColorImage::filled([128, 192], egui::Color32::WHITE), egui::TextureOptions::LINEAR);
        lock_unpoisoned(&cache.lru).touch_ready(&larger, now, egui::TextureOptions::LINEAR, newer.id());
        let cover = crate::sized_images::scroll_cover(&smaller).unwrap();
        assert_eq!(cache.borrow_scroll_cover(&ctx, &smaller, cover, true).unwrap().id, id);
        assert_eq!(visits(), 2);
        assert_eq!(cache.borrow_scroll_cover(&ctx, &smaller, cover, false).unwrap().id, newer.id());
        assert_eq!(visits(), 2);
        cache.forget(&larger);
        assert!(ctx.tex_manager().read().meta(newer.id()).is_some(), "external handle intentionally remains");
        assert_eq!(cache.borrow_scroll_cover(&ctx, &smaller, cover, false).unwrap().id, id);
        assert_eq!(visits(), 1);
        cache.forget(&old);
        assert!(cache.borrow_scroll_cover(&ctx, &smaller, cover, true).is_none());
        assert_eq!(visits(), 0);
        let recycle = ctx.load_texture(larger.clone(),
            egui::ColorImage::filled([128, 192], egui::Color32::WHITE), egui::TextureOptions::LINEAR);
        lock_unpoisoned(&cache.lru).touch_ready(&larger, now, egui::TextureOptions::LINEAR, recycle.id());
        let recycle_id = recycle.id();
        drop(recycle);
        let manager = ctx.tex_manager();
        lock_unpoisoned(&cache.lru).prune_released(&manager.read());
        assert!(manager.read().meta(recycle_id).is_none());
        assert!(cache.borrow_scroll_cover(&ctx, &smaller, cover, true).is_none());
        assert_eq!(visits(), 0);

        // An index hit must not grant a retired opaque registration access.
        let retired = "file:///aurora-local-art/ff00ef00ff00ef00ff00ef00ff00ef00.png";
        assert!(!crate::local_art::is_registered_uri(retired));
        let retired_big = url(retired, 96.0, 192.0);
        let retired_small = url(retired, 64.0, 128.0);
        let opaque = ctx.load_texture(retired_big.clone(),
            egui::ColorImage::filled([96, 192], egui::Color32::WHITE), egui::TextureOptions::LINEAR);
        lock_unpoisoned(&cache.lru).touch_ready(&retired_big, now, egui::TextureOptions::LINEAR, opaque.id());
        assert!(matches!(load(&retired_small), Err(LoadError::Loading(reason)) if reason == "local artwork registration retired"));
        assert_eq!(visits(), 0);
        cache.forget_all();
        assert_eq!(lock_unpoisoned(&cache.lru).used.len(), 0);
        assert!(cache.borrow_scroll_cover(&ctx, &smaller, cover, true).is_none());
        assert_eq!(visits(), 0);
    }

    // Share one CPU raster across five synthetic texture references. egui
    // still records the real per-handle texture cost; no GPU or I/O involved.
    struct ScrollPressurePixels {
        covers: Arc<AtomicUsize>,
        full: Arc<egui::ColorImage>,
        almost: Arc<egui::ColorImage>,
    }

    impl egui::load::ImageLoader for ScrollPressurePixels {
        fn id(&self) -> &str { "m25a-scroll-pressure" }
        fn load(&self, _: &egui::Context, uri: &str, _: egui::SizeHint) -> egui::load::ImageLoadResult {
            let image = match uri.strip_prefix("fixture:thumb-pressure/") {
                Some("almost") => self.almost.clone(),
                Some(_) => self.full.clone(),
                None => {
                    let cover = crate::sized_images::scroll_cover(uri).ok_or(LoadError::NotSupported)?;
                    if cover.source != SCROLL_ART {
                        return Err(LoadError::NotSupported);
                    }
                    self.covers.fetch_add(1, Ordering::Relaxed);
                    Arc::new(egui::ColorImage::filled(
                        [cover.w as usize, cover.h as usize], egui::Color32::WHITE,
                    ))
                }
            };
            Ok(egui::load::ImagePoll::Ready { image })
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    fn scroll_pressure_fixture() -> (egui::Context, Arc<UnloadUnused>, Arc<AtomicUsize>) {
        let ctx = egui::Context::default();
        let covers = Arc::new(AtomicUsize::default());
        ctx.add_image_loader(Arc::new(ScrollPressurePixels {
            covers: covers.clone(),
            full: Arc::new(egui::ColorImage::filled([2048, 2048], egui::Color32::WHITE)),
            almost: Arc::new(egui::ColorImage::filled([2048, 2024], egui::Color32::WHITE)),
        }));
        install_bounded_texture_loader(&ctx);
        let cache = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())).unwrap();
        for n in 0..5 {
            w28_fixture_texture(&ctx, &format!("fixture:thumb-pressure/{n}"), egui::TextureOptions::LINEAR);
        }
        w28_fixture_texture(&ctx, "fixture:thumb-pressure/almost", egui::TextureOptions::LINEAR);
        assert_eq!(cache.byte_size(), MAX_TEXTURE_BYTES - 192 * 1024);
        (ctx, cache, covers)
    }

    #[test]
    fn m25a_scroll_reversal_bridges_budget_pressure_without_another_texture() {
        let (ctx, cache, covers) = scroll_pressure_fixture();
        let small = ui::widgets::sized_url(SCROLL_ART, egui::vec2(96.0, 160.0), true);
        let big = ui::widgets::sized_url(SCROLL_ART, egui::vec2(176.0, 256.0), true);
        let old = w28_fixture_texture(&ctx, &small, egui::TextureOptions::LINEAR);
        let occupied = cache.byte_size();
        let zoomed = w28_fixture_texture(&ctx, &big, egui::TextureOptions::LINEAR);
        eprintln!("zoom_peak_bytes={} old_id_reused={}", cache.byte_size(), zoomed == old);
        assert_eq!(zoomed, old);
        assert_eq!(cache.byte_size(), occupied);
        assert!(occupied <= MAX_TEXTURE_BYTES);
        assert_eq!(covers.load(Ordering::Relaxed), 2, "once per size lookup, no alias decode");

        let now = std::time::Instant::now();
        cache.sweep(0, now);
        assert_eq!(w28_fixture_texture(&ctx, &small, egui::TextureOptions::LINEAR), old);
        eprintln!("cover_image_lookups_after_reversal={}", covers.load(Ordering::Relaxed));
        assert_eq!(covers.load(Ordering::Relaxed), 2, "reversal hits retained cover");
        assert_eq!(w28_fixture_texture(&ctx, &big, egui::TextureOptions::LINEAR), old);
        cache.sweep(1, now + LOAD_RETRY); // inactive fillers yield to this visible URI
        let replacement = w28_fixture_texture(&ctx, &big, egui::TextureOptions::LINEAR);
        assert_ne!(old, replacement);
        assert!(ctx.tex_manager().read().meta(old).is_some(), "current pass bridge was pinned");
        assert!(cache.byte_size() <= MAX_TEXTURE_BYTES);
    }

    #[test]
    fn m25a_retired_cover_keeps_charging_external_ref_and_pending_frame_free() {
        let (ctx, cache, _) = scroll_pressure_fixture();
        let small = ui::widgets::sized_url(SCROLL_ART, egui::vec2(96.0, 160.0), true);
        let big = ui::widgets::sized_url(SCROLL_ART, egui::vec2(176.0, 256.0), true);
        let old = w28_fixture_texture(&ctx, &small, egui::TextureOptions::LINEAR);
        let manager = ctx.tex_manager();
        manager.write().retain(old);
        cache.forget(&small);
        assert!(manager.read().meta(old).is_some());
        let pending = || matches!(
            cache.load(&ctx, &big, egui::TextureOptions::LINEAR, Default::default()).unwrap(),
            egui::load::TexturePoll::Pending { .. }
        );
        assert!(pending(), "live external reference still pays despite owner eviction");
        manager.write().free(old);
        assert!(manager.read().meta(old).is_none());
        assert!(pending(), "same-pass free still queued in TextureManager delta");

        let now = std::time::Instant::now();
        cache.sweep(0, now);
        let mut delta = manager.write().take_delta();
        assert!(delta.free.contains(&old));
        delta.clear(); // the headless fixture intentionally consumes, not paints, this frame
        let replacement = w28_fixture_texture(&ctx, &big, egui::TextureOptions::LINEAR);
        assert_ne!(old, replacement);
        assert!(cache.byte_size() <= MAX_TEXTURE_BYTES);
    }


    fn w53_seed_scroll_owner(
        ctx: &egui::Context,
        cache: &UnloadUnused,
        n: usize,
        pixels: &Arc<egui::ColorImage>,
        keep: bool,
    ) -> (egui::TextureId, Option<egui::TextureHandle>) {
        // Use genuine manager allocations, sharing CPU pixels only. Distinct
        // owned handles still pay their full actual renderer footprint.
        let uri = format!("https://fixture.invalid/m32i/{n}.png#sir-fit=cover,96x160");
        let handle = ctx.load_texture(uri.clone(), egui::ImageData::Color(pixels.clone()),
            egui::TextureOptions::LINEAR);
        let id = handle.id();
        let external = keep.then(|| handle.clone());
        lock_unpoisoned(&cache.scroll).live.insert(uri.clone(), ScrollTexture {
            handle,
            source_size: egui::vec2(pixels.size[0] as f32, pixels.size[1] as f32),
        });
        lock_unpoisoned(&cache.lru).touch_ready(&uri, std::time::Instant::now(),
            egui::TextureOptions::LINEAR, id);
        (id, external)
    }

    #[test]
    fn w53_scroll_sweep_retired_frees_next_pass_and_accounts_external_refs() {
        use egui::load::TexturePoll;
        // Exercise entry and byte pressure independently, at the production caps.
        for (size, count) in [([1, 1], MAX_TEXTURE_ENTRIES), ([2048, 2048], 6)] {
            let ctx = egui::Context::default();
            ctx.add_image_loader(Arc::new(ScrollPixels(Default::default())));
            install_bounded_texture_loader(&ctx);
            let cache = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())).unwrap();
            let pixels = Arc::new(egui::ColorImage::filled(size, egui::Color32::WHITE));
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut ids = Vec::new();
            let mut external = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                if ids.is_empty() {
                    for n in 0..count {
                        let (id, keep) = w53_seed_scroll_owner(ui.ctx(), &cache, n, &pixels, n == 0);
                        ids.push(id);
                        if keep.is_some() { external = keep; }
                    }
                }
            });
            textures.finish(&mut out);
            assert_eq!(cache.byte_size(), count * size[0] * size[1] * 4);
            assert_eq!(lock_unpoisoned(&cache.lru).handle_count(), count);

            let new_uri = ui::widgets::sized_url(SCROLL_ART, egui::vec2(96.0, 160.0), true);
            let mut denied = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                denied = Some(ui.ctx().try_load_texture(&new_uri, egui::TextureOptions::LINEAR,
                    Default::default()));
            });
            textures.finish(&mut out);
            assert!(matches!(denied, Some(Ok(TexturePoll::Pending { size: Some(_) }))));
            assert!(textures.image(ids[0]).is_some(), "external reference still lives");
            assert!(textures.image(ids[1]).is_none(), "sweep queues and renderer consumes the free");
            {
                let scroll = lock_unpoisoned(&cache.scroll);
                assert!(scroll.retired[&ids[0]].released_on.is_none());
                assert!(scroll.retired[&ids[1]].released_on.is_some(), "stamp in evicting pass");
            }

            let mut admitted = None;
            let mut out = ctx.run_ui(Default::default(), |ui| {
                admitted = Some(ui.ctx().try_load_texture(&new_uri, egui::TextureOptions::LINEAR,
                    Default::default()));
            });
            textures.finish(&mut out);
            let Some(Ok(TexturePoll::Ready { texture })) = admitted else {
                panic!("previous pass frees must not block the very next visible upload")
            };
            assert_eq!(textures.image(texture.id).unwrap().pixels[0], egui::Color32::WHITE);
            assert!(ctx.tex_manager().read().meta(ids[0]).is_some());
            drop(external.take());
            let mut out = ctx.run_ui(Default::default(), |_| {});
            textures.finish(&mut out);
            assert!(textures.image(ids[0]).is_none());
        }

        // Freshly retired but externally retained covers can alone push a
        // below-low-water live list over entry capacity. No pressure request
        // is needed: high-water sweep sees the shared footprint itself.
        let ctx = egui::Context::default();
        install_bounded_texture_loader(&ctx);
        let cache = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())).unwrap();
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut external = Vec::new();
        let mut oldest_owned = None;
        let pixels = Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::WHITE));
        const KEPT: usize = 100;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            if external.is_empty() {
                for n in 0..MAX_TEXTURE_ENTRIES + 1 {
                    let (id, keep) = w53_seed_scroll_owner(ui.ctx(), &cache, n, &pixels, n < KEPT);
                    if let Some(keep) = keep { external.push(keep); }
                    if n == KEPT { oldest_owned = Some(id); }
                }
            }
        });
        textures.finish(&mut out);
        for n in 0..KEPT {
            cache.forget(&format!("https://fixture.invalid/m32i/{n}.png#sir-fit=cover,96x160"));
        }
        assert!(lock_unpoisoned(&cache.lru).handle_count() < TARGET_TEXTURE_ENTRIES);
        let mut out = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut out);
        assert_eq!(lock_unpoisoned(&cache.lru).handle_count() + KEPT, TARGET_TEXTURE_ENTRIES);
        assert!(textures.image(oldest_owned.unwrap()).is_none());
        assert!(external.iter().all(|handle| textures.image(handle.id()).is_some()));
        drop(external);
        let mut out = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut out);
    }

    #[test]
    fn w53_scroll_existing_raster_pressure_avoids_duplicate_decode() {
        use egui::load::{ImagePoll, TexturePoll};
        const SOURCE: &str = "https://fixture.invalid/w53-m32i/decoded-owner.png";
        let ctx = egui::Context::default();
        let loader = crate::sized_images::SizedLoader::shared();
        ctx.add_image_loader(loader.clone());
        let mut png = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            176, 256, image::Rgba([17, 43, 231, 255]),
        )).write_to(&mut png, image::ImageFormat::Png).unwrap();
        ctx.include_bytes(SOURCE, png.into_inner());
        install_bounded_texture_loader(&ctx);
        let cache = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())).unwrap();
        let owner = ui::widgets::sized_url(SOURCE, egui::vec2(176.0, 256.0), true);
        let request = ui::widgets::sized_url(SOURCE, egui::vec2(96.0, 160.0), true);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            match ctx.try_load_image(&owner, Default::default()).unwrap() {
                ImagePoll::Ready { .. } => break,
                ImagePoll::Pending { .. } => {
                    assert!(std::time::Instant::now() < deadline, "offline owner decode timed out");
                    std::thread::sleep(Duration::from_millis(3));
                }
            }
        }
        let mut textures = crate::test_textures::FrameTextures::default();
        let tiny = Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::WHITE));
        let mut staged = false;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            if !staged {
                for n in 0..MAX_TEXTURE_ENTRIES {
                    let _ = w53_seed_scroll_owner(ui.ctx(), &cache, n, &tiny, false);
                }
                staged = true;
            }
        });
        textures.finish(&mut out);
        assert_eq!(crate::sized_images::existing_scroll_raster(
            crate::sized_images::scroll_cover(&request).unwrap(), &request), Some(owner.clone()));

        let mut result = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            result = Some(ui.ctx().try_load_texture(&request, egui::TextureOptions::LINEAR,
                Default::default()));
        });
        textures.finish(&mut out);
        assert!(matches!(result, Some(Ok(TexturePoll::Pending { size: Some(_) }))));
        assert!(!loader.test_has_entry(&request), "no probe, queue or second raster for the alias");
        assert!(loader.test_is_ready(&owner), "retain the unpaid, decoded owner");

        let mut out = ctx.run_ui(Default::default(), |ui| {
            result = Some(ui.ctx().try_load_texture(&request, egui::TextureOptions::LINEAR,
                Default::default()));
        });
        textures.finish(&mut out);
        let Some(Ok(TexturePoll::Ready { texture })) = result else {
            panic!("existing raster must upload under its owner after sweep")
        };
        assert_eq!(textures.image(texture.id).unwrap().pixels[0],
            egui::Color32::from_rgb(17, 43, 231));
        assert_eq!(ctx.tex_manager().read().meta(texture.id).unwrap().name, owner);
        assert!(!loader.test_has_entry(&request));
        ctx.forget_image(&owner);
        ctx.forget_image(SOURCE);
        let mut out = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut out);
        assert!(textures.image(texture.id).is_none());
    }

    #[test]
    fn w53_scroll_stale_exact_id_yields_to_a_live_same_source_bucket() {
        let ctx = egui::Context::default();
        install_bounded_texture_loader(&ctx);
        let cache = ctx.data(|d| d.get_temp::<Arc<UnloadUnused>>(bounded_texture_loader_key())).unwrap();
        let owner = ui::widgets::sized_url(SCROLL_ART, egui::vec2(176.0, 256.0), true);
        let request = ui::widgets::sized_url(SCROLL_ART, egui::vec2(96.0, 160.0), true);
        let mut textures = crate::test_textures::FrameTextures::default();
        let mut borrowed = None;
        let mut real = None;
        let mut out = ctx.run_ui(Default::default(), |ui| {
            let ctx = ui.ctx();
            let now = std::time::Instant::now();
            let gone = ctx.load_texture(request.clone(),
                egui::ColorImage::filled([96, 160], egui::Color32::BLACK), egui::TextureOptions::LINEAR);
            let live = ctx.load_texture(owner.clone(),
                egui::ColorImage::filled([176, 256], egui::Color32::WHITE), egui::TextureOptions::LINEAR);
            {
                let mut lru = lock_unpoisoned(&cache.lru);
                lru.touch_ready(&request, now, egui::TextureOptions::LINEAR, gone.id());
                lru.touch_ready(&owner, now, egui::TextureOptions::LINEAR, live.id());
            }
            drop(gone); // metadata vanishes before LRU pruning
            borrowed = cache.borrow_scroll_cover(ctx, &request,
                crate::sized_images::scroll_cover(&request).unwrap(), true).map(|texture| texture.id);
            real = Some(live);
        });
        textures.finish(&mut out);
        assert_eq!(borrowed, real.as_ref().map(|handle| handle.id()));
        assert!(textures.image(real.as_ref().unwrap().id()).is_some());
        drop(real.take());
        let mut out = ctx.run_ui(Default::default(), |_| {});
        textures.finish(&mut out);
    }

    #[test]
    fn w36_option_variants_count_real_handles_and_preserve_current_pass() {
        // Keep byte pressure below the ceiling; only distinct option handles
        // trigger the entry budget. This fixture owns the same URI namespace
        // that the real bounded loader requests, without a network loader.
        const PREFIX: &str = "fixture:w36/";
        let (ctx, cache) = still_texture_fixture(PREFIX, [1, 1]);
        let names: Vec<_> = (0..=MAX_TEXTURE_ENTRIES / 2)
            .map(|n| format!("{PREFIX}{n}"))
            .collect();
        let ids: Vec<_> = names.iter().map(|uri| [
            w28_fixture_texture(&ctx, uri, egui::TextureOptions::LINEAR),
            w28_fixture_texture(&ctx, uri, egui::TextureOptions::NEAREST),
        ]).collect();
        assert!(ids.iter().all(|[linear, nearest]| linear != nearest));
        assert!(cache.inner.byte_size() < MAX_TEXTURE_BYTES);
        assert_eq!(lock_unpoisoned(&cache.lru).len(), names.len());
        assert_eq!(lock_unpoisoned(&cache.lru).handle_count(), names.len() * 2);
        assert!(lock_unpoisoned(&cache.lru).handle_count() > MAX_TEXTURE_ENTRIES);
        let now = std::time::Instant::now();
        cache.sweep(0, now);
        {
            let manager = ctx.tex_manager();
            let manager = manager.read();
            assert!(ids.iter().flatten().all(|&id| manager.meta(id).is_some()),
                "budget may not evict any variant used in the current pass");
        }
        assert!(retain_linear_still_for_pass(&ctx, &names[0], ids[0][0]));
        cache.sweep(1, now + Duration::from_millis(10));
        assert!(lock_unpoisoned(&cache.lru).handle_count()<=TARGET_TEXTURE_ENTRIES);
        assert!(ctx.tex_manager().read().meta(ids[0][0]).is_some());
        assert!(ctx.tex_manager().read().meta(ids[1][0]).is_none());
        assert!(ctx.tex_manager().read().meta(ids[1][1]).is_none());
    }

    #[test]
    fn w40_pressure_snapshot_sums_only_live_exact_option_handles() {
        const PREFIX: &str = "fixture:w40/";
        let (ctx, cache) = still_texture_fixture(PREFIX, [8, 8]);
        let a = "fixture:w40/A";
        let b = "fixture:w40/B";
        let linear = w28_fixture_texture(&ctx, a, egui::TextureOptions::LINEAR);
        let nearest = w28_fixture_texture(&ctx, a, egui::TextureOptions::NEAREST);
        let other = w28_fixture_texture(&ctx, b, egui::TextureOptions::LINEAR);
        assert_ne!(linear, nearest);
        let measured = cache.inner.byte_size();
        let manager = ctx.tex_manager();
        let manager = manager.read();
        let lru = lock_unpoisoned(&cache.lru);
        let costs = lru.reconciled_costs(&manager, measured).unwrap();
        assert_eq!(costs[a], manager.meta(linear).unwrap().bytes_used()
            + manager.meta(nearest).unwrap().bytes_used());
        assert_eq!(costs[b], manager.meta(other).unwrap().bytes_used());
        assert!(lru.reconciled_costs(&manager, measured + 1).is_none());
        assert!(lru.lru_candidates(0).is_empty(), "snapshot does not unpin painted textures");
    }

    #[test]
    fn w28_still_lease_shares_96mib_and_384_entry_eviction() {
        let (ctx, cache) = w28_cache_fixture();
        let now = std::time::Instant::now();
        let uris: Vec<_> = (0..=MAX_TEXTURE_ENTRIES).map(|n| format!("fixture:w28/{n}")).collect();
        let ids: Vec<_> = uris.iter().map(|u|
            w28_fixture_texture(&ctx, u, egui::TextureOptions::LINEAR)).collect();

        // 385 * 256 KiB stresses both production high watermarks together.
        assert!(cache.inner.byte_size() > MAX_TEXTURE_BYTES);
        assert!(lock_unpoisoned(&cache.lru).len() > MAX_TEXTURE_ENTRIES);
        cache.sweep(0, now);
        assert!(retain_linear_still_for_pass(&ctx, &uris[0], ids[0]));
        cache.sweep(1, now + Duration::from_millis(10));
        assert!(cache.inner.byte_size() <= TARGET_TEXTURE_BYTES);
        assert!(lock_unpoisoned(&cache.lru).len() <= TARGET_TEXTURE_ENTRIES);
        assert!(ctx.tex_manager().read().meta(ids[0]).is_some(), "oldest but actually drawn");
        assert!(ctx.tex_manager().read().meta(ids[1]).is_none(), "true unused LRU");
        assert!(!retain_linear_still_for_pass(&ctx, &uris[1], ids[1]));
    }

    #[test]
    fn texture_lru_protects_active_pass_and_evicts_oldest_unused() {
        let base = std::time::Instant::now();
        let mut lru = TextureLru::default();

        // Pass 0: draw cover-a and cover-b.
        lru.touch("cover-a", base);
        lru.touch("cover-b", base + Duration::from_millis(5));
        let (active0, stale0) = lru.finish_pass_and_take_expired(base + Duration::from_millis(16), 0, UNUSED_FOR);
        assert!(stale0.is_empty());
        assert!(lru.lru_candidates(active0).is_empty(), "textures used in current pass must not be evicted");

        // Pass 1 (1s later): only cover-b is drawn; cover-a is off-screen.
        let t1 = base + Duration::from_secs(1);
        lru.touch("cover-b", t1);
        let (active1, stale1) = lru.finish_pass_and_take_expired(t1, 1, UNUSED_FOR);
        assert!(stale1.is_empty());
        assert_eq!(lru.lru_candidates(active1), vec!["cover-a".to_string()]);

        // Pass 2 (after UNUSED_FOR): cover-a expires, cover-b is drawn again and stays live.
        let t2 = base + UNUSED_FOR + Duration::from_secs(1);
        lru.touch("cover-b", t2);
        let (active2, stale2) = lru.finish_pass_and_take_expired(t2, 2, UNUSED_FOR);
        assert_eq!(stale2, vec!["cover-a".to_string()]);
        assert_eq!(lru.len(), 1);
        assert!(lru.lru_candidates(active2).is_empty());

        // Explicit forget removes cleanly without leaving stale tracking entries.
        assert!(lru.remove("cover-b"));
        assert!(!lru.remove("cover-b"));
        assert_eq!(lru.len(), 0);
    }

    #[test]
    fn texture_lru_survives_qam_open_beyond_5s_and_expires_after_90s() {
        assert_eq!(UNUSED_FOR, Duration::from_secs(90));
        assert!(MAX_TEXTURE_BYTES >= 64 * 1024 * 1024 && MAX_TEXTURE_BYTES <= 96 * 1024 * 1024);
        assert!(TARGET_TEXTURE_BYTES < MAX_TEXTURE_BYTES);
        assert!(TARGET_TEXTURE_ENTRIES < MAX_TEXTURE_ENTRIES);

        let base = std::time::Instant::now();
        let mut lru = TextureLru::default();
        lru.touch("cover-1", base);
        lru.touch("cover-2", base + Duration::from_millis(10));
        let (_, stale0) = lru.finish_pass_and_take_expired(base + Duration::from_millis(16), 0, UNUSED_FOR);
        assert!(stale0.is_empty());

        // Simulating QAM / Menu open for 10s, 30s, 60s, and 89s: no cover eviction thrash.
        for (pass, secs) in [(1, 10), (2, 30), (3, 60), (4, 89)] {
            let (_, stale) = lru.finish_pass_and_take_expired(base + Duration::from_secs(secs), pass, UNUSED_FOR);
            assert!(stale.is_empty(), "covers must not be evicted after {secs}s idle");
            assert_eq!(lru.len(), 2);
        }

        // After 91s (> UNUSED_FOR), idle covers expire cleanly.
        let (_, stale_after) = lru.finish_pass_and_take_expired(base + Duration::from_secs(91), 5, UNUSED_FOR);
        assert_eq!(stale_after.len(), 2);
        assert_eq!(lru.len(), 0);
    }

    #[test]
    fn trim_for_game_launch_clears_texture_lru_loader() {
        let ctx = egui::Context::default();
        let loader = Arc::new(UnloadUnused::default());
        loader.lru.lock().unwrap().touch("cover-a", std::time::Instant::now());
        loader.lru.lock().unwrap().touch("cover-b", std::time::Instant::now());
        assert_eq!(loader.lru.lock().unwrap().len(), 2);

        ctx.add_texture_loader(loader.clone());
        ImageCache::trim_for_game_launch(&ctx);
        assert_eq!(loader.lru.lock().unwrap().len(), 0);
        assert!(loader.last_sweep.lock().unwrap().is_none());
        // Repeated trim calls are safe and idempotent.
        ImageCache::trim_for_game_launch(&ctx);
        assert_eq!(loader.lru.lock().unwrap().len(), 0);
    }

    #[test]
    fn ready_and_failed_eviction_is_deterministic_with_equal_timestamps() {
        let same_time = std::time::Instant::now();
        let mut ready_map = HashMap::new();
        for name in ["d.png", "b.png", "e.png", "a.png", "c.png"] {
            ready_map.insert(
                format!("https://cdn.example/{name}"),
                Entry::Ready(Bytes::from(vec![0u8; 100]), None, same_time, ArtworkHeader::default()),
            );
        }
        // Cap 400 -> trims to <= 200 bytes (2 entries), preserving keep_uri (a.png) and lexicographically
        // newest tie-broken URI (e.png) while deterministically evicting b.png, c.png, d.png first.
        evict_ready_lru(&mut ready_map, Some("https://cdn.example/a.png"), 400, 100);
        assert!(ready_map.contains_key("https://cdn.example/a.png"));
        assert!(ready_map.contains_key("https://cdn.example/e.png"));
        assert!(!ready_map.contains_key("https://cdn.example/b.png"));
        assert!(!ready_map.contains_key("https://cdn.example/c.png"));
        assert!(!ready_map.contains_key("https://cdn.example/d.png"));

        // Failed cache eviction with identical timestamps deterministically drops lexicographically earliest keys.
        let mut failed_map = HashMap::new();
        for i in 0..MAX_FAILED_ENTRIES {
            failed_map.insert(
                format!("https://cdn.example/f-{i:05}.jpg"),
                Entry::Failed { err: "HTTP 404".into(), at: same_time, disk_cached: false },
            );
        }
        insert_cache_entry(
            &mut failed_map,
            &mut OversizeCache::default(),
            "https://cdn.example/f-99999.jpg".into(),
            Entry::Failed { err: "HTTP 404".into(), at: same_time, disk_cached: false },
            same_time,
        );
        assert!(failed_map.len() <= MAX_FAILED_ENTRIES);
        assert!(!failed_map.contains_key("https://cdn.example/f-00000.jpg"));
        assert!(failed_map.contains_key("https://cdn.example/f-99999.jpg"));
    }

    #[test]
    fn texture_lru_eviction_is_deterministic_with_identical_timestamps() {
        let same_time = std::time::Instant::now();
        let mut lru = TextureLru::default();

        // Touch in a specific order with the exact same Instant in pass 0.
        lru.touch("cover-z", same_time);
        lru.touch("cover-a", same_time);
        lru.touch("cover-m", same_time);
        let (_, stale0) = lru.finish_pass_and_take_expired(same_time, 0, UNUSED_FOR);
        assert!(stale0.is_empty());

        // Pass 1: none of the three are touched; candidates must follow exact FIFO touch sequence.
        let (active1, stale1) = lru.finish_pass_and_take_expired(same_time + Duration::from_secs(1), 1, UNUSED_FOR);
        assert!(stale1.is_empty());
        assert_eq!(
            lru.lru_candidates(active1),
            vec!["cover-z".to_string(), "cover-a".to_string(), "cover-m".to_string()]
        );

        // Re-touching cover-z during pass 2 protects it in pass 2 and moves it to the end in pass 3.
        lru.touch("cover-z", same_time + Duration::from_secs(1));
        let (active2, _) = lru.finish_pass_and_take_expired(same_time + Duration::from_secs(2), 2, UNUSED_FOR);
        assert_eq!(
            lru.lru_candidates(active2),
            vec!["cover-a".to_string(), "cover-m".to_string()]
        );
        let (active3, _) = lru.finish_pass_and_take_expired(same_time + Duration::from_secs(3), 3, UNUSED_FOR);
        assert_eq!(
            lru.lru_candidates(active3),
            vec!["cover-a".to_string(), "cover-m".to_string(), "cover-z".to_string()]
        );
    }

    #[test]
    fn ui_w14_old_same_uri_cannot_publish_amid_replacement_or_cancel() {
        // In-memory fake destination/commit: no HTTP, disk, or real cache.
        let live: LiveLoads = Default::default();
        let path = PathBuf::from("ui-w14-fake-cache-generation");
        let a = FetchTicket::register(&live, "https://example.test/picture", Some(path.clone()));
        assert!(a.active());
        lock_unpoisoned(&live).clear();
        let b = FetchTicket::register(&live, "https://example.test/picture", Some(path.clone()));
        assert!(!a.active());
        let mut published = 0;
        assert_eq!(a.commit_disk(&path, || published = 1), None);
        assert_eq!(b.commit_disk(&path, || published = 2), Some(()));
        assert_eq!(published, 2);
        drop(a);
        assert!(b.active());

        // A second desktop context shares the disk path, but not visible bytes.
        let overlay: LiveLoads = Default::default();
        let c = FetchTicket::register(&overlay, "https://example.test/picture", Some(path.clone()));
        assert!(b.active());
        assert_eq!(b.commit_disk(&path, || published = 3), None);
        assert_eq!(c.commit_disk(&path, || published = 4), Some(()));
        assert_eq!(published, 4);
    }

    #[test]
    fn m48y_evicted_ready_generation_cannot_lend_stale_cover_or_overwrite_same_url() {
        fn png(color: [u8; 3]) -> Bytes {
            let mut out = std::io::Cursor::new(Vec::new());
            image::RgbImage::from_pixel(3, 5, image::Rgb(color))
                .write_to(&mut out, image::ImageFormat::Png).unwrap();
            Bytes::from(out.into_inner())
        }
        let uri = "https://example.invalid/m48y-cover-evict";
        let cached = format!("{CACHED_ART_PREFIX}{uri}");
        let fallback = "https://example.invalid/m48y-cover-evict-fallback";
        let path = std::env::temp_dir().join("m48y-cover-evict-synthetic-owner");
        let old_bytes = png([240, 20, 30]);
        let replacement = png([10, 210, 35]);
        let cached_bytes = png([15, 60, 230]);
        let mut initial = HashMap::new();
        let now = std::time::Instant::now();
        initial.insert(uri.into(), Entry::Ready(old_bytes.clone(), None, now,
            ArtworkHeader::inspect(&old_bytes)));
        initial.insert(cached.clone(), Entry::Ready(cached_bytes.clone(), None, now,
            ArtworkHeader::inspect(&cached_bytes)));
        let map = Arc::new(Mutex::new(initial));
        let live = LiveLoads::default();
        let old_ticket = FetchTicket::register(&live, uri, Some(path.clone()));
        let local_ticket = FetchTicket::register(&live, &cached, None);
        let (cloned, old_read_ready) = std::sync::mpsc::channel();
        let (resume, replacement_ready) = std::sync::mpsc::channel();

        std::thread::scope(|scope| {
            let reader_map = Arc::clone(&map);
            let reader_ticket = Arc::clone(&old_ticket);
            let reader_path = path.clone();
            let stale = scope.spawn(move || {
                // Real loader policy: clone Ready bytes before the header
                // check. Pause this read exactly at that generation boundary.
                load_first_art_checked(&[uri.into(), fallback.into()], |source| {
                    assert_eq!(source, uri, "never fall through to another URL on stale generation");
                    let bytes = {
                        let state = lock_unpoisoned(&reader_map);
                        let Some(Entry::Ready(bytes, _, _, _)) = state.get(source)
                            else { panic!("expected old ready snapshot") };
                        bytes.clone()
                    };
                    cloned.send(()).unwrap();
                    replacement_ready.recv_timeout(Duration::from_secs(5)).unwrap();
                    assert!(!reader_ticket.active());
                    // In-memory fake destination callback only. No disk I/O.
                    assert_eq!(reader_ticket.commit_disk(&reader_path, ||
                        panic!("retired ticket cannot overwrite the new source")), None::<()>);
                    Ok(BytesPoll::Ready { bytes, mime: None, size: None })
                }, |source, bytes| ready_art_header(&lock_unpoisoned(&reader_map), source, bytes)
                    .map(|header| header.accepts("library_600x900.jpg")))
            });
            old_read_ready.recv_timeout(Duration::from_secs(5)).unwrap();
            // Byte/entry pressure removes the exact normal source while
            // the old read still owns an Arc; the cached-only variant is a
            // separate key and remains protected as the current keep URI.
            {
                let mut state = lock_unpoisoned(&map);
                evict_ready_lru(&mut state, Some(&cached), MAX_READY_BYTES, 1);
                assert!(!state.contains_key(uri));
                assert!(matches!(state.get(&cached), Some(Entry::Ready(bytes, _, _, _))
                    if std::ptr::eq(bytes.as_ref(), cached_bytes.as_ref())));
            }
            let current = FetchTicket::register(&live, uri, Some(path.clone()));
            assert!(local_ticket.active());
            assert!(current.active() && !old_ticket.active());
            assert_eq!(local_ticket.commit_disk(&path, || panic!("cache-only cannot write disk")), None::<()>);
            let mut committed = 0;
            assert_eq!(current.commit_disk(&path, || committed = 1), Some(()));
            assert_eq!(committed, 1);
            {
                let mut state = lock_unpoisoned(&map);
                insert_cache_entry(&mut state, &mut OversizeCache::default(), uri.into(),
                    Entry::Ready(replacement.clone(), None, now, ArtworkHeader::inspect(&replacement)), now);
            }
            resume.send(()).unwrap();
            assert!(matches!(stale.join().unwrap().unwrap(), BytesPoll::Pending { .. }));
            // The next fresh visible lookup can recover the new encoded
            // image; the stale completion neither poisons it nor makes a
            // permanent blank, and the cached-only snapshot is independent.
            let actual = load_first_art_checked(&[uri.into(), fallback.into()], |source| {
                assert_eq!(source, uri);
                let state = lock_unpoisoned(&map);
                let Some(Entry::Ready(bytes, _, _, _)) = state.get(source) else { panic!("replacement missing") };
                Ok(BytesPoll::Ready { bytes: bytes.clone(), mime: None, size: None })
            }, |source, bytes| ready_art_header(&lock_unpoisoned(&map), source, bytes)
                .map(|header| header.accepts("library_600x900.jpg"))).unwrap();
            assert!(matches!(actual, BytesPoll::Ready { bytes, .. }
                if std::ptr::eq(bytes.as_ref(), replacement.as_ref())));
            assert!(ready_art_header(&lock_unpoisoned(&map), uri, &old_bytes).is_none());
            drop(old_ticket);
            assert!(current.active());
        });
    }

    #[test]
    fn m48y_transient_retry_and_cached_only_negative_have_distinct_lru_lifetimes() {
        let now = std::time::Instant::now() + FRESH_FOR;
        let uri = "https://example.invalid/m48y-retry";
        let cached = format!("{CACHED_ART_PREFIX}{uri}");
        let mut map = HashMap::new();
        let mut memo = OversizeCache::default();
        let failed = |disk_cached| Entry::Failed { err: "synthetic failure".into(),
            at: now - FAILED_TTL, disk_cached };
        map.insert(uri.into(), failed(false));
        map.insert(cached.clone(), failed(true));
        for n in 0..MAX_FAILED_ENTRIES-2 {
            map.insert(format!("synthetic:old-{n}"), failed(false));
        }
        // Pressure purges expired transient entries but not a fresh
        // persistent negative observation from the other exact namespace.
        insert_cache_entry(&mut map, &mut memo, "synthetic:new".into(),
            Entry::Failed { err: "new transient".into(), at: now, disk_cached: false }, now);
        assert!(!map.contains_key(uri), "expired normal source must be eligible to re-admit");
        assert!(matches!(map.get(&cached), Some(Entry::Failed {disk_cached:true,..})));
        assert_eq!(map.len(), 2);

        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(3, 5).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let bytes = Bytes::from(png.into_inner());
        insert_cache_entry(&mut map, &mut memo, uri.into(),
            Entry::Ready(bytes.clone(), None, now, ArtworkHeader::inspect(&bytes)), now);
        assert!(ready_art_header(&map, uri, &bytes).unwrap().accepts("library_600x900.jpg"));
        assert!(ready_art_header(&map, &cached, &bytes).is_none());
        assert!(matches!(map.get(&cached), Some(Entry::Failed {disk_cached:true,..})));
    }

    #[test]
    fn trim_for_game_launch_bumps_generation_and_clears_bytes_loader() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let ctx = egui::Context::default();
        let cache = Arc::new(ImageCache {
            dir: std::env::temp_dir().join("aurora-image-cache-trim-test"),
            rt: rt.handle().clone(),
            http: build_http_client(),
            trusted_http: build_trusted_https_client(),
            slots: Arc::new(tokio::sync::Semaphore::new(PARALLEL)),
            disk_slots: Arc::new(tokio::sync::Semaphore::new(DISK_PARALLEL)),
            admitted: Arc::new(tokio::sync::Semaphore::new(MAX_LOAD_JOBS)),
            entries: Default::default(),
            oversize: Default::default(),
            generation: Arc::new(AtomicU64::new(0)),
            live_loads: Default::default(),
        });
        let before_epoch = cache.generation.load(Ordering::Acquire);
        lock_unpoisoned(&cache.entries).insert(
            "https://shared.fastly.steamstatic.com/test.jpg".into(),
            Entry::Ready(Bytes::from(vec![1u8; 64]), Some("image/jpeg".into()), std::time::Instant::now(), ArtworkHeader::default()),
        );
        assert_eq!(cache.byte_size(), 64);

        ctx.add_bytes_loader(cache.clone());
        trim_for_game_launch(&ctx);

        assert_eq!(cache.byte_size(), 0);
        assert!(cache.generation.load(Ordering::Acquire) > before_epoch);
    }
}
