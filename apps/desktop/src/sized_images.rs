//! Still pictures decoded at the size they're drawn at, on a few threads.
//!
//! egui's own image loader decodes every picture in full (a 600×900 library
//! capsule is 2.2 MB as a texture, drawn at ~190×280) and starts a thread
//! per picture, so opening a page full of art decoded dozens at once. The
//! widgets ask for `<url>#sir-fit=<cover|contain>,<w>x<h>` (see
//! `ui::widgets::sized_url`); this loader reads the picture's bytes through
//! the normal (disk-cached) bytes loader, decodes and shrinks it on a small
//! pool, and keeps the result only until it's on the GPU.

use egui::ColorImage;
use egui::load::{BytesPoll, ImageLoadResult, ImageLoader, ImagePoll, LoadError, SizeHint};
use std::collections::{BTreeSet, HashMap};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Decoded pictures nobody picked up for this long are dropped.
const UNCLAIMED_FOR: Duration = Duration::from_secs(10);
/// Cap decoded in-memory `Entry::Ready` pixel bytes and count so rapid scrolling
/// cannot accumulate unbounded decoded images before upload/sweep.
const MAX_READY_BYTES: usize = 32 * 1024 * 1024;
// Match the native Odin and in-game egui host maximum before upload.
const MAX_READY_SIDE: u32 = 8192;
const MAX_READY_ENTRIES: usize = 128;
/// Failed decode entries expire after this TTL and are capped in count.
const FAILED_TTL: Duration = Duration::from_secs(120);
const MAX_FAILED_ENTRIES: usize = 1024;
const MAX_IMAGE_DIM: u32 = 32768;
const MAX_IMAGE_ALLOC: u64 = 64 << 20;
const MAX_QUEUED_JOBS: usize = 32;
const IDLE_PENDING: Duration = Duration::from_millis(650);
// An event-driven view may otherwise never poll again while a decode sits in
// the queue. Renew visible demand before the idle lease, without frame polling.
const PENDING_REPAINT: Duration = Duration::from_millis(325);
const DEMAND_SWEEP: Duration = Duration::from_millis(200);
const SOURCE_RETRY: Duration = Duration::from_millis(96);
const MAX_SOURCE_RETRIES: usize = 512;

fn image_limits() -> image::Limits {
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_DIM);
    limits.max_image_height = Some(MAX_IMAGE_DIM);
    limits.max_alloc = Some(MAX_IMAGE_ALLOC);
    limits
}

/// Cap inline rich-text/store image URLs through [`ui::widgets::sized_url`] (up to `1600×1200`)
/// so `SizedLoader` decodes and downscales them under [`image_limits`].
pub fn inline_url(url: &str, max_w: f32, max_h: f32, ppp: f32) -> String {
    let scale = if ppp.is_finite() && ppp > 0.0 { ppp } else { 1.0 };
    let w = if max_w.is_finite() { (max_w * scale).clamp(64.0, 1600.0) } else { 1600.0 };
    let h = if max_h.is_finite() { (max_h * scale).clamp(64.0, 1200.0) } else { 1200.0 };
    ui::widgets::sized_url(url, egui::vec2(w, h), false)
}

/// Exact forgets retain their original meaning. A raw source retirement
/// additionally invalidates every *valid* sized derivative of that source.
/// Strip the same optional filter as SizedLoader::load before parsing;
/// never compare a URI prefix, basename, app ID or normalized path.
pub(crate) fn forgotten_image_matches(candidate: &str, retired: &str) -> bool {
    if candidate == retired { return true; }
    let plain = candidate.strip_suffix(ui::widgets::BLUR_BOTTOM_SUFFIX)
        .or_else(|| candidate.strip_suffix(ui::widgets::BLUR_SUFFIX))
        .unwrap_or(candidate);
    ui::widgets::parse_sized(plain).is_some_and(|(source, _, _, _)| source == retired)
}

/// Only unfiltered portrait covers participate. The full source URI (including
/// its query or opaque local registration) is the identity, never an AppId,
/// filename, or normalized path.
#[derive(Clone, Copy)]
pub(crate) struct ScrollCover<'a> {
    pub source: &'a str,
    pub w: u32,
    pub h: u32,
}

pub(crate) fn scroll_cover(uri: &str) -> Option<ScrollCover<'_>> {
    let (source, cover, w, h) = ui::widgets::parse_sized(uri)?;
    (cover && w < h).then_some(ScrollCover { source, w, h })
}

impl ScrollCover<'_> {
    pub(crate) fn nearby(self, candidate: &str) -> Option<(u32, u32)> {
        // Reject other sources cheaply and do not accept a source-prefix match.
        if !candidate.strip_prefix(self.source)?.starts_with("#sir-fit=cover,") {
            return None;
        }
        let cover = scroll_cover(candidate)?;
        (self.w.max(cover.w) <= 2 * self.w.min(cover.w)
            && self.h.max(cover.h) <= 2 * self.h.min(cover.h))
            .then_some((cover.w, cover.h))
    }

    pub(crate) fn fits(self, candidate: (u32, u32), pixels: [usize; 2]) -> bool {
        candidate.0 >= self.w && candidate.1 >= self.h
            && pixels[0] >= self.w as usize && pixels[1] >= self.h as usize
    }
}

/// Exact entries remain the sole owners. This secondary index contains only
/// keys of current unblurred portrait covers, grouped by their full source URI.
/// It lives under the same cache lock and every structural mutation goes
/// through these methods. No decoded pixels, texture IDs, generation tokens,
/// or lifetime/budget accounting belong to the index. Ordered sets visit only
/// live keys, even after churn; no sparse-table capacity scan or arbitrary
/// candidate cutoff can alter the existing ranking.
pub(crate) struct CoverEntries<V> {
    entries: HashMap<String, V>,
    by_source: HashMap<String, BTreeSet<String>>,
    #[cfg(test)]
    candidate_visits: std::cell::Cell<usize>,
    #[cfg(test)]
    retain_visits: usize,
}

impl<V> Default for CoverEntries<V> {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            by_source: HashMap::new(),
            #[cfg(test)]
            candidate_visits: Default::default(),
            #[cfg(test)]
            retain_visits: 0,
        }
    }
}

// Read-only map access; deliberately no DerefMut or entry() bypass.
impl<V> std::ops::Deref for CoverEntries<V> {
    type Target = HashMap<String, V>;

    fn deref(&self) -> &Self::Target {
        &self.entries
    }
}

impl<V> CoverEntries<V> {
    pub(crate) fn get_mut(&mut self, uri: &str) -> Option<&mut V> {
        self.entries.get_mut(uri)
    }

    pub(crate) fn insert(&mut self, uri: String, entry: V) -> Option<V> {
        if !self.entries.contains_key(&uri)
            && let Some(cover) = scroll_cover(&uri)
        {
            self.by_source.entry(cover.source.to_owned()).or_default().insert(uri.clone());
        }
        self.entries.insert(uri, entry)
    }

    fn unindex(index: &mut HashMap<String, BTreeSet<String>>, uri: &str) {
        let Some(cover) = scroll_cover(uri) else { return };
        if let Some(owners) = index.get_mut(cover.source) {
            owners.remove(uri);
            if owners.is_empty() {
                index.remove(cover.source);
            }
        }
    }

    pub(crate) fn remove(&mut self, uri: &str) -> Option<V> {
        let removed = self.entries.remove(uri);
        if removed.is_some() {
            Self::unindex(&mut self.by_source, uri);
        }
        removed
    }

    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&String, &mut V) -> bool) {
        let index = &mut self.by_source;
        self.entries.retain(|uri, entry| {
            #[cfg(test)]
            { self.retain_visits += 1; }
            let retained = keep(uri, entry);
            if !retained {
                Self::unindex(index, uri);
            }
            retained
        });
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.by_source.clear();
    }

    pub(crate) fn candidates<'a>(
        &'a self, source: &'a str,
    ) -> impl Iterator<Item = (&'a String, &'a V)> + 'a {
        self.by_source.get(source).into_iter().flat_map(|owners| owners.iter())
            .filter_map(move |uri| {
                // Count visits on the actual lazy selection iterator, even on
                // short-circuiting decode competition. Not on a parallel test path.
                #[cfg(test)]
                self.candidate_visits.set(self.candidate_visits.get() + 1);
                self.entries.get_key_value(uri)
            })
    }

    #[cfg(test)]
    pub(crate) fn take_candidate_visits(&self) -> usize {
        self.candidate_visits.replace(0)
    }
}

#[cfg(test)]
impl<V, const N: usize> From<[(String, V); N]> for CoverEntries<V> {
    fn from(entries: [(String, V); N]) -> Self {
        let mut map = Self::default();
        for (uri, value) in entries {
            map.insert(uri, value);
        }
        map
    }
}

/// Keep a single sufficiently large resized raster serving adjacent buckets;
/// only return its existing URI, never pin another copy of the decoded pixels.
pub(crate) fn existing_scroll_raster(request: ScrollCover<'_>, uri: &str) -> Option<String> {
    if !crate::local_art::is_registered_uri(request.source) {
        return None;
    }
    let entries = SHARED_SIZED_LOADER.get()?.entries.lock().ok()?;
    best_scroll_raster(&entries, request, uri, Instant::now())
}

fn best_scroll_raster(
    entries: &CoverEntries<Entry>, request: ScrollCover<'_>, uri: &str, now: Instant,
) -> Option<String> {
    entries.candidates(request.source).filter_map(|(owner, entry)| {
        let Entry::Ready(image, at) = entry else { return None };
        let bucket = request.nearby(owner)?;
        (owner != uri && request.fits(bucket, image.size)
            && now.saturating_duration_since(*at) <= UNCLAIMED_FOR)
            .then(|| (image.pixels.len(), owner))
    }).min().map(|(_, owner)| owner.clone())
}

enum Entry {
    Probing(Arc<()>),
    Pending { job: Arc<DecodeRequest>, waiters: Vec<SizedWake>, last_demand: Instant },
    Ready(Arc<ColorImage>, Instant),
    Failed(String, Instant),
}

fn rgba_ready_bytes(image: &ColorImage) -> usize {
    image.pixels.len().saturating_mul(4)
}

fn evict_sized_entries(
    map: &mut CoverEntries<Entry>,
    keep_uri: Option<&str>,
    now: Instant,
    max_ready_bytes: usize,
    max_ready_entries: usize,
    max_failed_entries: usize,
) {
    map.retain(|k, e| {
        let keep = keep_uri == Some(k.as_str());
        match e {
            Entry::Probing(_) => true,
            Entry::Pending { last_demand, .. } => now.saturating_duration_since(*last_demand) < IDLE_PENDING,
            Entry::Ready(image, at) => rgba_ready_bytes(image) <= max_ready_bytes
                && image.size.iter().all(|&side| side <= MAX_READY_SIDE as usize)
                && (keep || now.saturating_duration_since(*at) <= UNCLAIMED_FOR),
            Entry::Failed(_, at) => keep || now.saturating_duration_since(*at) < FAILED_TTL,
        }
    });

    let failed_count = map.values().filter(|e| matches!(e, Entry::Failed(_, _))).count();
    if failed_count > max_failed_entries {
        let mut oldest_failed: Vec<(Instant, String)> = map
            .iter()
            .filter_map(|(k, e)| match e {
                Entry::Failed(_, at) if keep_uri != Some(k.as_str()) => Some((*at, k.clone())),
                _ => None,
            })
            .collect();
        oldest_failed.sort_unstable_by_key(|(at, _)| *at);
        let drop_n = failed_count.saturating_sub(max_failed_entries / 2);
        for (_, k) in oldest_failed.into_iter().take(drop_n) {
            map.remove(&k);
        }
    }

    let mut ready_bytes = 0usize;
    let mut ready_count = 0usize;
    for e in map.values() {
        if let Entry::Ready(img, _) = e {
            ready_bytes = ready_bytes.saturating_add(img.pixels.len().saturating_mul(4));
            ready_count += 1;
        }
    }
    if ready_bytes <= max_ready_bytes && ready_count <= max_ready_entries {
        return;
    }
    let target_bytes = if ready_bytes > max_ready_bytes { max_ready_bytes / 2 } else { max_ready_bytes };
    let target_entries = if ready_count > max_ready_entries { max_ready_entries / 2 } else { max_ready_entries };
    let mut oldest_ready: Vec<(Instant, usize, String)> = map
        .iter()
        .filter_map(|(k, e)| match e {
            Entry::Ready(img, at) if keep_uri != Some(k.as_str()) => {
                Some((*at, img.pixels.len().saturating_mul(4), k.clone()))
            }
            _ => None,
        })
        .collect();
    oldest_ready.sort_unstable_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    for (_, bytes, k) in oldest_ready {
        if ready_bytes <= target_bytes && ready_count <= target_entries {
            break;
        }
        if map.remove(&k).is_some() {
            ready_bytes = ready_bytes.saturating_sub(bytes);
            ready_count = ready_count.saturating_sub(1);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Blur {
    None,
    /// Sharp at the top, blurred toward the bottom (game page backdrops).
    Bottom,
    /// Blurred all over (frosted profile panels).
    All,
}

// Queue nodes hold weak references only. Forgetting an unstarted generation drops both
// its source bytes and its capacity reservation immediately, even if its node is still queued.
const MAX_RESERVED_BYTES: usize = 256 << 20;
const MAX_SOURCE_BYTES: usize = 16 << 20;
#[derive(Default)]
struct LimitsUsed { jobs: usize, bytes: usize }
struct Reservation { meter: Arc<Mutex<LimitsUsed>>, bytes: usize }
impl Reservation {
    fn grow_to(&mut self, bytes: usize) -> bool {
        let extra = bytes.saturating_sub(self.bytes);
        let Ok(mut used) = self.meter.lock() else { return false };
        if extra > MAX_RESERVED_BYTES.saturating_sub(used.bytes) { return false; }
        used.bytes += extra;
        self.bytes += extra;
        true
    }
    fn acquire(meter: &Arc<Mutex<LimitsUsed>>, bytes: usize) -> Option<Self> {
        let mut used = meter.lock().ok()?;
        if used.jobs >= MAX_QUEUED_JOBS || bytes > MAX_RESERVED_BYTES.saturating_sub(used.bytes) { return None; }
        used.jobs += 1;
        used.bytes += bytes;
        Some(Self { meter: meter.clone(), bytes })
    }
}
impl Drop for Reservation {
    fn drop(&mut self) {
        let mut used = self.meter.lock().unwrap_or_else(|e| e.into_inner());
        used.jobs -= 1;
        used.bytes -= self.bytes;
    }
}
fn decode_cost(source: &[u8]) -> Result<usize, String> {
    if source.len() > MAX_SOURCE_BYTES { return Err("image source exceeds byte limit".into()); }
    if is_animated_webp(source) { return Err(ui::widgets::USE_ORIGINAL_IMAGE.into()); }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(source))
        .with_guessed_format().map_err(|e| e.to_string())?;
    reader.limits(image_limits());
    let (w,h) = reader.into_dimensions().map_err(|e| e.to_string())?;
    let pixels = u64::from(w) * u64::from(h);
    if pixels == 0 || pixels > MAX_IMAGE_ALLOC / 4 || w > MAX_IMAGE_DIM || h > MAX_IMAGE_DIM {
        return Err("image exceeds pixel limit".into());
    }
    // Reserve full source, 8-byte decoder output, RGBA conversion, resize and ColorImage
    // while in flight. The separately capped Ready cache owns the published result.
    Ok(source.len() + pixels as usize * 20)
}
struct DecodeRequest {
    reservation: Mutex<Reservation>,
    source: String,
    bytes: egui::load::Bytes,
    cover: bool,
    blur: Blur,
    w: u32,
    h: u32,
}
/// Home owns permission to wake its viewport, not the canonical bytes/decode job.
#[derive(Clone, Default)]
pub(crate) struct HomeStockVisit(Arc<VisitGate>);

#[derive(Default)]
struct VisitGate {
    // join() can prune dead waiters under a cache lock; it must never wait for a delivery.
    retired: std::sync::atomic::AtomicBool,
    delivering: Mutex<Option<std::thread::ThreadId>>,
    changed: std::sync::Condvar,
}

impl VisitGate {
    fn live(&self) -> bool { !self.retired.load(std::sync::atomic::Ordering::Acquire) }

    // Admission and closing are serialized. Unlike a second live() load, a permit
    // lasts until the real Context request has returned, including an unwind.
    fn enter(&self) -> Option<Delivery<'_>> {
        let current = std::thread::current().id();
        let mut owner = self.delivering.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if !self.live() || *owner == Some(current) { return None; }
            if owner.is_none() { break; }
            owner = self.changed.wait(owner).unwrap_or_else(|e| e.into_inner());
        }
        *owner = Some(current);
        Some(Delivery(self))
    }

    // Home closes its visit outside Context callbacks/locks and cache locks. No
    // gate mutex is held across egui, nor by a retiring thread while it waits.
    fn retire(&self) {
        let current = std::thread::current().id();
        let owner = self.delivering.lock().unwrap_or_else(|e| e.into_inner());
        self.retired.store(true, std::sync::atomic::Ordering::Release);
        self.changed.notify_all();
        // Reentry from this delivery's native repaint callback means the actual
        // request is already committed. No other delivery can have a permit.
        drop(self.changed.wait_while(owner, |who| who.is_some() && *who != Some(current))
            .unwrap_or_else(|e| e.into_inner()));
    }
}

struct Delivery<'a>(&'a VisitGate);
impl Drop for Delivery<'_> {
    fn drop(&mut self) {
        *self.0.delivering.lock().unwrap_or_else(|e| e.into_inner()) = None;
        self.0.changed.notify_all();
    }
}

impl HomeStockVisit {
    pub(crate) fn retire(&self) {
        self.0.retire();
    }

    pub(crate) fn poll<T>(&self, ctx: &egui::Context, uri: &str, f: impl FnOnce() -> T) -> T {
        // Only the exact synchronous stock texture / nested source lookup is scoped.
        // Other callers on the same ROOT may independently own completion wakes.
        let scope = StockDemand {
            ctx: ctx.clone(), view: ctx.viewport_id(), texture: uri.to_owned(), visit: Arc::downgrade(&self.0),
            #[cfg(test)]
            pass: ctx.cumulative_pass_nr(),
        };
        STOCK_DEMAND.with(|stack| stack.borrow_mut().push(scope));
        let _guard = StockPollGuard;
        f()
    }
}

type VisitFlag = std::sync::Weak<VisitGate>;
struct StockDemand {
    ctx: egui::Context,
    view: egui::ViewportId,
    texture: String,
    visit: VisitFlag,
    #[cfg(test)]
    pass: u64,
}

#[cfg(test)]
impl HomeStockVisit {
    // Snapshot the actual synchronous source of an egui repaint callback;
    // never consult Context inside its callback (its lock may still be held).
    pub(crate) fn test_repaint_source() -> Option<(Self, egui::ViewportId, u64, String)> {
        STOCK_DEMAND.with(|stack| {
            let stack = stack.borrow();
            let s = stack.last()?;
            Some((Self(s.visit.upgrade()?), s.view, s.pass, s.texture.clone()))
        })
    }
    pub(crate) fn same(&self, other: &Self) -> bool { Arc::ptr_eq(&self.0, &other.0) }
}
thread_local! {
    static STOCK_DEMAND: std::cell::RefCell<Vec<StockDemand>> = const { std::cell::RefCell::new(Vec::new()) };
}
struct StockPollGuard;
impl Drop for StockPollGuard {
    fn drop(&mut self) { STOCK_DEMAND.with(|stack| { stack.borrow_mut().pop(); }); }
}

#[derive(Clone)]
pub(crate) struct CompletionWake {
    ctx: egui::Context,
    view: egui::ViewportId,
    home: Option<VisitFlag>,
}
impl CompletionWake {
    pub(crate) fn new(ctx: &egui::Context, uri: &str) -> Self {
        let view = ctx.viewport_id();
        let home = STOCK_DEMAND.with(|stack| {
            let stack = stack.borrow();
            let s = stack.last()?;
            (s.ctx == *ctx && s.view == view && (uri == s.texture.as_str() || uri == plain_source_uri(&s.texture)))
                .then(|| s.visit.clone())
        });
        Self { ctx: ctx.clone(), view, home }
    }
    fn live(&self) -> bool {
        self.home.as_ref().is_none_or(|h| h.upgrade().is_some_and(|gate| gate.live()))
    }
    #[cfg(test)]
    pub(crate) fn live_home(&self, ctx: &egui::Context, view: egui::ViewportId, visit: &HomeStockVisit) -> bool {
        self.ctx == *ctx && self.view == view && self.live()
            && self.home.as_ref().is_some_and(|h| h.ptr_eq(&Arc::downgrade(&visit.0)))
    }
    pub(crate) fn join(self, waiters: &mut Vec<Self>, cap: usize) {
        if !self.live() { return; }
        waiters.retain(Self::live);
        if let Some(previous) = waiters.iter_mut().find(|w| w.ctx == self.ctx && w.view == self.view) {
            // At most one Home Scene per context. An ordinary same-viewport poll
            // always survives leaving Home, regardless of registration order.
            if self.home.is_none() { *previous = self; }
        } else if waiters.len() < cap { waiters.push(self); }
    }
    pub(crate) fn repaint(&self) {
        self.repaint_after(Duration::ZERO);
    }
    fn repaint_after(&self, delay: Duration) {
        let visit;
        let _delivery = if let Some(witness) = &self.home {
            let Some(gate) = witness.upgrade() else { return };
            visit = gate;
            if !visit.live() { return; }
            #[cfg(test)]
            completion_delivery_tests::at_stage(false);
            let Some(permit) = visit.enter() else { return };
            #[cfg(test)]
            completion_delivery_tests::at_stage(true);
            Some(permit)
        } else { None };
        self.ctx.request_repaint_after_for(delay, self.view);
    }
}

#[cfg(test)]
mod completion_delivery_tests {
    use super::*;
    use std::sync::mpsc::{channel, Sender, Receiver};

    // Per-worker one-shot scheduling point, never shared with another parallel test.
    thread_local! {
        static PAUSE: std::cell::RefCell<Option<(bool, Sender<()>, Receiver<()>)>> = const { std::cell::RefCell::new(None) };
    }
    pub(super) fn at_stage(admitted: bool) {
        let pause = PAUSE.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.as_ref().is_some_and(|s| s.0 == admitted) { slot.take() } else { None }
        });
        if let Some((_, reached, resume)) = pause {
            reached.send(()).unwrap();
            resume.recv().unwrap();
        }
    }
    const SRC: &str = "https://m36m.invalid/stock.png";
    const URI: &str = "https://m36m.invalid/stock.png#sir-fit=cover,64x64";
    fn home(ctx: &egui::Context, visit: &HomeStockVisit) -> CompletionWake {
        visit.poll(ctx, URI, || CompletionWake::new(ctx, URI))
    }
    fn deliver(wake: &CompletionWake, delay: Duration) {
        if delay.is_zero() { wake.repaint(); } else { wake.repaint_after(delay); }
    }
    fn observe(ctx: &egui::Context) -> Arc<Mutex<Vec<(egui::ViewportId, Duration)>>> {
        let requests = Arc::new(Mutex::new(Vec::new()));
        let log = requests.clone();
        ctx.set_repaint_observer(move |r| log.lock().unwrap().push((r.viewport_id, r.delay)));
        requests
    }
    #[test]
    fn m36m_retire_between_live_probe_and_native_submission_only_wakes_child() {
        for (producer, delay) in [(SRC, Duration::ZERO), (URI, Duration::ZERO), (URI, Duration::from_millis(96))] {
            let ctx = egui::Context::default();
            let old = HomeStockVisit::default();
            let child = egui::ViewportId::from_hash_of("m36m-child");
            let mut waiters = Vec::new();
            old.poll(&ctx, URI, || CompletionWake::new(&ctx, producer)).join(&mut waiters, 4);
            ctx.set_embed_viewports(false);
            let mut raw = egui::RawInput { viewport_id: child, ..Default::default() };
            raw.viewports.entry(child).or_default().parent = Some(egui::ViewportId::ROOT);
            // Consume the viewport's startup tick before recording: an already
            // scheduled ZERO would coalesce a valid child scheduler callback.
            for _ in 0..3 {
                let mut out = ctx.run_ui(raw.clone(), |_| {});
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
            let mut out = ctx.run_ui(raw, |ui| CompletionWake::new(ui.ctx(), producer).join(&mut waiters, 4));
            crate::test_textures::finish_frame(&ctx, &mut out);
            assert_eq!(waiters.len(), 2);
            let requests = observe(&ctx);
            let (notify, scheduled) = channel();
            ctx.set_request_repaint_callback(move |r| notify.send((r.viewport_id, r.delay)).unwrap());
            let (tx, reached) = channel();
            let (resume, rx) = channel();
            std::thread::scope(|s| {
                let worker = s.spawn(move || {
                    PAUSE.with(|p| p.replace(Some((false, tx, rx))));
                    for wake in waiters { deliver(&wake, delay); }
                });
                reached.recv().unwrap(); // worker has already observed this Home as live
                old.retire();           // unmount fully returns before we resume it
                resume.send(()).unwrap();
                worker.join().unwrap();
            });
            assert_eq!(*requests.lock().unwrap(), vec![(child, delay)]);
            assert_eq!(scheduled.try_iter().collect::<Vec<_>>(), vec![(child, delay)]);
        }
    }
    #[test]
    fn m36m_admitted_delivery_finishes_before_retire_returns() {
        for delay in [Duration::ZERO, Duration::from_millis(96)] {
            let ctx = egui::Context::default();
            let old = HomeStockVisit::default();
            let wake = home(&ctx, &old);
            let requests = observe(&ctx);
            let (tx, reached) = channel();
            let (resume, rx) = channel();
            std::thread::scope(|s| {
                let worker = s.spawn(move || {
                    PAUSE.with(|p| p.replace(Some((true, tx, rx))));
                    deliver(&wake, delay);
                });
                reached.recv().unwrap(); // admitted, but egui has not yet seen the request
                let retirement = s.spawn(|| {
                    old.retire();
                    assert_eq!(*requests.lock().unwrap(), vec![(egui::ViewportId::ROOT, delay)]);
                });
                let gate = &old.0;
                let guard = gate.delivering.lock().unwrap();
                drop(gate.changed.wait_while(guard, |_| gate.live()).unwrap());
                assert!(!retirement.is_finished()); // closing denies new requests while draining
                resume.send(()).unwrap();
                worker.join().unwrap();
                retirement.join().unwrap();
            });
            deliver(&home(&ctx, &old), delay);
            assert_eq!(requests.lock().unwrap().len(), 1);
        }
    }
    #[test]
    fn m36m_independent_root_new_visit_and_missing_owner() {
        for ordinary_first in [true, false] {
            let ctx = egui::Context::default();
            let old = HomeStockVisit::default();
            let requests = observe(&ctx);
            let mut waiters = Vec::new();
            let (notify, scheduled) = channel();
            ctx.set_request_repaint_callback(move |r| notify.send((r.viewport_id, r.delay)).unwrap());
            let ordinary = CompletionWake::new(&ctx, URI);
            if ordinary_first { ordinary.clone().join(&mut waiters, 4); }
            home(&ctx, &old).join(&mut waiters, 4);
            if !ordinary_first { ordinary.join(&mut waiters, 4); }
            old.retire();
            assert_eq!(waiters.len(), 1);
            waiters.pop().unwrap().repaint();
            home(&ctx, &old).repaint();
            let dead = home(&ctx, &HomeStockVisit::default());
            dead.repaint();
            let root = egui::ViewportId::ROOT;
            assert_eq!(*requests.lock().unwrap(), vec![(root, Duration::ZERO)]);
            assert_eq!(scheduled.try_iter().collect::<Vec<_>>(), vec![(root, Duration::ZERO)]);
            // Consume the ordinary ROOT tick first: its shorter deadline must not
            // obscure whether a later independent Home can actually wake the host.
            for _ in 0..3 {
                let mut out = ctx.run_ui(Default::default(), |_| {});
                crate::test_textures::finish_frame(&ctx, &mut out);
            }
            for _ in scheduled.try_iter() {}
            requests.lock().unwrap().clear();
            let new = HomeStockVisit::default();
            home(&ctx, &new).repaint_after(PENDING_REPAINT);
            assert_eq!(*requests.lock().unwrap(), vec![(root, PENDING_REPAINT)]);
            assert_eq!(scheduled.try_iter().collect::<Vec<_>>(), vec![(root, PENDING_REPAINT)]);
        }
    }
    #[test]
    fn m36m_already_submitted_repaint_survives_callback_retirement() {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            let mut out = ctx.run_ui(Default::default(), |_| {});
            crate::test_textures::finish_frame(&ctx, &mut out);
        }
        let visit = HomeStockVisit::default();
        let wake = home(&ctx, &visit);
        let (tx, rx) = channel();
        let gate = visit.clone();
        ctx.set_request_repaint_callback(move |r| {
            gate.retire(); // already inside the actual callback; must not self-deadlock
            tx.send((r.viewport_id, r.delay)).unwrap();
        });
        wake.repaint();
        let root = egui::ViewportId::ROOT;
        assert_eq!(rx.try_recv(), Ok((root, Duration::ZERO)));
        assert!(!wake.live());
        wake.repaint();
        assert!(rx.try_recv().is_err());
        let mut out = ctx.run_ui(Default::default(), |_| {});
        crate::test_textures::finish_frame(&ctx, &mut out);
        assert_eq!(out.viewport_output[&root].repaint_delay, Duration::ZERO);
        assert_eq!(rx.try_recv(), Ok((root, Duration::ZERO))); // egui consumed the prior submission
    }
}

type SizedWake = CompletionWake;
struct Job {
    uri: String,
    request: std::sync::Weak<DecodeRequest>,
    // Context whose bytes loaders supplied `request.bytes` (used only to
    // release compressed bytes after decode; never a repaint witness).
    bytes_ctx: egui::Context,
}
struct WarmDemand {
    ctx: egui::Context,
    view: egui::ViewportId,
    image_uri: String,
    bytes_uri: String,
}
thread_local! {
    static WARM_DEMAND: std::cell::RefCell<Vec<WarmDemand>> = const { std::cell::RefCell::new(Vec::new()) };
}
struct WarmDemandGuard;
impl Drop for WarmDemandGuard {
    fn drop(&mut self) {
        WARM_DEMAND.with(|stack| {
            stack.borrow_mut().pop();
        });
    }
}
fn plain_source_uri(uri: &str) -> &str {
    let plain = uri.strip_suffix(ui::widgets::BLUR_BOTTOM_SUFFIX)
        .or_else(|| uri.strip_suffix(ui::widgets::BLUR_SUFFIX))
        .unwrap_or(uri);
    ui::widgets::parse_sized(plain).map_or(uri, |(source, _, _, _)| source)
}
/// Speculative decode-only probe on the canonical URI. Shares the exact
/// `SizedLoader`/`ImageCache` cache and in-flight generations with visible
/// consumers without registering a viewport wake witness or retry timer.
pub(crate) fn warm_load_image(ctx: &egui::Context, uri: &str) -> ImageLoadResult {
    let demand = WarmDemand {
        ctx: ctx.clone(),
        view: ctx.viewport_id(),
        image_uri: uri.to_owned(),
        bytes_uri: plain_source_uri(uri).to_owned(),
    };
    WARM_DEMAND.with(|stack| stack.borrow_mut().push(demand));
    let _guard = WarmDemandGuard;
    ctx.try_load_image(uri, SizeHint::default())
}
fn is_warm_image_demand(ctx: &egui::Context, uri: &str) -> bool {
    let view = ctx.viewport_id();
    WARM_DEMAND.with(|stack| {
        stack.borrow().last().is_some_and(|w| w.ctx == *ctx && w.view == view && w.image_uri == uri)
    })
}
pub(crate) fn is_warm_bytes_demand(ctx: &egui::Context, uri: &str) -> bool {
    let view = ctx.viewport_id();
    WARM_DEMAND.with(|stack| {
        stack.borrow().last().is_some_and(|w| w.ctx == *ctx && w.view == view && w.bytes_uri == uri)
    })
}
pub struct SizedLoader {
    entries: Arc<Mutex<CoverEntries<Entry>>>,
    jobs: Mutex<SyncSender<Job>>,
    meter: Arc<Mutex<LimitsUsed>>,
    swept: Mutex<Instant>,
    source_retry: Arc<Mutex<SourceRetry>>,
}

#[derive(Default)]
struct SourceRetry {
    by_url: HashMap<String, Instant>,
    overflow_until: Option<Instant>,
}

impl SourceRetry {
    fn defer(&mut self, url: &str, now: Instant) -> Duration {
        self.by_url.retain(|_, due| *due > now);
        let until = now + SOURCE_RETRY;
        if self.by_url.len() >= MAX_SOURCE_RETRIES && !self.by_url.contains_key(url) {
            // Bound the key set even when a fast-scrolling page changes every URI.
            self.overflow_until = Some(until);
        } else {
            self.by_url.insert(url.to_owned(), until);
        }
        SOURCE_RETRY
    }

    fn remaining(&self, url: &str, now: Instant) -> Option<Duration> {
        self.by_url.get(url).copied().max(self.overflow_until)
            .filter(|&due| due > now).map(|due| due - now)
    }
}

static SHARED_SIZED_LOADER: OnceLock<Arc<SizedLoader>> = OnceLock::new();

/// Read an already-decoded sized image without starting the pool, scheduling
/// a decode, touching the bytes loader, or updating the cache's eviction age.
/// The render pass must keep only its derived tiny value, not the image.
pub(crate) fn with_existing_sized_image<T>(
    uri: &str, read: impl FnOnce(&ColorImage) -> T,
) -> Option<T> {
    let plain = uri.strip_suffix(ui::widgets::BLUR_BOTTOM_SUFFIX)
        .or_else(|| uri.strip_suffix(ui::widgets::BLUR_SUFFIX)).unwrap_or(uri);
    let (source, _, _, _) = ui::widgets::parse_sized(plain)?;
    if !crate::local_art::is_registered_uri(source) {
        return None;
    }
    SHARED_SIZED_LOADER.get()?.with_ready_image(uri, read)
}

impl SizedLoader {
    fn with_ready_image<T>(&self, uri: &str, read: impl FnOnce(&ColorImage) -> T) -> Option<T> {
        let image = {
            let entries = self.entries.lock().ok()?;
            match entries.get(uri)? {
                Entry::Ready(image, _) => Arc::clone(image),
                _ => return None,
            }
        };
        // Never hold the cache lock through a renderer callback. The borrowed
        // image drops immediately after it; no new cache owner is retained.
        Some(read(&image))
    }

    /// Returns the process-wide shared [`SizedLoader`] worker pool and cache so
    /// secondary `egui::Context` instances (e.g. in-game layers or auxiliary
    /// windows) reuse the same decode worker threads and decoded cache.
    pub fn shared() -> Arc<Self> {
        Arc::clone(SHARED_SIZED_LOADER.get_or_init(|| {
            let entries: Arc<Mutex<CoverEntries<Entry>>> = Default::default();
            let (tx, rx) = std::sync::mpsc::sync_channel::<Job>(MAX_QUEUED_JOBS);
            let rx = Arc::new(Mutex::new(rx));
            let source_retry = Arc::new(Mutex::new(SourceRetry::default()));
            // A few decoders: enough to keep up with scrolling, few enough that a
            // page of art doesn't hold dozens of full-size pictures at once.
            let threads = std::thread::available_parallelism().map(|n| (n.get() / 2).clamp(1, 3)).unwrap_or(2);
            for i in 0..threads {
                let (rx, entries, retry) = (rx.clone(), entries.clone(), source_retry.clone());
                let _ = std::thread::Builder::new().name(format!("picture-decode-{i}")).spawn(move || worker(&rx, &entries, &retry));
            }
            Arc::new(SizedLoader { entries, jobs: Mutex::new(tx), meter: Default::default(),
                swept: Mutex::new(Instant::now()), source_retry })
        }))
    }

    pub fn install(ctx: &egui::Context) {
        ctx.add_image_loader(Self::shared());
    }

    /// Drop decoded pictures that were never uploaded (scrolled past while decoding)
    /// and enforce bounded LRU / failed-entry caps.
    fn sweep(&self) {
        let mut swept = self.swept.lock().unwrap();
        if swept.elapsed() < DEMAND_SWEEP {
            return;
        }
        let now = Instant::now();
        *swept = now;
        let mut map = self.entries.lock().unwrap();
        evict_sized_entries(&mut map, None, now, MAX_READY_BYTES, MAX_READY_ENTRIES, MAX_FAILED_ENTRIES);
    }
}

enum DecodeOutcome {
    Image(Result<ColorImage, String>),
    Retry,
    Retired,
}
fn live_decode_demand(
    entries: &mut CoverEntries<Entry>,
    uri: &str,
    request: &Arc<DecodeRequest>,
    now: Instant,
) -> Option<Instant> {
    let Entry::Pending { job: active, last_demand, .. } = entries.get(uri)? else {
        return None;
    };
    if !Arc::ptr_eq(active, request) {
        return None; // An older queued job must never remove a replacement.
    }
    let last_demand = *last_demand;
    if now.saturating_duration_since(last_demand) >= IDLE_PENDING {
        entries.remove(uri);
        return None;
    }
    Some(last_demand)
}

fn decoded_entry(
    result: Result<ColorImage, String>, last_demand: Instant, now: Instant,
) -> Entry {
    match result {
        Ok(image) if rgba_ready_bytes(&image) <= MAX_READY_BYTES
            && image.size.iter().all(|&side| side <= MAX_READY_SIDE as usize) =>
            Entry::Ready(Arc::new(image), last_demand),
        Ok(_) => Entry::Failed("image exceeds Ready budget".into(), now),
        Err(e) => Entry::Failed(e, now),
    }
}

fn decode_request(
    request: &DecodeRequest,
    resizer: &mut fast_image_resize::Resizer,
    still_wanted: impl FnOnce() -> bool,
) -> DecodeOutcome {
    if !crate::local_art::is_registered_uri(&request.source) {
        return DecodeOutcome::Retired;
    }
    // This can parse image/container headers and must not run in load()/paint.
    let cost = match decode_cost(&request.bytes) {
        Ok(cost) if cost <= MAX_RESERVED_BYTES => cost,
        result => return DecodeOutcome::Image(Err(
            result.err().unwrap_or_else(|| "image exceeds decode budget".into()),
        )),
    };
    // A demand can retire even while parsing the header. Do not grow the
    // reserve or start the full decoder for that abandoned generation.
    if !still_wanted() {
        return DecodeOutcome::Retired;
    }
    if !request.reservation.lock().unwrap().grow_to(cost) {
        return DecodeOutcome::Retry;
    }
    DecodeOutcome::Image(decode_with(
        &request.bytes, request.cover, request.w, request.h, resizer,
        crate::local_art::is_local_art_uri(&request.source),
    ).map(|mut image| {
        match request.blur {
            Blur::None => {}
            Blur::Bottom => blur_bottom_with(&mut image, resizer),
            Blur::All => blur_all_with(&mut image, resizer),
        }
        image
    }))
}

fn run_job(
    job: Job,
    resizer: &mut fast_image_resize::Resizer,
    entries: &Mutex<CoverEntries<Entry>>,
    source_retry: &Mutex<SourceRetry>,
) {
    let Some(request) = job.request.upgrade() else { return };
    let live = || live_decode_demand(
        &mut entries.lock().unwrap(), &job.uri, &request, Instant::now(),
    ).is_some();
    if !live() {
        return;
    }
    let result = decode_request(&request, resizer, live);
    let mut map = entries.lock().unwrap();
    let now = Instant::now();
    // Check the same demand again before publishing. A running decoder
    // still owns its reservation until its allocations are dropped.
    let Some(last_demand) = live_decode_demand(&mut map, &job.uri, &request, now) else {
        return;
    };
    let Some(Entry::Pending { waiters, .. }) = map.get_mut(&job.uri) else { return };
    let waiters = std::mem::take(waiters);
    if !crate::local_art::is_registered_uri(&request.source) || matches!(&result, DecodeOutcome::Retired) {
        map.remove(&job.uri);
        drop(map);
        for wake in waiters {
            wake.repaint();
        }
        return;
    }
    let result = match result {
        DecodeOutcome::Image(result) => result,
        DecodeOutcome::Retry => {
            // Share one retry time among all fit sizes for the same source,
            // only when a visible consumer is actually waiting.
            let delay = (!waiters.is_empty())
                .then(|| source_retry.lock().unwrap().defer(&request.source, now));
            map.remove(&job.uri);
            drop(map);
            if let Some(delay) = delay {
                for wake in waiters {
                    wake.repaint_after(delay);
                }
            }
            return;
        }
        DecodeOutcome::Retired => unreachable!("retired sizes were removed above"),
    };
    let entry = decoded_entry(result, last_demand, now);
    // Ready priority comes from demand, not from whichever decoder
    // happened to finish last. Do not exempt the just-finished bitmap:
    // it may be from the previous scale or the card the user left.
    let keep = matches!(&entry, Entry::Failed(..)).then(|| job.uri.clone());
    map.insert(job.uri, entry);
    evict_sized_entries(&mut map, keep.as_deref(), now, MAX_READY_BYTES, MAX_READY_ENTRIES, MAX_FAILED_ENTRIES);
    drop(map);
    // Leave intentional animated-image fallback intact. Never turn a disk
    // miss, expired registration, or capacity retry into a full-size decode.
    if !is_animated_image(&request.bytes) {
        for loader in job.bytes_ctx.loaders().bytes.lock().iter() {
            loader.forget(&request.source);
        }
    }
    for wake in waiters {
        wake.repaint();
    }
}

fn worker(rx: &Mutex<Receiver<Job>>, entries: &Mutex<CoverEntries<Entry>>, source_retry: &Mutex<SourceRetry>) {
    let mut resizer = fast_image_resize::Resizer::new();
    loop {
        let Ok(job) = rx.lock().unwrap().recv() else { return };
        run_job(job, &mut resizer, entries, source_retry);
    }
}

/// Fast O(1) RIFF/VP8X header check for animated WebP (RFC 9649).
/// Animated WebP files always begin with `RIFF....WEBPVP8X` (chunk size >= 10)
/// with the Animation flag (bit 1, `0x02`) set at byte offset 20.
fn is_animated_webp(bytes: &[u8]) -> bool {
    if bytes.len() < 30 {
        return false;
    }
    &bytes[0..4] == b"RIFF"
        && &bytes[8..12] == b"WEBP"
        && &bytes[12..16] == b"VP8X"
        && u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) >= 10
        && (bytes[20] & 0x02) != 0
}

/// Fast header check for animated GIF, APNG, or WebP without instantiating a full decoder.
fn is_animated_image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"GIF8")
        || is_animated_webp(bytes)
        || (bytes.starts_with(b"\x89PNG\r\n\x1a\n")
            && bytes.get(..1024).unwrap_or(bytes).windows(4).any(|w| w == b"acTL"))
}

fn premultiply_rgba(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        let a = u16::from(px[3]);
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            for c in &mut px[..3] {
                *c = ((u16::from(*c) * a + 127) / 255) as u8;
            }
        }
    }
}

fn unpremultiply_rgba(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        let a = u16::from(px[3]);
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            for c in &mut px[..3] {
                *c = (((u16::from(*c) * 255 + a / 2) / a).min(255)) as u8;
            }
        }
    }
}

fn resize_rgba_fallback(
    src_buf: &[u8],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
    premultiply_alpha: bool,
) -> Option<Vec<u8>> {
    let mut raw = src_buf.to_vec();
    if premultiply_alpha {
        premultiply_rgba(&mut raw);
    }
    let rgba = image::RgbaImage::from_raw(sw, sh, raw)?;
    let mut resized = image::imageops::resize(&rgba, dw, dh, image::imageops::FilterType::Triangle).into_raw();
    if premultiply_alpha {
        unpremultiply_rgba(&mut resized);
    }
    Some(resized)
}

/// Resize an RGBA8 buffer using `fast_image_resize`, falling back to `imageops::resize` only on error.
fn resize_rgba(
    src_buf: &[u8],
    sw: u32,
    sh: u32,
    dw: u32,
    dh: u32,
    resizer: &mut fast_image_resize::Resizer,
    premultiply_alpha: bool,
) -> Vec<u8> {
    use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, images::{Image, ImageRef}};
    if let Ok(src) = ImageRef::new(sw, sh, src_buf, PixelType::U8x4) {
        let mut dst = Image::new(dw, dh, PixelType::U8x4);
        let opts = ResizeOptions::new()
            .resize_alg(ResizeAlg::Convolution(FilterType::Bilinear))
            .use_alpha(premultiply_alpha);
        if resizer.resize(&src, &mut dst, &opts).is_ok() {
            return dst.buffer().to_vec();
        }
    }
    if let Some(resized) = resize_rgba_fallback(src_buf, sw, sh, dw, dh, premultiply_alpha) {
        return resized;
    }
    src_buf.to_vec()
}

/// Fast O(w*h) 3-pass separable box blur on an RGBA8 buffer (approximates Gaussian blur).
fn box_blur_rgba(buf: &mut [u8], w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 || radius == 0 || buf.len() != w * h * 4 {
        return;
    }
    let mut tmp = vec![0u8; buf.len()];
    let window = (radius * 2 + 1) as u32;
    for _ in 0..3 {
        // Horizontal pass: buf -> tmp
        for y in 0..h {
            let row = y * w;
            let mut sum = [0u32; 4];
            for dx in -(radius as isize)..=(radius as isize) {
                let sx = dx.clamp(0, (w - 1) as isize) as usize;
                let off = (row + sx) * 4;
                for c in 0..4 {
                    sum[c] += u32::from(buf[off + c]);
                }
            }
            for x in 0..w {
                let dst = (row + x) * 4;
                for c in 0..4 {
                    tmp[dst + c] = (sum[c] / window) as u8;
                }
                let out_x = (x as isize - radius as isize).clamp(0, (w - 1) as isize) as usize;
                let in_x = (x as isize + radius as isize + 1).clamp(0, (w - 1) as isize) as usize;
                let out_off = (row + out_x) * 4;
                let in_off = (row + in_x) * 4;
                for c in 0..4 {
                    sum[c] = sum[c] + u32::from(buf[in_off + c]) - u32::from(buf[out_off + c]);
                }
            }
        }
        // Vertical pass: tmp -> buf
        for x in 0..w {
            let mut sum = [0u32; 4];
            for dy in -(radius as isize)..=(radius as isize) {
                let sy = dy.clamp(0, (h - 1) as isize) as usize;
                let off = (sy * w + x) * 4;
                for c in 0..4 {
                    sum[c] += u32::from(tmp[off + c]);
                }
            }
            for y in 0..h {
                let dst = (y * w + x) * 4;
                for c in 0..4 {
                    buf[dst + c] = (sum[c] / window) as u8;
                }
                let out_y = (y as isize - radius as isize).clamp(0, (h - 1) as isize) as usize;
                let in_y = (y as isize + radius as isize + 1).clamp(0, (h - 1) as isize) as usize;
                let out_off = (out_y * w + x) * 4;
                let in_off = (in_y * w + x) * 4;
                for c in 0..4 {
                    sum[c] = sum[c] + u32::from(tmp[in_off + c]) - u32::from(tmp[out_off + c]);
                }
            }
        }
    }
}

/// Decode, then shrink so the picture still covers (or fits in) `w`×`h`.
#[cfg(test)]
fn decode(bytes: &[u8], cover: bool, w: u32, h: u32) -> Result<ColorImage, String> {
    let mut resizer = fast_image_resize::Resizer::new();
    decode_with(bytes, cover, w, h, &mut resizer, false)
}

fn decode_with(
    bytes: &[u8],
    cover: bool,
    w: u32,
    h: u32,
    resizer: &mut fast_image_resize::Resizer,
    orient_local_jpeg: bool,
) -> Result<ColorImage, String> {
    if is_animated_webp(bytes) {
        return Err(ui::widgets::USE_ORIGINAL_IMAGE.into());
    }
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?;
    let mut limits = image_limits();
    reader.limits(limits.clone());
    let img = if orient_local_jpeg && reader.format() == Some(image::ImageFormat::Jpeg) {
        use image::ImageDecoder as _;
        let mut decoder = reader.into_decoder().map_err(|e| e.to_string())?;
        // Retain ImageReader::decode's buffer accounting. The worker's existing
        // per-pixel reservation also covers the JPEG orientation transform.
        limits.reserve(decoder.total_bytes()).map_err(|e| e.to_string())?;
        decoder.set_limits(limits).map_err(|e| e.to_string())?;
        let orientation = decoder
            .orientation()
            .unwrap_or(image::metadata::Orientation::NoTransforms);
        let mut raster = image::DynamicImage::from_decoder(decoder).map_err(|e| e.to_string())?;
        raster.apply_orientation(orientation);
        raster
    } else {
        reader.decode().map_err(|e| e.to_string())?
    };
    let (iw, ih) = (img.width().max(1), img.height().max(1));
    let (nw, nh) = ready_dimensions(iw, ih, w, h, cover);
    let rgba = img.into_rgba8();
    if (nw, nh) != (iw, ih) {
        let resized = resize_rgba(rgba.as_raw(), iw, ih, nw, nh, resizer, true);
        return Ok(ColorImage::from_rgba_unmultiplied([nw as usize, nh as usize], &resized));
    }
    Ok(ColorImage::from_rgba_unmultiplied([nw as usize, nh as usize], rgba.as_raw()))
}

fn ready_dimensions(iw: u32, ih: u32, w: u32, h: u32, cover: bool) -> (u32, u32) {
    let (sx, sy) = (f64::from(w) / f64::from(iw), f64::from(h) / f64::from(ih));
    let scale = if cover { sx.max(sy) } else { sx.min(sy) };
    let requested = if scale < 0.9 {
        (((f64::from(iw) * scale).ceil() as u32).max(1),
         ((f64::from(ih) * scale).ceil() as u32).max(1))
    } else {
        (iw, ih)
    };
    let pixels = u64::from(requested.0) * u64::from(requested.1);
    let cap = (MAX_READY_BYTES / 4) as u64;
    if pixels <= cap && requested.0.max(requested.1) <= MAX_READY_SIDE {
        return requested;
    }
    // A cover of a very wide source can otherwise exceed the byte budget
    // or the native host's upload side even at a small requested size.
    let shrink = (cap as f64 / pixels as f64).sqrt()
        .min(f64::from(MAX_READY_SIDE) / f64::from(requested.0.max(requested.1)))
        .min(1.0);
    let nw = ((f64::from(requested.0) * shrink).floor() as u32).max(1);
    let nh = ((f64::from(requested.1) * shrink).floor() as u32).max(1)
        .min(((cap / u64::from(nw)).max(1)) as u32);
    (nw, nh)
}

fn blur_quarter_scale(image: &ColorImage, radius: usize, resizer: &mut fast_image_resize::Resizer) -> Vec<u8> {
    let [w, h] = image.size;
    let mut raw = Vec::with_capacity(w * h * 4);
    for p in &image.pixels {
        raw.extend_from_slice(&p.to_array());
    }
    let sw = (w as u32 / 4).max(1);
    let sh = (h as u32 / 4).max(1);
    let mut small = resize_rgba(&raw, w as u32, h as u32, sw, sh, resizer, false);
    box_blur_rgba(&mut small, sw as usize, sh as usize, radius);
    resize_rgba(&small, sw, sh, w as u32, h as u32, resizer, false)
}

/// Bake a smooth vertical blur into the existing artwork. Only the small
/// copy needs a blur pass, and both samples use the same coordinates.
#[cfg(test)]
fn blur_bottom(image: &mut ColorImage) {
    let mut resizer = fast_image_resize::Resizer::new();
    blur_bottom_with(image, &mut resizer);
}

fn blur_bottom_with(image: &mut ColorImage, resizer: &mut fast_image_resize::Resizer) {
    use egui::Color32;
    let [w, h] = image.size;
    if w == 0 || h == 0 {
        return;
    }
    let soft = blur_quarter_scale(image, 3, resizer);
    for (y, (sharp, blurred)) in image.pixels.chunks_exact_mut(w).zip(soft.chunks_exact(w * 4)).enumerate() {
        let k = ((y as f32 / h as f32 - 0.34) / 0.60).clamp(0.0, 1.0);
        let weight = (256.0 * k * k * (3.0 - 2.0 * k)).round() as u16;
        if weight == 0 {
            continue;
        }
        for (pixel, other) in sharp.iter_mut().zip(blurred.chunks_exact(4)) {
            let from = pixel.to_array();
            let mix = |i: usize| ((u16::from(from[i]) * (256 - weight) + u16::from(other[i]) * weight) / 256) as u8;
            *pixel = Color32::from_rgba_premultiplied(mix(0), mix(1), mix(2), mix(3));
        }
    }
}

/// Blur the whole picture strongly (Steam's `backdrop-filter: blur`), on a
/// quarter-size copy scaled back up.
fn blur_all_with(image: &mut ColorImage, resizer: &mut fast_image_resize::Resizer) {
    let [w, h] = image.size;
    if w == 0 || h == 0 {
        return;
    }
    let soft = blur_quarter_scale(image, 5, resizer);
    for (pixel, other) in image.pixels.iter_mut().zip(soft.chunks_exact(4)) {
        *pixel = egui::Color32::from_rgba_premultiplied(other[0], other[1], other[2], other[3]);
    }
}

const MAX_PENDING_WAITERS: usize = 4;

fn push_unique_waiter(waiters: &mut Vec<SizedWake>, ctx: &egui::Context, uri: &str) {
    SizedWake::new(ctx, uri).join(waiters, MAX_PENDING_WAITERS);
}

fn preempt_warm_pending(map: &mut CoverEntries<Entry>) -> bool {
    let victim = map
        .iter()
        .filter_map(|(uri, entry)| match entry {
            Entry::Pending { job, waiters, last_demand }
                if waiters.is_empty() && Arc::strong_count(job) == 1 =>
            {
                Some((*last_demand, uri.clone()))
            }
            _ => None,
        })
        .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
        .map(|(_, uri)| uri);
    victim.is_some_and(|uri| map.remove(&uri).is_some())
}

impl ImageLoader for SizedLoader {
    fn id(&self) -> &str {
        egui::generate_loader_id!(SizedLoader)
    }

    fn load(&self, ctx: &egui::Context, uri: &str, _: SizeHint) -> ImageLoadResult {
        let visible = !is_warm_image_demand(ctx, uri);
        let (plain, blur) = match (uri.strip_suffix(ui::widgets::BLUR_BOTTOM_SUFFIX), uri.strip_suffix(ui::widgets::BLUR_SUFFIX)) {
            (Some(p), _) => (p, Blur::Bottom),
            (None, Some(p)) => (p, Blur::All),
            (None, None) => (uri, Blur::None),
        };
        let Some((url, cover, w, h)) = ui::widgets::parse_sized(plain) else {
            return Err(LoadError::NotSupported);
        };
        if !crate::local_art::is_registered_uri(url) {
            return Err(LoadError::Loading("local artwork registration retired".into()));
        }
        let (probe, mut reservation) = {
            let now = Instant::now();
            let mut map = self.entries.lock().unwrap();
            let mut retire = false;
            match map.get_mut(uri) {
                Some(Entry::Probing(_)) => {
                    if visible {
                        ctx.request_repaint_after(Duration::from_millis(33));
                    }
                    return Ok(ImagePoll::Pending { size: None });
                }
                Some(Entry::Pending { waiters, last_demand, .. })
                    if now.saturating_duration_since(*last_demand) < IDLE_PENDING =>
                {
                    if visible {
                        *last_demand = now;
                        push_unique_waiter(waiters, ctx, uri);
                        drop(map);
                        ctx.request_repaint_after(PENDING_REPAINT);
                    } else if waiters.is_empty() {
                        *last_demand = now;
                    }
                    return Ok(ImagePoll::Pending { size: None });
                }
                // A return to this card after the idle cutoff is a new
                // demand, not permission for an old job to publish.
                Some(Entry::Pending { .. }) => retire = true,
                Some(Entry::Ready(image, at)) => {
                    *at = now;
                    return Ok(ImagePoll::Ready { image: image.clone() });
                }
                Some(Entry::Failed(e, at)) => {
                    if now.saturating_duration_since(*at) < FAILED_TTL {
                        return Err(LoadError::Loading(e.clone()));
                    }
                    retire = true;
                }
                None => {}
            }
            if retire {
                map.remove(uri);
            }
            // An adjacent size of the same cover already owns a decode. Give
            // it a chance to publish before admitting a competing reservation.
            // Do not renew its demand from this size: scrolling away must
            // still retire an old generation at the original idle deadline.
            let competing = scroll_cover(uri).is_some_and(|request|
                map.candidates(request.source).any(|(other, entry)| {
                    request.nearby(other).is_some()
                        && match entry {
                            Entry::Probing(_) => true,
                            Entry::Pending { last_demand, .. } =>
                                now.saturating_duration_since(*last_demand) < IDLE_PENDING,
                            _ => false,
                        }
                })
            );
            if competing {
                drop(map);
                if visible {
                    ctx.request_repaint_after(SOURCE_RETRY);
                }
                return Ok(ImagePoll::Pending { size: None });
            }
            if let Some(remaining) = self.source_retry.lock().unwrap().remaining(url, now) {
                if visible {
                    ctx.request_repaint_after(remaining);
                }
                return Ok(ImagePoll::Pending { size: None });
            }
            let reservation = Reservation::acquire(&self.meter, 0).or_else(|| {
                (visible && preempt_warm_pending(&mut map))
                    .then(|| Reservation::acquire(&self.meter, 0))
                    .flatten()
            });
            let Some(reservation) = reservation else {
                if visible {
                    ctx.request_repaint_after(self.source_retry.lock().unwrap().defer(url, now));
                }
                return Ok(ImagePoll::Pending { size: None });
            };
            // Install a generation *before* calling another loader: it may yield while
            // another view forgets or replaces this URI.
            let probe = Arc::new(());
            map.insert(uri.to_owned(), Entry::Probing(probe.clone()));
            (probe, reservation)
        };
        let source = ctx.try_load_bytes(url);
        let mut map = self.entries.lock().unwrap();
        if !matches!(map.get(uri), Some(Entry::Probing(active)) if Arc::ptr_eq(active, &probe)) {
            return Ok(ImagePoll::Pending { size: None });
        }
        map.remove(uri);
        match source {
            Ok(BytesPoll::Ready { bytes, .. }) => {
                if bytes.len() > MAX_SOURCE_BYTES {
                    let error = "image source exceeds byte limit".to_owned();
                    let now = Instant::now();
                    map.insert(uri.to_owned(), Entry::Failed(error.clone(), now));
                    evict_sized_entries(&mut map, Some(uri), now, MAX_READY_BYTES, MAX_READY_ENTRIES, MAX_FAILED_ENTRIES);
                    return Err(LoadError::Loading(error));
                }
                let mut grew = reservation.grow_to(bytes.len());
                while !grew && visible && preempt_warm_pending(&mut map) {
                    grew = reservation.grow_to(bytes.len());
                }
                if !grew {
                    drop(map);
                    if visible {
                        ctx.request_repaint_after(self.source_retry.lock().unwrap().defer(url, Instant::now()));
                    }
                    return Ok(ImagePoll::Pending { size: None });
                }
                let request = Arc::new(DecodeRequest {
                    reservation: Mutex::new(reservation), source: url.to_owned(), bytes, cover, blur, w, h,
                });
                let job = Job { uri: uri.to_owned(), request: Arc::downgrade(&request), bytes_ctx: ctx.clone() };
                let waiters = if visible { vec![SizedWake::new(ctx, uri)] } else { Vec::new() };
                map.insert(uri.to_owned(), Entry::Pending {
                    job: request, waiters, last_demand: Instant::now(),
                });
                let queued = self.jobs.lock().unwrap().try_send(job);
                match queued {
                    Ok(()) => {
                        drop(map);
                        if visible {
                            ctx.request_repaint_after(PENDING_REPAINT);
                        }
                    }
                    Err(TrySendError::Full(_)) => {
                        // One source has one earliest retry, even across different fit sizes.
                        map.remove(uri);
                        drop(map);
                        if visible {
                            ctx.request_repaint_after(self.source_retry.lock().unwrap().defer(url, Instant::now()));
                        }
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        let now = Instant::now();
                        let error = "no decoder".to_owned();
                        map.insert(uri.to_string(), Entry::Failed(error.clone(), now));
                        evict_sized_entries(&mut map, Some(uri), now, MAX_READY_BYTES, MAX_READY_ENTRIES, MAX_FAILED_ENTRIES);
                        return Err(LoadError::Loading(error));
                    }
                }
                Ok(ImagePoll::Pending { size: None })
            }
            Ok(BytesPoll::Pending { size }) => Ok(ImagePoll::Pending { size }),
            Err(e) => Err(e),
        }
    }

    fn end_pass(&self, _pass_index: u64) {
        self.sweep();
    }

    fn forget(&self, uri: &str) {
        // CoverEntries::retain also unindexes the dropped portrait keys.
        // Dropping a Pending or Probing entry revokes that exact generation;
        // a worker still holding the old request cannot republish it.
        let mut entries = self.entries.lock().unwrap();
        if plain_source_uri(uri) != uri {
            // A valid sized key cannot be the raw parent of another sized key.
            // Scroll uploads retire these exact raster owners one at a time.
            entries.remove(uri);
        } else {
            entries.retain(|candidate, _| !forgotten_image_matches(candidate, uri));
        }
    }

    fn forget_all(&self) {
        self.entries.lock().unwrap().clear();
        *self.source_retry.lock().unwrap() = SourceRetry::default();
    }

    fn byte_size(&self) -> usize {
        self.entries.lock().unwrap().values().map(|e| if let Entry::Ready(i, _) = e { i.pixels.len() * 4 } else { 0 }).sum()
    }

    fn has_pending(&self) -> bool {
        self.entries.lock().unwrap().values().any(|e| matches!(e, Entry::Probing(_) | Entry::Pending { .. }))
    }
}

#[cfg(test)]
pub(crate) struct SizedTestQueue {
    rx: Receiver<Job>,
    resizer: fast_image_resize::Resizer,
}

#[cfg(test)]
pub(crate) struct SizedBudgetHold {
    _reservation: Reservation,
}

#[cfg(test)]
impl SizedLoader {
    pub(crate) fn test_suspended() -> (Arc<Self>, SizedTestQueue) {
        let (tx, rx) = std::sync::mpsc::sync_channel(MAX_QUEUED_JOBS);
        (
            Arc::new(Self {
                entries: Default::default(),
                jobs: Mutex::new(tx),
                meter: Default::default(),
                swept: Mutex::new(Instant::now()),
                source_retry: Default::default(),
            }),
            SizedTestQueue { rx, resizer: fast_image_resize::Resizer::new() },
        )
    }

    pub(crate) fn test_run_next_job(&self, queue: &mut SizedTestQueue) -> bool {
        let Ok(job) = queue.rx.try_recv() else { return false };
        run_job(job, &mut queue.resizer, &self.entries, &self.source_retry);
        true
    }

    pub(crate) fn test_expire_pending(&self, uri: &str) -> bool {
        let mut entries = self.entries.lock().unwrap();
        if let Some(Entry::Pending { last_demand, .. }) = entries.get_mut(uri) {
            *last_demand = Instant::now() - IDLE_PENDING;
            true
        } else {
            false
        }
    }

    pub(crate) fn test_sweep_now(&self) {
        let now = Instant::now();
        *self.swept.lock().unwrap() = now;
        let mut map = self.entries.lock().unwrap();
        evict_sized_entries(&mut map, None, now, MAX_READY_BYTES, MAX_READY_ENTRIES, MAX_FAILED_ENTRIES);
    }

    pub(crate) fn test_home_waiter(&self, uri: &str, ctx: &egui::Context, view: egui::ViewportId, visit: &HomeStockVisit) -> bool {
        matches!(self.entries.lock().unwrap().get(uri), Some(Entry::Pending { waiters, .. })
            if waiters.iter().any(|w| w.live_home(ctx, view, visit)))
    }

    pub(crate) fn test_pending_waiters(&self, uri: &str) -> Option<usize> {
        match self.entries.lock().unwrap().get(uri) {
            Some(Entry::Pending { waiters, .. }) => Some(waiters.len()),
            _ => None,
        }
    }

    pub(crate) fn test_queued_jobs(&self) -> usize {
        self.meter.lock().unwrap().jobs
    }

    pub(crate) fn test_is_ready(&self, uri: &str) -> bool {
        matches!(self.entries.lock().unwrap().get(uri), Some(Entry::Ready(..)))
    }

    pub(crate) fn test_is_failed(&self, uri: &str) -> bool {
        matches!(self.entries.lock().unwrap().get(uri), Some(Entry::Failed(..)))
    }

    pub(crate) fn test_has_entry(&self, uri: &str) -> bool {
        self.entries.lock().unwrap().contains_key(uri)
    }

    pub(crate) fn test_hold_remaining_budget(&self, leave_bytes: usize) -> SizedBudgetHold {
        let bytes = {
            let used = self.meter.lock().unwrap();
            MAX_RESERVED_BYTES
                .saturating_sub(leave_bytes)
                .saturating_sub(used.bytes)
        };
        SizedBudgetHold {
            _reservation: Reservation::acquire(&self.meter, bytes)
                .expect("reserve remaining test budget"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jpeg(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::from_fn(w, h, |x, y| image::Rgb([(x % 256) as u8, (y % 256) as u8, 128]));
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Jpeg).unwrap();
        out.into_inner()
    }

    #[test]
    fn ui_w14_wide_ready_cover_is_bounded_and_nearly_preserves_aspect() {
        for (iw, ih) in [(26_000, 384), (384, 26_000)] {
            let (w, h) = ready_dimensions(iw, ih, 512, 512, true);
            assert!(u64::from(w) * u64::from(h) * 4 <= MAX_READY_BYTES as u64);
            assert!(w.max(h) <= MAX_READY_SIDE);
            assert!(w < iw && h < ih);
            assert!(((w as f64 / h as f64) / (iw as f64 / ih as f64) - 1.0).abs() < 0.01);
        }
        assert_eq!(ready_dimensions(600, 900, 200, 300, true), (200, 300));
    }

    #[test]
    fn ui_w14_current_ready_image_is_not_exempt_from_single_entry_cap() {
        let now = Instant::now();
        let bitmap = Arc::new(ColorImage::filled([8, 8], egui::Color32::BLACK));
        let mut entries = CoverEntries::from([("retained".into(), Entry::Ready(bitmap, now))]);
        evict_sized_entries(&mut entries, Some("retained"), now, 128, MAX_READY_ENTRIES, MAX_FAILED_ENTRIES);
        assert!(entries.is_empty());
    }

    #[test]
    fn ui_w14_leaving_page_releases_idle_decode_reservation() {
        let at = Instant::now();
        let meter = Arc::new(Mutex::new(LimitsUsed::default()));
        let request = Arc::new(DecodeRequest {
            reservation: Mutex::new(Reservation::acquire(&meter, 16).unwrap()), source: String::new(),
            bytes: egui::load::Bytes::Static(&[]), cover: false, blur: Blur::None, w: 1, h: 1,
        });
        let queued = Arc::downgrade(&request);
        let mut entries = CoverEntries::from([("old".into(), Entry::Pending {
            job: request, waiters: Vec::new(), last_demand: at,
        })]);
        evict_sized_entries(&mut entries, None, at + IDLE_PENDING, MAX_READY_BYTES, MAX_READY_ENTRIES, MAX_FAILED_ENTRIES);
        assert!(queued.upgrade().is_none());
        assert!(entries.is_empty());
        assert_eq!(meter.lock().unwrap().jobs, 0);
    }

    #[test]
    fn w40_expired_decode_does_not_charge_or_retire_the_replacement() {
        let at = Instant::now();
        let meter = Arc::new(Mutex::new(LimitsUsed::default()));
        let make_request = || Arc::new(DecodeRequest {
            reservation: Mutex::new(Reservation::acquire(&meter, 16).unwrap()),
            source: String::new(), bytes: egui::load::Bytes::Static(&[]),
            cover: false, blur: Blur::None, w: 1, h: 1,
        });
        let stale = make_request();
        let replacement = make_request();
        let mut entries = CoverEntries::from([("A@1.5".into(), Entry::Pending {
            job: Arc::clone(&stale), waiters: Vec::new(), last_demand: at,
        })]);
        let now = at + IDLE_PENDING;
        assert_eq!(live_decode_demand(&mut entries, "A@1.5", &stale, now), None);
        assert!(entries.is_empty());
        drop(stale);
        assert_eq!(meter.lock().unwrap().bytes, 16);
        entries.insert("A@1.5".into(), Entry::Pending {
            job: Arc::clone(&replacement), waiters: Vec::new(), last_demand: now,
        });
        let obsolete = make_request();
        assert_eq!(live_decode_demand(&mut entries, "A@1.5", &obsolete, now), None);
        assert_eq!(live_decode_demand(&mut entries, "A@1.5", &replacement, now), Some(now));
        drop(obsolete);
        entries.clear();
        drop(replacement);
        let used = meter.lock().unwrap();
        assert_eq!((used.jobs, used.bytes), (0, 0));
    }

    #[test]
    fn w40_late_thumb_at_previous_scale_loses_to_reversed_current_demand() {
        let start = Instant::now();
        let back = start + Duration::from_millis(50);
        let late = back + Duration::from_millis(10);
        let pixels = || Ok(ColorImage::filled([1, 1], egui::Color32::WHITE));
        let mut map = CoverEntries::from([
            ("A@1.5".into(), decoded_entry(pixels(), back, back)),
            ("B@1.0".into(), decoded_entry(pixels(), start, late)),
            ("A@1.0".into(), decoded_entry(pixels(), start, start)),
        ]);
        evict_sized_entries(&mut map, None, late, 1024, 2, MAX_FAILED_ENTRIES);
        assert!(map.contains_key("A@1.5"));
        assert!(!map.contains_key("B@1.0"));
    }

    #[test]
    fn ui_w14_retry_same_source_gate_with_120hz_polls() {
        let now = Instant::now();
        let mut retry = SourceRetry::default();
        assert_eq!(retry.defer("asset", now), SOURCE_RETRY);
        for frame in 1..12 {
            assert!(retry.remaining("asset", now + Duration::from_micros(frame * 8_333)).is_some());
        }
        assert_eq!(retry.remaining("asset", now + SOURCE_RETRY), None);
        assert_eq!(retry.remaining("different asset", now), None);
    }

    #[test]
    fn w28_local_art_decode_budget_waits_without_original_size_fallback() {
        let meter = Arc::new(Mutex::new(LimitsUsed::default()));
        let body = egui::load::Bytes::from(jpeg(64, 96));
        let hold = Reservation::acquire(&meter, MAX_RESERVED_BYTES - body.len()).unwrap();
        let work = DecodeRequest {
            reservation: Mutex::new(Reservation::acquire(&meter, body.len()).unwrap()),
            source: "fixture".into(), bytes: body, cover: false, blur: Blur::None, w: 16, h: 24,
        };
        let mut resizer = fast_image_resize::Resizer::new();
        assert!(matches!(decode_request(&work, &mut resizer, || true), DecodeOutcome::Retry));
        drop(hold);
        assert!(matches!(decode_request(&work, &mut resizer, || true),
            DecodeOutcome::Image(Ok(image)) if image.size == [16, 24]));
    }

    #[test]
    fn w28_local_art_stale_registration_is_retired_before_header_parse() {
        let meter = Arc::new(Mutex::new(LimitsUsed::default()));
        let work = DecodeRequest {
            reservation: Mutex::new(Reservation::acquire(&meter, 0).unwrap()),
            source: "file:///aurora-local-art/stale-fixture.png".into(),
            bytes: egui::load::Bytes::Static(b"not an image"), cover: false, blur: Blur::None, w: 16, h: 24,
        };
        let mut resizer = fast_image_resize::Resizer::new();
        assert!(matches!(decode_request(&work, &mut resizer, || true), DecodeOutcome::Retired));
        assert_eq!(meter.lock().unwrap().bytes, 0);
    }

    #[test]
    fn backdrop_keeps_the_top_sharp_and_blurs_the_bottom_in_place() {
        let width = 128;
        let height = 128;
        let mut image = ColorImage::filled([width, height], egui::Color32::BLACK);
        for row in image.pixels.chunks_exact_mut(width) {
            for x in (0..width).step_by(2) {
                row[x] = egui::Color32::WHITE;
            }
        }
        let original = image.clone();
        blur_bottom(&mut image);
        assert_eq!(image.size, original.size);
        assert_eq!(&image.pixels[..width * 40], &original.pixels[..width * 40]);
        let contrast = |y| {
            let i: usize = y * width + width / 2;
            image.pixels[i].r().abs_diff(image.pixels[i + 1].r())
        };
        assert!(contrast(80) < contrast(40));
        assert!(contrast(120) < contrast(80));
    }

    #[test]
    fn resizes_static_webp_and_preserves_animation() {
        let mut encoded = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(128, 64).write_to(&mut encoded, image::ImageFormat::WebP).unwrap();
        assert_eq!(decode(encoded.get_ref(), false, 32, 32).unwrap().size, [32, 16]);
        let animated = b"\
        \x52\x49\x46\x46\x84\x00\x00\x00\x57\x45\x42\x50\x56\x50\x38\x58\
        \x0a\x00\x00\x00\x02\x00\x00\x00\x07\x00\x00\x07\x00\x00\x41\x4e\
        \x49\x4d\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x41\x4e\x4d\x46\
        \x28\x00\x00\x00\x00\x00\x00\x00\x00\x00\x07\x00\x00\x07\x00\x00\
        \x64\x00\x00\x02\x56\x50\x38\x4c\x10\x00\x00\x00\x2f\x07\xc0\x01\
        \x00\x07\x10\xe5\x2e\x45\xff\x03\x11\xd1\xff\x00\x41\x4e\x4d\x46\
        \x28\x00\x00\x00\x00\x00\x00\x00\x00\x00\x07\x00\x00\x07\x00\x00\
        \x64\x00\x00\x00\x56\x50\x38\x4c\x0f\x00\x00\x00\x2f\x07\xc0\x01\
        \x00\x07\x10\x51\xee\xfe\x07\x22\xa2\xff\x01\x00";
        assert_eq!(decode(animated, false, 4, 4).unwrap_err(), ui::widgets::USE_ORIGINAL_IMAGE);
    }

    #[test]
    fn w53_sized_stock_jpeg_does_not_apply_local_exif() {
        let stock = crate::local_art::preview_test_art::quadrant_jpeg(6);
        let meter = Arc::new(Mutex::new(LimitsUsed::default()));
        let request = DecodeRequest {
            reservation: Mutex::new(Reservation::acquire(&meter, stock.len()).unwrap()),
            source: "https://fixture.invalid/w53-stock.jpg".to_owned(),
            bytes: egui::load::Bytes::from(stock),
            cover: false, blur: Blur::None, w: 64, h: 64,
        };
        let DecodeOutcome::Image(Ok(image)) =
            decode_request(&request, &mut fast_image_resize::Resizer::new(), || true)
        else { panic!("offline stock JPEG failed to decode"); };
        assert_eq!(image.size, [64, 43], "stock decodes in original raw orientation");
        let pixel = image.pixels[10 * 64 + 16];
        assert!(pixel.r() > 160 && pixel.g() < 80 && pixel.b() < 80);
    }

    #[test]
    fn shrinks_to_the_drawn_size() {
        let capsule = jpeg(600, 900);
        // Cover 192×384: the width needs 192, the height 384 → 256×384.
        assert_eq!(decode(&capsule, true, 192, 384).unwrap().size, [256, 384]);
        // Contain in 192×384: the width limits → 192×288.
        assert_eq!(decode(&capsule, false, 192, 384).unwrap().size, [192, 288]);
        // Drawn about as large as it is: kept whole.
        assert_eq!(decode(&capsule, true, 600, 900).unwrap().size, [600, 900]);
        assert_eq!(decode(&capsule, true, 2048, 2048).unwrap().size, [600, 900]);
    }

    #[test]
    fn sized_urls_round_trip() {
        let url = "https://shared.steamstatic.com/store_item_assets/steam/apps/10/library_600x900.jpg?t=1";
        let sized = ui::widgets::sized_url(url, egui::vec2(180.0, 270.0), true);
        assert_eq!(ui::widgets::parse_sized(&sized), Some((url, true, 192, 384)));
        // Animations and huge draws stay plain.
        assert_eq!(ui::widgets::sized_url("https://x/a.gif", egui::vec2(10.0, 10.0), true), "https://x/a.gif");
        assert_eq!(ui::widgets::sized_url(url, egui::vec2(4000.0, 100.0), true), url);
    }

    fn png(w: u32, h: u32) -> Vec<u8> {
        let img = image::RgbImage::new(w, h);
        let mut out = std::io::Cursor::new(Vec::new());
        img.write_to(&mut out, image::ImageFormat::Png).unwrap();
        out.into_inner()
    }

    #[test]
    fn decode_rejects_oversized_dimensions_and_alloc() {
        let ok = png(100, 100);
        assert_eq!(decode(&ok, false, 1600, 1200).unwrap().size, [100, 100]);

        // Narrow Workshop strips can exceed 8192 pixels and must be resized.
        let workshop_strip = png(150, 30_393);
        let resized = decode(&workshop_strip, false, 256, 512).unwrap();
        assert!(resized.size[1] <= 512);

        let wide = png(MAX_IMAGE_DIM + 1, 1);
        assert!(decode(&wide, false, 1600, 1200).is_err(), "expected width beyond the image limit to be rejected");

        let tall = png(1, MAX_IMAGE_DIM + 1);
        assert!(decode(&tall, false, 1600, 1200).is_err(), "expected height beyond the image limit to be rejected");

        // 5000x5000 RGB = 75 MB (> 64 MiB max_alloc) within the dimension limit.
        let bomb = png(5000, 5000);
        assert!(decode(&bomb, false, 1600, 1200).is_err(), "expected > 64 MiB allocation to be rejected");
    }

    #[test]
    fn inline_url_wraps_and_caps_through_sized_url() {
        let url = "https://cdn.example/post/banner.png?v=1";
        let wrapped = inline_url(url, 900.0, 700.0, 1.0);
        assert_eq!(ui::widgets::parse_sized(&wrapped), Some((url, false, 1024, 768)));

        // HiDPI scales stay capped at 1600x1200 (step -> 2048x1536) instead of dropping #sir-fit.
        let hidpi = inline_url(url, 900.0, 1200.0, 3.0);
        assert_eq!(ui::widgets::parse_sized(&hidpi), Some((url, false, 2048, 1536)));

        // Zero/tiny widths clamp cleanly without dropping #sir-fit.
        let zero = inline_url("https://cdn.example/shot.jpg", 0.0, 700.0, 1.0);
        assert_eq!(ui::widgets::parse_sized(&zero), Some(("https://cdn.example/shot.jpg", false, 64, 768)));

        // Animations and non-HTTP URIs remain untouched.
        assert_eq!(inline_url("https://cdn.example/anim.gif", 900.0, 700.0, 1.0), "https://cdn.example/anim.gif");
        assert_eq!(inline_url("file:///tmp/x.png", 900.0, 700.0, 1.0), "file:///tmp/x.png");
    }

    #[test]
    fn w25_ready_sized_query_does_not_queue_decode_refresh_age_or_pin_pixels() {
        let at = Instant::now();
        let decoded = Arc::new(ColorImage::new([2, 2], vec![egui::Color32::RED; 4]));
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let meter = Arc::new(Mutex::new(LimitsUsed::default()));
        let request = Arc::new(DecodeRequest { reservation: Mutex::new(Reservation::acquire(&meter, 16).unwrap()), source: String::new(),
            bytes: egui::load::Bytes::Static(&[]), cover: false, blur: Blur::None, w:1, h:1 });
        let map = CoverEntries::from([
            ("ready".to_owned(), Entry::Ready(Arc::clone(&decoded), at)),
            ("pending".to_owned(), Entry::Pending { job: request, waiters: Vec::new(), last_demand: at }),
            ("failed".to_owned(), Entry::Failed("fixture".into(), at)),
        ]);
        let loader = SizedLoader {
            source_retry: Default::default(),
            entries: Arc::new(Mutex::new(map)), jobs: Mutex::new(tx), meter, swept: Mutex::new(at),
        };
        let owners = Arc::strong_count(&decoded);
        let first_pixel = loader.with_ready_image("ready", |image| {
            assert!(loader.entries.try_lock().is_ok(), "callback must execute outside the map lock");
            image.pixels[0]
        });
        assert_eq!(first_pixel, Some(egui::Color32::RED));
        assert_eq!(Arc::strong_count(&decoded), owners);
        for key in ["pending", "failed", "unknown"] {
            assert_eq!(loader.with_ready_image::<usize>(key, |_| panic!("not already ready")), None);
        }
        let entries = loader.entries.lock().unwrap();
        assert_eq!(entries.len(), 3);
        assert!(matches!(entries.get("ready"), Some(Entry::Ready(pixels, stamp)) if Arc::ptr_eq(pixels, &decoded) && *stamp == at));
        assert!(matches!(entries.get("pending"), Some(Entry::Pending { waiters, .. }) if waiters.is_empty()));
        assert!(matches!(entries.get("failed"), Some(Entry::Failed(_, stamp)) if *stamp == at));
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));
    }

    #[test]
    fn sized_cache_evicts_expired_and_lru_ready_and_failed_entries() {
        let base = Instant::now();
        let mut map = CoverEntries::default();
        // 5 decoded 10x10 images = 400 bytes each (2000 bytes total).
        for i in 0..5usize {
            let img = Arc::new(ColorImage::filled([10, 10], egui::Color32::WHITE));
            map.insert(format!("img-{i}"), Entry::Ready(img, base + Duration::from_millis((i as u64) * 10)));
        }
        // Touch img-0 so it becomes most recently used.
        if let Some(Entry::Ready(_, at)) = map.get_mut("img-0") {
            *at = base + Duration::from_millis(100);
        }
        // Byte cap 1800 -> trims down to <= 900 bytes (2 entries) while keeping img-4 (keep_uri) and img-0 (newest).
        evict_sized_entries(&mut map, Some("img-4"), base + Duration::from_millis(100), 1800, 16, 16);
        assert!(map.contains_key("img-0"), "most-recently-used decoded image should survive");
        assert!(map.contains_key("img-4"), "kept decoded image should survive");
        assert!(!map.contains_key("img-1"), "oldest LRU decoded image should be evicted");
        assert!(!map.contains_key("img-2"), "second-oldest LRU decoded image should be evicted");
        assert!(!map.contains_key("img-3"), "third-oldest LRU decoded image should be evicted");

        // Expired failed entries are removed and excess failed entries are capped.
        map.clear();
        map.insert("expired-fail".into(), Entry::Failed("err".into(), base));
        let later = base + FAILED_TTL + Duration::from_secs(1);
        for i in 0..10usize {
            map.insert(format!("fail-{i}"), Entry::Failed("err".into(), later + Duration::from_millis(i as u64)));
        }
        evict_sized_entries(&mut map, Some("fail-9"), later + Duration::from_millis(20), MAX_READY_BYTES, MAX_READY_ENTRIES, 6);
        assert!(!map.contains_key("expired-fail"), "expired failed entry must be evicted");
        assert!(map.len() <= 3, "failed entries must be capped to <= max/2, got {}", map.len());
        assert!(map.contains_key("fail-9"));
    }

    #[test]
    fn webp_anim_header_detection_handles_animated_static_and_truncated() {
        // Minimal valid 30-byte RIFF/VP8X header with ANIM bit (0x02) set.
        let mut vp8x_anim = [0u8; 30];
        vp8x_anim[0..4].copy_from_slice(b"RIFF");
        vp8x_anim[8..12].copy_from_slice(b"WEBP");
        vp8x_anim[12..16].copy_from_slice(b"VP8X");
        vp8x_anim[16..20].copy_from_slice(&10u32.to_le_bytes());
        vp8x_anim[20] = 0x02;
        assert!(is_animated_webp(&vp8x_anim));
        assert!(is_animated_image(&vp8x_anim));

        // Truncated header (< 30 bytes) must safely return false.
        assert!(!is_animated_webp(&vp8x_anim[..29]));
        assert!(!is_animated_webp(&[]));

        // VP8X without ANIM bit (e.g. alpha + ICC flags 0x30) is static.
        let mut vp8x_static = vp8x_anim;
        vp8x_static[20] = 0x30;
        assert!(!is_animated_webp(&vp8x_static));
        assert!(!is_animated_image(&vp8x_static));

        // VP8X with invalid chunk size (< 10) is rejected.
        let mut vp8x_short_chunk = vp8x_anim;
        vp8x_short_chunk[16..20].copy_from_slice(&9u32.to_le_bytes());
        assert!(!is_animated_webp(&vp8x_short_chunk));

        // Simple static WebP (VP8 / VP8L) returns false.
        let mut vp8_simple = vp8x_anim;
        vp8_simple[12..16].copy_from_slice(b"VP8 ");
        assert!(!is_animated_webp(&vp8_simple));

        // GIF and APNG are detected by is_animated_image, plain PNG is not.
        assert!(is_animated_image(b"GIF89a\x01\x00\x01\x00"));
        let mut apng = b"\x89PNG\r\n\x1a\n".to_vec();
        apng.extend_from_slice(b"0000acTL0000");
        assert!(is_animated_image(&apng));
        assert!(!is_animated_image(b"\x89PNG\r\n\x1a\n0000IHDR0000"));
    }

    #[test]
    fn shared_pool_is_reused_across_calls_and_contexts() {
        let a = SizedLoader::shared();
        let b = SizedLoader::shared();
        assert!(Arc::ptr_eq(&a, &b), "SizedLoader::shared() must return the same process-wide pool");

        let ctx1 = egui::Context::default();
        let ctx2 = egui::Context::default();
        SizedLoader::install(&ctx1);
        SizedLoader::install(&ctx2);

        let loader_id = a.id().to_owned();
        let in_ctx1 = ctx1
            .loaders()
            .image
            .lock()
            .iter()
            .filter(|l| l.id() == loader_id)
            .cloned()
            .collect::<Vec<_>>();
        let in_ctx2 = ctx2
            .loaders()
            .image
            .lock()
            .iter()
            .filter(|l| l.id() == loader_id)
            .cloned()
            .collect::<Vec<_>>();
        assert_eq!(in_ctx1.len(), 1);
        assert_eq!(in_ctx2.len(), 1);
        assert!(
            std::ptr::eq(
                Arc::as_ptr(&in_ctx1[0]) as *const (),
                Arc::as_ptr(&in_ctx2[0]) as *const (),
            ),
            "multiple egui::Context installs must share the exact same SizedLoader instance"
        );
    }

    #[test]
    fn pending_waiters_deduplicate_repeated_root_polls_before_hitting_cap() {
        let root = egui::Context::default();
        let overlay = egui::Context::default();
        let mut waiters = Vec::new();

        // Repeated polls from the root context must occupy only a single slot.
        for _ in 0..8 {
            push_unique_waiter(&mut waiters, &root, "test:ordinary");
        }
        assert_eq!(waiters.len(), 1);

        // An overlay context arriving later must still register cleanly.
        push_unique_waiter(&mut waiters, &overlay, "test:ordinary");
        push_unique_waiter(&mut waiters, &overlay, "test:ordinary");
        assert_eq!(waiters.len(), 2);

        // Distinct contexts remain bounded at MAX_PENDING_WAITERS (4).
        for _ in 0..4 {
            push_unique_waiter(&mut waiters, &egui::Context::default(), "test:ordinary");
        }
        assert_eq!(waiters.len(), MAX_PENDING_WAITERS);
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    fn request(meter: &Arc<Mutex<LimitsUsed>>, n: usize) -> Arc<DecodeRequest> {
        Arc::new(DecodeRequest { reservation: Mutex::new(Reservation::acquire(meter, n).unwrap()), source: String::new(),
            bytes: egui::load::Bytes::Static(&[]), cover:false, blur:Blur::None, w:1,h:1 })
    }
    const W52_SOURCE: &str = "https://fixture.invalid/cover.png";

    struct W52Bytes;
    impl egui::load::BytesLoader for W52Bytes {
        fn id(&self) -> &str { "w52-offline-cover-fixture" }
        fn load(&self, _: &egui::Context, uri: &str) -> egui::load::BytesLoadResult {
            assert_eq!(uri, W52_SOURCE);
            Ok(BytesPoll::Ready {
                bytes: egui::load::Bytes::Static(b"synthetic queued bytes; no decoder"),
                size: None,
                mime: None,
            })
        }
        fn forget(&self, _: &str) {}
        fn forget_all(&self) {}
        fn byte_size(&self) -> usize { 0 }
    }

    fn w52_suspended_queue() -> (SizedLoader, Receiver<Job>) {
        let (tx, rx) = std::sync::mpsc::sync_channel(MAX_QUEUED_JOBS);
        (SizedLoader {
            entries: Default::default(),
            jobs: Mutex::new(tx),
            meter: Default::default(),
            swept: Mutex::new(Instant::now()),
            source_retry: Default::default(),
        }, rx)
    }

    #[test]
    fn m29yg_context_forget_raw_retires_sized_fit_blurs_and_pending_generation_only() {
        let ctx = egui::Context::default();
        let (loader, _rx) = w52_suspended_queue(); // no worker, disk or network
        let loader = Arc::new(loader);
        ctx.add_image_loader(loader.clone());
        const RAW: &str = "file:///aurora-local-art/1234567890abcdef1234567890abcdef.png";
        const OTHER: &str = "file:///aurora-local-art/1234567890abcdef1234567890abcdef.webp";
        let fit = ui::widgets::sized_url(RAW, egui::vec2(64.0, 96.0), true);
        let contain = ui::widgets::sized_url(RAW, egui::vec2(96.0, 64.0), false);
        let blur = format!("{contain}{}", ui::widgets::BLUR_SUFFIX);
        let bottom = format!("{fit}{}", ui::widgets::BLUR_BOTTOM_SUFFIX);
        let other = ui::widgets::sized_url(OTHER, egui::vec2(64.0, 96.0), true);
        let malformed = format!("{RAW}#sir-fit=cover,64x95");
        let failed_variant = ui::widgets::sized_url(RAW, egui::vec2(128.0, 192.0), true);
        let ready = || Entry::Ready(Arc::new(ColorImage::filled([4, 8], egui::Color32::RED)), Instant::now());
        let pending = request(&loader.meter, 12);
        let weak = Arc::downgrade(&pending);
        {
            let mut entries = loader.entries.lock().unwrap();
            for uri in [RAW, &fit, &contain, &bottom, &other, &malformed] {
                entries.insert(uri.to_string(), ready());
            }
            entries.insert(blur.clone(), Entry::Pending {
                job: pending, waiters: Vec::new(), last_demand: Instant::now(),
            });
            entries.insert(failed_variant.clone(), Entry::Failed("fixture".into(), Instant::now()));
            assert_eq!(entries.candidates(RAW).count(), 2);
            assert_eq!(entries.candidates(OTHER).count(), 1);
        }
        assert_eq!(loader.with_ready_image(&fit, |image| image.pixels[0]), Some(egui::Color32::RED));
        assert_eq!(loader.with_ready_image(&bottom, |image| image.pixels[0]), Some(egui::Color32::RED));
        assert!(loader.has_pending());

        // Exact derivative forget does not accidentally retire siblings.
        ctx.forget_image(&fit);
        assert!(loader.with_ready_image(&fit, |_| ()).is_none());
        assert!(loader.with_ready_image(&bottom, |_| ()).is_some());
        loader.entries.lock().unwrap().insert(fit.clone(), ready());

        // Route through the real context callback used by local_art Change/Reset.
        ctx.forget_image(RAW);
        let entries = loader.entries.lock().unwrap();
        for uri in [RAW, &fit, &contain, &blur, &bottom, &failed_variant] {
            assert!(!entries.contains_key(uri), "retired cache entry: {uri}");
        }
        assert!(entries.contains_key(&other));
        assert!(entries.contains_key(&malformed), "invalid suffix is not a parsed derivative");
        assert_eq!(entries.candidates(RAW).count(), 0);
        assert_eq!(entries.candidates(OTHER).count(), 1);
        drop(entries);
        assert!(weak.upgrade().is_none());
        assert_eq!(loader.meter.lock().unwrap().jobs, 0);
        assert!(!loader.has_pending());
        assert_eq!(loader.with_ready_image(&other, |image| image.pixels[0]), Some(egui::Color32::RED));

        let http = "https://fixture.invalid/a/cover.png";
        let same_basename = "https://fixture.invalid/b/cover.png";
        let query = format!("{http}?other=1");
        let http_fit = ui::widgets::sized_url(http, egui::vec2(64.0, 96.0), true);
        let other_fit = ui::widgets::sized_url(same_basename, egui::vec2(64.0, 96.0), true);
        let query_fit = ui::widgets::sized_url(&query, egui::vec2(64.0, 96.0), true);
        assert!(forgotten_image_matches(&http_fit, http));
        assert!(!forgotten_image_matches(&other_fit, http));
        assert!(!forgotten_image_matches(&query_fit, http));
    }

    #[test]
    fn w52_visible_queued_cover_keeps_an_idle_view_awake_and_retires_old_generation() {
        let ctx = egui::Context::default();
        ctx.add_bytes_loader(Arc::new(W52Bytes));
        let (loader, rx) = w52_suspended_queue();
        let uri = ui::widgets::sized_url(W52_SOURCE, egui::vec2(96.0, 96.0), false);

        // Drain initialization repaints; thereafter the only timed repaint
        // comes from loading the visible cover, with no worker or real I/O.
        let mut textures = crate::test_textures::FrameTextures::default();
        for _ in 0..3 {
            let mut output = ctx.run_ui(Default::default(), |_| {});
            textures.finish(&mut output);
        }
        let mut visible_poll = || {
            let mut out = ctx.run_ui(Default::default(), |ui| {
                assert!(matches!(loader.load(ui.ctx(), &uri, SizeHint::default()),
                    Ok(ImagePoll::Pending { .. })));
            });
            textures.finish(&mut out);
            let delay = out.viewport_output[&egui::ViewportId::ROOT].repaint_delay;
            assert!(delay > Duration::ZERO && delay <= PENDING_REPAINT, "pending cover wake: {delay:?}");
        };
        visible_poll(); // admission must arm a wake while the worker is stalled
        let old = rx.try_recv().ok().expect("first decode job");
        visible_poll(); // a cache hit must rearm it without a second job
        assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Empty)));

        {
            let mut entries = loader.entries.lock().unwrap();
            let Some(Entry::Pending { last_demand, .. }) = entries.get_mut(&uri) else {
                panic!("cover must still be pending");
            };
            *last_demand = Instant::now() - IDLE_PENDING;
        }
        visible_poll(); // returning after the cutoff must not revive the old request
        let replacement = rx.try_recv().ok().expect("one replacement decode job");
        assert!(old.request.upgrade().is_none());
        assert!(replacement.request.upgrade().is_some());
        assert_eq!(loader.meter.lock().unwrap().jobs, 1);
    }

    #[test]
    fn w52_scroll_adjacent_portrait_size_does_not_duplicate_a_live_decode() {
        let ctx = egui::Context::default();
        ctx.add_bytes_loader(Arc::new(W52Bytes));
        let (loader, rx) = w52_suspended_queue();
        let a = ui::widgets::sized_url(W52_SOURCE, egui::vec2(96.0, 160.0), true);
        let b = ui::widgets::sized_url(W52_SOURCE, egui::vec2(128.0, 192.0), true);
        assert_ne!(a, b);
        for uri in [&a, &b, &a, &b] {
            assert!(matches!(loader.load(&ctx, uri, SizeHint::default()), Ok(ImagePoll::Pending { .. })));
        }
        assert_eq!(loader.meter.lock().unwrap().jobs, 1, "prior independent size keys reserved two jobs");
        let old = rx.try_recv().unwrap();
        assert_eq!(old.uri, a);
        assert!(rx.try_recv().is_err());

        let mut entries = loader.entries.lock().unwrap();
        let Some(Entry::Pending { last_demand, .. }) = entries.get_mut(&a) else { unreachable!() };
        *last_demand = Instant::now() - IDLE_PENDING;
        drop(entries);
        assert!(matches!(loader.load(&ctx, &b, SizeHint::default()), Ok(ImagePoll::Pending { .. })));
        let replacement = rx.try_recv().unwrap();
        assert_eq!(replacement.uri, b, "an off-screen old size cannot block the visible new size");
        let generated = old.request.upgrade().unwrap();
        assert!(live_decode_demand(&mut loader.entries.lock().unwrap(), &a, &generated, Instant::now()).is_none());
    }

    #[test]
    fn w52_decoder_disconnection_reports_terminal_error_without_another_frame() {
        let ctx = egui::Context::default();
        ctx.add_bytes_loader(Arc::new(W52Bytes));
        let (loader, rx) = w52_suspended_queue();
        drop(rx);
        let uri = ui::widgets::sized_url(W52_SOURCE, egui::vec2(96.0, 96.0), false);
        assert!(matches!(loader.load(&ctx, &uri, SizeHint::default()),
            Err(LoadError::Loading(error)) if error == "no decoder"));
        assert!(!loader.has_pending());
        assert_eq!(loader.meter.lock().unwrap().jobs, 0);
    }

    #[test]
    fn m29i_cover_raster_index_visits_only_source_and_retires_owners() {
        let now = Instant::now();
        let url = |source: &str, w, h| ui::widgets::sized_url(source, egui::vec2(w, h), true);
        let exact = url(W52_SOURCE, 64.0, 96.0);
        let old = url(W52_SOURCE, 64.0, 128.0);
        let other = url(W52_SOURCE, 96.0, 128.0);
        let far = url(W52_SOURCE, 384.0, 512.0);
        let failed = url(W52_SOURCE, 96.0, 192.0);
        let ready = |size| Entry::Ready(Arc::new(ColorImage::filled(size, egui::Color32::WHITE)), now);
        let mut entries = CoverEntries::default();
        for n in 0..512 {
            let foreign = format!("https://fixture.invalid/unrelated/{n}.png");
            entries.insert(url(&foreign, 64.0, 96.0), Entry::Failed("fixture".into(), now));
        }
        let prefix = format!("{W52_SOURCE}&different=1");
        entries.insert(url(&prefix, 64.0, 128.0), ready([64, 128]));
        entries.insert(exact.clone(), ready([64, 96]));
        entries.insert(old.clone(), ready([64, 128]));
        entries.insert(other.clone(), ready([96, 128]));
        entries.insert(far.clone(), ready([1, 1]));
        entries.insert(failed, Entry::Failed("fixture".into(), now));
        let request = scroll_cover(&exact).unwrap();
        assert_eq!(best_scroll_raster(&entries, request, &exact, now), Some(old.clone()));
        assert_eq!(entries.take_candidate_visits(), 5);
        assert_eq!(entries.len(), 518);
        assert!(entries.remove(&old).is_some());
        assert_eq!(best_scroll_raster(&entries, request, &exact, now), Some(other.clone()));
        assert_eq!(entries.take_candidate_visits(), 4);
        entries.insert(other, Entry::Failed("retired".into(), now));
        assert_eq!(best_scroll_raster(&entries, request, &exact, now), None);
        assert_eq!(entries.take_candidate_visits(), 4, "replacement must not duplicate an owner");
        evict_sized_entries(&mut entries, None, now + UNCLAIMED_FOR + FAILED_TTL,
            MAX_READY_BYTES, MAX_READY_ENTRIES, MAX_FAILED_ENTRIES);
        assert_eq!(entries.candidates(W52_SOURCE).count(), 0);
        assert_eq!(entries.take_candidate_visits(), 0);
        entries.insert(old, ready([64, 128]));
        entries.clear();
        assert_eq!(entries.candidates(W52_SOURCE).count(), 0);
    }

    #[test]
    fn m29i_cover_decode_competition_is_source_bounded_and_generation_safe() {
        let ctx = egui::Context::default();
        ctx.add_bytes_loader(Arc::new(W52Bytes));
        let (loader, rx) = w52_suspended_queue();
        let a = ui::widgets::sized_url(W52_SOURCE, egui::vec2(96.0, 160.0), true);
        let b = ui::widgets::sized_url(W52_SOURCE, egui::vec2(128.0, 192.0), true);
        {
            let mut entries = loader.entries.lock().unwrap();
            for n in 0..512 {
                let source = format!("https://fixture.invalid/unrelated/{n}.png");
                let uri = ui::widgets::sized_url(&source, egui::vec2(96.0, 160.0), true);
                entries.insert(uri, Entry::Failed("foreign".into(), Instant::now()));
            }
        }
        assert!(matches!(loader.load(&ctx, &a, SizeHint::default()), Ok(ImagePoll::Pending { .. })));
        let old = rx.try_recv().unwrap();
        assert_eq!(loader.entries.lock().unwrap().take_candidate_visits(), 0);
        assert!(matches!(loader.load(&ctx, &a, SizeHint::default()), Ok(ImagePoll::Pending { .. })));
        assert_eq!(loader.entries.lock().unwrap().take_candidate_visits(), 0, "exact lookup is primary");
        assert!(matches!(loader.load(&ctx, &b, SizeHint::default()), Ok(ImagePoll::Pending { .. })));
        assert_eq!(loader.entries.lock().unwrap().take_candidate_visits(), 1);
        assert_eq!(loader.meter.lock().unwrap().jobs, 1);
        assert!(rx.try_recv().is_err());
        {
            let mut entries = loader.entries.lock().unwrap();
            let Some(Entry::Pending { last_demand, .. }) = entries.get_mut(&a) else { unreachable!() };
            *last_demand = Instant::now() - IDLE_PENDING;
        }
        assert!(matches!(loader.load(&ctx, &b, SizeHint::default()), Ok(ImagePoll::Pending { .. })));
        assert_eq!(loader.entries.lock().unwrap().take_candidate_visits(), 1);
        let replacement = rx.try_recv().unwrap();
        assert_eq!(replacement.uri, b);
        let generated = old.request.upgrade().unwrap();
        {
            let mut entries = loader.entries.lock().unwrap();
            assert!(live_decode_demand(&mut entries, &a, &generated, Instant::now()).is_none());
            assert_eq!(entries.candidates(W52_SOURCE).map(|(k, _)| k.as_str()).collect::<Vec<_>>(), vec![b.as_str()]);
        }
        loader.forget(&b);
        assert_eq!(loader.entries.lock().unwrap().candidates(W52_SOURCE).count(), 0);
        loader.forget_all();
        assert!(loader.entries.lock().unwrap().is_empty());

        let (disconnected, rx) = w52_suspended_queue();
        drop(rx);
        assert!(matches!(disconnected.load(&ctx, &a, SizeHint::default()),
            Err(LoadError::Loading(error)) if error == "no decoder"));
        assert!(matches!(disconnected.load(&ctx, &b, SizeHint::default()),
            Err(LoadError::Loading(error)) if error == "no decoder"));
        assert_eq!(disconnected.entries.lock().unwrap().take_candidate_visits(), 1);
        assert_eq!(disconnected.meter.lock().unwrap().jobs, 0);
    }


    #[test]
    fn m55n_exact_upload_forget_skips_unrelated_rows_and_releases_only_old_request() {
        let ctx = egui::Context::default();
        let (loader, rx) = w52_suspended_queue();
        let loader = Arc::new(loader);
        ctx.add_image_loader(loader.clone());
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbImage::new(256, 384).write_to(&mut png, image::ImageFormat::Png).unwrap();
        ctx.include_bytes(W52_SOURCE, png.into_inner());
        let small = ui::widgets::sized_url(W52_SOURCE, egui::vec2(96.0, 160.0), true);
        let larger = ui::widgets::sized_url(W52_SOURCE, egui::vec2(128.0, 192.0), true);
        let retained = ui::widgets::sized_url(W52_SOURCE, egui::vec2(384.0, 512.0), true);
        let pixels = Arc::new(ColorImage::filled([4, 8], egui::Color32::GREEN));
        let current = ctx.load_texture(&retained, pixels.clone(), egui::TextureOptions::LINEAR);
        {
            let mut entries = loader.entries.lock().unwrap();
            for i in 0..512 {
                entries.insert(format!("https://fixture.invalid/library/{i}.png"),
                    Entry::Failed("isolated".into(), Instant::now()));
            }
            entries.insert(retained.clone(), Entry::Ready(pixels, Instant::now()));
        }
        for uri in [&small, &larger, &small] {
            assert!(matches!(ctx.try_load_image(uri, SizeHint::default()), Ok(ImagePoll::Pending { .. })));
        }
        let old = rx.try_recv().unwrap();
        assert_eq!(old.uri, small);
        assert!(rx.try_recv().is_err());
        assert_eq!(loader.meter.lock().unwrap().jobs, 1);

        let before = loader.entries.lock().unwrap().retain_visits;
        ctx.forget_image(&small);
        let inspected = loader.entries.lock().unwrap().retain_visits - before;
        assert!(old.request.upgrade().is_none());
        assert_eq!(loader.meter.lock().unwrap().jobs, 0);
        assert_eq!(loader.meter.lock().unwrap().bytes, 0);
        assert!(matches!(ctx.try_load_image(&larger, SizeHint::default()), Ok(ImagePoll::Pending { .. })));
        let new = rx.try_recv().unwrap();
        let mut resizer = fast_image_resize::Resizer::new();
        run_job(old, &mut resizer, &loader.entries, &loader.source_retry);
        assert!(new.request.upgrade().is_some(), "stale completion cannot retire the new size");
        run_job(new, &mut resizer, &loader.entries, &loader.source_retry);
        assert!(loader.test_is_ready(&larger));
        assert!(!loader.test_has_entry(&small));
        assert!(loader.test_is_ready(&retained));
        assert_eq!(loader.meter.lock().unwrap().jobs, 0);
        assert_eq!(loader.meter.lock().unwrap().bytes, 0);
        let mut textures = crate::test_textures::FrameTextures::default();
        textures.finish(&mut ctx.run_ui(Default::default(), |_| {}));
        assert_eq!(textures.image(current.id()).unwrap().pixels[0], egui::Color32::GREEN);
        assert_eq!(inspected, 0, "retiring one upload key must not walk unrelated library entries");
    }

    #[test]
    fn reservation_is_bounded_and_generational() {
        let meter = Arc::new(Mutex::new(LimitsUsed::default()));
        let mut probe = Reservation::acquire(&meter, 0).unwrap();
        assert!(probe.grow_to(16));
        assert!(!probe.grow_to(MAX_RESERVED_BYTES + 1));
        assert_eq!(meter.lock().unwrap().bytes, 16);
        drop(probe);
        let old = request(&meter, MAX_RESERVED_BYTES);
        assert!(Reservation::acquire(&meter, 1).is_none());
        let queued = Arc::downgrade(&old);
        drop(old);
        let replacement = request(&meter, 1);
        assert!(queued.upgrade().is_none());
        let active = replacement.clone();
        drop(replacement);
        assert_eq!(meter.lock().unwrap().jobs, 1);
        drop(active);
        let permits: Vec<_> = (0..MAX_QUEUED_JOBS).map(|_| request(&meter, 1)).collect();
        assert!(Reservation::acquire(&meter, 1).is_none());
        drop(permits);
        assert_eq!(meter.lock().unwrap().bytes, 0);
    }

    #[test]
    fn w53_sized_decode_transparent_edge_avoids_rgb_bleed_and_dark_halo() {
        let fixture = image::RgbaImage::from_fn(256, 192, |x, y| {
            if (65..191).contains(&x) && (49..143).contains(&y) {
                image::Rgba([255, 255, 255, 255])
            } else if x < 128 {
                image::Rgba([0, 0, 0, 0])
            } else {
                image::Rgba([255, 0, 255, 0])
            }
        });
        let encode = |format: image::ImageFormat| -> Vec<u8> {
            let mut out = std::io::Cursor::new(Vec::new());
            fixture.write_to(&mut out, format).unwrap();
            out.into_inner()
        };
        let png_bytes = egui::load::Bytes::from(encode(image::ImageFormat::Png));
        let webp_bytes = egui::load::Bytes::from(encode(image::ImageFormat::WebP));

        const PNG_SRC: &str = "https://fixture.invalid/w53-alpha.png";
        const WEBP_SRC: &str = "https://fixture.invalid/w53-alpha.webp";

        struct AlphaFixtureBytes {
            png: egui::load::Bytes,
            webp: egui::load::Bytes,
        }
        impl egui::load::BytesLoader for AlphaFixtureBytes {
            fn id(&self) -> &str { "w53-alpha-fixture-bytes" }
            fn load(&self, _: &egui::Context, uri: &str) -> egui::load::BytesLoadResult {
                let bytes = match uri {
                    PNG_SRC => self.png.clone(),
                    WEBP_SRC => self.webp.clone(),
                    other => panic!("unexpected fixture URI: {other}"),
                };
                Ok(BytesPoll::Ready { bytes, size: None, mime: None })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        let assert_clean_white_edges = |image: &ColorImage, label: &str| {
            let [w, h] = image.size;
            assert!(w < 256 && h < 192, "{label}: expected downscale, got {w}x{h}");
            let mut semi_left = 0usize;
            let mut semi_right = 0usize;
            let mut transparent = 0usize;
            let mut opaque = 0usize;
            for y in 0..h {
                for x in 0..w {
                    let pixel = image.pixels[y * w + x];
                    match pixel.a() {
                        0 => {
                            assert_eq!(
                                pixel,
                                egui::Color32::TRANSPARENT,
                                "{label} ({x},{y}): fully transparent pixel leaked RGB {:?}",
                                pixel.to_array()
                            );
                            transparent += 1;
                        }
                        255 => {
                            assert_eq!(
                                pixel,
                                egui::Color32::WHITE,
                                "{label} ({x},{y}): opaque white pixel shifted {:?}",
                                pixel.to_array()
                            );
                            opaque += 1;
                        }
                        a => {
                            let expected = egui::Color32::from_rgba_unmultiplied(255, 255, 255, a);
                            assert!(
                                pixel.r().abs_diff(expected.r()) <= 4
                                    && pixel.g().abs_diff(expected.g()) <= 4
                                    && pixel.b().abs_diff(expected.b()) <= 4,
                                "{label} ({x},{y}): dark halo / alpha bleed: got {:?}, expected ~{:?}",
                                pixel.to_array(),
                                expected.to_array()
                            );
                            assert!(
                                pixel.r().abs_diff(pixel.g()) <= 2 && pixel.b().abs_diff(pixel.g()) <= 2,
                                "{label} ({x},{y}): magenta/chroma bleed on semi-transparent edge: {:?}",
                                pixel.to_array()
                            );
                            if x < w / 2 {
                                semi_left += 1;
                            } else {
                                semi_right += 1;
                            }
                        }
                    }
                }
            }
            assert!(
                semi_left > 0 && semi_right > 0 && transparent > 0 && opaque > 0,
                "{label}: expected both left/right semi-transparent edges, transparent, and opaque pixels (got left={semi_left}, right={semi_right}, transparent={transparent}, opaque={opaque})"
            );
        };

        let ctx = egui::Context::default();
        ctx.add_bytes_loader(Arc::new(AlphaFixtureBytes { png: png_bytes, webp: webp_bytes }));
        let (loader, rx) = w52_suspended_queue();
        let mut resizer = fast_image_resize::Resizer::new();

        for (format_label, src) in [("png", PNG_SRC), ("webp", WEBP_SRC)] {
            for (mode_label, cover) in [("contain", false), ("cover", true)] {
                let uri = ui::widgets::sized_url(src, egui::vec2(64.0, 64.0), cover);
                assert!(matches!(
                    loader.load(&ctx, &uri, SizeHint::default()),
                    Ok(ImagePoll::Pending { .. })
                ));
                let job = rx.try_recv().expect("queued decode job");
                run_job(job, &mut resizer, &loader.entries, &loader.source_retry);
                let Ok(ImagePoll::Ready { image }) = loader.load(&ctx, &uri, SizeHint::default()) else {
                    panic!("{format_label}/{mode_label}: expected ready image from SizedLoader");
                };
                assert_clean_white_edges(&image, &format!("{format_label}/{mode_label}"));
            }
        }

        // Verify the imageops::resize fallback path also premultiplies/unpremultiplies cleanly.
        let fallback_raw = resize_rgba_fallback(fixture.as_raw(), 256, 192, 64, 48, true)
            .expect("imageops fallback resize");
        let fallback_image = ColorImage::from_rgba_unmultiplied([64, 48], &fallback_raw);
        assert_clean_white_edges(&fallback_image, "fallback/contain");

        // Verify blur_bottom_with and blur_all_with (premultiply_alpha = false) do not regress
        // or double-premultiply already-premultiplied ColorImage pixels.
        let mut striped = ColorImage::filled([128, 128], egui::Color32::BLACK);
        for row in striped.pixels.chunks_exact_mut(128) {
            for x in (0..128).step_by(2) {
                row[x] = egui::Color32::WHITE;
            }
        }
        let mut bottom_blurred = striped.clone();
        blur_bottom_with(&mut bottom_blurred, &mut resizer);
        assert_eq!(bottom_blurred.size, [128, 128]);
        assert_eq!(&bottom_blurred.pixels[..128 * 40], &striped.pixels[..128 * 40]);
        let row_contrast = |img: &ColorImage, y: usize| {
            let i = y * 128 + 64;
            img.pixels[i].r().abs_diff(img.pixels[i + 1].r())
        };
        assert!(row_contrast(&bottom_blurred, 80) < row_contrast(&bottom_blurred, 40));
        assert!(row_contrast(&bottom_blurred, 120) < row_contrast(&bottom_blurred, 80));

        let mut all_blurred = striped.clone();
        blur_all_with(&mut all_blurred, &mut resizer);
        assert_eq!(all_blurred.size, [128, 128]);
        assert!(row_contrast(&all_blurred, 20) < row_contrast(&striped, 20));
        assert!(row_contrast(&all_blurred, 64) < row_contrast(&striped, 64));

        // End-to-end SizedLoader blur variants on transparent PNG keep neutral pixels without chroma bleed.
        let base_uri = ui::widgets::sized_url(PNG_SRC, egui::vec2(64.0, 64.0), false);
        for suffix in [ui::widgets::BLUR_BOTTOM_SUFFIX, ui::widgets::BLUR_SUFFIX] {
            let blur_uri = format!("{base_uri}{suffix}");
            assert!(matches!(
                loader.load(&ctx, &blur_uri, SizeHint::default()),
                Ok(ImagePoll::Pending { .. })
            ));
            let job = rx.try_recv().expect("queued blur decode job");
            run_job(job, &mut resizer, &loader.entries, &loader.source_retry);
            let Ok(ImagePoll::Ready { image }) = loader.load(&ctx, &blur_uri, SizeHint::default()) else {
                panic!("blur variant {suffix}: expected ready image from SizedLoader");
            };
            assert_eq!(image.size, [64, 48]);
            for (idx, pixel) in image.pixels.iter().enumerate() {
                assert!(
                    pixel.r().abs_diff(pixel.g()) <= 2 && pixel.b().abs_diff(pixel.g()) <= 2,
                    "blur variant {suffix} pixel {idx} had chroma bleed: {:?}",
                    pixel.to_array()
                );
            }
            if suffix == ui::widgets::BLUR_BOTTOM_SUFFIX {
                assert_eq!(image.pixels[0], egui::Color32::TRANSPARENT);
            } else {
                assert!(image.pixels[24 * 64 + 32].a() > 0);
            }
        }
    }
}
