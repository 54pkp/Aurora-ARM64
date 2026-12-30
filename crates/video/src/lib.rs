//! Native trailer playback: no web view, no external player.
//!
//! - Streams HLS (fMP4 segments, what Steam serves for trailers) or plain MP4
//!   (Steam's microtrailers) over HTTP, a few segments ahead.
//! - Decodes H.264 and AAC with Windows Media Foundation (built into Windows),
//!   or on Linux with the system's `ffmpeg` program (`ffdec`).
//! - Plays audio through WASAPI, or PulseAudio/PipeWire on Linux (`pulse`);
//!   its clock drives A/V sync (a wall clock when there's no audio).
//! - Hands frames to egui as a texture; [`widget`] draws a Steam-like player.
//!
//! Threads: a tokio task downloads, one thread decodes video into a short
//! frame queue, one decodes and plays audio. The UI picks the frame for the
//! current clock in [`Player::poll`] and asks egui to repaint when the next
//! one is due, so a paused player costs nothing.

pub mod hls;
pub mod live;
pub mod mp4;
pub mod widget;
mod yuv;
mod native_file;
pub mod local_playback;
pub mod local_codec;
pub use native_file::{LocalFile, LocalPlayback, LocalDecodedFrame, LOCAL_MAX_BYTES,
    LOCAL_MANAGED_MAX_FILE_BYTES, local_decode_available};

mod engine;
mod webm;
#[cfg(not(windows))]
mod ffdec;
#[cfg(windows)]
mod mf;
#[cfg(not(windows))]
mod pulse;
#[cfg(windows)]
mod wasapi;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Whether video decoding is available on this platform.
pub fn supported() -> bool {
    #[cfg(windows)]
    {
        true
    }
    #[cfg(not(windows))]
    {
        ffdec::available()
    }
}

/// What to play.
#[derive(Debug, Clone, PartialEq)]
pub enum Source {
    /// HLS master or media playlist.
    Hls(String),
    /// A plain MP4 file.
    Mp4(String),
    /// Official Steam CDN startup movie MP4 anchored to its canonical item key.
    /// Fails closed for unapproved URLs, cross-item redirects, or mismatched responses.
    SteamMp4(String),
    /// Short official Steam CDN startup movie. Fails closed for unsupported inputs.
    Webm(String),
}

impl Source {
    /// Validate the public item identity before building a Steam startup MP4 source.
    /// Direct construction is checked identically by the player before its first GET.
    pub fn steam_mp4(url: &str) -> Result<Self, &'static str> {
        steam_startup_source_url(url, SteamStartupMedia::Mp4).map(|_| Source::SteamMp4(url.to_owned()))
    }
    /// Validate the public item identity before building a WebM source. Direct
    /// construction is checked identically by the player before its first GET.
    pub fn steam_webm(url: &str) -> Result<Self, &'static str> {
        webm::source_url(url).map(|_| Source::Webm(url.to_owned()))
    }
    pub fn url(&self) -> &str {
        match self {
            Source::Hls(u) | Source::Mp4(u) | Source::SteamMp4(u) | Source::Webm(u) => u,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Options {
    pub autoplay: bool,
    pub muted: bool,
    /// 0..=1
    pub volume: f32,
    pub looping: bool,
    /// Starting quality: the smallest variant at least this wide (pixels).
    pub width: u32,
}

impl Default for Options {
    fn default() -> Self {
        Self { autoplay: true, muted: false, volume: 0.7, looping: false, width: 1280 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// Nothing to show yet.
    Loading,
    /// Waiting for data mid-playback.
    Buffering,
    Playing,
    Paused,
    Ended,
    Failed,
}

/// One quality of an HLS stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality {
    pub width: u32,
    pub height: u32,
}

/// How long the UI may go without polling before playback pauses itself
/// (page hidden, window minimized).
const UNSEEN: Duration = Duration::from_millis(500);
/// Download this far ahead of the play position.
const AHEAD: f64 = 30.0;
/// Decoded frames kept ready.
const MAX_FRAMES: usize = 4;

pub(crate) struct Seg {
    pub url: String,
    pub start: f64,
    pub dur: f64,
}

/// The segments of one stream.
pub(crate) struct Plan {
    pub init: Option<String>,
    pub segs: Vec<Seg>,
    /// A whole plain MP4 file as the only segment.
    pub single: bool,
}

impl Plan {
    fn from_media(m: hls::Media) -> Self {
        let mut t = 0.0;
        let segs = m
            .segments
            .into_iter()
            .map(|(url, dur)| {
                let s = Seg { url, start: t, dur };
                t += dur;
                s
            })
            .collect();
        Plan { init: m.init, segs, single: false }
    }
    fn require_video(self) -> Result<Self, String> {
        if self.segs.is_empty() {
            return Err(i18n::t!("The video playlist contains no segments.").to_string());
        }
        Ok(self)
    }

    pub fn index_at(&self, t: f64) -> usize {
        if self.single {
            return 0;
        }
        self.segs.iter().rposition(|s| s.start <= t + 1e-3).unwrap_or(0)
    }
    pub fn init_url(&self) -> &str {
        self.init.as_deref().unwrap_or_else(|| self.segs.first().map(|s| s.url.as_str()).unwrap_or(""))
    }
    fn end(&self) -> f64 {
        self.segs.last().map(|s| s.start + s.dur).unwrap_or(0.0)
    }
}

pub(crate) struct Frame {
    pub pts: f64,
    pub image: egui::ColorImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Audio {
    /// Not known yet whether there's audio.
    Pending,
    /// The audio thread runs the clock.
    On,
    /// No audio: the UI runs a wall clock.
    Off,
}

pub(crate) struct St {
    /// Bumped on every seek / quality switch; workers restart when it changes.
    pub epoch: u64,
    pub target: f64,
    /// Playlists loaded.
    pub ready: bool,
    pub video: Option<Arc<Plan>>,
    pub audio_plan: Option<Arc<Plan>>,
    pub duration: f64,
    pub variants: Vec<hls::Variant>,
    pub variant: usize,
    /// None = pick by `width`.
    pub manual: Option<usize>,
    pub width: u32,
    pub cache: HashMap<String, Arc<Vec<u8>>>,

    pub frames: VecDeque<Frame>,
    /// Recycled RGBA frame buffers returned after GPU upload to avoid 8 MiB
    /// `mmap`/page-fault cycles every frame (above Linux's 128 KiB mmap threshold).
    pub free_px: Vec<Vec<egui::Color32>>,
    /// A frame was decoded since the last restart.
    pub has_frame: bool,
    pub video_eos: bool,
    /// Exclusive end of the last actual queued local picture's proved
    /// presentation interval. Cleared on every decode restart; metadata
    /// duration or a drained worker alone cannot establish playback EOF.
    pub local_frame_end: Option<f64>,
    /// Actual decoded local picture bound. Survives seeks on the same Shared,
    /// but is not itself a painted or terminal receipt.
    local_seek_end: Option<f64>,
    /// The verified image's indexed last interval, available before the first
    /// ordinary seek. Never used to establish a presented frame or EOF.
    local_index_tail: Option<local_playback::IndexedTail>,

    pub audio: Audio,
    pub audio_eos: bool,

    /// Clock: `clock` seconds at `clock_at`, advancing if `running`.
    pub clock: f64,
    pub clock_at: Instant,
    pub running: bool,

    pub paused: bool,
    pub auto_paused: bool,
    pub last_poll: Instant,
    pub volume: f32,
    pub muted: bool,
    pub looping: bool,
    pub error: Option<String>,
}

impl St {
    fn ordinary_local_target(&self, requested: f64) -> Option<f64> {
        let target = local_seek_target(requested, self.local_seek_end.unwrap_or(self.duration))?;
        // Actual decoder proof, when available, takes precedence. A new
        // Player/Shared has no index receipt from an older publication.
        Some(if self.local_seek_end.is_none() {
            self.local_index_tail.map_or(target, |tail| tail.bound_target(target))
        } else { target })
    }

    /// Start over from `t`: workers drop what they have and seek.
    pub fn restart(&mut self, t: f64) {
        self.epoch += 1;
        self.target = t.max(0.0);
        if self.duration > 0.0 {
            self.target = self.target.min((self.duration - 0.05).max(0.0));
        }
        self.frames.clear();
        self.free_px.clear();
        self.has_frame = false;
        self.video_eos = false;
        self.local_frame_end = None;
        self.audio_eos = false;
        self.clock = self.target;
        self.clock_at = Instant::now();
        self.running = false;
    }
}

pub(crate) struct Shared {
    pub m: Mutex<St>,
    pub cv: Condvar,
    pub stop: AtomicBool,
    pub epoch: AtomicU64,
    pub ctx: egui::Context,
    pub local: Option<Arc<native_file::LocalControl>>,
}

impl Shared {
    pub fn lock(&self) -> MutexGuard<'_, St> {
        self.m.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed) || self.local.as_ref().is_some_and(|local| !local.live())
    }
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }
    /// Wake workers and the UI after a state change.
    pub fn notify(&self) {
        self.cv.notify_all();
    }
    pub fn repaint(&self) {
        self.ctx.request_repaint();
    }
    pub fn wait<'a>(&self, g: MutexGuard<'a, St>, ms: u64) -> MutexGuard<'a, St> {
        self.cv.wait_timeout(g, Duration::from_millis(ms)).map(|r| r.0).unwrap_or_else(|e| e.into_inner().0)
    }
    /// Downloaded bytes of `url`, waiting for them. None if stopped, or if
    /// `epoch` is given and playback restarted meanwhile.
    pub fn wait_data(&self, url: &str, epoch: Option<u64>) -> Option<Arc<Vec<u8>>> {
        let mut st = self.lock();
        loop {
            if self.stopped() || epoch.is_some_and(|g| g != st.epoch) {
                return None;
            }
            if let Some(d) = st.cache.get(url) {
                return Some(d.clone());
            }
            st = self.wait(st, 100);
        }
    }
    pub fn fail(&self, msg: impl Into<String>) {
        let msg = msg.into();
        if self.local.is_some() { tracing::warn!("managed local video decode failed"); }
        else { tracing::warn!("video: {msg}"); }
        self.lock().error.get_or_insert(msg);
        self.stop.store(true, Ordering::Relaxed);
        if let Some(local) = &self.local { local.signal_cancel(); }
        self.notify();
        self.repaint();
    }
}

// A bare JoinHandle detaches the request, including parallel MP4 ranges.
struct CancelOnDrop<T>(tokio::task::JoinHandle<T>);

impl<T> Drop for CancelOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A playing (or paused) video. Dropping it stops everything.
pub struct Player {
    webm: bool,
    sh: Arc<Shared>,
    download: Option<CancelOnDrop<()>>,
    tex: Option<egui::TextureHandle>,
    /// Generation of the frame in `tex`.
    shown_epoch: u64,
    shown_pts: f64,
    local_sequence: u64,
    pos: f64,
    status: Status,
    ended_flag: bool,
    /// Full screen requested (the widget shows it).
    pub fullscreen: bool,
    pub(crate) ui: widget::UiState,
}

// All local terminal witnesses refer to one decode epoch. The decoder may
// be drained while its final picture is paused or still due on screen.
fn local_end_due(want: bool, submitted: bool, changing_picture: bool,
    clock: f64, end: Option<f64>) -> bool {
    want && submitted && !changing_picture && end.is_some_and(|end|
        clock.is_finite() && end.is_finite() && clock >= end)
}

fn local_seek_target(requested: f64, duration: f64) -> Option<f64> {
    if !requested.is_finite() { return None; }
    // Local file PTS use microseconds. Keep a tail seek within the proved
    // half-open container duration instead of the streaming 50ms preroll
    // clamp (which collapses an entire short clip to zero).
    Some(if duration.is_finite() && duration > 0.0 {
        requested.clamp(0.0,(duration-0.000_001).max(0.0))
    } else { requested.max(0.0) })
}

impl Player {
    fn new_shared(ctx: &egui::Context, opts: Options, local: Option<Arc<native_file::LocalControl>>) -> Arc<Shared> {
        let now = Instant::now();
        let st = St {
            epoch: 0,
            target: 0.0,
            ready: false,
            video: None,
            audio_plan: None,
            duration: 0.0,
            variants: Vec::new(),
            variant: 0,
            manual: None,
            width: opts.width,
            cache: HashMap::new(),
            frames: VecDeque::new(),
            free_px: Vec::new(),
            has_frame: false,
            video_eos: false,
            local_frame_end: None,
            local_seek_end: None,
            local_index_tail: None,
            audio: Audio::Pending,
            audio_eos: false,
            clock: 0.0,
            clock_at: now,
            running: false,
            paused: !opts.autoplay,
            auto_paused: false,
            last_poll: now,
            volume: opts.volume.clamp(0.0, 1.0),
            muted: opts.muted,
            looping: opts.looping,
            error: None,
        };
        Arc::new(Shared { m: Mutex::new(st), cv: Condvar::new(), stop: AtomicBool::new(false),
            epoch: AtomicU64::new(0), ctx: ctx.clone(), local })
    }

    fn from_shared(sh: Arc<Shared>, download: Option<CancelOnDrop<()>>) -> Self {
        Self { webm: false, sh, download, tex: None, shown_epoch: u64::MAX, shown_pts: 0.0,
            local_sequence: 0, pos: 0.0, status: Status::Loading, ended_flag: false,
            fullscreen: false, ui: Default::default() }
    }

    fn start_workers(sh: &Arc<Shared>) -> bool {
        // Never feed a local recording through the URL/trailer workers while
        // the protected decoder boundary is unconnected.
        if sh.local.is_some() { return false; }
        let a = sh.clone();
        let guard = sh.local.as_ref().map(|control| control.worker());
        if std::thread::Builder::new().name("video-decode".into()).spawn(move || {
            let _guard = guard;
            engine::video_thread(a)
        }).is_err() {
            return false;
        }
        // Local source parsing determines whether an audio track actually
        // exists. The remote trailer path still starts both as before.
        if sh.local.is_some() && sh.lock().audio_plan.is_none() { return true; }
        let b = sh.clone();
        let guard = sh.local.as_ref().map(|control| control.worker());
        std::thread::Builder::new().name("video-audio".into()).spawn(move || {
            let _guard = guard;
            engine::audio_thread(b)
        }).is_ok()
    }

    pub fn new(rt: &tokio::runtime::Handle, ctx: &egui::Context, source: Source, opts: Options) -> Self {
        let sh = Self::new_shared(ctx, opts, None);
        let mut download_task = None;
        if let Source::Webm(raw) = source {
            if let Err(e) = webm::source_url(&raw) { sh.fail(e); }
            else { download_task = Some(CancelOnDrop(rt.spawn(webm::start(sh.clone(), raw)))); }
            let mut player = Self::from_shared(sh, download_task);
            player.webm = true;
            return player;
        }
        if let Source::SteamMp4(ref raw) = source {
            if let Err(e) = steam_startup_source_url(raw, SteamStartupMedia::Mp4) {
                sh.fail(e);
                return Self::from_shared(sh, None);
            }
        }
        if !supported() {
            sh.fail(i18n::t!("Trailers need FFmpeg. Install the ffmpeg package, then restart Aurora."));
        } else if !Self::start_workers(&sh) {
            sh.fail("could not start decoder threads");
        } else if !sh.stopped() {
            download_task = Some(CancelOnDrop(rt.spawn(download(sh.clone(), source))));
        }
        Self::from_shared(sh, download_task)
    }

    /// Advance playback to now: picks the frame for the clock, uploads it and
    /// schedules the next repaint. Call once per frame while visible.
    pub fn poll(&mut self, ctx: &egui::Context) {
        if let Some(control) = &self.sh.local {
            if ctx.viewport_id() != egui::ViewportId::ROOT || self.sh.stopped() {
                control.signal_cancel();
                self.status = Status::Failed;
                self.tex = None;
                self.ended_flag = false;
                return;
            }
        }
        let selection = self.sh.local.as_ref().and_then(|c| c.selection_bounds());
        let now = Instant::now();
        let mut st = self.sh.lock();
        // Never restart a looping preview that produced no frame from the beginning.
        // A seek near the end can legitimately leave no frame after the target.
        if st.video_eos && st.target == 0.0 && !st.has_frame && st.error.is_none() {
            st.error = Some(i18n::t!("No video frames could be decoded.").to_string());
        }
        if st.error.is_some() {
            self.status = Status::Failed;
            self.ended_flag = false;
            self.sh.stop.store(true, Ordering::Relaxed);
            drop(st);
            self.sh.notify();
            self.download = None;
            return;
        }
        let away = now.duration_since(st.last_poll) > UNSEEN;
        st.last_poll = now;
        st.auto_paused = false;
        let want = !st.paused;
        let local = self.sh.local.as_ref();
        let local_end = (local.is_some() && st.video_eos).then_some(st.local_frame_end).flatten();
        let local_submitted = local.is_none_or(|control| control.painted(st.epoch));

        // The clock.
        let mut clock = st.clock;
        match st.audio {
            Audio::On => {
                if st.running {
                    clock += now.duration_since(st.clock_at).as_secs_f64().min(0.06);
                }
            }
            Audio::Off => {
                if st.running {
                    if !away {
                        clock += now.duration_since(st.clock_at).as_secs_f64();
                    }
                    let starved = st.frames.is_empty() && !st.video_eos;
                    st.clock = clock;
                    st.clock_at = now;
                    if !want || starved {
                        st.running = false;
                    }
                } else if want && st.ready && local_submitted && (st.has_frame || st.video_eos)
                    && (!st.frames.is_empty() || local_end.is_some_and(|end| clock < end)) {
                    // A short paused selection can already have drained all
                    // packets. Once its actual frame has been submitted, play
                    // the remaining proved duration even without another frame.
                    st.running = true;
                    st.clock_at = now;
                }
            }
            Audio::Pending => {}
        }
        if st.duration > 0.0 {
            clock = clock.min(st.duration);
        }
        if let Some(bounds) = selection {
            clock = clock.min(bounds.end_us as f64 / 1e6);
        }
        if let Some(end) = local_end {
            clock = clock.min(end);
            if st.audio == Audio::Off { st.clock = clock; }
        }

        // The frame for this moment: the newest one that is due. Right after a
        // restart show the first one at once (a preview while paused/buffering).
        let mut pick: Option<Frame> = None;
        let fresh = self.shown_epoch != st.epoch;
        while let Some(f) = st.frames.front() {
            // A seek key can precede the exact authorized range. Decoder
            // preroll/fallback is not permission to upload that picture.
            if selection.is_some_and(|bounds| !bounds.contains_seconds(f.pts)) {
                let _ = st.frames.pop_front();
                self.sh.notify();
                continue;
            }
            if fresh && pick.is_none() || f.pts <= clock + 0.004 {
                if let Some(prev) = pick.take() {
                    if st.free_px.len() < 4 {
                        st.free_px.push(prev.image.pixels);
                    }
                }
                pick = st.frames.pop_front();
                if fresh {
                    break;
                }
            } else {
                break;
            }
        }
        if pick.is_some() {
            self.sh.notify();
        }
        if local.is_some() && fresh && pick.is_none() && st.video_eos && st.frames.is_empty() {
            st.error = Some(if selection.is_some() { "No picture inside authorized selection".into() }
                else { i18n::t!("No video frames could be decoded.").to_string() });
            self.status = Status::Failed;
            self.tex = None;
            self.ended_flag = false;
            self.sh.stop.store(true, Ordering::Release);
            drop(st);
            self.sh.notify();
            return;
        }
        let epoch = st.epoch;
        let next_due = st.frames.front().map(|f| f.pts - clock);

        let drained = st.ready && st.audio != Audio::Pending && st.video_eos
            && st.frames.is_empty() && (st.audio == Audio::Off || st.audio_eos);
        let ended = drained && (local.is_none()
            || local_end_due(want,local_submitted,fresh || pick.is_some(),clock,local_end));
        if ended && local.is_some() {
            st.running = false;
            st.clock = clock;
            st.clock_at = now;
        }
        if ended && st.looping {
            let start = selection.map_or(0.0, |b| b.start_us as f64 / 1e6);
            st.restart(start);
            if selection.is_some() { st.target = start; st.clock = start; }
            self.sh.epoch.store(st.epoch, Ordering::Relaxed);
            self.sh.notify();
        } else if ended && !self.ended_flag && self.status != Status::Ended {
            tracing::debug!("video: ended at {clock:.2}");
            self.ended_flag = true;
        }
        self.pos = if ended {
            if local.is_some() { local_end.unwrap_or(clock) }
            else { selection.map_or(st.duration.max(clock), |b| b.end_us as f64 / 1e6) }
        } else { clock };
        self.status = if ended && !st.looping {
            Status::Ended
        } else if self.tex.is_none() {
            Status::Loading
        } else if st.paused {
            Status::Paused
        } else if !st.running {
            Status::Buffering
        } else {
            Status::Playing
        };
        drop(st);

        if let Some(f) = pick {
            self.shown_epoch = epoch;
            self.shown_pts = f.pts;
            if self.sh.local.is_some() {
                let Some(sequence) = self.local_sequence.checked_add(1) else {
                    self.sh.fail("Local decoded frame sequence exhausted");
                    return;
                };
                self.local_sequence = sequence;
            }
            match &mut self.tex {
                Some(t) if t.size() == f.image.size => t.set_partial([0, 0], f.image, egui::TextureOptions::LINEAR),
                Some(t) => t.set(f.image, egui::TextureOptions::LINEAR),
                None => self.tex = Some(ctx.load_texture("video-frame", f.image, egui::TextureOptions::LINEAR)),
            }
        }

        let after = match self.status {
            Status::Playing => Some(next_due.unwrap_or(0.01).clamp(0.004, 0.05)),
            Status::Loading | Status::Buffering => Some(0.1),
            _ => None,
        };
        if let Some(s) = after {
            let d = Duration::from_secs_f64(s);
            // The main window's pass also paints the full-screen window.
            ctx.request_repaint_after_for(d, egui::ViewportId::ROOT);
        }
    }

    /// The current picture and its size in pixels.
    pub fn texture(&self) -> Option<(egui::TextureId, egui::Vec2)> {
        if self.webm && (self.sh.stopped() || self.shown_epoch != self.sh.epoch()) { return None; }
        // A local seek, cancellation or revocation must never expose a texture
        // minted under the previous authorization/decode epoch.
        if let Some(control) = &self.sh.local {
            if self.sh.stopped() || self.shown_epoch != self.sh.epoch()
                || control.selection_bounds().is_some_and(|bounds| !bounds.contains_seconds(self.shown_pts)) {
                return None;
            }
        }
        self.tex.as_ref().map(|t| (t.id(), t.size_vec2()))
    }

    pub fn status(&self) -> Status {
        self.status
    }
    /// Seconds into the video.
    pub fn position(&self) -> f64 {
        self.pos
    }
    pub fn duration(&self) -> f64 {
        self.sh.lock().duration
    }
    /// False once it's known there's no sound (or no audio device).
    pub fn has_audio(&self) -> bool {
        self.sh.lock().audio != Audio::Off
    }
    pub fn error(&self) -> Option<String> {
        self.sh.lock().error.clone()
    }

    /// End of the downloaded stretch from the play position, in seconds.
    pub fn buffered(&self) -> f64 {
        let st = self.sh.lock();
        if self.webm && st.ready && st.error.is_none() { return st.duration; }
        let Some(v) = st.video.clone() else { return 0.0 };
        if v.single {
            return if st.cache.contains_key(&v.segs[0].url) { st.duration } else { 0.0 };
        }
        let mut end = self.pos;
        let mut i = v.index_at(self.pos);
        while let Some(s) = v.segs.get(i) {
            let have_audio = st.audio_plan.as_ref().is_none_or(|a| a.segs.get(a.index_at(s.start + 0.01)).is_none_or(|x| st.cache.contains_key(&x.url)));
            if !st.cache.contains_key(&s.url) || !have_audio {
                break;
            }
            end = s.start + s.dur;
            i += 1;
        }
        end
    }

    /// True once, when playback reached the end (not when looping).
    pub fn take_ended(&mut self) -> bool {
        std::mem::take(&mut self.ended_flag)
    }

    pub fn is_paused(&self) -> bool {
        self.sh.lock().paused
    }
    pub fn play(&mut self) {
        // Local playback starts with a decoded frame from this epoch. A
        // backend's availability or a successful open alone is not playback.
        if self.sh.local.as_ref().is_some_and(|control|
            self.local_decoded_frame().is_none_or(|frame| !control.painted(frame.decode_epoch))) {
            return;
        }
        tracing::debug!("video: play ({:?})", self.status);
        let mut st = self.sh.lock();
        if self.status == Status::Ended {
            let selection = self.sh.local.as_ref().and_then(|c| c.selection_bounds());
            let start = selection.map_or(0.0, |b| b.start_us as f64 / 1e6);
            st.restart(start);
            if selection.is_some() { st.target = start; st.clock = start; }
            self.sh.epoch.store(st.epoch, Ordering::Relaxed);
        }
        st.paused = false;
        drop(st);
        self.sh.notify();
        self.sh.repaint();
    }
    pub fn pause(&mut self) {
        tracing::debug!("video: pause");
        self.sh.lock().paused = true;
        self.sh.notify();
        self.sh.repaint();
    }
    pub fn toggle(&mut self) {
        if self.status == Status::Ended || self.is_paused() { self.play() } else { self.pause() }
    }
    pub fn seek(&mut self, t: f64) {
        let selection = self.sh.local.as_ref().and_then(|c| c.selection_bounds());
        let local = self.sh.local.is_some();
        // Serialize the seek with publication of the verified sample table.
        let mut st = self.sh.lock();
        if local && self.sh.stopped() { return; }
        let t = if let Some(bounds) = selection {
            let Some(target) = bounds.target_seconds(t) else { return; };
            target
        } else if local {
            let Some(target) = st.ordinary_local_target(t) else { return; };
            target
        } else { t };
        tracing::debug!("video: seek to {t:.2}");
        st.restart(t);
        if local { st.target = t; st.clock = t; }
        self.sh.epoch.store(st.epoch, Ordering::Relaxed);
        drop(st);
        self.ended_flag = false;
        self.pos = t;
        self.sh.notify();
        self.sh.repaint();
    }
    pub fn volume(&self) -> f32 {
        self.sh.lock().volume
    }
    pub fn muted(&self) -> bool {
        self.sh.lock().muted
    }
    pub fn set_volume(&mut self, v: f32) {
        self.sh.lock().volume = v.clamp(0.0, 1.0);
    }
    pub fn set_muted(&mut self, m: bool) {
        self.sh.lock().muted = m;
    }
    pub fn set_looping(&mut self, l: bool) {
        self.sh.lock().looping = l;
    }

    /// Available qualities, smallest first (empty for plain MP4).
    pub fn qualities(&self) -> Vec<Quality> {
        self.sh.lock().variants.iter().map(|v| Quality { width: v.width, height: v.height }).collect()
    }
    /// (current variant index, chosen manually?)
    pub fn quality(&self) -> (usize, bool) {
        let st = self.sh.lock();
        (st.variant, st.manual.is_some())
    }
    /// Pick a quality, or None for automatic (by the displayed width).
    pub fn set_quality(&mut self, q: Option<usize>) {
        self.sh.lock().manual = q;
    }
    /// The width the video is shown at, in physical pixels (automatic quality).
    pub fn set_display_width(&mut self, px: u32) {
        let mut st = self.sh.lock();
        if st.width != px {
            st.width = px;
        }
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.sh.stop.store(true, Ordering::Relaxed);
        if let Some(control) = &self.sh.local { control.signal_cancel(); }
        self.sh.notify();
    }
}

/// The smallest variant at least `width` wide (the largest if none is).
fn pick_variant(vs: &[hls::Variant], width: u32) -> usize {
    vs.iter().position(|v| v.width >= width.saturating_sub(16)).unwrap_or(vs.len().saturating_sub(1))
}

// ---------------------------------------------------------------- download

/// Byte-range part size: big segments come in parallel parts, which is
/// much faster when the CDN or a proxy limits each connection.
const PART: u64 = 384 * 1024;
/// Segments downloaded at the same time.
const PARALLEL: usize = 3;
/// Maximum size for a single downloaded segment or playlist/MP4 asset (256 MiB).
const MAX_MEDIA_BYTES: usize = 256 * 1024 * 1024;
/// Maximum concurrent byte-range requests across a single `get()`.
const MAX_RANGE_CONCURRENCY: usize = 6;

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

fn validate_media_url(url: &reqwest::Url) -> Result<(), String> {
    if !matches!(url.scheme(), "https" | "http") {
        return Err("unsupported media scheme".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("media URL cannot carry credentials".into());
    }
    let Some(host) = url.host_str() else {
        return Err("media URL missing host".into());
    };
    let clean = host.trim_end_matches('.');
    let unbracketed = clean.strip_prefix('[').and_then(|s| s.strip_suffix(']')).unwrap_or(clean);
    if let Ok(ip) = unbracketed.parse::<std::net::IpAddr>() {
        if !is_public_ip(ip) {
            return Err("blocked non-public media IP".into());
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
        return Err("blocked local media hostname".into());
    }
    Ok(())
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

fn resolve_public_addrs(host: &str) -> Result<Vec<std::net::SocketAddr>, String> {
    use std::net::ToSocketAddrs;
    let mut out = Vec::new();
    for addr in (host, 0).to_socket_addrs().map_err(|e| e.to_string())? {
        if !is_public_ip(addr.ip()) {
            tracing::warn!("video: blocked non-public DNS resolution for {host} -> {}", addr.ip());
            return Err("blocked non-public media DNS resolution".into());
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
            tracing::warn!("video: blocked disallowed DNS resolution for trusted CDN {host} -> {}", addr.ip());
            return Err("blocked disallowed media DNS resolution".into());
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

const STEAM_STARTUP_SOURCE_ERR: &str = "Requires an official HTTPS Steam CDN startup movie URL";
const STEAM_STARTUP_MAX_REDIRECTS: usize = 3;
const STEAM_STARTUP_CDN_PREFIXES: [&str; 3] = [
    "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/",
    "https://shared.akamai.steamstatic.com/community_assets/images/items/",
    "https://shared.fastly.steamstatic.com/community_assets/images/items/",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SteamStartupMedia {
    Mp4,
    Webm,
}

impl SteamStartupMedia {
    const fn suffix(self) -> &'static str {
        match self {
            Self::Mp4 => ".mp4",
            Self::Webm => ".webm",
        }
    }
}

/// Same canonical public identity as `model::art::startup_movie_url`.
/// CDN migration can only switch between recognized prefixes, never change the
/// AppID, item filename, extension, or attach query/fragment/userinfo/port overrides.
pub(crate) fn steam_startup_item_key(
    raw: &str,
    media: SteamStartupMedia,
) -> Result<&str, &'static str> {
    if raw.len() > 2048 {
        return Err(STEAM_STARTUP_SOURCE_ERR);
    }
    let key = STEAM_STARTUP_CDN_PREFIXES
        .iter()
        .find_map(|p| raw.strip_prefix(*p))
        .ok_or(STEAM_STARTUP_SOURCE_ERR)?;
    let (app, file) = key.split_once('/').ok_or(STEAM_STARTUP_SOURCE_ERR)?;
    let n = app.parse::<u32>().map_err(|_| STEAM_STARTUP_SOURCE_ERR)?;
    let stem = file
        .strip_suffix(media.suffix())
        .ok_or(STEAM_STARTUP_SOURCE_ERR)?;
    if n == 0
        || n.to_string() != app
        || stem.is_empty()
        || file.len() > 255
        || !stem
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return Err(STEAM_STARTUP_SOURCE_ERR);
    }
    Ok(key)
}

pub(crate) fn steam_startup_source_url(
    raw: &str,
    media: SteamStartupMedia,
) -> Result<reqwest::Url, &'static str> {
    steam_startup_item_key(raw, media)?;
    let url = reqwest::Url::parse(raw).map_err(|_| STEAM_STARTUP_SOURCE_ERR)?;
    if url.as_str() != raw
        || validate_media_url(&url).is_err()
        || !is_trusted_https_steam_cdn_url(&url)
    {
        return Err(STEAM_STARTUP_SOURCE_ERR);
    }
    Ok(url)
}

pub(crate) fn steam_startup_same_item(
    raw: &str,
    expected: &str,
    media: SteamStartupMedia,
) -> bool {
    steam_startup_item_key(raw, media).is_ok_and(|key| key == expected)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SteamStartupAnchor {
    media: SteamStartupMedia,
    key: Arc<str>,
}

impl SteamStartupAnchor {
    pub(crate) fn parse(
        raw: &str,
        media: SteamStartupMedia,
    ) -> Result<(reqwest::Url, Self), &'static str> {
        let key = steam_startup_item_key(raw, media)?;
        let url = steam_startup_source_url(raw, media)?;
        Ok((url, Self { media, key: Arc::from(key) }))
    }

    pub(crate) fn key(&self) -> &str {
        &self.key
    }

    pub(crate) fn allow_redirect(&self, previous_hops: usize, target: &reqwest::Url) -> bool {
        previous_hops < STEAM_STARTUP_MAX_REDIRECTS
            && target.query().is_none()
            && target.fragment().is_none()
            && validate_media_url(target).is_ok()
            && is_trusted_https_steam_cdn_url(target)
            && steam_startup_same_item(target.as_str(), &self.key, self.media)
    }

    pub(crate) fn verify_final_response(
        &self,
        status: reqwest::StatusCode,
        final_url: &reqwest::Url,
        remote_addr: Option<std::net::SocketAddr>,
    ) -> Result<(), &'static str> {
        let ok_status = match self.media {
            SteamStartupMedia::Mp4 => {
                matches!(status, reqwest::StatusCode::OK | reqwest::StatusCode::PARTIAL_CONTENT)
            }
            SteamStartupMedia::Webm => status == reqwest::StatusCode::OK,
        };
        if !ok_status
            || final_url.query().is_some()
            || final_url.fragment().is_some()
            || validate_media_url(final_url).is_err()
            || !is_trusted_https_steam_cdn_url(final_url)
            || !steam_startup_same_item(final_url.as_str(), &self.key, self.media)
            || remote_addr.is_none_or(|a| !is_allowed_trusted_cdn_ip(a.ip()))
        {
            return Err(match self.media {
                SteamStartupMedia::Mp4 => "Rejected Steam startup MP4 HTTPS response",
                SteamStartupMedia::Webm => "Rejected WebM HTTPS response",
            });
        }
        Ok(())
    }

    pub(crate) fn redirect_policy(&self) -> reqwest::redirect::Policy {
        let anchor = self.clone();
        let err = match self.media {
            SteamStartupMedia::Mp4 => "Blocked Steam startup MP4 redirect",
            SteamStartupMedia::Webm => "Blocked WebM redirect",
        };
        reqwest::redirect::Policy::custom(move |attempt| {
            if anchor.allow_redirect(attempt.previous().len(), attempt.url()) {
                attempt.follow()
            } else {
                tracing::warn!("video: {err} to {}", attempt.url());
                attempt.error(err)
            }
        })
    }
}

#[derive(Clone)]
enum HttpClients {
    Generic {
        public: reqwest::Client,
        trusted_https: reqwest::Client,
    },
    SteamStartupMp4 {
        client: reqwest::Client,
        anchor: SteamStartupAnchor,
    },
}

impl HttpClients {
    fn build() -> Self {
        let public_redirect = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                tracing::warn!("video: blocked redirect (too many redirects) to {}", attempt.url());
                return attempt.error("too many redirects");
            }
            if let Err(err) = validate_media_url(attempt.url()) {
                tracing::warn!("video: blocked redirect to {}: {err}", attempt.url());
                return attempt.error(err);
            }
            if let Some(origin) = attempt.previous().first() {
                if origin.scheme() == "https" && attempt.url().scheme() != "https" {
                    tracing::warn!("video: blocked HTTPS-to-HTTP redirect from {origin} to {}", attempt.url());
                    return attempt.error("refusing HTTPS-to-HTTP media redirect");
                }
                if origin.host_str().is_some_and(is_trusted_steam_cdn_host)
                    && !attempt.url().host_str().is_some_and(is_trusted_steam_cdn_host)
                {
                    tracing::warn!("video: blocked redirect off Steam CDN from {origin} to {}", attempt.url());
                    return attempt.error("refusing redirect off Steam CDN");
                }
            }
            attempt.follow()
        });
        let trusted_redirect = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 5 {
                tracing::warn!("video: blocked Steam CDN redirect (too many redirects) to {}", attempt.url());
                return attempt.error("too many redirects");
            }
            if let Err(err) = validate_media_url(attempt.url()) {
                tracing::warn!("video: blocked Steam CDN redirect to {}: {err}", attempt.url());
                return attempt.error(err);
            }
            if !is_trusted_https_steam_cdn_url(attempt.url()) {
                tracing::warn!("video: blocked redirect off trusted HTTPS Steam CDN to {}", attempt.url());
                return attempt.error("refusing redirect off trusted HTTPS Steam CDN");
            }
            attempt.follow()
        });
        let public = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(15))
            .redirect(public_redirect)
            .dns_resolver(Arc::new(PublicDnsResolver))
            .build()
            .unwrap_or_default();
        let trusted_https = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(15))
            .https_only(true)
            .redirect(trusted_redirect)
            .dns_resolver(Arc::new(TrustedSteamCdnDnsResolver))
            .build()
            .unwrap_or_default();
        Self::Generic { public, trusted_https }
    }

    fn build_steam_startup_mp4(raw: &str) -> Result<Self, String> {
        let (_url, anchor) = SteamStartupAnchor::parse(raw, SteamStartupMedia::Mp4)
            .map_err(str::to_string)?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(15))
            .https_only(true)
            .no_proxy()
            .redirect(anchor.redirect_policy())
            .dns_resolver(Arc::new(TrustedSteamCdnDnsResolver))
            .build()
            .map_err(|_| "Steam startup MP4 HTTPS client unavailable".to_string())?;
        Ok(Self::SteamStartupMp4 { client, anchor })
    }

    fn for_url(&self, url: &reqwest::Url) -> &reqwest::Client {
        match self {
            Self::Generic { public, trusted_https } => {
                if is_trusted_https_steam_cdn_url(url) {
                    trusted_https
                } else {
                    public
                }
            }
            Self::SteamStartupMp4 { client, .. } => client,
        }
    }

    fn steam_startup_anchor(&self) -> Option<&SteamStartupAnchor> {
        match self {
            Self::Generic { .. } => None,
            Self::SteamStartupMp4 { anchor, .. } => Some(anchor),
        }
    }
}

/// Parse `Content-Range: bytes <start>-<end>/<total>` into `(start, end, total)`.
fn parse_content_range(header: &str) -> Option<(u64, u64, u64)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (span, total) = rest.split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let (s, e, t) = (start.trim().parse::<u64>().ok()?, end.trim().parse::<u64>().ok()?, total.trim().parse::<u64>().ok()?);
    (s <= e && e < t).then_some((s, e, t))
}

/// One request (optionally a byte range), retried. Returns the body and the
/// full size when the server answered with a range.
async fn fetch(
    http: &HttpClients,
    sh: &Shared,
    url: &str,
    range: Option<(u64, u64)>,
    require_partial: bool,
    enforce_public_ip: bool,
) -> Result<(Vec<u8>, Option<u64>), String> {
    let parsed = if let Some(anchor) = http.steam_startup_anchor() {
        let expected = steam_startup_source_url(url, SteamStartupMedia::Mp4)
            .map_err(str::to_string)?;
        if !steam_startup_same_item(expected.as_str(), anchor.key(), SteamStartupMedia::Mp4) {
            tracing::warn!("video: blocked mismatched Steam startup MP4 URL {url}");
            return Err("Rejected Steam startup MP4 URL".into());
        }
        expected
    } else {
        let parsed = reqwest::Url::parse(url).map_err(|e| e.to_string())?;
        if enforce_public_ip {
            if let Err(err) = validate_media_url(&parsed) {
                tracing::warn!("video: blocked media URL {url}: {err}");
                return Err(err);
            }
        }
        parsed
    };
    let client = http.for_url(&parsed);
    let mut last = String::new();
    for attempt in 0..4u32 {
        if sh.stopped() {
            return Err("stopped".into());
        }
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(400 << attempt)).await;
        }
        let mut req = client.get(parsed.clone());
        if let Some((a, b)) = range {
            req = req.header(reqwest::header::RANGE, format!("bytes={a}-{b}"));
        }
        match req.send().await.and_then(|r| r.error_for_status()) {
            Ok(mut r) => {
                if let Some(anchor) = http.steam_startup_anchor() {
                    if let Err(err) =
                        anchor.verify_final_response(r.status(), r.url(), r.remote_addr())
                    {
                        tracing::warn!(
                            "video: {err} (final_url={}, remote={:?})",
                            r.url(),
                            r.remote_addr()
                        );
                        return Err(err.into());
                    }
                } else if enforce_public_ip
                    && r.remote_addr().is_some_and(|a| {
                        if is_trusted_https_steam_cdn_url(r.url()) {
                            !is_allowed_trusted_cdn_ip(a.ip())
                        } else {
                            !is_public_ip(a.ip())
                        }
                    })
                {
                    if let Some(addr) = r.remote_addr() {
                        tracing::warn!("video: blocked response from non-public IP {addr} for {url}");
                    }
                    return Err("blocked non-public media host".into());
                }
                let is_partial = r.status() == reqwest::StatusCode::PARTIAL_CONTENT;
                if require_partial && !is_partial {
                    return Err("expected 206 Partial Content for range request".into());
                }
                let (total, max_body) = if is_partial {
                    let cr = r
                        .headers()
                        .get(reqwest::header::CONTENT_RANGE)
                        .and_then(|v| v.to_str().ok())
                        .and_then(parse_content_range)
                        .ok_or_else(|| "invalid Content-Range header".to_string())?;
                    if cr.2 > MAX_MEDIA_BYTES as u64 {
                        return Err("Content-Range total exceeds 256 MiB limit".into());
                    }
                    if let Some((a, b)) = range {
                        let expected_end = b.min(cr.2.saturating_sub(1));
                        if cr.0 != a || cr.1 != expected_end {
                            return Err("Content-Range does not match requested byte range".into());
                        }
                    }
                    let expected_len = (cr.1 - cr.0 + 1) as usize;
                    (Some(cr.2), expected_len.min(MAX_MEDIA_BYTES))
                } else {
                    (None, MAX_MEDIA_BYTES)
                };
                if r.content_length().is_some_and(|n| n > max_body as u64) {
                    return Err("video response exceeds allowed byte limit".into());
                }
                let mut body = Vec::new();
                loop {
                    match r.chunk().await {
                        Ok(Some(chunk)) => {
                            if body.len().saturating_add(chunk.len()) > max_body {
                                return Err("video response exceeds allowed byte limit".into());
                            }
                            body.extend_from_slice(&chunk);
                        }
                        Ok(None) => {
                            if is_partial && body.len() != max_body {
                                return Err("truncated range response".into());
                            }
                            return Ok((body, total));
                        }
                        Err(e) => {
                            last = e.to_string();
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                if http.steam_startup_anchor().is_some() && e.is_redirect() {
                    return Err(e.to_string());
                }
                last = e.to_string();
            }
        }
    }
    Err(last)
}

/// A whole file: the first part tells the size, the rest come in parallel.
async fn get(http: HttpClients, sh: Arc<Shared>, url: String) -> Result<Vec<u8>, String> {
    get_with_policy(http, sh, url, true).await
}

async fn get_with_policy(http: HttpClients, sh: Arc<Shared>, url: String, enforce_public_ip: bool) -> Result<Vec<u8>, String> {
    let started = Instant::now();
    let (mut body, total) = fetch(&http, &sh, &url, Some((0, PART - 1)), false, enforce_public_ip).await?;
    if let Some(total) = total.filter(|t| *t > PART) {
        if total > MAX_MEDIA_BYTES as u64 {
            return Err("Content-Range total exceeds 256 MiB limit".into());
        }
        let sem = Arc::new(tokio::sync::Semaphore::new(MAX_RANGE_CONCURRENCY));
        let mut parts = Vec::new();
        let mut a = PART;
        while a < total {
            let b = (a + PART).min(total) - 1;
            let (h, s, u, sem) = (http.clone(), sh.clone(), url.clone(), sem.clone());
            parts.push(CancelOnDrop(tokio::spawn(async move {
                let _permit = sem.acquire_owned().await.map_err(|e| e.to_string())?;
                fetch(&h, &s, &u, Some((a, b)), true, enforce_public_ip).await.map(|r| r.0)
            })));
            a = b + 1;
        }
        body.reserve((total as usize).saturating_sub(body.len()).min(MAX_MEDIA_BYTES));
        for mut part in parts {
            let chunk = (&mut part.0).await.map_err(|e| e.to_string())??;
            if body.len().saturating_add(chunk.len()) > MAX_MEDIA_BYTES {
                return Err("video response exceeds 256 MiB limit".into());
            }
            body.extend(chunk);
        }
    }
    tracing::debug!("video: {} bytes in {:?}: {url}", body.len(), started.elapsed());
    Ok(body)
}

async fn text(http: &HttpClients, sh: &Arc<Shared>, url: &str) -> Result<String, String> {
    get(http.clone(), sh.clone(), url.to_string()).await.map(|b| String::from_utf8_lossy(&b).into_owned())
}

async fn media_plan(http: &HttpClients, sh: &Arc<Shared>, url: &str) -> Result<Plan, String> {
    Ok(Plan::from_media(hls::parse_media(&text(http, sh, url).await?, url)))
}

/// Load the playlists, then keep the next stretch of segments downloaded.
async fn download(sh: Arc<Shared>, source: Source) {
    // One client pair for all players: later trailers reuse warm connections.
    static HTTP: std::sync::OnceLock<HttpClients> = std::sync::OnceLock::new();
    let http = match &source {
        Source::SteamMp4(raw) => match HttpClients::build_steam_startup_mp4(raw) {
            Ok(http) => http,
            Err(e) => {
                if !sh.stopped() {
                    sh.fail(e);
                }
                return;
            }
        },
        _ => HTTP.get_or_init(HttpClients::build).clone(),
    };
    if let Err(e) = load(&http, &sh, &source).await {
        if !sh.stopped() {
            sh.fail(e);
        }
        return;
    }
    let mut inflight = tokio::task::JoinSet::new();
    let mut busy: HashMap<String, tokio::task::AbortHandle> = HashMap::new();
    let mut rejected = None;
    while !sh.stopped() {
        // Quality switch.
        let switch = {
            let st = sh.lock();
            // Automatic quality only goes up (e.g. for full screen): going
            // back down would rebuffer for nothing.
            let want = st.manual.unwrap_or_else(|| pick_variant(&st.variants, st.width).max(st.variant)).min(st.variants.len().saturating_sub(1));
            // Continue serving the current stream after a failed switch. Retry on a new selection.
            let request = (want, st.manual);
            if rejected != Some(request) {
                rejected = None;
            }
            (!st.variants.is_empty() && want != st.variant && rejected.is_none()).then(|| (request, st.variants[want].url.clone()))
        };
        if let Some(((i, manual), url)) = switch {
            match media_plan(&http, &sh, &url).await.and_then(Plan::require_video) {
                Ok(plan) => {
                    let mut st = sh.lock();
                    if st.manual != manual || sh.stopped() {
                        continue;
                    }
                    let old: Vec<String> = st.video.iter().flat_map(|p| p.segs.iter().map(|s| s.url.clone()).chain(p.init.clone())).collect();
                    for u in old {
                        st.cache.remove(&u);
                    }
                    st.video = Some(Arc::new(plan));
                    st.variant = i;
                    let at = st.clock;
                    st.restart(at);
                    sh.epoch.store(st.epoch, Ordering::Relaxed);
                    drop(st);
                    sh.notify();
                }
                Err(e) => {
                    rejected = Some((i, manual));
                    tracing::warn!("video: quality switch: {e}");
                }
            }
            continue;
        }

        // What to fetch next, and what to keep.
        let (todo, keep) = {
            let st = sh.lock();
            let pos = st.clock.max(st.target.min(st.clock + AHEAD));
            let mut todo: Vec<(f64, String)> = Vec::new();
            let mut keep: HashSet<String> = HashSet::new();
            for plan in [&st.video, &st.audio_plan].into_iter().flatten() {
                if let Some(i) = &plan.init {
                    keep.insert(i.clone());
                    if !st.cache.contains_key(i) {
                        todo.push((-1.0, i.clone()));
                    }
                }
                let i0 = plan.index_at(pos);
                if let Some(prev) = i0.checked_sub(1).and_then(|i| plan.segs.get(i)) {
                    keep.insert(prev.url.clone());
                }
                for s in plan.segs.iter().skip(i0) {
                    if s.start > pos + AHEAD && keep.len() > 3 {
                        break;
                    }
                    keep.insert(s.url.clone());
                    if !st.cache.contains_key(&s.url) {
                        todo.push((s.start, s.url.clone()));
                    }
                }
            }
            todo.sort_by(|a, b| a.0.total_cmp(&b.0));
            todo.dedup_by(|a, b| a.1 == b.1);
            (todo, keep)
        };
        sh.lock().cache.retain(|k, _| keep.contains(k));
        // Drop downloads nobody needs any more (after a seek), start new ones.
        busy.retain(|u, h| {
            let k = keep.contains(u);
            if !k {
                h.abort();
            }
            k
        });
        let free = PARALLEL.saturating_sub(busy.len());
        let start: Vec<String> = todo.into_iter().map(|(_, u)| u).filter(|u| !busy.contains_key(u)).take(free).collect();
        for url in start {
            let (h, s, u) = (http.clone(), sh.clone(), url.clone());
            let handle = inflight.spawn(async move {
                let r = get(h, s, u.clone()).await;
                (u, r)
            });
            busy.insert(url, handle);
        }
        if inflight.is_empty() {
            tokio::time::sleep(Duration::from_millis(200)).await;
            continue;
        }
        let Ok(Some(result)) = tokio::time::timeout(Duration::from_millis(250), inflight.join_next_with_id()).await else { continue };
        let (id, (url, r)) = match result {
            Ok(value) => value,
            Err(e) => {
                if busy.values().any(|h| h.id() == e.id()) {
                    return sh.fail(i18n::t!("The video download was interrupted."));
                }
                continue;
            }
        };
        // An obsolete task can finish after a seek, even for a newly requested URL.
        if busy.get(&url).is_none_or(|h| h.id() != id) {
            continue;
        }
        busy.remove(&url);
        let mut st = sh.lock();
        match r {
            Ok(bytes) => {
                st.cache.insert(url, Arc::new(bytes));
            }
            Err(_) if !sh.stopped() => {
                drop(st);
                return sh.fail(i18n::t!("The video download was interrupted."));
            }
            Err(_) => {}
        }
        drop(st);
        sh.notify();
        sh.repaint();
    }
}

async fn load(http: &HttpClients, sh: &Arc<Shared>, source: &Source) -> Result<(), String> {
    let (video, audio, variants, variant) = match source {
        Source::Webm(_) => return Err("WebM cannot be loaded as an MP4/HLS media plan".into()),
        Source::Mp4(url) => {
            let plan = Arc::new(Plan { init: None, segs: vec![Seg { url: url.clone(), start: 0.0, dur: 0.0 }], single: true });
            (plan.clone(), Some(plan), Vec::new(), 0)
        }
        Source::SteamMp4(url) => {
            let validated = steam_startup_source_url(url, SteamStartupMedia::Mp4)
                .map_err(str::to_string)?;
            let Some(anchor) = http.steam_startup_anchor() else {
                return Err("Steam startup MP4 requires an anchored HTTPS client".into());
            };
            if !steam_startup_same_item(validated.as_str(), anchor.key(), SteamStartupMedia::Mp4) {
                return Err("Rejected Steam startup MP4 URL".into());
            }
            let plan = Arc::new(Plan {
                init: None,
                segs: vec![Seg { url: validated.as_str().to_owned(), start: 0.0, dur: 0.0 }],
                single: true,
            });
            (plan.clone(), Some(plan), Vec::new(), 0)
        }
        Source::Hls(url) => {
            let body = text(http, sh, url).await?;
            if hls::is_master(&body) {
                let variants = hls::parse_master(&body, url);
                if variants.is_empty() {
                    return Err("empty playlist".into());
                }
                let i = {
                    let st = sh.lock();
                    st.manual.unwrap_or_else(|| pick_variant(&variants, st.width)).min(variants.len() - 1)
                };
                let (video, audio) = tokio::join!(media_plan(http, sh, &variants[i].url), async {
                    match &variants[i].audio {
                        Some(a) => Some(media_plan(http, sh, a).await),
                        None => None,
                    }
                });
                let video = video?.require_video()?;
                let audio = audio.transpose()?.filter(|p| !p.segs.is_empty()).map(Arc::new);
                let video = Arc::new(video);
                let audio = audio.or_else(|| Some(video.clone()));
                (video, audio, variants, i)
            } else {
                let plan = Arc::new(Plan::from_media(hls::parse_media(&body, url)).require_video()?);
                (plan.clone(), Some(plan), Vec::new(), 0)
            }
        }
    };
    let mut st = sh.lock();
    if !video.single {
        st.duration = video.end();
    }
    st.video = Some(video);
    st.audio_plan = audio;
    st.variants = variants;
    st.variant = variant;
    st.ready = true;
    drop(st);
    sh.notify();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn w52_local_eos_waits_for_presented_picture_and_its_actual_end() {
        // A single, paused frame has already drained the entire bitstream;
        // neither that nor the decoder's upload alone implies a played end.
        let end = Some(3.001);
        assert!(!local_end_due(false,true,false,3.001,end));
        assert!(!local_end_due(true,false,false,3.001,end));
        assert!(!local_end_due(true,true,true,3.001,end));
        assert!(!local_end_due(true,true,false,3.000_999,end));
        assert!(local_end_due(true,true,false,3.001,end));
        assert!(!local_end_due(true,true,false,3.001,None));
        assert!(!local_end_due(true,true,false,f64::NAN,end));
        assert!((local_seek_target(0.030,0.032).unwrap()-0.030).abs()<1e-12);
        assert!((local_seek_target(0.032,0.032).unwrap()-0.031_999).abs()<1e-12);
        assert_eq!(local_seek_target(f64::NAN,0.032),None);
        let sh=test_shared();
        let mut state=sh.lock();
        state.local_frame_end=end;
        state.video_eos=true;
        state.restart(0.0);
        assert_eq!(state.local_frame_end,None);
        assert!(!state.video_eos);
    }

    fn test_shared() -> Arc<Shared> {
        let now = Instant::now();
        let st = St {
            epoch: 0,
            target: 0.0,
            ready: false,
            video: None,
            audio_plan: None,
            duration: 0.0,
            variants: Vec::new(),
            variant: 0,
            manual: None,
            width: 1280,
            cache: HashMap::new(),
            frames: VecDeque::new(),
            free_px: Vec::new(),
            has_frame: false,
            video_eos: false,
            local_frame_end: None,
            local_seek_end: None,
            local_index_tail: None,
            audio: Audio::Pending,
            audio_eos: false,
            clock: 0.0,
            clock_at: now,
            running: false,
            paused: true,
            auto_paused: false,
            last_poll: now,
            volume: 0.7,
            muted: false,
            looping: false,
            error: None,
        };
        Arc::new(Shared {
            m: Mutex::new(st),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            ctx: egui::Context::default(),
            local: None,
        })
    }

    #[test]
    fn empty_decode_cannot_loop_or_report_success() {
        let sh = test_shared();
        let mut player = Player {
            webm: false,
            sh: sh.clone(), download: None, tex: None, shown_epoch: u64::MAX, shown_pts: 0.0, local_sequence: 0, pos: 0.0,
            status: Status::Loading, ended_flag: false, fullscreen: false, ui: Default::default(),
        };
        {
            let mut st = sh.lock();
            st.ready = true;
            st.looping = true;
            st.audio = Audio::Off;
            st.video_eos = true;
        }
        player.poll(&sh.ctx);
        assert_eq!(player.status(), Status::Failed);
        assert!(player.error().is_some());
        assert!(!player.take_ended());
        assert!(sh.stopped());
        assert_eq!(sh.epoch(), 0);
    }

    #[test]
    fn requires_media_segments_not_just_an_init_map() {
        let parse = |body| Plan::from_media(hls::parse_media(body, "https://example.invalid/v.m3u8")).require_video();
        assert!(parse("#EXTM3U\n#EXT-X-ENDLIST").is_err());
        assert!(parse("#EXTM3U\n#EXT-X-MAP:URI=\"init.mp4\"").is_err());
        assert!(parse("#EXTM3U\n#EXTINF:2,\na.m4s").is_ok());
    }

    #[tokio::test]
    async fn content_range_underflow_and_limit() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = std::thread::spawn(move || {
            for _ in 0..4 {
                let (mut sock, _) = listener.accept().unwrap();
                let mut req = [0u8; 2048];
                let n = sock.read(&mut req).unwrap_or(0);
                let req_s = String::from_utf8_lossy(&req[..n]);
                let first_line = req_s.lines().next().unwrap_or("");
                if first_line.contains("/huge") {
                    let hdr = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/300000000\r\nContent-Length: 4\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes());
                    let _ = sock.write_all(b"abcd");
                } else if first_line.contains("/malformed") {
                    let hdr = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-499999/450000\r\nContent-Length: 500000\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes());
                    let _ = sock.write_all(&vec![b'a'; 500_000]);
                } else if req_s.to_ascii_lowercase().contains("range: bytes=0-") {
                    let hdr = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-393215/450000\r\nContent-Length: 393216\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes());
                    let _ = sock.write_all(&vec![b'a'; 393_216]);
                } else {
                    let hdr = "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 393216-449999/450000\r\nContent-Length: 56784\r\nConnection: close\r\n\r\n";
                    let _ = sock.write_all(hdr.as_bytes());
                    let _ = sock.write_all(&vec![b'b'; 56_784]);
                }
            }
        });

        let raw = reqwest::Client::new();
        let http = HttpClients::Generic { public: raw.clone(), trusted_https: raw };
        let sh = test_shared();
        // Production get() must reject loopback URLs (SSRF).
        let ssrf = get(http.clone(), sh.clone(), format!("http://{addr}/ok")).await;
        assert!(ssrf.is_err(), "loopback media URL must be rejected");

        // Valid multi-part range download assembles exact bytes.
        let ok = get_with_policy(http.clone(), sh.clone(), format!("http://{addr}/ok"), false).await.unwrap();
        assert_eq!(ok.len(), 450_000);

        // Malformed Content-Range (end >= total) must be rejected cleanly.
        let bad = get_with_policy(http.clone(), sh.clone(), format!("http://{addr}/malformed"), false).await;
        assert!(bad.is_err(), "malformed Content-Range must be rejected");

        // total > 256 MiB must fail cleanly.
        let huge = get_with_policy(http, sh, format!("http://{addr}/huge"), false).await;
        assert!(huge.is_err(), "Content-Range total > 256 MiB must be rejected");
        srv.join().unwrap();
    }

    #[test]
    fn trusted_https_steam_cdn_media_policy() {
        for trusted in [
            "https://video.fastly.steamstatic.com/store_trailers/1/hls_master.m3u8",
            "https://video.fastly.steamstatic.com:443/store_trailers/1/hls_master.m3u8",
            "https://video.akamai.steamstatic.com/store_trailers/1/hls_master.m3u8",
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/440/movie.mp4",
            "https://steamvideo-a.akamaihd.net/store_trailers/1/movie.mp4",
            "https://media.steampowered.com/apps/440/movie.mp4",
        ] {
            let url = reqwest::Url::parse(trusted).unwrap();
            assert!(is_trusted_https_steam_cdn_url(&url), "expected trusted HTTPS Steam CDN: {trusted}");
        }
        for untrusted in [
            "http://video.fastly.steamstatic.com/store_trailers/1/hls_master.m3u8",
            "https://video.fastly.steamstatic.com:8443/store_trailers/1/hls_master.m3u8",
            "https://evil-steamstatic.com/movie.mp4",
            "https://198.18.0.1/movie.mp4",
            "https://127.0.0.1/movie.mp4",
        ] {
            let url = reqwest::Url::parse(untrusted).unwrap();
            assert!(!is_trusted_https_steam_cdn_url(&url), "must not treat as trusted HTTPS Steam CDN: {untrusted}");
        }
        assert!(!is_trusted_steam_cdn_host("foo..steamstatic.com"));
        for allowed_ip in ["1.1.1.1", "198.18.0.1", "100.64.0.1", "10.0.0.1", "192.168.1.1", "fc00::1", "fd12::1"] {
            let ip: std::net::IpAddr = allowed_ip.parse().unwrap();
            assert!(is_allowed_trusted_cdn_ip(ip), "expected allowed trusted CDN IP: {allowed_ip}");
        }
        for blocked_ip in ["127.0.0.1", "::1", "::ffff:127.0.0.1", "169.254.169.254", "fe80::1", "0.0.0.0", "::", "224.0.0.1", "255.255.255.255"] {
            let ip: std::net::IpAddr = blocked_ip.parse().unwrap();
            assert!(!is_allowed_trusted_cdn_ip(ip), "must reject disallowed trusted CDN IP: {blocked_ip}");
        }
        assert!(resolve_public_addrs("198.18.0.1").is_err());
        assert!(resolve_trusted_cdn_addrs("198.18.0.1").is_err());
        assert!(resolve_trusted_cdn_addrs("127.0.0.1").is_err());
    }

    #[test]
    fn w53_steam_startup_mp4_anchored_item_redirect_and_final_receipt() {
        let cdn_akamai = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/7/hero_1-a.mp4";
        let shared_akamai = "https://shared.akamai.steamstatic.com/community_assets/images/items/7/hero_1-a.mp4";
        let shared_fastly = "https://shared.fastly.steamstatic.com/community_assets/images/items/7/hero_1-a.mp4";

        for valid in [cdn_akamai, shared_akamai, shared_fastly] {
            let src = Source::steam_mp4(valid).expect("canonical Steam startup MP4 must be admitted");
            assert_eq!(src, Source::SteamMp4(valid.to_owned()));
            assert_eq!(src.url(), valid);
            let (parsed, anchor) = SteamStartupAnchor::parse(valid, SteamStartupMedia::Mp4).unwrap();
            assert_eq!(parsed.as_str(), valid);
            assert_eq!(anchor.key(), "7/hero_1-a.mp4");
        }

        let overlong_file = format!(
            "https://shared.fastly.steamstatic.com/community_assets/images/items/7/{}.mp4",
            "a".repeat(252)
        );
        for bad in [
            shared_fastly.replace("https:", "http:"),
            shared_fastly.replace(".com/", ".com:8443/"),
            shared_fastly.replace(".com/", ".com:443/"),
            shared_fastly.replace(".com/", ".com.example/"),
            shared_fastly.replace("shared.fastly.steamstatic.com", "video.fastly.steamstatic.com"),
            shared_fastly.replace("shared.fastly.steamstatic.com", "media.steampowered.com"),
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/7/hero_1-a.mp4".into(),
            "https://cdn.akamai.steamstatic.com/community_assets/images/items/7/hero_1-a.mp4".into(),
            "https://shared.fastly.steamstatic.com/steamcommunity/public/images/items/7/hero_1-a.mp4".into(),
            shared_fastly.replace("https://", "https://a:b@"),
            shared_fastly.replace("https://", "https://@"),
            shared_fastly.replace("/7/", "/0/"),
            shared_fastly.replace("/7/", "/07/"),
            shared_fastly.replace("/7/", "/6/../7/"),
            shared_fastly.replace("/7/", "/7/%2e%2e/7/"),
            shared_fastly.replace("/7/", "/7/%2F"),
            shared_fastly.replace("hero_1-a.mp4", "sub/hero_1-a.mp4"),
            shared_fastly.replace("hero_1-a.mp4", ".mp4"),
            shared_fastly.replace(".mp4", ".webm"),
            shared_fastly.replace(".mp4", ".MP4"),
            format!("{shared_fastly}?key=1"),
            format!("{shared_fastly}?"),
            format!("{shared_fastly}?x=.mp4"),
            format!("{shared_fastly}#clip"),
            format!("{shared_fastly}/"),
            format!("{shared_fastly}/extra"),
            overlong_file,
            "file:///x.mp4".into(),
            "https://127.0.0.1/community_assets/images/items/7/hero_1-a.mp4".into(),
        ] {
            assert!(Source::steam_mp4(&bad).is_err(), "must reject invalid startup MP4: {bad}");
        }

        let (_url, anchor) = SteamStartupAnchor::parse(cdn_akamai, SteamStartupMedia::Mp4).unwrap();
        // Same canonical item across sanctioned host aliases is allowed within the hop bound.
        for alias in [cdn_akamai, shared_akamai, shared_fastly] {
            let target = reqwest::Url::parse(alias).unwrap();
            assert!(anchor.allow_redirect(1, &target), "hop 1 alias must be allowed: {alias}");
            assert!(anchor.allow_redirect(2, &target), "hop 2 alias must be allowed: {alias}");
            assert!(!anchor.allow_redirect(3, &target), "hop 3 must exceed redirect bound: {alias}");
        }
        // Redirects to another AppID, filename, path, query, fragment, container, host, port or scheme fail closed.
        for blocked_redirect in [
            shared_fastly.replace("/7/", "/8/"),
            shared_fastly.replace("hero_1-a.mp4", "other.mp4"),
            shared_fastly.replace("hero_1-a.mp4", "HERO_1-A.mp4"),
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/7/hero_1-a.mp4".into(),
            "https://cdn.akamai.steamstatic.com/community_assets/images/items/7/hero_1-a.mp4".into(),
            "https://shared.fastly.steamstatic.com/steamcommunity/public/images/items/7/hero_1-a.mp4".into(),
            "https://video.fastly.steamstatic.com/community_assets/images/items/7/hero_1-a.mp4".into(),
            shared_fastly.replace(".mp4", ".webm"),
            format!("{shared_fastly}?v=2"),
            format!("{shared_fastly}?"),
            format!("{shared_fastly}?x=.mp4"),
            format!("{shared_fastly}#t=1"),
            format!("{shared_fastly}/extra"),
            shared_fastly.replace("https:", "http:"),
            shared_fastly.replace(".com/", ".com:8443/"),
            shared_fastly.replace("https://", "https://user@"),
            shared_fastly.replace(".com/", ".com.example/"),
            "https://127.0.0.1/community_assets/images/items/7/hero_1-a.mp4".into(),
            "https://169.254.169.254/community_assets/images/items/7/hero_1-a.mp4".into(),
        ] {
            let target = reqwest::Url::parse(&blocked_redirect).unwrap();
            assert!(!anchor.allow_redirect(1, &target), "must block redirect: {blocked_redirect}");
        }

        // Final response receipt checks status, canonical URL identity, and allowed peer IP.
        let ok_public: std::net::SocketAddr = "1.1.1.1:443".parse().unwrap();
        let ok_tun: std::net::SocketAddr = "198.18.0.1:443".parse().unwrap();
        let ok_tun_v6: std::net::SocketAddr = "[fc00::1]:443".parse().unwrap();
        for final_alias in [cdn_akamai, shared_akamai, shared_fastly] {
            let final_url = reqwest::Url::parse(final_alias).unwrap();
            for status in [reqwest::StatusCode::OK, reqwest::StatusCode::PARTIAL_CONTENT] {
                for addr in [ok_public, ok_tun, ok_tun_v6] {
                    assert!(
                        anchor.verify_final_response(status, &final_url, Some(addr)).is_ok(),
                        "expected valid final receipt for {status} {final_alias} @ {addr}"
                    );
                }
            }
        }
        let valid_final = reqwest::Url::parse(shared_fastly).unwrap();
        for bad_status in [
            reqwest::StatusCode::NO_CONTENT,
            reqwest::StatusCode::FOUND,
            reqwest::StatusCode::FORBIDDEN,
        ] {
            assert!(anchor.verify_final_response(bad_status, &valid_final, Some(ok_public)).is_err());
        }
        assert!(anchor.verify_final_response(reqwest::StatusCode::OK, &valid_final, None).is_err());
        for bad_ip in [
            "127.0.0.1:443",
            "[::1]:443",
            "[::ffff:127.0.0.1]:443",
            "169.254.169.254:443",
            "[fe80::1]:443",
            "0.0.0.0:443",
        ] {
            let addr: std::net::SocketAddr = bad_ip.parse().unwrap();
            assert!(
                anchor.verify_final_response(reqwest::StatusCode::OK, &valid_final, Some(addr)).is_err(),
                "must reject disallowed remote IP: {bad_ip}"
            );
        }
        for mismatched_final in [
            shared_fastly.replace("/7/", "/8/"),
            shared_fastly.replace("hero_1-a.mp4", "other.mp4"),
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/7/hero_1-a.mp4".into(),
            "https://video.fastly.steamstatic.com/community_assets/images/items/7/hero_1-a.mp4".into(),
            format!("{shared_fastly}?override=1"),
            format!("{shared_fastly}#frag"),
            shared_fastly.replace(".mp4", ".webm"),
        ] {
            let url = reqwest::Url::parse(&mismatched_final).unwrap();
            assert!(
                anchor.verify_final_response(reqwest::StatusCode::OK, &url, Some(ok_public)).is_err(),
                "must reject mismatched final response URL: {mismatched_final}"
            );
        }
    }

    #[tokio::test]
    async fn w53_steam_startup_mp4_route_fails_closed_without_touching_generic_mp4() {
        let valid_mp4 = "https://cdn.akamai.steamstatic.com/steamcommunity/public/images/items/10/owned.mp4";
        let other_app_mp4 = "https://shared.fastly.steamstatic.com/community_assets/images/items/11/owned.mp4";
        let other_item_mp4 = "https://shared.fastly.steamstatic.com/community_assets/images/items/10/other.mp4";
        let trailer_mp4 = "https://video.fastly.steamstatic.com/store_trailers/1/movie.mp4";

        // Direct construction of an invalid SteamMp4 or Webm source fails closed in Player::new.
        let rt = tokio::runtime::Handle::current();
        let ctx = egui::Context::default();
        let mut bad_mp4 = Player::new(&rt, &ctx, Source::SteamMp4(trailer_mp4.into()), Options::default());
        bad_mp4.poll(&ctx);
        assert_eq!(bad_mp4.status(), Status::Failed);
        assert!(bad_mp4.error().is_some());

        let mut bad_webm = Player::new(&rt, &ctx, Source::Webm(valid_mp4.into()), Options::default());
        bad_webm.poll(&ctx);
        assert_eq!(bad_webm.status(), Status::Failed);
        assert!(bad_webm.error().is_some());

        // SteamMp4 refuses the generic HttpClients pair, while generic MP4 trailers remain unaffected.
        let generic_http = HttpClients::build();
        let sh_generic = test_shared();
        assert!(load(&generic_http, &sh_generic, &Source::SteamMp4(valid_mp4.into())).await.is_err());
        assert!(load(&generic_http, &sh_generic, &Source::Mp4(trailer_mp4.into())).await.is_ok());
        assert_eq!(sh_generic.lock().video.as_ref().unwrap().segs[0].url, trailer_mp4);

        // Anchored SteamMp4 client loads only its anchored canonical item and rejects mismatched URLs before any GET.
        let anchored_http = HttpClients::build_steam_startup_mp4(valid_mp4).unwrap();
        let sh_anchored = test_shared();
        assert!(load(&anchored_http, &sh_anchored, &Source::SteamMp4(valid_mp4.into())).await.is_ok());
        assert_eq!(sh_anchored.lock().video.as_ref().unwrap().segs[0].url, valid_mp4);
        assert!(load(&anchored_http, &sh_anchored, &Source::SteamMp4(other_app_mp4.into())).await.is_err());
        assert!(fetch(&anchored_http, &sh_anchored, other_app_mp4, None, false, true).await.is_err());
        assert!(fetch(&anchored_http, &sh_anchored, other_item_mp4, None, false, true).await.is_err());
        assert!(fetch(&anchored_http, &sh_anchored, &format!("{valid_mp4}?x=1"), None, false, true).await.is_err());

        // Exercise the actual reqwest::redirect::Policy closure offline against local 302 targets.
        let (_url, anchor) = SteamStartupAnchor::parse(valid_mp4, SteamStartupMedia::Mp4).unwrap();
        let blocked_targets = [
            other_app_mp4.to_owned(),
            other_item_mp4.to_owned(),
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/10/owned.mp4".into(),
            format!("{valid_mp4}?override=1"),
            "http://shared.fastly.steamstatic.com/community_assets/images/items/10/owned.mp4".into(),
        ];
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let count = blocked_targets.len();
        let targets_srv = blocked_targets.clone();
        let srv = std::thread::spawn(move || {
            for target in targets_srv {
                let (mut sock, _) = listener.accept().unwrap();
                let mut req = [0u8; 1024];
                let _ = sock.read(&mut req);
                let resp = format!(
                    "HTTP/1.1 302 Found\r\nLocation: {target}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = sock.write_all(resp.as_bytes());
            }
        });
        let policy_client = reqwest::Client::builder()
            .no_proxy()
            .redirect(anchor.redirect_policy())
            .build()
            .unwrap();
        for i in 0..count {
            let err = policy_client
                .get(format!("http://{addr}/step-{i}"))
                .send()
                .await
                .unwrap_err();
            assert!(err.is_redirect(), "blocked startup MP4 redirect must fail policy, got {err}");
        }
        tokio::task::spawn_blocking(move || srv.join().unwrap()).await.unwrap();
    }
}
