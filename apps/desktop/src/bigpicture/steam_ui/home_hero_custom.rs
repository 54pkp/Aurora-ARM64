//! A bounded, owner-scoped lookup. Don't enumerate userdata or allow file:
//! input from the network. Off the UI thread, probe only fixed Hero names
//! under the active Steam account. Cached misses also avoid per-frame I/O.
use super::gap15;
use egui::{Context, Id};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    fs,
    io::Read,
    path::Path,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};

const MAX_SOURCE: u64 = 8 * 1024 * 1024;
// Check a visible resident opportunistically on existing paint passes only.
const VISIBLE_RECHECK: Duration = Duration::from_secs(15);
const REVISIT_RECHECK: Duration = Duration::from_secs(2);
const CACHE_ENTRIES: usize = 3; // active, inactive, hidden next
static WORKERS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
type Key = (std::path::PathBuf, u32, model::AppId);

#[derive(Clone)]
struct Sample {
    image: Arc<egui::ColorImage>,
    delay: u32,
}
struct Clip {
    samples: Vec<Sample>,
    total: u64,
    can_play: bool,
}
impl Clip {
    fn sample(&self, seconds: f64) -> (usize, Duration) {
        let millis = (seconds.max(0.0) * 1000.0).min(u64::MAX as f64);
        let whole = millis as u64;
        let cycle = whole % self.total.max(1);
        let mut end = 0u64;
        for (index, frame) in self.samples.iter().enumerate() {
            end += u64::from(frame.delay);
            if cycle < end {
                // Preserve the existing half-open integer-ms frame selection
                // but include the fractional ms in its next repaint deadline.
                let remaining = (end - cycle) as f64 - millis.fract();
                return (index, Duration::from_secs_f64(remaining / 1000.0));
            }
        }
        (0, Duration::ZERO)
    }

    #[cfg(test)]
    fn at(&self, seconds: f64) -> usize {
        self.sample(seconds).0
    }
}

/// The clip clock is distinct from the CSS-style Hero zoom. It advances only
/// across consecutive draws in the same focus residency, not while decoding,
/// outgoing, offscreen, or frozen. A cached return starts at its last sample.
#[derive(Clone, Copy, Default)]
struct Phase {
    played: f64,
    last_scene_elapsed: Option<f64>,
}
impl Phase {
    fn follow(&mut self, elapsed: f64, continuing: bool) -> f64 {
        let mut elapsed = elapsed.max(0.0);
        if continuing && let Some(last) = self.last_scene_elapsed {
            elapsed = elapsed.max(last);
            self.played += elapsed - last;
        }
        self.last_scene_elapsed = Some(elapsed);
        self.played
    }
}

#[derive(Clone, Copy)]
pub(super) enum Paint {
    Preload { animate: bool },
    Still,
    // The blend has no visible incoming pixels yet. Decode the animation,
    // but don't start its clock until an incoming frame is actually seen.
    EntryPoster,
    // The stage is returning from a terminal miss. Only the exact cached
    // surface may inherit its logical elapsed anchor; a new decode starts cold.
    ResumeAfterMiss { elapsed: f64, texture: egui::TextureId },
    // When there is an admitted layer for this same AppID, bind elapsed to
    // its exact texture. A new same-path version must not inherit its clock.
    Follow { elapsed: f64, continuing: bool, source: Option<egui::TextureId> },
}
impl Paint {
    fn wants_animation(self) -> bool {
        matches!(
            self,
            Self::Follow { .. } | Self::EntryPoster | Self::ResumeAfterMiss { .. }
                | Self::Preload { animate: true }
        )
    }
    fn is_preload(self) -> bool {
        matches!(self, Self::Preload { .. })
    }
}

struct Asset {
    uri: String,
    source_digest: [u8; 32],
    clip: Clip,
    phase: Phase,
    // A new CPU clip can reuse the handle; the uploaded sample is identified separately.
    gpu: Option<(Option<usize>, egui::TextureHandle)>,
}
enum State {
    Loading,
    Ready(Option<Asset>),
}

fn keeps_uploaded_sample(
    uploaded: usize,
    handle: &egui::TextureHandle,
    old_samples: &[Sample],
    new_samples: &[Sample],
) -> bool {
    let Some((old, new)) = old_samples.get(uploaded).zip(new_samples.get(uploaded)) else {
        return false;
    };
    if Arc::ptr_eq(&old.image, &new.image) {
        return true;
    }
    // Keep an already presented higher-density poster on GPU for the exact
    // same URI/digest while playback is still on frame 0. Once PTS advances
    // past frame 0, render_sample uploads the budgeted animation frame.
    if uploaded != 0 {
        return false;
    }
    let current = handle.size();
    current[0] >= new.image.size[0]
        && current[1] >= new.image.size[1]
        && current != new.image.size
}

fn replace_ready(slot: &mut State, mut ready: Option<Asset>) -> State {
    if let State::Ready(Some(old)) = slot
        && let Some(new) = ready.as_mut()
        && old.uri == new.uri && old.source_digest == new.source_digest
    {
        // A decoder completion never writes a GPU frame. Keep the shared
        // surface until the live painter samples the replacement. Its first
        // sample does not catch up on wall time spent decoding.
        new.phase = old.phase;
        new.phase.last_scene_elapsed = None;
        new.gpu = old.gpu.take().map(|(uploaded, handle)| {
            // A cold progressive load shares the already presented first
            // sample with the final clip, and a static-to-animated upgrade
            // keeps a denser already-presented frame 0 until PTS advances.
            let uploaded = uploaded.filter(|&i| {
                keeps_uploaded_sample(i, &handle, &old.clip.samples, &new.clip.samples)
            });
            (uploaded, handle)
        });
    }
    std::mem::replace(slot, State::Ready(ready))
}
struct Entry {
    key: Key,
    stamp: Option<Instant>,
    playback: bool,
    working: Arc<std::sync::atomic::AtomicBool>,
    state: Arc<Mutex<State>>,
}
type CacheCell = Arc<Mutex<Cache>>;
type ResultWitness = Weak<Mutex<State>>;

struct Cache {
    entries: VecDeque<Entry>,
    foreground: Option<(ResultWitness, egui::ViewportId)>,
    last_focus: Option<Key>,
    wake_allowed: bool,
}

impl Default for Cache {
    fn default() -> Self { Self { entries: VecDeque::new(), foreground: None, last_focus: None, wake_allowed: true } }
}

impl Cache {
    /// Revoke each affected worker's generation. Transfer already published CPU/GPU
    /// pixels into a different result cell: even a finishing stale worker cannot
    /// replace that poster with a miss or claim its resumed viewport's wake.
    fn interrupt_decodes(&mut self, animated_only: bool) {
        use std::sync::atomic::Ordering;
        self.entries.retain_mut(|entry| {
            if (animated_only && !entry.playback) || !entry.working.swap(false, Ordering::AcqRel) {
                return true;
            }
            let retained = match entry.state.lock() {
                Ok(mut slot) => std::mem::replace(&mut *slot, State::Loading),
                Err(_) => return false,
            };
            let State::Ready(Some(asset)) = retained else {
                // An interrupted cold probe is not a cached negative lookup.
                return false;
            };
            entry.playback = asset.clip.samples.len() > 1;
            entry.stamp = None; // an interrupted reread did not verify its source
            entry.state = Arc::new(Mutex::new(State::Ready(Some(asset))));
            true
        });
    }

    fn take_completion_view(&mut self, result: &ResultWitness) -> Option<egui::ViewportId> {
        if !self.wake_allowed || !self.foreground.as_ref().is_some_and(|(cell, _)| cell.ptr_eq(result)) {
            return None;
        }
        self.foreground.take().map(|(_, viewport)| viewport)
    }
}

fn cache_id() -> Id {
    Id::unique("steam-home-owner-hero-cache")
}

/// Hide/freeze without dropping already decoded art. Old in-flight work may
/// still populate the cache, but cannot wake a viewport without a painter.
pub(super) fn retire_repaint(ctx: &Context) {
    let cache = ctx.data(|d| d.get_temp::<CacheCell>(cache_id()));
    if let Some(cache) = cache && let Ok(mut cache) = cache.lock() {
        cache.foreground = None;
    }
}

pub(super) fn set_wake_allowed(ctx: &Context, allowed: bool) {
    let cache = ctx.data_mut(|d| d.get_temp_mut_or_insert_with(cache_id(), || Arc::new(Mutex::new(Cache::default()))).clone());
    if let Ok(mut cache) = cache.lock() {
        cache.wake_allowed = allowed;
        if !allowed {
            cache.foreground = None;
            cache.last_focus = None;
            cache.interrupt_decodes(false);
        }
    };
}

#[cfg(test)]
fn completion_wake_allowed(cache: &Weak<Mutex<Cache>>) -> bool {
    cache.upgrade().is_some_and(|cache| cache.lock().ok().is_some_and(|cache| cache.wake_allowed))
}

/// Release the compressed/decompressed artwork and GPU handles when the stage disappears.
pub(super) fn clear(ctx: &Context) {
    if let Some(cache) = ctx.data_mut(|d| d.remove_temp::<CacheCell>(cache_id())) {
        // A worker may have just upgraded its weak cache reference. Retire
        // that exact owner even if the last Arc has not been released yet.
        if let Ok(mut cache) = cache.lock() { cache.wake_allowed = false; cache.foreground = None; };
    }
}

/// Retire only this app's old decode generations, including an already
/// queued upgrade. No file probing or other app eviction.
pub(super) fn invalidate_app(ctx: &Context, app: model::AppId) {
    let Some(cell) = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())) else { return; };
    let mut removed = Vec::new();
    if let Ok(mut cache) = cell.lock() {
        let mut keep = VecDeque::new();
        while let Some(entry) = cache.entries.pop_front() {
            if entry.key.2 == app {
                entry.working.store(false, std::sync::atomic::Ordering::Release);
                if cache.foreground.as_ref().is_some_and(|(w,_)| w.ptr_eq(&Arc::downgrade(&entry.state))) {
                    cache.foreground = None;
                }
                removed.push(entry);
            } else {
                keep.push_back(entry);
            }
        }
        cache.entries = keep;
        if cache.last_focus.as_ref().is_some_and(|k| k.2 == app) {
            cache.last_focus = None;
        }
    }
    drop(removed);
}

/// A retained texture handle is not proof the source is still current.
/// Read only the bounded cache's exact current decoded version.
pub(super) fn is_current_frame(ctx: &Context, app: model::AppId, uri: &str, texture: egui::TextureId) -> bool {
    let Some(cell) = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())) else { return false; };
    let Ok(cache) = cell.lock() else { return false; };
    cache.entries.iter().any(|entry| entry.key.2 == app && entry.state.lock().ok().is_some_and(|state|
        matches!(&*state, State::Ready(Some(asset)) if asset.uri == uri
            && asset.gpu.as_ref().is_some_and(|(_, handle)| handle.id() == texture))))
}

pub(super) struct Frame {
    pub(super) uri: String,
    pub(super) handle: egui::TextureHandle,
    pub(super) next_frame: Option<Duration>,
}

type FrameResult = Result<Option<Frame>, ()>;

#[cfg(test)]
fn discard_deadline(result: FrameResult) -> Result<Option<(String, egui::TextureHandle)>, ()> {
    result.map(|frame| frame.map(|Frame { uri, handle, .. }| (uri, handle)))
}

pub(super) fn frame(
    ctx: &Context,
    art: Option<gap15::PortraitArt<'_>>,
    app: model::AppId,
    paint: Paint,
    keep: [Option<model::AppId>; 2],
) -> FrameResult {
    let Some((root, rt, uid)) = art.filter(|(r, _, u)| r.is_absolute() && *u != 0 && app != 0)
    else {
        if !paint.is_preload() {
            retire_repaint(ctx);
        }
        return Ok(None);
    };
    frame_with_refresh_sample(
        ctx,
        (root.to_owned(), uid, app),
        paint,
        keep,
        &WORKERS,
        |job| {
            rt.spawn_blocking(job);
        },
        |key, animated, live, poster, prior| read_version(&key.0, key.1, key.2, animated, live, poster, prior),
    )
}

#[cfg(test)]
fn frame_with_decoder(
    ctx: &Context, key: Key, elapsed: f64, animate: bool,
    workers: &'static tokio::sync::Semaphore,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    load: impl FnOnce(&Key, bool, &dyn Fn() -> bool) -> Option<Asset> + Send + 'static,
) -> Result<Option<(String, egui::TextureHandle)>, ()> {
    let paint = if animate {
        Paint::Follow { elapsed, continuing: true, source: None }
    } else {
        Paint::Still
    };
    frame_with_decoder_mode(ctx, key, paint, [None; 2], workers, spawn, load)
}

#[cfg(test)]
fn frame_with_decoder_mode(
    ctx: &Context,
    key: Key,
    paint: Paint,
    keep: [Option<model::AppId>; 2],
    workers: &'static tokio::sync::Semaphore,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    load: impl FnOnce(&Key, bool, &dyn Fn() -> bool) -> Option<Asset> + Send + 'static,
) -> Result<Option<(String, egui::TextureHandle)>, ()> {
    frame_with_staged_decoder(ctx, key, paint, keep, workers, spawn, move |k, play, live, _| {
        load(k, play, live)
    })
}

#[cfg(test)]
fn frame_with_staged_decoder(
    ctx: &Context, key: Key, paint: Paint, keep: [Option<model::AppId>; 2],
    workers: &'static tokio::sync::Semaphore, spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    load: impl FnOnce(&Key, bool, &dyn Fn() -> bool, &dyn Fn(Asset)) -> Option<Asset> + Send + 'static,
) -> Result<Option<(String, egui::TextureHandle)>, ()> {
    frame_with_refresh(ctx, key, paint, keep, workers, spawn, move |k, play, live, poster, _| {
        load(k, play, live, poster).map(Load::New)
    })
}

// URI + file-byte digest + whether this exact version needs a playback upgrade.
type Version = (String, [u8; 32], bool);
enum Load {
    New(Asset),
    Unchanged,
    // The already presented same-path file is temporarily unreadable.
    // Do not treat this as evidence that the custom source was removed.
    Deferred,
}

#[cfg(test)]
fn frame_with_refresh(
    ctx: &Context,
    key: Key,
    paint: Paint,
    keep: [Option<model::AppId>; 2],
    workers: &'static tokio::sync::Semaphore,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    load: impl FnOnce(&Key, bool, &dyn Fn() -> bool, &dyn Fn(Asset), Option<&Version>) -> Option<Load> + Send + 'static,
) -> Result<Option<(String, egui::TextureHandle)>, ()> {
    discard_deadline(frame_with_refresh_sample(ctx, key, paint, keep, workers, spawn, load))
}

fn frame_with_refresh_sample(
    ctx: &Context,
    key: Key,
    paint: Paint,
    keep: [Option<model::AppId>; 2],
    workers: &'static tokio::sync::Semaphore,
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>),
    load: impl FnOnce(&Key, bool, &dyn Fn() -> bool, &dyn Fn(Asset), Option<&Version>) -> Option<Load> + Send + 'static,
) -> FrameResult {
    let viewport = ctx.viewport_id();
    let cache = ctx.data_mut(|d| {
        d.get_temp_mut_or_insert_with(cache_id(), || Arc::new(Mutex::new(Cache::default())))
            .clone()
    });
    let mut c = cache.lock().map_err(|_| ())?;
    let animate = paint.wants_animation();
    if matches!(paint, Paint::Still) {
        // Reduced motion still needs a current poster, but not the old animation
        // tail. A speculative neighbor's poster probe is not a mode change.
        c.interrupt_decodes(true);
    }
    let selected = c.wake_allowed && !paint.is_preload();
    let returning = selected && c.last_focus.as_ref() != Some(&key);
    if returning { c.last_focus = Some(key.clone()); }
    let mut job: Option<Box<dyn FnOnce() + Send>> = None;
    let mut previous = None;
    let mut state = None;
    let mut playback_upgrade = false;
    let mut prior_version = None;
    if let Some(pos) = c.entries.iter().position(|e| e.key == key) {
        let entry = c.entries.remove(pos).ok_or(())?;
        // A visible selection can observe a new file/version without waiting
        // three minutes. Never install a repeating timer, re-decode identical
        // bytes, or replace a result cell during its progressive decode.
        let interval = if returning { REVISIT_RECHECK }
            else if selected { VISIBLE_RECHECK } else { Duration::from_secs(180) };
        let working = entry.working.load(std::sync::atomic::Ordering::Acquire);
        let valid = working || entry.stamp.is_some_and(|stamp| stamp.elapsed() < interval);
        // Upgrade a static probe on the first visible frame only when it
        // actually found custom art. Cache misses remain valid.
        let needs_upgrade = !working && animate
            && !entry.playback
            && entry
                .state
                .lock()
                .ok()
                .is_some_and(|s| matches!(&*s, State::Ready(Some(a)) if a.clip.can_play && a.clip.samples.len() == 1));
        if valid && !needs_upgrade {
            state = Some(entry.state.clone());
            c.entries.push_back(entry);
        } else {
            playback_upgrade = needs_upgrade;
            if let Ok(slot) = entry.state.lock()
                && let State::Ready(Some(a)) = &*slot
            {
                prior_version = Some((a.uri.clone(), a.source_digest, needs_upgrade));
            }
            previous = Some(entry);
        }
    }
    let state = if let Some(state) = state {
        state
    } else {
        let permit = workers.try_acquire();
        if permit.is_err() {
            // A saturated playback upgrade is transient, not a cached miss. Keep the exact
            // same-key poster, retry after capacity returns and never mark it upgraded here.
            // Revalidation is opportunistic: a perfectly drawable resident
            // must not restart the signed repaint clock just to check its bytes.
            let retry = previous.is_none() || playback_upgrade;
            let resident = previous.as_ref().map(|e| e.state.clone());
            if let Some(previous) = previous { c.entries.push_back(previous); }
            if !paint.is_preload() {
                c.foreground = None;
            }
            let wake = c.wake_allowed;
            drop(c);
            if retry && wake && !paint.is_preload() {
                ctx.request_repaint_after(Duration::from_millis(50));
            }
            if let Some(state) = resident { return render_sample(ctx, &state, paint); }
            return Err(());
        }
        let permit = permit.map_err(|_| ())?;
        // Carry the last ready texture forward without sharing the old job's
        // result cell. A timed-out job must not publish over its replacement.
        let prior = previous
            .and_then(|entry| {
                let mut slot = entry.state.lock().ok()?;
                Some(std::mem::replace(&mut *slot, State::Loading))
            })
            .unwrap_or(State::Loading);
        let entry = Arc::new(Mutex::new(prior));
        if c.entries.len() >= CACHE_ENTRIES {
            // At most two painted entries are held. A neighbor or pending
            // focus must not discard their decoded clips and reset phase.
            let Some(victim) = c.entries.iter().position(|e| {
                e.key.0 != key.0 || e.key.1 != key.1 || !keep.contains(&Some(e.key.2))
            }) else { return Err(()); };
            c.entries.remove(victim);
        }
        let working = Arc::new(std::sync::atomic::AtomicBool::new(true));
        c.entries.push_back(Entry {
            working: Arc::clone(&working),
            key: key.clone(),
            stamp: Some(Instant::now()),
            playback: animate,
            state: entry.clone(),
        });
        let weak = Arc::downgrade(&entry);
        let wake_cache = Arc::downgrade(&cache);
        let repaint_ctx = ctx.clone();
        job = Some(Box::new(move || {
            // Do not keep the cache cell alive during I/O, decoding or resize.
            // Leaving Home, a scope change or eviction invalidates the job.
            let live = || working.load(std::sync::atomic::Ordering::Acquire)
                && weak.strong_count() != 0;
            let wake_current = || {
                let view = wake_cache.upgrade().and_then(|cache| {
                    let mut cache = cache.lock().ok()?;
                    cache.take_completion_view(&weak)
                });
                if let Some(view) = view {
                    repaint_ctx.request_repaint_of(view);
                }
            };
            let poster = |asset: Asset| {
                let published = weak.upgrade().is_some_and(|cell| {
                    let Ok(mut slot) = cell.lock() else { return false };
                    if !live() { return false; }
                    // Only the identical version may keep its currently drawn
                    // sample. A replaced same-path file presents its new first
                    // frame without waiting for the entire tail or mutating
                    // an outgoing layer's GPU handle.
                    if matches!(&*slot, State::Ready(Some(old))
                        if old.uri == asset.uri && old.source_digest == asset.source_digest) {
                        return false;
                    }
                    *slot = State::Ready(Some(asset));
                    true
                });
                if published {
                    wake_current();
                }
            };
            let mut published = false;
            if live() {
                let change = match load(&key, animate, &live, &poster, prior_version.as_ref()) {
                    Some(Load::Unchanged | Load::Deferred) => None,
                    Some(Load::New(asset)) => Some(Some(asset)),
                    None => Some(None),
                };
                if live() && let Some(found) = change
                    && let Some(cell) = weak.upgrade()
                {
                    // Drop a displaced clip/texture outside the shared lock.
                    let replaced = cell
                        .lock()
                        .ok()
                        .and_then(|mut slot| {
                            if !live() || (found.is_none() && matches!(&*slot, State::Ready(None))) { None }
                            else { Some(replace_ready(&mut slot, found)) }
                        });
                    published = replaced.is_some();
                    drop(replaced);
                }
            }
            working.store(false, std::sync::atomic::Ordering::Release);
            drop(permit);
            // The visible selection can adopt a pending warm job, or leave
            // before its own job completes. Match the result cell at delivery,
            // not the launch mode or AppID. Busy foreground polls retry on
            // their own deadline; stale or warm jobs need not wake any view.
            if published {
                wake_current();
            }
        }));
        entry
    };
    if c.wake_allowed && !paint.is_preload() {
        c.foreground = Some((Arc::downgrade(&state), viewport));
    }
    drop(c);
    if let Some(job) = job {
        spawn(job);
    }
    render_sample(ctx, &state, paint)
}

#[cfg(test)]
fn render_state(ctx: &Context, state: &Arc<Mutex<State>>, paint: Paint)
    -> Result<Option<(String, egui::TextureHandle)>, ()> {
    discard_deadline(render_sample(ctx, state, paint))
}

fn render_sample(ctx: &Context, state: &Arc<Mutex<State>>, paint: Paint) -> FrameResult {
    let mut slot = state.lock().map_err(|_| ())?;
    let State::Ready(result) = &mut *slot else {
        return Err(());
    };
    let Some(asset) = result else { return Ok(None) };
    if paint.is_preload() {
        // A neighboring probe may share the active/outgoing GPU handle.
        // Only warm the decoded cache, never set frame 0 or allocate a new texture.
        return asset.gpu.as_ref().map(|(_, handle)| Some(Frame {
            uri: asset.uri.clone(), handle: handle.clone(), next_frame: None,
        })).ok_or(());
    }
    let cursor = match paint {
        Paint::Follow { elapsed, continuing, source } if asset.clip.samples.len() > 1 => {
            if source.is_some_and(|id| !asset.gpu.as_ref().is_some_and(|(_, handle)| handle.id() == id)) {
                // New same-app artwork is admitted this very frame. Set the
                // first-sample anchor to zero to agree with Scene::present.
                // A later frame advances immediately from that anchor, not
                // from the prior source's possibly saturated 50-second clock.
                asset.phase = Phase::default();
                asset.phase.follow(0.0, false)
            } else {
                asset.phase.follow(elapsed, continuing)
            }
        },
        Paint::ResumeAfterMiss { elapsed, texture }
            if asset.clip.samples.len() > 1
                && asset.gpu.as_ref().is_some_and(|(_, handle)| handle.id() == texture) =>
            asset.phase.follow(elapsed, false),
        _ => {
            // A poster, explicit no-motion, or an upgrade in flight should
            // not consume play time or rewind an already visible frame.
            asset.phase.last_scene_elapsed = None;
            asset.phase.played
        }
    };
    let (idx, due) = asset.clip.sample(cursor);
    let next_frame = (asset.clip.samples.len() > 1
        && matches!(paint, Paint::Follow { .. } | Paint::ResumeAfterMiss { .. }))
        .then_some(due);
    if !asset.gpu.as_ref().is_some_and(|(last, _)| *last == Some(idx)) {
        // egui's ImageData carries this same Arc into the upload queue.
        // No ColorImage/Vec copy while the UI holds the shared result lock.
        let image = egui::ImageData::Color(Arc::clone(&asset.clip.samples.get(idx).ok_or(())?.image));
        if let Some((last, handle)) = &mut asset.gpu {
            handle.set(image, egui::TextureOptions::LINEAR);
            *last = Some(idx);
        } else {
            asset.gpu = Some((
                Some(idx),
                ctx.load_texture(&asset.uri, image, egui::TextureOptions::LINEAR),
            ));
        }
    }
    Ok(Some(Frame {
        uri: asset.uri.clone(),
        handle: asset.gpu.as_ref().ok_or(())?.1.clone(),
        next_frame,
    }))
}

fn plain_dir(p: &Path) -> bool {
    p.symlink_metadata()
        .ok()
        .is_some_and(|m| m.is_dir() && !local::is_symlink_or_reparse(&m))
}
#[cfg(test)]
fn read(
    root: &Path, uid: u32, app: u32, animated: bool,
    live: &dyn Fn() -> bool, poster: &dyn Fn(Asset),
) -> Option<Asset> {
    match read_version(root, uid, app, animated, live, poster, None)? {
        Load::New(a) => Some(a),
        Load::Unchanged | Load::Deferred => None,
    }
}

fn read_version(
    root: &Path,
    uid: u32,
    app: u32,
    animated: bool,
    live: &dyn Fn() -> bool,
    poster: &dyn Fn(Asset),
    prior: Option<&Version>,
) -> Option<Load> {
    if !live() || app == 0 || uid == 0 || !root.is_absolute() || !plain_dir(root) {
        return None;
    }
    let mut grid = root.to_owned();
    for c in ["userdata", &uid.to_string(), "config", "grid"] {
        grid.push(c);
        if !live() || !plain_dir(&grid) {
            return None;
        }
    }
    for ext in ["png", "webp", "gif"] {
        if !live() {
            return None;
        }
        let path = grid.join(format!("{app}_hero.{ext}"));
        let uri = reqwest::Url::from_file_path(&path).ok()?.to_string();
        let same_path = prior.is_some_and(|(name, _, _)| name == &uri);
        let bytes = match read_hero_source(&path, same_path, live) {
            HeroRead::Bytes(bytes) => bytes,
            HeroRead::Deferred => return Some(Load::Deferred),
            HeroRead::Skip => continue,
        };
        let digest = std::cell::OnceCell::<[u8; 32]>::new();
        let source_digest = || *digest.get_or_init(|| Sha256::digest(&bytes).into());
        let same_version = prior.is_some_and(|(name, digest, _)| name == &uri && digest == &source_digest());
        if same_version && prior.is_some_and(|(_,_,upgrade)| !upgrade) {
            return Some(Load::Unchanged);
        }
        if let Some(clip) = decode_staged(&bytes, animated, live, &|clip| {
            poster(Asset {
                uri: uri.clone(),
                source_digest: source_digest(),
                clip,
                phase: Phase::default(),
                gpu: None,
            });
        }) {
            return Some(Load::New(Asset {
                uri,
                source_digest: source_digest(),
                clip,
                phase: Phase::default(),
                gpu: None,
            }));
        }
        // Only fresh proof of the same file bytes may keep a valid poster
        // when the animation upgrade fails. Missing/replaced/vertical files
        // must retire the old version, even inside the visible TTL.
        if same_version && live() {
            return Some(Load::Unchanged);
        }
    }
    None
}

enum HeroRead {
    Bytes(Vec<u8>),
    Deferred,
    Skip,
}

fn read_hero_source(path: &Path, same_path: bool, live: &dyn Fn() -> bool) -> HeroRead {
    let on_error = |error: std::io::Error| {
        if same_path && live() && transient_source_error(&error) {
            HeroRead::Deferred
        } else {
            HeroRead::Skip
        }
    };
    if !live() {
        return HeroRead::Skip;
    }
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(error) => return on_error(error),
    };
    if !meta.is_file() || local::is_symlink_or_reparse(&meta) || meta.len() > MAX_SOURCE {
        return HeroRead::Skip;
    }
    let mut o = fs::OpenOptions::new();
    o.read(true);
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        o.custom_flags(0x0020_0000);
    }
    let file = match o.open(path) {
        Ok(file) => file,
        Err(error) => return on_error(error),
    };
    let opened = match file.metadata() {
        Ok(opened) => opened,
        Err(error) => return on_error(error),
    };
    if !opened.is_file() || local::is_symlink_or_reparse(&opened)
        || opened.len() > MAX_SOURCE
    {
        return HeroRead::Skip;
    }
    match read_source(file, live) {
        Ok(Some(bytes)) if bytes.len() as u64 == opened.len() => HeroRead::Bytes(bytes),
        // A file changing size during the read is not a complete decode
        // candidate. Retain only this key's previously admitted source.
        Ok(Some(_)) if same_path => HeroRead::Deferred,
        Err(error) => on_error(error),
        _ => HeroRead::Skip,
    }
}

fn transient_source_error(error: &std::io::Error) -> bool {
    use std::io::ErrorKind::{TimedOut, WouldBlock};
    matches!(error.kind(), TimedOut | WouldBlock)
        // Windows sharing/lock contention is not a policy AccessDenied (5).
        || (cfg!(windows) && matches!(error.raw_os_error(), Some(32 | 33)))
}

fn read_source(reader: impl Read, live: &dyn Fn() -> bool) -> std::io::Result<Option<Vec<u8>>> {
    let mut input = reader.take(MAX_SOURCE + 1);
    let mut buf = [0u8; 32 * 1024];
    let mut bytes = Vec::new();
    while live() {
        match input.read(&mut buf) {
            Ok(0) => return Ok(live().then_some(bytes)),
            Ok(n) if (bytes.len() + n) as u64 <= MAX_SOURCE => bytes.extend_from_slice(&buf[..n]),
            Ok(_) => return Ok(None),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(None)
}

// Use image's existing APNG/WebP animation decoders and keep one decoder
// alive for the entire stream. No per-frame reopen/redecode and no collection
// of raw full-size frames. Bound compressed input, canvas, intermediate
// allocation, total decoded pixels and retained pixels independently.
const KEEP_BYTES: usize = 16 * 1024 * 1024;
const FRAME_LIMIT: usize = 240;
const PIXEL_WORK_LIMIT: u64 = 320_000_000;
#[cfg(test)]
fn decode(bytes: &[u8], play: bool, live: &dyn Fn() -> bool) -> Option<Clip> {
    decode_staged(bytes, play, live, &|_| {})
}

fn decode_staged(
    bytes: &[u8],
    play: bool,
    live: &dyn Fn() -> bool,
    poster: &dyn Fn(Clip),
) -> Option<Clip> {
    use image::{AnimationDecoder, ImageDecoder};
    use std::io::Cursor;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(4096);
    limits.max_image_height = Some(2160);
    limits.max_alloc = Some(64 << 20);
    if !live() || bytes.len() as u64 > MAX_SOURCE {
        return None;
    }
    let input = Cursor::new(bytes);
    let render_static = |image: image::DynamicImage| {
        let (w, h) = (image.width(), image.height());
        if !live() || w <= h || h == 0 {
            return None;
        }
        // This is a texture ceiling, not an output size: enlarging small
        // static sources invents pixels and can triple their upload cost.
        let image = if w > 1920 || h > 1080 {
            image.thumbnail(1920, 1080)
        } else {
            image
        }.into_rgba8();
        if !live() {
            return None;
        }
        let rgba = Arc::new(egui::ColorImage::from_rgba_unmultiplied(
            [image.width() as usize, image.height() as usize],
            image.as_raw(),
        ));
        Some(Clip {
            samples: vec![Sample {
                image: rgba,
                delay: 1000,
            }],
            total: 1000,
            can_play: false,
        })
    };
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let decoder = image::codecs::png::PngDecoder::with_limits(input, limits).ok()?;
        let (w, h) = decoder.dimensions();
        if !live() || w <= h || h == 0 {
            return None;
        }
        if !decoder.is_apng().ok()? {
            return render_static(image::DynamicImage::from_decoder(decoder).ok()?);
        }
        let n = png_count(bytes, live)?;
        if !live() {
            return None;
        }
        return collect_staged(decoder.apng().ok()?.into_frames(), w, h, n, play, live, poster);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let (w, h, frames) = gif_layout(bytes, live)?;
        limits.check_dimensions(w, h).ok()?;
        let mut decoder = image::codecs::gif::GifDecoder::new(input).ok()?;
        decoder.set_limits(limits).ok()?;
        if decoder.dimensions() != (w, h) || !live() { return None; }
        return collect_staged(decoder.into_frames(), w, h, frames, play, live, poster);
    }
    if bytes.get(..4) != Some(b"RIFF") || bytes.get(8..12) != Some(b"WEBP") {
        return None;
    }
    let (n, bound) = webp_layout(bytes, live)?;
    if !live() {
        return None;
    }
    let mut decoder = image::codecs::webp::WebPDecoder::new(input).ok()?;
    decoder.set_limits(limits.clone()).ok()?;
    let (w, h) = decoder.dimensions();
    if !live() || w <= h || h == 0 || !bound.is_none_or(|(fw, fh)| fw <= w && fh <= h) {
        return None;
    }
    limits.reserve(u64::from(w) * u64::from(h) * 16).ok()?;
    if n == 0 {
        render_static(image::DynamicImage::from_decoder(decoder).ok()?)
    } else {
        collect_staged(decoder.into_frames(), w, h, n, play, live, poster)
    }
}
// Read only lengths and frame rectangles before entering the decoder. GIF
// has no declared frame count; compressed sub-blocks are skipped, not decoded
// twice. Count is used by the same canvas/work/retained-pixel budgets as APNG.
fn gif_layout(bytes: &[u8], live: &dyn Fn() -> bool) -> Option<(u32, u32, usize)> {
    fn word(s: &[u8], i: usize) -> Option<u32> {
        Some(u32::from(u16::from_le_bytes(s.get(i..i + 2)?.try_into().ok()?)))
    }
    fn palette(flags: u8) -> usize {
        if flags & 0x80 == 0 { 0 } else { 3usize << (1 + (flags & 7)) }
    }
    let (w, h) = (word(bytes, 6)?, word(bytes, 8)?);
    if w <= h || h == 0 { return None; }
    let mut blocks = bytes.get(13 + palette(*bytes.get(10)?)..)?;
    let mut n = 0usize;
    while live() {
        let (&tag, rest) = blocks.split_first()?;
        blocks = match tag {
            0x3b => return (n > 0).then_some((w, h, n)),
            0x21 => rest.get(1..)?, // extension label; then length-prefixed data
            0x2c => {
                let (x, y, fw, fh) = (word(rest, 0)?, word(rest, 2)?, word(rest, 4)?, word(rest, 6)?);
                if fw == 0 || fh == 0 || x + fw > w || y + fh > h { return None; }
                n = n.checked_add(1)?;
                rest.get(10 + palette(*rest.get(8)?)..)? // descriptor, palette, LZW size
            }
            _ => return None,
        };
        loop {
            if !live() { return None; }
            let (&length, tail) = blocks.split_first()?;
            blocks = tail.get(usize::from(length)..)?;
            if length == 0 { break; }
        }
    }
    None
}

fn png_count(mut s: &[u8], live: &dyn Fn() -> bool) -> Option<usize> {
    s = s.get(8..)?;
    while live() && s.len() >= 12 {
        let n = u32::from_be_bytes(s.get(..4)?.try_into().ok()?) as usize;
        let tag = s.get(4..8)?;
        if tag == b"acTL" && n == 8 {
            return Some(u32::from_be_bytes(s.get(8..12)?.try_into().ok()?) as usize);
        }
        if tag == b"IDAT" {
            return None;
        }
        s = s.get(n.checked_add(12)?..)?;
    }
    None
}
fn webp_chunk(s: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let n = u32::from_le_bytes(s.get(4..8)?.try_into().ok()?) as usize;
    let (payload, rest) = s.get(8..)?.split_at_checked(n)?;
    Some((s.get(..4)?, payload, rest.get(n % 2..)?))
}
// The WebP backend allocates VP8 planes using the embedded VP8 extent;
// validate each frame against its ANMF extent before entering that backend.
fn webp_layout(bytes: &[u8], live: &dyn Fn() -> bool) -> Option<(usize, Option<(u32, u32)>)> {
    let mut s = bytes.get(12..)?;
    let (mut count, mut largest) = (0usize, None);
    while !s.is_empty() {
        if !live() {
            return None;
        }
        let (tag, payload, next) = webp_chunk(s)?;
        s = next;
        if tag != b"ANMF" {
            continue;
        }
        let u24 = |offset: usize| -> Option<u32> {
            let v = payload.get(offset..offset + 3)?;
            Some(u32::from_le_bytes([v[0], v[1], v[2], 0]) + 1)
        };
        let (w, h) = (u24(6)?, u24(9)?);
        let mut frame = payload.get(16..)?;
        let (first, _, rest) = webp_chunk(frame)?;
        if first == b"ALPH" {
            frame = rest;
        }
        let (kind, data, _) = webp_chunk(frame)?;
        let actual = match kind {
            b"VP8 " => {
                let v = data.get(6..10)?;
                (
                    u32::from(u16::from_le_bytes([v[0], v[1]]) & 0x3fff),
                    u32::from(u16::from_le_bytes([v[2], v[3]]) & 0x3fff),
                )
            }
            b"VP8L" if data.first() == Some(&0x2f) => {
                let bits = u32::from_le_bytes(data.get(1..5)?.try_into().ok()?);
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            _ => return None,
        };
        if actual != (w, h) {
            return None;
        }
        let (pw, ph) = largest.unwrap_or((0, 0));
        largest = Some((w.max(pw), h.max(ph)));
        count = count.checked_add(1)?;
    }
    Some((count, largest))
}
#[cfg(test)]
fn collect(
    frames: impl Iterator<Item = image::ImageResult<image::Frame>>,
    w: u32,
    h: u32,
    declared: usize,
    play: bool,
    live: &dyn Fn() -> bool,
) -> Option<Clip> {
    collect_staged(frames, w, h, declared, play, live, &|_| {})
}

fn collect_staged(
    mut frames: impl Iterator<Item = image::ImageResult<image::Frame>>,
    w: u32,
    h: u32,
    declared: usize,
    play: bool,
    live: &dyn Fn() -> bool,
    poster: &dyn Fn(Clip),
) -> Option<Clip> {
    let pixels = u64::from(w) * u64::from(h);
    let can_play = (2..=FRAME_LIMIT).contains(&declared)
        && pixels.saturating_mul(declared as u64) <= PIXEL_WORK_LIMIT;
    let full = play && can_play;
    let n = if full { declared } else { 1 };
    let budget = (KEEP_BYTES / (4 * n)) as f64;
    let k = ((budget / pixels as f64).sqrt())
        .min(1600.0 / f64::from(w))
        .min(1.0);
    let dims = (
        (f64::from(w) * k).floor().max(1.0) as u32,
        (f64::from(h) * k).floor().max(1.0) as u32,
    );
    let mut samples = Vec::with_capacity(n);
    let mut total = 0u64;
    for _ in 0..n {
        // Advancing the codec can decode/composite a whole frame. Do not
        // request one more frame (or resize one just decoded) after eviction.
        if !live() {
            return None;
        }
        let Some(Ok(frame)) = frames.next() else { break };
        if !live() {
            return None;
        }
        let (num, den) = frame.delay().numer_denom_ms();
        // A zero-duration frame has no usable PTS. At a normal paint
        // cadence a succession of 1ms placeholders can forever sample the
        // same frame. Give unspecified durations a visible dwell; preserve
        // positive file timings independently of the Hero zoom clock.
        let delay = if num == 0 { 100 } else { (num / den.max(1)).clamp(1, 60_000) };
        let img = frame.into_buffer();
        if img.dimensions() != (w, h) {
            break;
        }
        let img = if img.dimensions() == dims {
            img
        } else {
            if !live() {
                return None;
            }
            image::imageops::resize(&img, dims.0, dims.1, image::imageops::FilterType::Triangle)
        };
        if !live() {
            return None;
        }
        let sample = Sample {
            delay,
            image: Arc::new(egui::ColorImage::from_rgba_unmultiplied(
                [dims.0 as usize, dims.1 as usize],
                img.as_raw(),
            )),
        };
        if full && samples.is_empty() {
            // Let the actual first composited frame drive the fade before
            // decoding the tail. Keep one decoder and share this pixel Arc.
            poster(Clip {
                samples: vec![sample.clone()],
                total: u64::from(delay),
                can_play,
            });
        }
        samples.push(sample);
        total += u64::from(delay);
    }
    if !live() || samples.is_empty() {
        return None;
    }
    if samples.len() != n {
        // Bad/truncated later frames do not invalidate a usable poster or
        // make the visible hero fall back to a different source mid-fade.
        samples.truncate(1);
        return Some(Clip {
            total: u64::from(samples[0].delay),
            samples,
            can_play: false,
        });
    }
    Some(Clip { samples, total, can_play })
}

#[cfg(test)]
mod tests {
    use super::*;
    // Synthetic, solid red and blue pixels. No Steam/user media.
    const APNG: &[u8] = &[
        137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 4, 0, 0, 0, 2, 8, 6,
        0, 0, 0, 127, 168, 125, 99, 0, 0, 0, 8, 97, 99, 84, 76, 0, 0, 0, 2, 0, 0, 0, 0, 243, 141,
        147, 112, 0, 0, 0, 26, 102, 99, 84, 76, 0, 0, 0, 0, 0, 0, 0, 4, 0, 0, 0, 2, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 1, 0, 10, 0, 0, 117, 136, 215, 19, 0, 0, 0, 18, 73, 68, 65, 84, 120, 156, 99,
        248, 207, 192, 240, 31, 25, 51, 160, 11, 0, 0, 15, 33, 15, 241, 4, 55, 198, 159, 0, 0, 0,
        26, 102, 99, 84, 76, 0, 0, 0, 1, 0, 0, 0, 4, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0,
        10, 0, 0, 238, 251, 61, 199, 0, 0, 0, 21, 102, 100, 65, 84, 0, 0, 0, 2, 120, 156, 99, 96,
        96, 248, 255, 31, 21, 163, 9, 0, 0, 255, 34, 15, 241, 163, 163, 141, 66, 0, 0, 0, 0, 73,
        69, 78, 68, 174, 66, 96, 130,
    ];
    const WEBP: &[u8] = &[
        82, 73, 70, 70, 132, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 88, 10, 0, 0, 0, 2, 0, 0, 0, 7,
        0, 0, 3, 0, 0, 65, 78, 73, 77, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 65, 78, 77, 70, 40, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 7, 0, 0, 3, 0, 0, 100, 0, 0, 2, 86, 80, 56, 76, 15, 0, 0, 0, 47, 7, 192,
        0, 0, 7, 16, 253, 143, 254, 7, 34, 162, 255, 1, 0, 65, 78, 77, 70, 40, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 7, 0, 0, 3, 0, 0, 100, 0, 0, 0, 86, 80, 56, 76, 15, 0, 0, 0, 47, 7, 192, 0, 0, 7, 16,
        209, 255, 254, 7, 34, 162, 255, 1, 0,
    ];
    // Two local synthetic 4×2 frames, red then blue; neither specifies a dwell.
    const GIF_ZERO: &[u8] = &[
        71,73,70,56,57,97,4,0,2,0,129,0,0,255,0,0,0,0,0,0,0,0,0,0,0,33,255,
        11,78,69,84,83,67,65,80,69,50,46,48,3,1,0,0,0,44,0,0,0,0,4,0,2,0,0,8,7,
        0,1,8,28,40,48,32,0,33,249,4,1,0,0,1,0,44,0,0,0,0,4,0,2,0,129,0,0,255,
        0,0,0,0,0,0,0,0,0,8,7,0,1,8,28,40,48,32,0,59,
    ];

    #[test]

    fn m23_hero_clip_clock_runs_past_pan_and_observes_each_dwell() {
        use super::super::{Art, Scene};
        let ctx = Context::default();
        for bytes in [APNG, WEBP] {
            let mut clip = decode(bytes, true, &|| true).expect("synthetic clip decodes");
            assert_eq!(clip.samples.len(), 2);
            // Deliberately different dwells; use actual decoded frame pixels.
            clip.samples[0].delay = 17;
            clip.samples[1].delay = 91;
            clip.total = 108;
            assert_eq!(clip.sample(0.01675), (0, Duration::from_micros(250)));
            assert_eq!(clip.sample(0.017), (1, Duration::from_millis(91)));
            let state = Arc::new(Mutex::new(State::Ready(Some(Asset {
                uri: "fixture://m23-hero".to_owned(), source_digest: [0; 32],
                clip, phase: Phase::default(), gpu: None,
            }))));
            let mut scene = Scene::default();
            scene.sampled_motion = true;
            let first = render_sample(&ctx, &state, scene.custom_paint(77, 0., true))
                .expect("sample").expect("texture");
            let id = first.handle.id();
            assert_eq!(first.next_frame, Some(Duration::from_millis(17)));
            scene.active = Some(Art {
                app: 77, uri: first.uri, texture: egui::load::SizedTexture::from_handle(&first.handle),
                _owner: Some(first.handle),
            });
            let sample = |time, moving| render_sample(&ctx, &state, scene.custom_paint(77, time, moving))
                .expect("sample").expect("texture");
            let before = sample(51.000, true);
            let after = sample(51.025, true);
            assert_eq!(before.handle.id(), id);
            assert_eq!(after.handle.id(), id);
            assert_eq!(scene.active_zoom(51.025), 1.0);
            assert_ne!(before.next_frame, after.next_frame);
            let no_motion = sample(70., false);
            assert_eq!(no_motion.handle.id(), id);
            assert_eq!(no_motion.next_frame, None);
            assert_eq!(sample(99., true).next_frame, after.next_frame,
                "return anchors the old PTS without spending hidden time");
            assert_eq!(render_sample(&ctx, &state, Paint::Preload { animate: true })
                .unwrap().unwrap().next_frame, None);
        }
    }

    #[test]
    fn w52_hero_zero_delay_real_containers_and_oversize_canvas() {
        // Change only the timing fields on the known synthetic two-frame files.
        let mut png = APNG.to_vec();
        let mut p = 8;
        while p + 12 <= png.len() {
            let n = u32::from_be_bytes(png[p..p+4].try_into().unwrap()) as usize;
            if &png[p+4..p+8] == b"fcTL" {
                png[p+28..p+30].fill(0);
                let mut crc = u32::MAX;
                for &b in &png[p+4..p+8+n] {
                    crc ^= u32::from(b);
                    for _ in 0..8 { crc = (crc >> 1) ^ ((0u32.wrapping_sub(crc & 1)) & 0xedb8_8320); }
                }
                png[p+8+n..p+12+n].copy_from_slice(&(!crc).to_be_bytes());
            }
            p += 12 + n;
        }
        let mut webp = WEBP.to_vec();
        let mut p = 12;
        while p + 8 <= webp.len() {
            let n = u32::from_le_bytes(webp[p+4..p+8].try_into().unwrap()) as usize;
            if &webp[p..p+4] == b"ANMF" { webp[p+20..p+23].fill(0); }
            p += 8 + n + n % 2;
        }
        for bytes in [GIF_ZERO, png.as_slice(), webp.as_slice()] {
            let clip = decode(bytes, true, &|| true).expect("bounded two-frame Hero");
            assert_eq!((clip.samples.len(), clip.total), (2, 200));
            assert!(clip.samples[clip.at(0.033)].image.pixels[0].r() > 225);
            assert!(clip.samples[clip.at(0.132)].image.pixels[0].b() > 225);
            assert_eq!(clip.at(0.202), 0);
            let still = decode(bytes, false, &|| true).unwrap();
            assert_eq!(still.samples.len(), 1);
            assert!(still.can_play);
        }
        let mut wide = GIF_ZERO.to_vec();
        wide[6..8].copy_from_slice(&4097u16.to_le_bytes());
        assert_eq!(gif_layout(&wide, &|| true), Some((4097, 2, 2)));
        assert!(decode_staged(&wide, true, &|| true, &|_| panic!("over-limit canvas published")).is_none());
        assert!(gif_layout(GIF_ZERO, &|| false).is_none());
    }

    #[test]
    fn w52_hero_refresh_skips_decode_for_same_bytes_and_replaces_same_path() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let root = tempfile::tempdir().unwrap();
        let grid = root.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        let path = grid.join("42_hero.gif");
        std::fs::write(&path, GIF_ZERO).unwrap();
        let ctx = Context::default();
        let key = (root.path().to_owned(), 7, 42);
        let reads = Arc::new(AtomicUsize::new(0));
        let posters = Arc::new(AtomicUsize::new(0));
        let render = |elapsed| {
            let (reads, posters) = (reads.clone(), posters.clone());
            let observer = ctx.clone();
            frame_with_refresh(&ctx, key.clone(), Paint::Follow { elapsed, continuing: true, source: None },
                [None; 2], &POOL, |job| job(), move |k, play, live, post, prior| {
                    reads.fetch_add(1, Ordering::SeqCst);
                    read_version(&k.0, k.1, k.2, play, live, &|a| {
                        posters.fetch_add(1, Ordering::SeqCst);
                        let version = a.source_digest;
                        post(a);
                        let cache = observer.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
                        let state = cache.lock().unwrap().entries.iter().find(|e| &e.key == k).unwrap().state.clone();
                        let slot = state.lock().unwrap();
                        let State::Ready(Some(poster)) = &*slot else { panic!("poster was not published") };
                        assert_eq!(poster.source_digest, version, "new same-path poster is visible before the tail finishes");
                        assert_eq!(poster.clip.samples.len(), 1);
                    }, prior)
                }).unwrap().unwrap().1
        };
        let expire = || {
            let c = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
            let mut cache = c.lock().unwrap();
            cache.entries.iter_mut().find(|e| e.key == key).unwrap().stamp =
                Some(Instant::now() - VISIBLE_RECHECK - Duration::from_secs(1));
        };
        let original = render(0.0);
        assert_eq!(render(0.132).id(), original.id());
        assert_eq!(uploaded_frame(&ctx, &key), Some(1));
        assert_eq!(reads.load(Ordering::SeqCst), 1);
        expire();
        assert_eq!(render(0.165).id(), original.id());
        assert_eq!(uploaded_frame(&ctx, &key), Some(1));
        assert_eq!(reads.load(Ordering::SeqCst), 2);
        assert_eq!(posters.load(Ordering::SeqCst), 1, "same bytes did not enter the GIF decoder again");
        let mut next = GIF_ZERO.to_vec();
        next[13..16].copy_from_slice(&[0, 255, 0]); // equal-length replacement, same URI
        std::fs::write(&path, next).unwrap();
        expire();
        assert_ne!(render(3.0).id(), original.id(), "old outgoing handle cannot be overwritten");
        assert_eq!(uploaded_frame(&ctx, &key), Some(0));
        assert_eq!(posters.load(Ordering::SeqCst), 2);
        let c = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
        let state = c.lock().unwrap().entries.iter().find(|e| e.key == key).unwrap().state.clone();
        let s = state.lock().unwrap();
        let State::Ready(Some(a)) = &*s else { panic!("replacement not ready") };
        assert_eq!(a.phase.played, 0.0, "the old version's PTS was not inherited");
        assert_eq!(a.clip.samples[0].image.pixels[0], egui::Color32::GREEN);
    }

    #[test]
    fn w112_hero_actual_apng_webp_frames_and_static_policy() {
        for b in [APNG, WEBP] {
            let clip = decode(b, true, &|| true).expect("bounded two-frame custom Hero");
            assert_eq!((clip.samples.len(), clip.total), (2, 200));
            assert_eq!(clip.at(0.0), 0);
            assert_eq!(clip.at(0.15), 1);
            assert_eq!(clip.at(0.2), 0);
            assert!(clip.samples[0].image.pixels[0].r() > 225);
            assert!(clip.samples[1].image.pixels[0].b() > 225);
            let poster = decode(b, false, &|| true).expect("static poster");
            assert_eq!(poster.samples.len(), 1);
            assert_eq!(poster.at(8.0), 0);
        }
    }
    #[test]
    fn w52_hero_cold_apng_webp_publish_first_frame_before_tail() {
        use std::{cell::RefCell, sync::mpsc, thread};

        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let wait = Duration::from_secs(5);
        for bytes in [APNG, WEBP] {
            let ctx = Context::default();
            let key = (std::path::PathBuf::from("fixture"), 7, 41);
            let (first_tx, first_rx) = mpsc::channel();
            let (resume_tx, resume_rx) = mpsc::channel();
            let next = RefCell::new(None::<Box<dyn FnOnce() + Send>>);
            let follow = |elapsed| Paint::Follow { elapsed, continuing: true, source: None };
            let paint = |mode| frame_with_staged_decoder(
                &ctx, key.clone(), mode, [None; 2], &POOL,
                |_| panic!("the same result cell should be reused"),
                |_, _, _, _| panic!("must not decode twice"),
            );
            let demand = || {
                let cache = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
                let pending = cache.lock().unwrap().foreground.is_some();
                pending
            };
            assert!(frame_with_staged_decoder(
                &ctx, key.clone(), follow(0.0), [None; 2], &POOL,
                |job| assert!(next.borrow_mut().replace(job).is_none()),
                move |_, play, live, publish| {
                    let make = |clip| Asset {
                        uri: "fixture:cold".into(),
                        source_digest: Sha256::digest(bytes).into(),
                        clip,
                        phase: Phase::default(),
                        gpu: None,
                    };
                    decode_staged(bytes, play, live, &|first| {
                        assert_eq!(first.samples.len(), 1);
                        assert!(first.samples[0].image.pixels[0].r() > 225);
                        publish(make(first));
                        first_tx.send(()).unwrap();
                        resume_rx.recv_timeout(wait).unwrap();
                    }).map(make)
                },
            ).is_err());
            let worker = thread::spawn(next.borrow_mut().take().unwrap());
            first_rx.recv_timeout(wait).unwrap();
            assert!(!demand(), "the first ready frame must wake the exact painter");
            assert_eq!(uploaded_frame(&ctx, &key), None, "worker publishes CPU pixels only");
            let (_, first) = paint(follow(4.0)).unwrap().unwrap();
            assert_eq!(paint(follow(9.0)).unwrap().unwrap().1.id(), first.id());
            assert_eq!(uploaded_frame(&ctx, &key), Some(0));

            retire_repaint(&ctx);
            resume_tx.send(()).unwrap();
            worker.join().unwrap();
            assert!(!demand(), "a hidden owner must not receive the tail completion");
            assert_eq!(uploaded_frame(&ctx, &key), Some(0), "the identical poster Arc stays uploaded");
            assert_eq!(paint(follow(20.0)).unwrap().unwrap().1.id(), first.id());
            assert_eq!(uploaded_frame(&ctx, &key), Some(0), "decoding time did not consume frames");
            paint(follow(20.15)).unwrap().unwrap();
            assert_eq!(uploaded_frame(&ctx, &key), Some(1));
        }
    }

    #[test]
    fn w52_covered_or_reduced_hero_cancels_decode_tail_and_resumes_real_poster() {
        use std::{cell::RefCell, sync::mpsc, thread};
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        for (ext, bytes) in [("png", APNG), ("webp", WEBP)] {
            for reduced in [false, true] {
                let root = tempfile::tempdir().unwrap();
                let grid = root.path().join("userdata/7/config/grid");
                std::fs::create_dir_all(&grid).unwrap();
                let path = grid.join(format!("41_hero.{ext}"));
                std::fs::write(&path, bytes).unwrap();
                let ctx = Context::default();
                let key = (root.path().to_owned(), 7, 41);
                let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());
                let enqueue = |job| jobs.borrow_mut().push_back(job);
                let pop = || jobs.borrow_mut().pop_front().expect("expected a decoder job");
                let follow = |elapsed| Paint::Follow { elapsed, continuing: true, source: None };
                let timeout = Duration::from_secs(5);
                let (first_tx, first_rx) = mpsc::channel();
                let (go_tx, go_rx) = mpsc::channel();
                assert!(frame_with_staged_decoder(&ctx, key.clone(), follow(0.0), [None; 2],
                    &POOL, enqueue, move |k, play, live, publish| {
                        let clip = read_version(&k.0, k.1, k.2, play, live, &|poster| {
                            publish(poster);
                            first_tx.send(()).unwrap();
                            go_rx.recv_timeout(timeout).unwrap();
                        }, None);
                        assert!(!live() && clip.is_none(), "do not advance the next codec frame");
                        None
                    }).is_err());
                let worker = thread::spawn(pop());
                first_rx.recv_timeout(timeout).unwrap();
                let draw = |mode| frame_with_refresh(&ctx, key.clone(), mode, [None; 2],
                    &POOL, enqueue, move |k, play, live, publish, prior| {
                        let (uri, digest, upgrade) = prior.expect("interrupted poster version");
                        assert_eq!(uri, reqwest::Url::from_file_path(k.0.join("userdata/7/config/grid")
                            .join(format!("41_hero.{ext}"))).unwrap().as_str());
                        let expected: [u8; 32] = Sha256::digest(bytes).into();
                        assert_eq!(*digest, expected);
                        assert_eq!(play, mode.wants_animation());
                        let load = read_version(&k.0, k.1, k.2, play, live, publish, prior);
                        if *upgrade {
                            assert!(play, "only foreground animation upgrades this poster");
                            assert!(matches!(&load, Some(Load::New(a)) if a.clip.samples.len() == 2));
                        } else {
                            assert!(!play, "a reduced same-version recheck only needs a poster");
                            assert!(matches!(&load, Some(Load::Unchanged)));
                        }
                        load
                    }).unwrap().unwrap().1;
                let held = draw(follow(1.0));
                assert_eq!(uploaded_frame(&ctx, &key), Some(0));
                if reduced {
                    assert_eq!(draw(Paint::Still).id(), held.id());
                } else {
                    set_wake_allowed(&ctx, false);
                    assert!(jobs.borrow().is_empty(), "no hidden retry");
                }
                go_tx.send(()).unwrap();
                worker.join().unwrap();
                assert_eq!(uploaded_frame(&ctx, &key), Some(0));
                if reduced { pop()(); } else { set_wake_allowed(&ctx, true); }
                assert_eq!(draw(follow(600.0)).id(), held.id());
                pop()(); // only foreground demand can upgrade the retained poster
                assert_eq!(draw(follow(600.0)).id(), held.id());
                assert_eq!(uploaded_frame(&ctx, &key), Some(0), "no wall-clock catch-up");
                assert_eq!(draw(follow(600.15)).id(), held.id());
                assert_eq!(uploaded_frame(&ctx, &key), Some(1));
                assert!(jobs.borrow().is_empty());
            }
        }
    }

    #[test]
    fn w52_hero_static_recheck_decodes_only_changed_poster_and_keeps_unchanged_full_clip() {
        use std::cell::RefCell;
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        for changed in [false, true] {
            let ctx = Context::default();
            let key = (std::path::PathBuf::from("fixture"), 7, 41);
            let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());
            let run = || jobs.borrow_mut().pop_front().expect("expected a decode")();
            let follow = Paint::Follow { elapsed: 0.0, continuing: false, source: None };
            let sample = |mode: Paint, bytes: &'static [u8]| frame_with_refresh(
                &ctx, key.clone(), mode, [None; 2], &POOL, |job| jobs.borrow_mut().push_back(job),
                move |_, play, live, _, prior| {
                    assert_eq!(play, mode.wants_animation(), "use current demand, not old playback");
                    let digest: [u8; 32] = Sha256::digest(bytes).into();
                    if prior.is_some_and(|(_, old, _)| old == &digest) { return Some(Load::Unchanged); }
                    Some(Load::New(Asset { uri: "fixture:hero".into(), source_digest: digest,
                        clip: decode(bytes, play, live)?, phase: Phase::default(), gpu: None }))
                },
            );
            assert!(sample(follow, APNG).is_err());
            run();
            let original = sample(follow, APNG).unwrap().unwrap().1;
            let cache = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
            cache.lock().unwrap().entries.front_mut().unwrap().stamp = None;
            let next = if changed { WEBP } else { APNG };
            assert_eq!(sample(Paint::Still, next).unwrap().unwrap().1.id(), original.id());
            run();
            let static_texture = sample(Paint::Still, next).unwrap().unwrap().1;
            assert_eq!(original.id() != static_texture.id(), changed);
            assert!(jobs.borrow().is_empty());
            let resumed = sample(follow, next).unwrap().unwrap().1;
            assert_eq!(resumed.id(), static_texture.id());
            assert_eq!(jobs.borrow().len(), usize::from(changed),
                "upgrade a replacement poster once; do not re-decode unchanged full frames");
            if changed { run(); }
        }
    }

    #[cfg(windows)]
    #[test]
    fn w53_m42l_hero_same_key_survives_sharing_race_then_retires_removed_source() {
        use std::{cell::RefCell, os::windows::fs::OpenOptionsExt};

        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let root = tempfile::tempdir().unwrap();
        let grid = root.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        let path = grid.join("42_hero.gif");
        std::fs::write(&path, GIF_ZERO).unwrap();
        let key = (root.path().to_owned(), 7, 42);
        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());

        let poll = |textures: &mut crate::test_textures::FrameTextures, app| {
            let mut shown = Err(());
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                shown = frame_with_refresh_sample(
                    ui.ctx(), (key.0.clone(), key.1, app), Paint::Still,
                    [Some(42), None], &POOL, |job| jobs.borrow_mut().push_back(job),
                    |k, play, live, post, prior| read_version(&k.0, k.1, k.2, play, live, post, prior),
                );
            });
            textures.finish(&mut out);
            shown
        };
        let finish_job = || jobs.borrow_mut().pop_front().unwrap()();
        let expire = || {
            let c = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
            c.lock().unwrap().entries.iter_mut().find(|e| e.key == key).unwrap().stamp =
                Some(Instant::now() - VISIBLE_RECHECK - Duration::from_secs(1));
        };

        assert!(poll(&mut textures, 42).is_err());
        finish_job();
        let original = poll(&mut textures, 42).unwrap().unwrap();
        let id = original.handle.id();
        let first_pixel = textures.image(id).unwrap().pixels[0];

        let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
        expire();
        assert_eq!(poll(&mut textures, 42).unwrap().unwrap().handle.id(), id);
        finish_job();
        assert_eq!(poll(&mut textures, 42).unwrap().unwrap().handle.id(), id);
        assert_eq!(textures.image(id).unwrap().pixels[0], first_pixel);

        // Another foreground key cannot adopt the original app's poster.
        assert!(poll(&mut textures, 43).is_err());
        finish_job();
        assert!(poll(&mut textures, 43).unwrap().is_none());
        drop(held);

        let mut replacement = GIF_ZERO.to_vec();
        replacement[13..16].copy_from_slice(&[0, 255, 0]);
        std::fs::write(&path, replacement).unwrap();
        expire();
        assert_eq!(poll(&mut textures, 42).unwrap().unwrap().handle.id(), id);
        finish_job();
        let next = poll(&mut textures, 42).unwrap().unwrap();
        assert_ne!(next.handle.id(), id);
        assert_eq!(textures.image(next.handle.id()).unwrap().pixels[0], egui::Color32::GREEN);

        std::fs::remove_file(&path).unwrap();
        expire();
        let _ = poll(&mut textures, 42);
        finish_job();
        assert!(poll(&mut textures, 42).unwrap().is_none());
        assert!(!is_current_frame(&ctx, 42, &next.uri, next.handle.id()));
    }


    #[test]
    fn m46n_hero_corrupt_replacement_falls_back_before_retiring_cancelled_decode() {
        use std::cell::RefCell;

        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let root = tempfile::tempdir().unwrap();
        let grid = root.path().join("userdata/7/config/grid");
        fs::create_dir_all(&grid).unwrap();
        let primary = grid.join("42_hero.png");
        let alternate = grid.join("42_hero.gif");
        let make_png = |bytes: [u8; 4]| {
            let img = image::RgbaImage::from_pixel(8, 4, image::Rgba(bytes));
            let mut encoded = std::io::Cursor::new(Vec::new());
            img.write_to(&mut encoded, image::ImageFormat::Png).unwrap();
            encoded.into_inner()
        };
        fs::write(&primary, make_png([255, 0, 0, 255])).unwrap();
        let mut blue = GIF_ZERO.to_vec();
        blue[13..16].copy_from_slice(&[0, 0, 255]);
        fs::write(&alternate, blue).unwrap();
        fs::write(grid.join("43_hero.png"), make_png([0, 255, 0, 255])).unwrap();

        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());
        let key = |app| (root.path().to_owned(), 7, app);
        let poll = |textures: &mut crate::test_textures::FrameTextures, app, retire_after_read| {
            let mut shown = Err(());
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let ctx = ctx.clone();
                let primary = primary.clone();
                let alternate = alternate.clone();
                shown = frame_with_refresh_sample(
                    ui.ctx(), key(app), Paint::Still, [Some(42), Some(43)], &POOL,
                    |job| jobs.borrow_mut().push_back(job),
                    move |k, play, live, poster, prior| {
                        let found = read_version(&k.0, k.1, k.2, play, live, poster, prior);
                        if retire_after_read {
                            assert_eq!(k.2, 42);
                            assert!(matches!(&found, Some(Load::New(_))), "worker read valid replacement bytes before cancellation");
                            fs::remove_file(primary).unwrap();
                            fs::remove_file(alternate).unwrap();
                            invalidate_app(&ctx, k.2);
                            assert!(!live(), "retiring this app invalidates the in-flight worker");
                        }
                        found
                    },
                );
            });
            textures.finish(&mut out);
            shown
        };
        let finish = || {
            let job = jobs.borrow_mut().pop_front().expect("expected a real queued job");
            job();
        };
        let expire = || {
            let cache = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
            let mut cache = cache.lock().unwrap();
            let slot = cache.entries.iter_mut().find(|e| e.key == key(42)).unwrap();
            slot.stamp = Some(Instant::now() - VISIBLE_RECHECK - Duration::from_secs(1));
        };
        let pixel = |tex: &crate::test_textures::FrameTextures, f: &Frame| {
            tex.image(f.handle.id()).unwrap().pixels[0]
        };

        assert!(poll(&mut textures, 42, false).is_err());
        finish();
        let first = poll(&mut textures, 42, false).unwrap().unwrap();
        assert_eq!(pixel(&textures, &first), egui::Color32::RED);
        assert!(poll(&mut textures, 43, false).is_err());
        finish();
        let peer = poll(&mut textures, 43, false).unwrap().unwrap();
        assert_eq!(pixel(&textures, &peer), egui::Color32::GREEN);

        // A malformed replacement has no frame, but another same-AppID
        // source does. Never borrow the other game's already admitted art.
        fs::write(&primary, b"not a complete hero image").unwrap();
        expire();
        assert_eq!(poll(&mut textures, 42, false).unwrap().unwrap().handle.id(), first.handle.id());
        finish();
        let fallback = poll(&mut textures, 42, false).unwrap().unwrap();
        assert!(fallback.uri.ends_with("/42_hero.gif"));
        assert_ne!(fallback.handle.id(), first.handle.id());
        assert_ne!(fallback.handle.id(), peer.handle.id());
        assert_eq!(pixel(&textures, &fallback), egui::Color32::BLUE);
        assert!(!is_current_frame(&ctx, 42, &first.uri, first.handle.id()));

        // Revoke while another real decode has its bytes, but before its
        // final publication. A held GPU handle is not a valid custom frame.
        fs::write(&primary, make_png([255, 255, 0, 255])).unwrap();
        expire();
        assert_eq!(poll(&mut textures, 42, true).unwrap().unwrap().handle.id(), fallback.handle.id());
        finish();
        assert!(!is_current_frame(&ctx, 42, &fallback.uri, fallback.handle.id()));
        assert!(is_current_frame(&ctx, 43, &peer.uri, peer.handle.id()));
        assert!(poll(&mut textures, 42, false).is_err(), "fresh generation is not a cached miss");
        finish();
        assert!(poll(&mut textures, 42, false).unwrap().is_none(), "confirmed miss lets the host try stock");
        assert!(poll(&mut textures, 42, false).unwrap().is_none(), "old custom art cannot return on the next pass");
        assert_eq!(poll(&mut textures, 43, false).unwrap().unwrap().handle.id(), peer.handle.id());
        assert!(jobs.borrow().is_empty());
    }

    #[test]
    fn w52_hero_valid_first_frame_survives_a_bad_tail_without_reupload() {
        use std::cell::RefCell;
        let frames = [
            Ok(image::Frame::new(image::RgbaImage::from_pixel(
                8, 4, image::Rgba([255, 0, 0, 255]),
            ))),
            Err(image::ImageError::IoError(std::io::Error::from(
                std::io::ErrorKind::UnexpectedEof,
            ))),
        ];
        let first = RefCell::new(None);
        let clip = collect_staged(frames.into_iter(), 8, 4, 2, true, &|| true, &|clip| {
            assert!(first.replace(Some(clip)).is_none());
        }).expect("a tail error is not a first-frame miss");
        let first = first.into_inner().unwrap();
        assert_eq!(clip.samples.len(), 1);
        assert!(!clip.can_play);
        assert!(Arc::ptr_eq(&first.samples[0].image, &clip.samples[0].image));
        assert_eq!(clip.at(100.0), 0);
    }

    #[test]
    fn w10_qp03_home_exit_releases_both_workers_at_a_frame_boundary() {
        use std::{sync::mpsc, thread};
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let ctx = Context::default();
        let key = |app| (std::path::PathBuf::from("fixture"), 7, app);
        let spawn = |job: Box<dyn FnOnce() + Send>| {
            thread::spawn(job);
        };
        let wait = Duration::from_secs(5);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (stopped_tx, stopped_rx) = mpsc::channel();
        let mut resume = Vec::new();
        for app in [41, 42] {
            let (tx, rx) = mpsc::channel();
            resume.push(tx);
            let entered = entered_tx.clone();
            let stopped = stopped_tx.clone();
            assert!(frame_with_decoder(&ctx, key(app), 0.0, true, &POOL, spawn, move |k, play, live| {
                let mut advanced = 0;
                let frames = std::iter::from_fn(|| {
                    advanced += 1;
                    if advanced == 1 {
                        entered.send(app).ok()?;
                        rx.recv_timeout(wait).ok()?;
                    }
                    Some(Ok(image::Frame::new(image::RgbaImage::new(4, 2))))
                });
                let clip = collect(frames, 4, 2, 2, play, live);
                stopped.send((app, advanced, clip.is_none())).ok()?;
                clip.map(|clip| Asset {
                    uri: format!("fixture:{}", k.2),
                    source_digest: [0; 32],
                    clip,
                    phase: Phase::default(),
                    gpu: None,
                })
            }).is_err());
        }
        let mut entered = [
            entered_rx.recv_timeout(wait).unwrap(),
            entered_rx.recv_timeout(wait).unwrap(),
        ];
        entered.sort();
        assert_eq!(entered, [41, 42]);
        assert_eq!(POOL.available_permits(), 0);

        // This is the production clear invoked when the Home pass is absent.
        super::super::clear(&ctx);
        let no_spawn = |_: Box<dyn FnOnce() + Send>| panic!("still throttled");
        assert!(
            frame_with_decoder(&ctx, key(43), 0.0, true, &POOL, no_spawn, |_, _, _| None).is_err()
        );
        for tx in resume {
            tx.send(()).unwrap();
        }
        let mut stopped = [
            stopped_rx.recv_timeout(wait).unwrap(),
            stopped_rx.recv_timeout(wait).unwrap(),
        ];
        stopped.sort();
        assert_eq!(stopped, [(41, 1, true), (42, 1, true)]);

        let poll_until = |f: &mut dyn FnMut() -> bool| {
            let start = Instant::now();
            while !f() {
                assert!(start.elapsed() < wait, "worker did not return its permit");
                thread::sleep(Duration::from_millis(1));
            }
        };
        poll_until(&mut || POOL.available_permits() == 2);

        // A fresh visit can load immediately, and does not see either retired job.
        let fresh = |k: &Key, play, live: &dyn Fn() -> bool| {
            Some(Asset {
                uri: format!("fixture:{}", k.2),
                source_digest: Sha256::digest(APNG).into(),
                clip: decode(APNG, play, live)?,
                phase: Phase::default(),
                gpu: None,
            })
        };
        let _ = frame_with_decoder(&ctx, key(43), 0.0, true, &POOL, spawn, fresh);
        poll_until(&mut || POOL.available_permits() == 2);
        let (uri, first) = frame_with_decoder(&ctx, key(43), 0.0, true, &POOL, no_spawn, fresh)
            .unwrap()
            .unwrap();
        let (_, switched) = frame_with_decoder(&ctx, key(43), 0.15, true, &POOL, no_spawn, fresh)
            .unwrap()
            .unwrap();
        assert_eq!(uri, "fixture:43");
        assert_eq!(first.id(), switched.id(), "switch frames on the resident texture");
        super::super::clear(&ctx);
    }

    #[test]
    fn m29yg_lost_or_vertical_source_retires_upgrade_poster_and_app_invalidation_is_local() {
        use std::cell::RefCell;
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        for vertical in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let grid = root.path().join("userdata/7/config/grid");
            std::fs::create_dir_all(&grid).unwrap();
            let path = grid.join("42_hero.png");
            std::fs::write(&path, APNG).unwrap();
            std::fs::write(grid.join("43_hero.png"), APNG).unwrap();
            let ctx = Context::default();
            let jobs = RefCell::new(Vec::<Box<dyn FnOnce() + Send>>::new());
            let render = |app, paint| frame_with_refresh(&ctx, (root.path().to_owned(),7,app), paint,
                [Some(42),Some(43)], &POOL, |job| jobs.borrow_mut().push(job),
                |k, play, live, post, prior| read_version(&k.0,k.1,k.2,play,live,post,prior));
            assert!(render(42,Paint::Still).is_err());
            jobs.borrow_mut().pop().unwrap()();
            let (uri, old) = render(42,Paint::Still).unwrap().unwrap();
            assert!(render(43,Paint::Still).is_err());
            jobs.borrow_mut().pop().unwrap()();
            let (other_uri, other) = render(43,Paint::Still).unwrap().unwrap();
            let follow = Paint::Follow { elapsed: 0.0, continuing: true, source: Some(old.id()) };
            let (_, pending) = render(42,follow).unwrap().unwrap();
            assert_eq!(pending.id(),old.id());
            if vertical { image::RgbImage::new(2,8).save(&path).unwrap(); }
            else { std::fs::remove_file(&path).unwrap(); }
            jobs.borrow_mut().pop().unwrap()();
            assert!(render(42,follow).unwrap().is_none());
            assert!(!is_current_frame(&ctx,42,&uri,old.id()));
            assert!(is_current_frame(&ctx,43,&other_uri,other.id()));
            invalidate_app(&ctx,42);
            assert!(render(42,Paint::Still).is_err());
            invalidate_app(&ctx,42); // retire queued generation before its worker can publish
            jobs.borrow_mut().pop().unwrap()();
            assert!(!is_current_frame(&ctx,42,&uri,old.id()));
            assert!(is_current_frame(&ctx,43,&other_uri,other.id()));
        }
    }

    #[test]
    fn w10_qp03_failed_animation_upgrade_keeps_the_resident_poster() {
        use std::cell::RefCell;
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let ctx = Context::default();
        let key = || (std::path::PathBuf::from("fixture"), 7, 41);
        let work = RefCell::new(None::<Box<dyn FnOnce() + Send>>);
        let spawn = |job| assert!(work.borrow_mut().replace(job).is_none());
        let decode_poster = |_: &Key, play, live: &dyn Fn() -> bool| {
            Some(Asset {
                uri: "fixture:poster".into(),
                source_digest: Sha256::digest(APNG).into(),
                clip: decode(APNG, play, live)?,
                phase: Phase::default(),
                gpu: None,
            })
        };
        assert!(
            frame_with_decoder(&ctx, key(), 0.0, false, &POOL, spawn, decode_poster).is_err()
        );
        work.borrow_mut().take().unwrap()();
        let (_, poster) = frame_with_decoder(&ctx, key(), 0.0, false, &POOL, spawn, decode_poster)
            .unwrap()
            .unwrap();

        // A busy worker pool is not a failed decode. Keep the actual poster
        // resident, and leave playback eligible for the next frame after release.
        let lock = POOL.try_acquire_many(POOL.available_permits() as u32).unwrap();
        let (shown, waiting) = frame_with_decoder(&ctx, key(), 0.15, true, &POOL, spawn, decode_poster)
            .unwrap().unwrap();
        assert_eq!(shown, "fixture:poster");
        assert_eq!(poster.id(), waiting.id());
        assert!(work.borrow().is_none());
        drop(lock);
        // A decoder failure may keep only the exact same-byte source
        // witnessed by the real read_version path. None means source lost.
        let fail = |_: &Key, play: bool, _: &dyn Fn() -> bool, _: &dyn Fn(Asset), prior: Option<&Version>| {
            assert!(play);
            let (uri,digest,upgrade) = prior.expect("exact upgrade source witness");
            assert_eq!(uri,"fixture:poster");
            assert_eq!(*digest,<[u8;32]>::from(Sha256::digest(APNG)));
            assert!(*upgrade);
            Some(Load::Unchanged)
        };
        let mode = Paint::Follow { elapsed: 0.15, continuing: true, source: Some(poster.id()) };
        let (_, upgrading) = frame_with_refresh(&ctx, key(), mode, [None;2], &POOL, spawn, fail)
            .unwrap().unwrap();
        assert_eq!(poster.id(), upgrading.id());
        work.borrow_mut().take().unwrap()();
        let (uri, after) = frame_with_refresh(&ctx, key(), mode, [None;2], &POOL, spawn, fail)
            .unwrap().unwrap();
        assert_eq!(uri, "fixture:poster");
        assert_eq!(poster.id(), after.id());
        assert!(work.borrow().is_none(), "failed upgrade must not retry each frame");
    }

    fn uploaded_frame(ctx: &Context, key: &Key) -> Option<usize> {
        let cache = ctx.data(|d| {
            d.get_temp::<Arc<Mutex<Cache>>>(Id::unique("steam-home-owner-hero-cache"))
        }).unwrap();
        let cache = cache.lock().unwrap();
        let entry = cache.entries.iter().find(|e| &e.key == key)?;
        let state = entry.state.lock().unwrap();
        match &*state {
            State::Ready(Some(asset)) => asset.gpu.as_ref().and_then(|(index, _)| *index),
            _ => None,
        }
    }

    #[test]
    fn w44_decoder_completion_is_owned_by_the_current_foreground_result_cell() {
        use std::cell::RefCell;
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        for bytes in [APNG, WEBP] {
            let ctx = Context::default();
            let key = |app| (std::path::PathBuf::from("fixture"), 7, app);
            let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());
            let run = |index| {
                let job = jobs.borrow_mut().remove(index).unwrap();
                job();
            };
            let paint = |app, mode| frame_with_decoder_mode(
                &ctx, key(app), mode, [None; 2], &POOL,
                |job| jobs.borrow_mut().push_back(job),
                move |k, play, live| {
                    if k.2 == 45 { return None; }
                    Some(Asset {
                        uri: format!("fixture:{}", k.2),
                        source_digest: Sha256::digest(bytes).into(),
                        clip: decode(bytes, play, live)?,
                        phase: Phase::default(),
                        gpu: None,
                    })
                },
            );
            let foreground = || {
                let cache = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
                let demand = cache.lock().unwrap().foreground.clone();
                demand.map(|(cell, view)| {
                    assert_eq!(view, egui::ViewportId::ROOT);
                    cell
                })
            };
            let follow = Paint::Follow { elapsed: 0.0, continuing: false, source: None };

            // A decode-only warm job creates no demand; it may be adopted in place.
            assert!(paint(41, Paint::Preload { animate: true }).is_err());
            assert!(foreground().is_none());
            assert!(paint(42, follow).is_err());
            let stale = foreground().unwrap();
            assert!(paint(41, follow).is_err());
            let current = foreground().unwrap();
            assert!(!stale.ptr_eq(&current));
            assert_eq!(jobs.borrow().len(), 2, "promotion reuses its pending job");
            run(1);
            assert!(foreground().unwrap().ptr_eq(&current), "old completion cannot claim wake");
            assert_eq!(uploaded_frame(&ctx, &key(42)), None);
            run(0);
            assert!(foreground().is_none(), "exact promoted completion consumes the demand");
            assert_eq!(uploaded_frame(&ctx, &key(41)), None, "no GPU upload on completion");
            assert_eq!(paint(41, follow).unwrap().unwrap().0, "fixture:41");

            // The real hide/freeze hook revokes wake authority, but keeps pixels reusable.
            assert!(paint(43, follow).is_err());
            retire_repaint(&ctx);
            run(0);
            assert!(foreground().is_none());
            assert_eq!(uploaded_frame(&ctx, &key(43)), None);
            assert!(paint(43, follow).unwrap().is_some());

            // A new visit may select the same AppID. Its job must own a distinct cell.
            assert!(paint(44, follow).is_err());
            let old_visit = foreground().unwrap();
            clear(&ctx);
            assert!(paint(44, follow).is_err());
            let new_visit = foreground().unwrap();
            assert!(!old_visit.ptr_eq(&new_visit));
            run(0);
            assert!(foreground().unwrap().ptr_eq(&new_visit));
            run(0);
            assert!(foreground().is_none());

            // A current miss also wakes: the next paint may pick a normal still.
            assert!(paint(45, follow).is_err());
            assert!(foreground().is_some());
            run(0);
            assert!(foreground().is_none());
            assert!(paint(45, follow).unwrap().is_none());
        }
    }

    #[test]
    fn w39_apng_webp_late_upgrade_reuses_poster_and_does_not_consume_decode_time() {
        use std::cell::RefCell;
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        for bytes in [APNG, WEBP] {
            let ctx = Context::default();
            let key = (std::path::PathBuf::from("fixture"), 7, 41);
            let next = RefCell::new(None::<Box<dyn FnOnce() + Send>>);
            let run = || next.borrow_mut().take().unwrap()();
            let paint = |mode| frame_with_decoder_mode(
                &ctx, key.clone(), mode, [None; 2], &POOL,
                |job| assert!(next.borrow_mut().replace(job).is_none()),
                move |_, play, live| Some(Asset {
                    uri: "fixture:poster".into(),
                    source_digest: Sha256::digest(bytes).into(),
                    clip: decode(bytes, play, live)?,
                    phase: Phase::default(),
                    gpu: None,
                }),
            );
            assert!(paint(Paint::Preload { animate: false }).is_err());
            run();
            let (_, poster) = paint(Paint::Still).unwrap().unwrap();
            let follow = |elapsed| Paint::Follow { elapsed, continuing: true, source: None };
            assert_eq!(paint(follow(8.0)).unwrap().unwrap().1.id(), poster.id());
            assert_eq!(uploaded_frame(&ctx, &key), Some(0));
            run();
            assert_eq!(uploaded_frame(&ctx, &key), None, "a worker may not upload a frame");
            assert_eq!(paint(follow(8.43)).unwrap().unwrap().1.id(), poster.id());
            assert_eq!(uploaded_frame(&ctx, &key), Some(0), "start when actually painted");
            paint(follow(8.58)).unwrap().unwrap();
            assert_eq!(uploaded_frame(&ctx, &key), Some(1));
        }
    }

    #[test]
    fn w39_custom_rapid_abc_reverse_keeps_painted_frame_through_resize_and_preload() {
        use std::cell::RefCell;
        use super::super::{Art, Scene};
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let ctx = Context::default();
        let key = |app| (std::path::PathBuf::from("fixture"), 7, app);
        let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());
        let run = || jobs.borrow_mut().pop_front().unwrap()();
        let sample = |app, mode, keep| frame_with_decoder_mode(
            &ctx, key(app), mode, keep, &POOL,
            |job| jobs.borrow_mut().push_back(job),
            move |k, play, live| Some(Asset {
                uri: format!("fixture:{}", k.2),
                source_digest: Sha256::digest(if app == 41 { APNG } else { WEBP }).into(),
                clip: decode(if app == 41 { APNG } else { WEBP }, play, live)?,
                phase: Phase::default(),
                gpu: None,
            }),
        ).map(|ready| ready.map(|(uri, handle)| Art {
            app, uri,
            texture: egui::load::SizedTexture::from_handle(&handle),
            _owner: Some(handle),
        }));
        let mut scene = Scene::default();
        let sample_live = |scene: &Scene, app, now| {
            sample(app, scene.custom_paint(app, now, true), scene.custom_keep())
        };
        scene.select(41, 0, 0.0);
        assert!(sample_live(&scene, 41, 0.0).is_err());
        run();
        scene.present(sample_live(&scene, 41, 0.0).unwrap(), false, 0.0, true);
        let a = scene.active.as_ref().unwrap().texture.id;
        sample_live(&scene, 41, 0.15).unwrap().unwrap();
        assert_eq!(uploaded_frame(&ctx, &key(41)), Some(1));

        scene.select(42, 1, 0.175);
        assert!(sample_live(&scene, 42, 0.175).is_err());
        scene.present(None, true, 0.175, true);
        assert_eq!(scene.active.as_ref().unwrap().texture.id, a, "pending B is not drawable");
        run();
        scene.present(sample_live(&scene, 42, 0.19).unwrap(), false, 0.19, true);
        let b = scene.active.as_ref().unwrap().texture.id;
        assert_ne!(a, b);
        scene.select(43, 2, 0.32);
        assert!(scene.defers_retarget(0.32));
        let probe = Paint::Preload { animate: true };
        assert!(sample(43, probe, scene.custom_keep()).is_err());
        // An additional speculative candidate may evict the pending C, never A/B.
        assert!(sample(44, probe, scene.custom_keep()).is_err());
        assert_eq!(jobs.borrow().len(), 2);
        assert_eq!(uploaded_frame(&ctx, &key(41)), Some(1));
        assert_eq!(uploaded_frame(&ctx, &key(42)), Some(0));

        ctx.set_pixels_per_point(1.5);
        scene.select(41, 0, 0.4);
        assert!(scene.defers_retarget(0.4), "reverse may not rewrite an outgoing handle");
        assert_eq!(scene.inactive.as_ref().unwrap().texture.id, a);
        assert!(!scene.defers_retarget(0.51));
        let ready = sample_live(&scene, 41, 0.51).unwrap().unwrap();
        assert_eq!(ready.texture.id, a, "return uses its resident image, not a new upload ID");
        assert_eq!(uploaded_frame(&ctx, &key(41)), Some(1), "reverse must not rewind A");
        scene.present(Some(ready), false, 0.51, true);
        assert_eq!(scene.inactive.as_ref().unwrap().texture.id, b);
        assert_eq!(uploaded_frame(&ctx, &key(42)), Some(0));
        assert_eq!(jobs.borrow().len(), 2, "no extra decode for a resize/resume");
        sample_live(&scene, 41, 0.58).unwrap().unwrap();
        assert_eq!(uploaded_frame(&ctx, &key(41)), Some(1), "first visible return shows the held frame");
        sample_live(&scene, 41, 0.65).unwrap().unwrap();
        assert_eq!(uploaded_frame(&ctx, &key(41)), Some(0), "clip progresses from prior phase");
        run(); // C was evicted, so its late job must not publish.
        run(); // The newest probe can complete without allocating a texture.
        assert_eq!(uploaded_frame(&ctx, &key(43)), None);
        assert_eq!(uploaded_frame(&ctx, &key(44)), None);
    }

    #[test]
    fn w52_hero_first_visible_frame_and_warm_no_image_return_do_not_skip_pts() {
        use super::super::{Art, Scene};

        let ctx = Context::default();
        let make = |bytes: &[u8], app| {
            let uri = format!("fixture:{app}");
            Arc::new(Mutex::new(State::Ready(Some(Asset {
                uri, source_digest: Sha256::digest(bytes).into(),
                clip: decode(bytes, true, &|| true).unwrap(), phase: Phase::default(), gpu: None,
            }))))
        };
        let a = make(APNG, 41);
        let b = make(WEBP, 42);
        let frame = |state: &Arc<Mutex<State>>, scene: &Scene, app, time| {
            let (uri, handle) = render_state(&ctx, state, scene.custom_paint(app, time, true))
                .unwrap().unwrap();
            let slot = state.lock().unwrap();
            let State::Ready(Some(asset)) = &*slot else { panic!("missing art") };
            (Art { app, uri, texture: egui::load::SizedTexture::from_handle(&handle), _owner: Some(handle) },
                asset.gpu.as_ref().unwrap().0.unwrap())
        };
        let mut scene = Scene::default();
        scene.select(41, 0, 0.0);
        let (first_a, i) = frame(&a, &scene, 41, 0.0);
        let a_id = first_a.texture.id;
        assert_eq!(i, 0);
        scene.present(Some(first_a), false, 0.0, true);
        assert_eq!(frame(&a, &scene, 41, 0.15).1, 1);

        // An unresolved selection changes focus; it does not change what's on
        // screen. Instant reversal can't add the clock gap to the retained clip.
        scene.select(43, 2, 3.0);
        scene.present(None, true, 3.0, true);
        scene.select(41, 0, 7.0);
        // The first paint can come on a later pass if the pane was hidden.
        scene.select(41, 0, 7.01);
        let (resumed, i) = frame(&a, &scene, 41, 7.02);
        assert_eq!(i, 1);
        scene.present(Some(resumed), false, 7.02, true);
        assert!(!scene.clip_reanchor);

        scene.select(42, 1, 8.0);
        let (first_b, i) = frame(&b, &scene, 42, 8.0);
        assert_eq!(i, 0);
        scene.present(Some(first_b), false, 8.0, true);
        assert_eq!(frame(&b, &scene, 42, 8.0).1, 0, "same-time pass stays invisible");
        // Deliberately skip the early blend samples. The first visible B
        // frame is the decoded first frame even though 150ms would be frame 1.
        assert_eq!(frame(&b, &scene, 42, 8.15).1, 0);
        assert_eq!(frame(&b, &scene, 42, 8.30).1, 1);

        scene.select(43, 2, 8.40);
        scene.present(None, false, 8.40, true);
        assert!(scene.active.is_none(), "a terminal miss must not paint a different app");
        scene.select(41, 0, 9.0);
        let (warm, i) = frame(&a, &scene, 41, 9.0);
        assert_eq!((warm.texture.id, i), (a_id, 1), "warm return after a blank reuses A");
        let (cold, i) = frame(&make(APNG, 41), &scene, 41, 9.0);
        assert_ne!(cold.texture.id, a_id);
        assert_eq!(i, 0, "a cold visit starts at the real first frame");
    }

    #[test]
    fn w52_hero_terminal_miss_reverse_anchors_persistent_apng_and_webp_pts() {
        use super::super::{Art, Scene};
        use crate::test_textures::FrameTextures;

        for bytes in [APNG, WEBP] {
            let ctx = Context::default();
            let mut textures = FrameTextures::default();
            let state = Arc::new(Mutex::new(State::Ready(Some(Asset {
                uri: "fixture:failed-retarget-a".into(),
                source_digest: Sha256::digest(bytes).into(),
                clip: decode(bytes, true, &|| true).unwrap(),
                phase: Phase::default(),
                gpu: None,
            }))));
            let sample = |textures: &mut FrameTextures, scene: &Scene, at: f64| {
                let mut rendered = None;
                let mut output = ctx.run_ui(
                    egui::RawInput { time: Some(at), ..Default::default() },
                    |_| rendered = Some(render_state(&ctx, &state, scene.custom_paint(41, at, true))),
                );
                textures.with_frame(&mut output, |frame, output| {
                    let (uri, handle) = rendered
                        .expect("hero paint pass ran")
                        .expect("decoded hero paint succeeded")
                        .expect("decoded A must be visible");
                    let slot = state.lock().unwrap();
                    let State::Ready(Some(asset)) = &*slot else { panic!("expected decoded A") };
                    let (index, owner) = asset.gpu.as_ref().expect("A owns its texture");
                    let index = index.expect("A has an uploaded sample");
                    let id = handle.id();
                    assert_eq!(id, owner.id());
                    assert_eq!(uri, asset.uri);
                    let uploaded = output.textures_delta.set.get(&id).is_some_and(|deltas| {
                        for delta in deltas {
                            assert!(delta.is_whole(), "hero uploads must replace the full image");
                        }
                        !deltas.is_empty()
                    });
                    assert!(!output.textures_delta.free.contains(&id), "A must stay owned");

                    // Check the rendered pixels, including when warm return emits no upload.
                    let expected = &asset.clip.samples[index].image;
                    let image = frame.image(id).expect("A must be resident after uploads");
                    assert_eq!(image.size, expected.size);
                    assert_eq!(image.pixels, expected.pixels, "A must show its exact decoded frame");

                    let art = Art {
                        app: 41,
                        uri,
                        texture: egui::load::SizedTexture::from_handle(&handle),
                        _owner: Some(handle),
                    };
                    (art, index, asset.phase.played, uploaded)
                })
            };

            let mut scene = Scene::default();
            scene.select(41, 0, 1.0);
            let (first, i, _, uploaded) = sample(&mut textures, &scene, 1.0);
            let a_id = first.texture.id;
            assert_eq!((i, uploaded), (0, true));
            scene.present(Some(first), false, 1.0, true);
            scene.sampled_motion = true;
            let (blue, i, _, uploaded) = sample(&mut textures, &scene, 1.15);
            assert_eq!((i, uploaded), (1, true));
            scene.present(Some(blue), false, 1.15, true);

            scene.select(42, 1, 25.0);
            scene.present(None, true, 25.0, true);
            scene.present(None, false, 25.04, true);
            assert!(scene.active.is_none() && scene.inactive.is_none(), "never show A for failed B");
            assert_eq!(scene.custom_keep(), [Some(41), None]);

            scene.select(41, 0, 100.0);
            let (a, i, pts, uploaded) = sample(&mut textures, &scene, 100.0);
            assert_eq!((a.texture.id, i, uploaded), (a_id, 1, false));
            assert!((pts - 0.15).abs() < 0.00001);
            scene.present(Some(a), false, 100.0, true);
            assert!((scene.active_elapsed(100.0) - 24.0).abs() < 0.00001);
            let (_, i, pts, uploaded) = sample(&mut textures, &scene, 100.08);
            assert_eq!((i, uploaded), (0, true));
            assert!((pts - 0.23).abs() < 0.00001, "no elapsed catch-up after the held clip");

            drop(scene);
            drop(state);
            let mut output = ctx.run_ui(
                egui::RawInput { time: Some(100.09), ..Default::default() },
                |_| {},
            );
            textures.with_frame(&mut output, |frame, output| {
                assert!(output.textures_delta.free.contains(&a_id), "dropping A must free its ID");
                assert!(frame.image(a_id).is_some(), "the renderer frees A only after this frame");
            });
            assert!(textures.image(a_id).is_none(), "released A must no longer be resident");
        }
    }

    #[test]
    fn w52_hero_return_promoted_outgoing_clip_keeps_real_last_gpu_sample_after_lease_loss() {
        use super::super::{Art, Scene, zoom};
        use egui::load::{ImageLoader, ImageLoadResult, ImagePoll, LoadError, SizeHint, SizedTexture, TexturePoll};
        // A genuine bounded texture-cache lease for B, independent of A's
        // animated clip. All pixels and URI are synthetic.
        const B_URI: &str = "fixture:hero-return-b";
        struct Still;
        impl ImageLoader for Still {
            fn id(&self) -> &str { "w52-hero-return-still" }
            fn load(&self, _: &Context, uri: &str, _: SizeHint) -> ImageLoadResult {
                if uri != B_URI { return Err(LoadError::NotSupported); }
                Ok(ImagePoll::Ready { image: Arc::new(egui::ColorImage::filled([64, 32], egui::Color32::WHITE)) })
            }
            fn forget(&self, _: &str) {}
            fn forget_all(&self) {}
            fn byte_size(&self) -> usize { 0 }
        }

        for bytes in [APNG, WEBP] {
            let ctx = Context::default();
            ctx.add_image_loader(Arc::new(Still));
            crate::image_cache::install_bounded_texture_loader(&ctx);
            let state = Arc::new(Mutex::new(State::Ready(Some(Asset {
                uri: "fixture:hero-return-a".into(), source_digest: Sha256::digest(bytes).into(),
                clip: decode(bytes, true, &|| true).unwrap(), phase: Phase::default(), gpu: None,
            }))));
            let sample = |scene: &Scene, time: f64| {
                let (uri, handle) = render_state(&ctx, &state, scene.custom_paint(41, time, true))
                    .unwrap().unwrap();
                let slot = state.lock().unwrap();
                let State::Ready(Some(asset)) = &*slot else { panic!("missing real decoded clip") };
                (Art { app: 41, uri, texture: SizedTexture::from_handle(&handle), _owner: Some(handle) },
                    asset.gpu.as_ref().unwrap().0.unwrap(), asset.phase.played)
            };
            let mut scene = Scene::default();
            scene.select(41, 0, 0.0);
            let (a, index, pts) = sample(&scene, 0.0);
            let a_id = a.texture.id;
            assert_eq!((index, pts), (0, 0.0));
            scene.present(Some(a), false, 0.0, true);
            scene.sampled_motion = true;

            let TexturePoll::Ready { texture } = ctx.try_load_texture(B_URI,
                egui::TextureOptions::LINEAR, Default::default()).unwrap()
            else { panic!("expected synthetic still") };
            let b_id = texture.id;
            let b = Art { app: 42, uri: B_URI.into(), texture, _owner: None };
            assert_ne!(a_id, b_id);
            assert!(b.retain_for_pass(&ctx), "exact B cache owns a real lease before the switch");
            scene.select(42, 1, 0.15);
            // No new A sample is painted after t=0, but its outgoing
            // geometric pose is frozen at 0.15s when B becomes ready.
            scene.present(Some(b), false, 0.15, true);
            assert_eq!(scene.transition_direction, 1);
            assert_eq!(scene.inactive.as_ref().unwrap().texture.id, a_id);
            assert_eq!(scene.outgoing_elapsed, 0.15);
            let frozen_zoom = scene.outgoing_zoom();

            // Reverse while the blend is active and the real incoming B
            // lease is retired by the bounded cache, including a resize.
            ctx.set_pixels_per_point(1.5);
            scene.select(41, 0, 0.21);
            assert!(scene.defers_retarget(0.21));
            ctx.forget_image(B_URI);
            assert!(ctx.tex_manager().read().meta(b_id).is_none());
            scene.retain_visible_layers(&ctx, 41, true, 0.21);
            assert!(scene.inactive.is_none());
            assert_eq!(scene.active.as_ref().unwrap().texture.id, a_id);
            assert_eq!(scene.direction, -1);
            assert!((scene.active_zoom(0.21) - frozen_zoom).abs() < 0.00001);
            assert!((scene.active_zoom(0.21) - zoom(0.15)).abs() < 0.00001);

            let (restored, index, pts) = sample(&scene, 0.21);
            assert_eq!(restored.texture.id, a_id);
            assert_eq!((index, pts), (0, 0.0), "restored surface must be the last actually uploaded frame");
            scene.present(Some(restored), false, 0.21, true);
            assert!(!scene.clip_reanchor);
            let (fresh, index, pts) = sample(&scene, 0.36);
            assert_eq!((fresh.texture.id, index), (a_id, 1));
            assert!((pts - 0.15).abs() < 0.00001, "the new visible interval alone advances the clip");
            assert!(scene.active_zoom(0.36) > frozen_zoom);
        }
    }

    #[test]
    fn w10_qp03_cancelled_read_drops_partial_bytes() {
        use std::cell::Cell;
        struct StopAfterChunk<'a>(&'a Cell<u32>);
        impl Read for StopAfterChunk<'_> {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.0.set(self.0.get() + 1);
                buf[0] = 1;
                Ok(1)
            }
        }
        let calls = Cell::new(0);
        assert!(read_source(StopAfterChunk(&calls), &|| calls.get() == 0).unwrap().is_none());
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn w47_same_path_new_bytes_retire_old_clip_without_touching_outgoing_gpu() {
        let ctx = Context::default();
        let make = |bytes: &[u8]| Asset {
            uri: "fixture:same-path".into(), source_digest: Sha256::digest(bytes).into(),
            clip: decode(bytes, true, &|| true).unwrap(), phase: Phase::default(), gpu: None,
        };
        let state = Arc::new(Mutex::new(State::Ready(Some(make(APNG)))));
        render_state(&ctx, &state, Paint::Follow { elapsed: 0.0, continuing: false, source: None }).unwrap().unwrap();
        let (_, old) = render_state(&ctx, &state, Paint::Follow { elapsed: 0.15, continuing: true, source: None }).unwrap().unwrap();
        // Same source re-decoded may preserve the old texture and phase.
        {
            let mut slot = state.lock().unwrap();
            let _ = replace_ready(&mut slot, Some(make(APNG)));
        }
        let (_, same) = render_state(&ctx, &state, Paint::Follow { elapsed: 20.0, continuing: true, source: None }).unwrap().unwrap();
        assert_eq!(same.id(), old.id());
        // Same path and app, but new encoded bytes are a new clip. Its
        // first ready frame gets a fresh handle; the old drawn Art is intact.
        {
            let mut slot = state.lock().unwrap();
            let _ = replace_ready(&mut slot, Some(make(WEBP)));
        }
        let (_, next) = render_state(&ctx, &state, Paint::Follow { elapsed: 40.0, continuing: true, source: None }).unwrap().unwrap();
        assert_ne!(next.id(), old.id());
        let slot = state.lock().unwrap();
        let State::Ready(Some(asset)) = &*slot else { panic!("missing replacement") };
        assert_eq!(asset.phase.played, 0.0);
        assert_eq!(asset.gpu.as_ref().unwrap().0, Some(0));
    }

    #[test]
    fn w52_hero_same_app_replacement_after_settlement_starts_new_pts_at_first_frame() {
        use super::super::{Art, Scene};
        let ctx = Context::default();
        let make = |bytes: &[u8]| Asset {
            uri: "fixture:same-path".into(), source_digest: Sha256::digest(bytes).into(),
            clip: decode(bytes, true, &|| true).unwrap(), phase: Phase::default(), gpu: None,
        };
        let state = Arc::new(Mutex::new(State::Ready(Some(make(APNG)))));
        let sample = |scene: &Scene, time: f64| {
            let (uri, handle) = render_state(&ctx, &state, scene.custom_paint(41, time, true))
                .unwrap().unwrap();
            let slot = state.lock().unwrap();
            let State::Ready(Some(asset)) = &*slot else { panic!("missing art"); };
            (Art { app: 41, uri, texture: egui::load::SizedTexture::from_handle(&handle), _owner: Some(handle) },
                asset.gpu.as_ref().unwrap().0.unwrap(), asset.phase.played, asset.phase.last_scene_elapsed)
        };
        let mut scene = Scene::default();
        scene.select(41, 0, 0.0);
        let (first, index, pts, anchor) = sample(&scene, 0.0);
        assert_eq!((index, pts, anchor), (0, 0.0, Some(0.0)));
        scene.present(Some(first), false, 0.0, true);
        scene.sampled_motion = true;
        let (old, _, _, _) = sample(&scene, 60.0);
        let old_id = old.texture.id;
        scene.present(Some(old.clone()), false, 60.0, true);

        // Re-decode the identical source, e.g. refreshing a poster into an
        // animated clip: it keeps exactly the same handle and geometry clock.
        {
            let _ = replace_ready(&mut state.lock().unwrap(), Some(make(APNG)));
        }
        let (same, _, _, _) = sample(&scene, 60.05);
        assert_eq!(same.texture.id, old_id);
        scene.present(Some(same), false, 60.05, true);
        assert!(scene.active_elapsed(60.05) > 60.0);

        // Changed encoded bytes at the same path/app own a new surface.
        {
            let _ = replace_ready(&mut state.lock().unwrap(), Some(make(WEBP)));
        }
        let (replacement, index, pts, anchor) = sample(&scene, 60.10);
        let new_id = replacement.texture.id;
        assert_ne!(new_id, old_id);
        assert_eq!((index, pts, anchor), (0, 0.0, Some(0.0)));
        scene.present(Some(replacement), false, 60.10, true);
        assert_eq!(scene.active_elapsed(60.10), 0.0);
        assert_eq!(scene.active_zoom(60.10), 1.0);
        assert!(scene.inactive.is_none(), "same app artwork refresh is not a carousel switch");

        // The old 50s clamp no longer stalls the new clip or repaint period.
        let (next, index, pts, _) = sample(&scene, 60.25);
        assert_eq!((next.texture.id, index), (new_id, 1));
        assert!((pts - 0.15).abs() < 0.00001);
        assert!(ctx.tex_manager().read().meta(old.texture.id).is_some(),
            "old handle remains intact while the prior Art is retained");
    }

    #[test]
    fn w47_worker_completion_wake_follows_current_cache_owner_and_visibility() {
        let ctx = Context::default();
        let id = Id::unique("steam-home-owner-hero-cache");
        set_wake_allowed(&ctx, true);
        let original = ctx.data(|d| d.get_temp::<Arc<Mutex<Cache>>>(id)).unwrap();
        let weak = Arc::downgrade(&original);
        assert!(completion_wake_allowed(&weak));
        set_wake_allowed(&ctx, false);
        assert!(!completion_wake_allowed(&weak));
        set_wake_allowed(&ctx, true);
        assert!(completion_wake_allowed(&weak));
        clear(&ctx);
        set_wake_allowed(&ctx, true);
        assert!(!completion_wake_allowed(&weak), "retired worker cannot wake new owner");
        let new = ctx.data(|d| d.get_temp::<Arc<Mutex<Cache>>>(id)).unwrap();
        assert!(completion_wake_allowed(&Arc::downgrade(&new)));
    }

    #[test]
    fn w112_hero_custom_resolves_the_exact_owner_and_app_only() {
        let tmp = tempfile::tempdir().unwrap();
        let grid = tmp.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        std::fs::write(grid.join("42_hero.png"), APNG).unwrap();
        let asset = read(tmp.path(), 7, 42, true, &|| true, &|_| {}).unwrap();
        assert!(asset.uri.ends_with("/7/config/grid/42_hero.png"));
        assert_eq!(asset.clip.samples.len(), 2);
        assert!(read(tmp.path(), 8, 42, true, &|| true, &|_| {}).is_none());
        assert!(read(tmp.path(), 7, 43, true, &|| true, &|_| {}).is_none());
        assert!(read(tmp.path(), 0, 42, true, &|| true, &|_| {}).is_none());
    }

    #[test]
    fn m34y_static_hero_keeps_native_texels_and_caps_oversized_sources() {
        for (w, h, size) in [(3, 2, [3, 2]), (2048, 64, [1920, 60])] {
            let pixels = image::RgbaImage::from_fn(w, h, |x, y| {
                image::Rgba([(x % 251) as u8, (y % 251) as u8, 73, 255])
            });
            let mut bytes = std::io::Cursor::new(Vec::new());
            pixels.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            let clip = decode(bytes.get_ref(), true, &|| true).unwrap();
            assert!(!clip.can_play);
            assert_eq!(clip.samples.len(), 1);
            let frame = &clip.samples[0].image;
            assert_eq!(frame.size, size);
            if size == [3, 2] {
                for (actual, native) in frame.pixels.iter().zip(pixels.pixels()) {
                    assert_eq!(actual.to_array(), native.0, "small static source is never resampled");
                }
            }
        }
    }

    #[test]
    fn w53_home_custom_hero_same_poster_retains_density_until_clip_advances() {
        use super::super::{Art, Scene, SwitchLayer, art_mesh, home_scene_paint};
        use std::cell::RefCell;

        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);

        let crc32 = |tag: &[u8; 4], data: &[u8]| -> u32 {
            let mut crc = u32::MAX;
            for &b in tag.iter().chain(data.iter()) {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ ((0u32.wrapping_sub(crc & 1)) & 0xedb8_8320);
                }
            }
            !crc
        };
        let push_chunk = |out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]| {
            out.extend_from_slice(&(data.len() as u32).to_be_bytes());
            out.extend_from_slice(tag);
            out.extend_from_slice(data);
            out.extend_from_slice(&crc32(tag, data).to_be_bytes());
        };
        let encode_png = |img: &image::RgbaImage| -> Vec<u8> {
            let mut cursor = std::io::Cursor::new(Vec::new());
            img.write_to(&mut cursor, image::ImageFormat::Png).unwrap();
            cursor.into_inner()
        };
        let extract_ihdr_idat = |png: &[u8]| -> (Vec<u8>, Vec<u8>) {
            let (mut ihdr, mut idat, mut p) = (Vec::new(), Vec::new(), 8usize);
            while p + 12 <= png.len() {
                let n = u32::from_be_bytes(png[p..p + 4].try_into().unwrap()) as usize;
                let tag = &png[p + 4..p + 8];
                let data = &png[p + 8..p + 8 + n];
                if tag == b"IHDR" {
                    ihdr.extend_from_slice(data);
                } else if tag == b"IDAT" {
                    idat.extend_from_slice(data);
                }
                p += 12 + n;
            }
            (ihdr, idat)
        };
        let build_fctl = |seq: u32, w: u32, h: u32, delay_ms: u16| -> [u8; 26] {
            let mut buf = [0u8; 26];
            buf[0..4].copy_from_slice(&seq.to_be_bytes());
            buf[4..8].copy_from_slice(&w.to_be_bytes());
            buf[8..12].copy_from_slice(&h.to_be_bytes());
            buf[20..22].copy_from_slice(&delay_ms.to_be_bytes());
            buf[22..24].copy_from_slice(&1000u16.to_be_bytes());
            buf
        };

        // Synthetic 1024x576, 60-frame APNG: frame 0 has 1000ms dwell and crisp
        // 1px vertical / 8px horizontal grid lines; frames 1..59 are solid blue.
        let (w, h, num_frames) = (1024u32, 576u32, 60u32);
        let frame0 = image::RgbaImage::from_fn(w, h, |x, y| {
            if x % 2 == 0 || y % 8 == 0 {
                image::Rgba([244, 248, 255, 255])
            } else {
                image::Rgba([16, 24, 32, 255])
            }
        });
        let frame1 = image::RgbaImage::from_pixel(w, h, image::Rgba([24, 96, 224, 255]));
        let (ihdr, idat0) = extract_ihdr_idat(&encode_png(&frame0));
        let (_, idat1) = extract_ihdr_idat(&encode_png(&frame1));

        let mut apng = Vec::with_capacity(idat0.len() + idat1.len() * (num_frames as usize));
        apng.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        push_chunk(&mut apng, b"IHDR", &ihdr);
        let mut actl = [0u8; 8];
        actl[0..4].copy_from_slice(&num_frames.to_be_bytes());
        push_chunk(&mut apng, b"acTL", &actl);
        push_chunk(&mut apng, b"fcTL", &build_fctl(0, w, h, 1000));
        push_chunk(&mut apng, b"IDAT", &idat0);
        let mut seq = 1u32;
        for _ in 1..num_frames {
            push_chunk(&mut apng, b"fcTL", &build_fctl(seq, w, h, 100));
            seq += 1;
            let mut fdat = Vec::with_capacity(4 + idat1.len());
            fdat.extend_from_slice(&seq.to_be_bytes());
            fdat.extend_from_slice(&idat1);
            push_chunk(&mut apng, b"fdAT", &fdat);
            seq += 1;
        }
        push_chunk(&mut apng, b"IEND", &[]);

        let root = tempfile::tempdir().unwrap();
        let grid = root.path().join("userdata/7/config/grid");
        std::fs::create_dir_all(&grid).unwrap();
        let path = grid.join("42_hero.png");
        std::fs::write(&path, &apng).unwrap();

        let ctx = Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        let key = (root.path().to_owned(), 7, 42);
        let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let mut scene = Scene::default();

        fn has_hero_mesh(shapes: &[egui::epaint::ClippedShape], id: egui::TextureId) -> bool {
            fn visit(shape: &egui::Shape, id: egui::TextureId) -> bool {
                match shape {
                    egui::Shape::Mesh(mesh) => {
                        mesh.texture_id == id
                            && !mesh.vertices.is_empty()
                            && !mesh.indices.is_empty()
                            && mesh.vertices.iter().any(|v| v.color.a() > 0)
                    }
                    egui::Shape::Vec(children) => children.iter().any(|s| visit(s, id)),
                    _ => false,
                }
            }
            shapes.iter().any(|cs| visit(&cs.shape, id))
        }

        let assert_crisp_grid = |img: &egui::ColorImage| {
            assert_eq!(img.size, [1024, 576], "poster must keep full 1024x576 density");
            for y in [101usize, 289, 453] {
                for x in [100usize, 512, 820] {
                    let bright = img.pixels[y * 1024 + x];
                    let dark = img.pixels[y * 1024 + (x + 1)];
                    assert!(bright.r() > 220 && dark.r() < 40,
                        "fine grid contrast lost at ({x}, {y}): bright={bright:?} dark={dark:?}");
                }
            }
        };

        let run_pass = |textures: &mut crate::test_textures::FrameTextures,
            at: f64, paint: Option<Paint>, scene: &Scene,
            inspect: &mut dyn FnMut(&crate::test_textures::FrameTextures, &egui::FullOutput, Option<(Art, Option<Duration>)>)| {
            let mut drawn: Option<(Art, Option<Duration>)> = None;
            let mut out = ctx.run_ui(
                egui::RawInput {
                    time: Some(at),
                    screen_rect: Some(screen),
                    ..Default::default()
                },
                |ui| {
                    let Some(paint) = paint else { return; };
                    let stage = home_scene_paint::big_art_stage(screen, screen.top(), screen.height(), 1.0);
                    let res = frame_with_refresh_sample(
                        ui.ctx(),
                        key.clone(),
                        paint,
                        scene.custom_keep(),
                        &POOL,
                        |job| jobs.borrow_mut().push_back(job),
                        |k, play, live, post, prior| read_version(&k.0, k.1, k.2, play, live, post, prior),
                    );
                    if let Ok(Some(Frame { uri, handle, next_frame })) = res {
                        let art = Art {
                            app: 42,
                            uri,
                            texture: egui::load::SizedTexture::from_handle(&handle),
                            _owner: Some(handle),
                        };
                        if let Some(mesh) = art_mesh(
                            &art,
                            stage,
                            stage,
                            scene.active_zoom(at),
                            1.0,
                            SwitchLayer::SETTLED,
                        ) {
                            ui.painter().add(egui::Shape::mesh(mesh));
                        }
                        drawn = Some((art, next_frame));
                    }
                },
            );
            textures.with_frame(&mut out, |frame, output| inspect(frame, output, drawn));
        };

        // 1. Reduced Motion: cold static decode produces crisp 1024x576 poster.
        scene.select(42, 0, 0.0);
        run_pass(&mut textures, 0.0, Some(Paint::Still), &scene, &mut |_, _, drawn| {
            assert!(drawn.is_none());
        });
        jobs.borrow_mut().pop_front().expect("static decode job")();

        let mut poster_art = None;
        run_pass(&mut textures, 0.0, Some(Paint::Still), &scene, &mut |frame, output, drawn| {
            let (art, due) = drawn.expect("static poster ready");
            assert!(due.is_none());
            assert!(has_hero_mesh(&output.shapes, art.texture.id));
            assert_crisp_grid(frame.image(art.texture.id).expect("poster uploaded"));
            poster_art = Some(art);
        });
        let poster_art = poster_art.unwrap();
        let poster_id = poster_art.texture.id;
        scene.present(Some(poster_art), false, 0.0, false);

        // 2. Disable Reduced Motion: triggers 60-frame tail decode while keeping
        // the exact crisp poster resident.
        scene.sampled_motion = true;
        let follow_1 = scene.custom_paint(42, 1.0, true);
        run_pass(&mut textures, 1.0, Some(follow_1), &scene, &mut |frame, output, drawn| {
            let (art, due) = drawn.expect("resident poster during upgrade");
            assert_eq!(art.texture.id, poster_id);
            assert!(due.is_none());
            assert!(!output.textures_delta.set.contains_key(&poster_id));
            assert!(has_hero_mesh(&output.shapes, poster_id));
            assert_crisp_grid(frame.image(poster_id).unwrap());
        });
        jobs.borrow_mut().pop_front().expect("animation upgrade job")();
        assert_eq!(uploaded_frame(&ctx, &key), Some(0));

        // 3. Tail decode finished, but PTS has not crossed 1000ms (100% & 150% UI):
        // same GPU texture ID, no re-upload, full 1024x576 fine grid retained.
        let follow_15 = scene.custom_paint(42, 1.5, true);
        run_pass(&mut textures, 1.5, Some(follow_15), &scene, &mut |frame, output, drawn| {
            let (art, due) = drawn.expect("frame 0 after tail completion");
            assert_eq!(art.texture.id, poster_id);
            assert_eq!(due, Some(Duration::from_millis(1000)));
            assert!(!output.textures_delta.set.contains_key(&poster_id));
            assert!(has_hero_mesh(&output.shapes, poster_id));
            assert_crisp_grid(frame.image(poster_id).unwrap());
        });
        ctx.set_pixels_per_point(1.5);
        let follow_22 = scene.custom_paint(42, 2.2, true);
        run_pass(&mut textures, 2.2, Some(follow_22), &scene, &mut |frame, output, drawn| {
            let (art, due) = drawn.expect("still frame 0 at 700ms elapsed");
            assert_eq!(art.texture.id, poster_id);
            assert!(due.is_some_and(|d| d > Duration::ZERO && d <= Duration::from_millis(301)));
            assert!(!output.textures_delta.set.contains_key(&poster_id));
            assert!(has_hero_mesh(&output.shapes, poster_id));
            assert_crisp_grid(frame.image(poster_id).unwrap());
        });

        // 4. Immediately re-enable Reduced Motion before PTS advances: still crisp.
        run_pass(&mut textures, 2.3, Some(Paint::Still), &scene, &mut |frame, output, drawn| {
            let (art, due) = drawn.expect("reduced motion returns crisp poster");
            assert_eq!(art.texture.id, poster_id);
            assert!(due.is_none());
            assert!(!output.textures_delta.set.contains_key(&poster_id));
            assert!(has_hero_mesh(&output.shapes, poster_id));
            assert_crisp_grid(frame.image(poster_id).unwrap());
        });

        // 5. Resume motion and cross frame 0's 1000ms boundary -> switches to
        // budgeted low-density (352x198) frame 1 on the same texture ID.
        let follow_30 = scene.custom_paint(42, 3.0, true);
        run_pass(&mut textures, 3.0, Some(follow_30), &scene, &mut |frame, output, drawn| {
            let (art, _) = drawn.expect("resume anchor stays on frame 0");
            assert_eq!(art.texture.id, poster_id);
            assert!(!output.textures_delta.set.contains_key(&poster_id));
            assert_crisp_grid(frame.image(poster_id).unwrap());
        });
        let follow_335 = scene.custom_paint(42, 3.35, true);
        run_pass(&mut textures, 3.35, Some(follow_335), &scene, &mut |frame, output, drawn| {
            let (art, due) = drawn.expect("advanced to frame 1");
            assert_eq!(art.texture.id, poster_id);
            assert!(due.is_some());
            assert!(output.textures_delta.set.contains_key(&poster_id));
            assert!(has_hero_mesh(&output.shapes, poster_id));
            let img = frame.image(poster_id).unwrap();
            assert_eq!(img.size, [352, 198], "frame 1 uses budgeted animation density");
            let px = img.pixels[99 * 352 + 176];
            assert!(px.b() > 200 && px.r() < 40, "expected frame 1 blue pixel, got {px:?}");
        });

        // 6. Replace file on disk (different bytes/digest) -> new texture ID,
        // and old poster_id is freed once no Art retains it.
        let replacement = encode_png(&image::RgbaImage::from_pixel(
            w,
            h,
            image::Rgba([24, 200, 64, 255]),
        ));
        std::fs::write(&path, &replacement).unwrap();
        {
            let cache = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
            let mut guard = cache.lock().unwrap();
            guard.entries.iter_mut().find(|e| e.key == key).unwrap().stamp =
                Some(Instant::now() - VISIBLE_RECHECK - Duration::from_secs(1));
        }
        let follow_40 = scene.custom_paint(42, 4.0, true);
        run_pass(&mut textures, 4.0, Some(follow_40), &scene, &mut |_, _, drawn| {
            assert!(drawn.is_some());
        });
        jobs.borrow_mut().pop_front().expect("replacement decode job")();

        let mut replacement_art = None;
        let follow_41 = scene.custom_paint(42, 4.1, true);
        run_pass(&mut textures, 4.1, Some(follow_41), &scene, &mut |frame, output, drawn| {
            let (art, due) = drawn.expect("replacement static hero ready");
            assert_ne!(art.texture.id, poster_id, "replaced file must allocate a fresh ID");
            assert!(due.is_none());
            assert!(has_hero_mesh(&output.shapes, art.texture.id));
            let img = frame.image(art.texture.id).unwrap();
            assert_eq!(img.size, [1024, 576]);
            assert!(img.pixels[0].g() > 180 && img.pixels[0].r() < 40);
            replacement_art = Some(art);
        });
        let replacement_art = replacement_art.unwrap();
        let replacement_id = replacement_art.texture.id;
        scene.present(Some(replacement_art), false, 4.1, false);
        run_pass(&mut textures, 4.2, None, &scene, &mut |_, output, _| {
            assert!(output.textures_delta.free.contains(&poster_id), "replaced old ID must be freed");
        });
        assert!(textures.image(poster_id).is_none());

        // 7. Leave Home -> clear cache & scene frees the replacement ID too.
        super::super::clear(&ctx);
        scene = Scene::default();
        run_pass(&mut textures, 4.3, None, &scene, &mut |_, output, _| {
            assert!(output.textures_delta.free.contains(&replacement_id), "exit must free active ID");
        });
        assert!(textures.image(replacement_id).is_none());
    }
    #[test]
    fn m54i_pending_preload_reverse_preserves_painted_pan_geometry_and_pixels() {
        use super::super::{Art, Scene, SwitchLayer, art_mesh};
        use crate::test_textures::FrameTextures;
        use std::cell::RefCell;
        static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
        let ctx = Context::default();
        let key = |app| (std::path::PathBuf::from("fixture"), 7, app);
        let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());
        let run_job = || jobs.borrow_mut().pop_front().unwrap()();
        let sample = |app, mode, keep| frame_with_decoder_mode(
            &ctx, key(app), mode, keep, &POOL,
            |job| jobs.borrow_mut().push_back(job),
            move |k, play, live| {
                let bytes = if app == 41 { APNG } else { WEBP };
                Some(Asset {
                    uri: format!("fixture:{}", k.2),
                    source_digest: Sha256::digest(bytes).into(),
                    clip: decode(bytes, play, live)?,
                    phase: Phase::default(),
                    gpu: None,
                })
            },
        ).map(|ready| ready.map(|(uri, handle)| Art {
            app, uri, texture: egui::load::SizedTexture::from_handle(&handle),
            _owner: Some(handle),
        }));
        let stage = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920.0, 1080.0));
        let mut textures = FrameTextures::default();
        let mut scene = Scene::default();
        // Use the actual renderer's texture delta and transformed mesh, not a
        // duplicate pan formula or synthetic texture-ID-only assertion.
        let pass = |textures: &mut FrameTextures, scene: &mut Scene, app, now, moving, request| {
            let mut mesh = None;
            let mut output = ctx.run_ui(
                egui::RawInput { time: Some(now), screen_rect: Some(stage), ..Default::default() },
                |ui| {
                    if request {
                        let result = sample(app, scene.custom_paint(app, now, moving), scene.custom_keep());
                        match result {
                            Ok(ready) => scene.present(ready, false, now, moving),
                            Err(()) => scene.present(None, true, now, moving),
                        }
                    }
                    if let Some(art) = scene.visible_active(app, moving) {
                        let zoom = if moving { scene.active_zoom(now) } else { 1.0 };
                        let actual = art_mesh(art, stage, stage, zoom, 1.0, SwitchLayer::SETTLED).unwrap();
                        ui.painter().add(egui::Shape::mesh(actual.clone()));
                        mesh = Some(actual);
                    }
                },
            );
            textures.with_frame(&mut output, |frame, output| {
                mesh.map(|m| {
                    let image = frame.image(m.texture_id).expect("painted mesh texture is resident");
                    assert!(!output.textures_delta.free.contains(&m.texture_id));
                    let uploaded = output.textures_delta.set.get(&m.texture_id).is_some_and(|v| !v.is_empty());
                    let geometry = m.vertices.iter().map(|v| (v.pos, v.uv)).collect::<Vec<_>>();
                    (m.texture_id, geometry, image.pixels.clone(), uploaded)
                })
            })
        };
        scene.select(41, 0, 1.0);
        assert!(pass(&mut textures, &mut scene, 41, 1.0, true, true).is_none());
        run_job();
        let first = pass(&mut textures, &mut scene, 41, 1.01, true, true).unwrap();
        scene.sampled_motion = true;
        let advanced = pass(&mut textures, &mut scene, 41, 1.16, true, true).unwrap();
        assert_eq!(first.0, advanced.0);
        assert_ne!(first.2, advanced.2);
        assert_eq!(uploaded_frame(&ctx, &key(41)), Some(1));
        // Start a static neighbor preload but do not let its worker finish.
        assert!(sample(42, Paint::Preload { animate: false }, scene.custom_keep()).is_err());
        scene.select(42, 1, 1.18);
        let held = pass(&mut textures, &mut scene, 42, 1.18, true, true).unwrap();
        assert_eq!(held.0, advanced.0);
        assert_eq!(held.2, advanced.2);
        let still_held = pass(&mut textures, &mut scene, 42, 12.0, true, true).unwrap();
        assert_eq!((still_held.0, &still_held.1, &still_held.2), (held.0, &held.1, &held.2));
        assert!(!still_held.3);
        ctx.set_pixels_per_point(1.5);
        scene.select(41, 0, 15.0);
        let returned = pass(&mut textures, &mut scene, 41, 15.0, true, true).unwrap();
        assert_eq!((returned.0, &returned.1, &returned.2), (held.0, &held.1, &held.2));
        assert!(!returned.3);
        // B's late decode may enter its own cache only. It cannot upload,
        // replace A, or restart its pan while A is actually selected.
        while !jobs.borrow().is_empty() { run_job(); }
        assert_eq!(uploaded_frame(&ctx, &key(42)), None);
        let same = pass(&mut textures, &mut scene, 41, 15.0, true, true).unwrap();
        assert_eq!((same.0, &same.1, &same.2), (returned.0, &returned.1, &returned.2));
        assert!(!same.3);
        let resumed = pass(&mut textures, &mut scene, 41, 15.08, true, true).unwrap();
        assert_eq!(resumed.0, returned.0);
        assert_ne!(resumed.1, returned.1);
        assert_ne!(resumed.2, returned.2);
        assert_eq!(uploaded_frame(&ctx, &key(41)), Some(0));
        // In static mode A still resides but is not B's wallpaper.
        scene.select(42, 1, 15.1);
        assert!(pass(&mut textures, &mut scene, 42, 15.1, false, false).is_none());
    }

}

#[test]
fn home_neighbor_warm_does_not_rewind_visible_shared_texture() {
    let ctx = Context::default();
    let asset = || Asset {
        uri: "fixture:hero".into(),
        source_digest: [0; 32],
        clip: Clip { samples: vec![
            Sample { image: Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::RED)), delay: 100 },
            Sample { image: Arc::new(egui::ColorImage::filled([1, 1], egui::Color32::GREEN)), delay: 100 },
        ], total: 200, can_play: true },
        phase: Phase::default(),
        gpu: None,
    };
    let state = Arc::new(Mutex::new(State::Ready(Some(asset()))));
    render_state(&ctx, &state, Paint::Follow { elapsed: 0.0, continuing: false, source: None })
        .unwrap().unwrap();
    let (_, handle) = render_state(&ctx, &state, Paint::Follow { elapsed: 0.15, continuing: true, source: None })
        .unwrap().unwrap();
    let (_, warm) = render_state(&ctx, &state, Paint::Preload { animate: false }).unwrap().unwrap();
    assert_eq!(handle.id(), warm.id());
    let slot = state.lock().unwrap();
    let State::Ready(Some(active)) = &*slot else { panic!("lost resident") };
    assert_eq!(active.gpu.as_ref().unwrap().0, Some(1));
    let cold = Arc::new(Mutex::new(State::Ready(Some(asset()))));
    assert!(render_state(&ctx, &cold, Paint::Preload { animate: false }).is_err());
    let cold = cold.lock().unwrap();
    let State::Ready(Some(cold)) = &*cold else { panic!("lost preload") };
    assert!(cold.gpu.is_none());
}

#[test]
fn m57m_cold_return_wakes_only_selected_hero_and_never_the_exited_view() {
    use crate::test_textures::FrameTextures;
    use std::{cell::RefCell, sync::atomic::{AtomicUsize, Ordering}};

    static POOL: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(2);
    let ctx = Context::default();
    let key = |app| (std::path::PathBuf::from("fixture"), 7, app);
    let jobs = RefCell::new(VecDeque::<Box<dyn FnOnce() + Send>>::new());
    let wakes = Arc::new(Mutex::new(Vec::new()));
    ctx.set_request_repaint_callback({
        let wakes = wakes.clone();
        move |info| wakes.lock().unwrap().push((info.viewport_id, info.delay))
    });
    let take_wakes = || std::mem::take(&mut *wakes.lock().unwrap());
    let loads = Arc::new(AtomicUsize::new(0));
    let sample = |app, revision, color| {
        let loads = loads.clone();
        frame_with_refresh_sample(
            &ctx, key(app), Paint::EntryPoster, [Some(41), Some(42)], &POOL,
            |job| jobs.borrow_mut().push_back(job),
            move |key, _, _, _, _| {
                loads.fetch_add(1, Ordering::SeqCst);
                Some(Load::New(Asset {
                    uri: format!("fixture:{}", key.2),
                    source_digest: [revision; 32],
                    clip: Clip {
                        samples: vec![Sample {
                            image: Arc::new(egui::ColorImage::filled([12, 5], color)),
                            delay: 100,
                        }],
                        total: 100,
                        can_play: false,
                    },
                    phase: Phase::default(),
                    gpu: None,
                }))
            },
        )
    };
    let mut textures = FrameTextures::default();
    let pass = |textures: &mut FrameTextures, paint: &mut dyn FnMut()| {
        let mut out = ctx.run_ui(egui::RawInput::default(), |_| paint());
        textures.finish(&mut out);
    };
    let idle = |textures: &mut FrameTextures| {
        // Drain egui's own first-pass and follow-up repaints before inspecting
        // what the queued worker actually requests at the host callback.
        for _ in 0..3 {
            pass(textures, &mut || {});
        }
        take_wakes();
    };
    let run_job = |index| {
        let job = jobs.borrow_mut().remove(index).expect("original queued job");
        job();
    };
    pass(&mut textures, &mut || {
        assert!(sample(41, 1, egui::Color32::RED).is_err());
        assert!(sample(42, 2, egui::Color32::BLUE).is_err());
        assert!(sample(41, 1, egui::Color32::RED).is_err());
        assert_eq!(jobs.borrow().len(), 2, "both selections must reuse their pending jobs");
    });

    idle(&mut textures);
    run_job(1); // B returns before A, now selected again.
    assert_eq!(loads.load(Ordering::SeqCst), 1);
    assert!(take_wakes().is_empty(), "B's late completion must not wake A");
    run_job(0);
    assert_eq!(take_wakes(), vec![(egui::ViewportId::ROOT, Duration::ZERO)]);
    assert_eq!(loads.load(Ordering::SeqCst), 2);
    let mut a_id = None;
    pass(&mut textures, &mut || {
        let a = sample(41, 1, egui::Color32::RED).unwrap().unwrap();
        assert_eq!(a.uri, "fixture:41");
        assert!(a.next_frame.is_none(), "a static poster has no animation deadline");
        a_id = Some(a.handle.id());
    });
    let a_id = a_id.unwrap();
    assert_eq!(textures.image(a_id).unwrap().pixels[0], egui::Color32::RED);

    // Use the production cover mesh at actual egui densities. The fixture is
    // deliberately wider than the stage, so stretch, aspect and an exposed
    // edge cannot hide behind a same-aspect 1920x1080 test plate.
    let stage = egui::Rect::from_min_size(egui::pos2(11.0, 23.0), egui::vec2(602.0, 380.0));
    for density in [1.0, 1.5] {
        ctx.set_pixels_per_point(density);
        let mut out = ctx.run_ui(
            egui::RawInput { screen_rect: Some(stage.expand(20.0)), ..Default::default() },
            |ui| {
                assert!((ctx.pixels_per_point() - density).abs() < 0.001);
                let a = sample(41, 1, egui::Color32::RED).unwrap().unwrap();
                assert_eq!(a.handle.id(), a_id);
                let art = super::Art {
                    app: 41, uri: a.uri,
                    texture: egui::load::SizedTexture::from_handle(&a.handle),
                    _owner: Some(a.handle),
                };
                for z in [1.0, 1.1] {
                    let mesh = super::art_mesh(
                        &art, stage, stage, z, density, super::SwitchLayer::SETTLED,
                    ).unwrap();
                    assert_eq!(mesh.texture_id, a_id);
                    let mut bounds = egui::Rect::NOTHING;
                    for v in &mesh.vertices {
                        bounds.extend_with(v.pos);
                        assert!((0.0..=1.0).contains(&v.uv.x));
                        assert!((0.0..=1.0).contains(&v.uv.y));
                    }
                    for edge in [bounds.left() - stage.left(), bounds.right() - stage.right(),
                        bounds.top() - stage.top(), bounds.bottom() - stage.bottom()] {
                        assert!(edge.abs() < 0.01, "settled cover cannot expose an edge");
                    }
                    ui.painter().add(egui::Shape::mesh(mesh));
                }
            },
        );
        textures.with_frame(&mut out, |frame, out| {
            assert_eq!(frame.image(a_id).unwrap().pixels[0], egui::Color32::RED);
            assert!(!out.textures_delta.set.contains_key(&a_id), "rescale cannot reload A");
        });
    }

    let a_cache = ctx.data(|d| d.get_temp::<CacheCell>(cache_id())).unwrap();
    let expire_a = || {
        a_cache.lock().unwrap().entries.iter_mut().find(|e| e.key == key(41)).unwrap().stamp =
            Some(Instant::now() - VISIBLE_RECHECK - Duration::from_secs(1));
    };
    expire_a();
    pass(&mut textures, &mut || {
        let a = sample(41, 3, egui::Color32::GREEN).unwrap().unwrap();
        assert_eq!(a.handle.id(), a_id, "recheck must keep the exact resident");
    });
    retire_repaint(&ctx);
    idle(&mut textures);
    run_job(0);
    assert_eq!(loads.load(Ordering::SeqCst), 3, "hidden worker may finish caching");
    assert!(take_wakes().is_empty(), "offscreen completion must not wake Home");

    expire_a();
    let mut green_id = None;
    pass(&mut textures, &mut || {
        let a = sample(41, 4, egui::Color32::YELLOW).unwrap().unwrap();
        green_id = Some(a.handle.id());
    });
    let green_id = green_id.unwrap();
    assert_ne!(green_id, a_id);
    assert_eq!(textures.image(green_id).unwrap().pixels[0], egui::Color32::GREEN);
    assert!(textures.image(a_id).is_none());
    // Model a worker having already upgraded the old cache's weak pointer:
    // clear must revoke its wake even before that strong owner is dropped.
    clear(&ctx);
    idle(&mut textures);
    run_job(0);
    assert_eq!(loads.load(Ordering::SeqCst), 4, "the old worker actually returned");
    assert!(take_wakes().is_empty(), "old view must remain asleep after exit");
    drop(a_cache);
    pass(&mut textures, &mut || {});
    assert!(textures.image(green_id).is_none(), "exit retires the last texture");
}
