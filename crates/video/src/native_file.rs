//! An owner-authorized, pinned file. Verify the exact bytes before demuxing
//! and pass only bounded memory packets to the private in-process worker.
use crate::{mp4, Options, Player, Shared, MAX_MEDIA_BYTES};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicUsize, AtomicU64, Ordering}};
use std::time::{Duration, Instant};

mod matroska;

pub const LOCAL_MAX_BYTES: u64 = MAX_MEDIA_BYTES as u64;
/// Logical source/verification work limit, not an allocation allowance.
/// Managed selection retains at most 96 MiB of packets; legacy image limit
/// and remote media limits remain unchanged.
pub const LOCAL_MANAGED_MAX_FILE_BYTES: u64 = 16 * 1024 * 1024 * 1024;

const VISIBILITY_LEASE: Duration = Duration::from_millis(900);
// A dropped view may outlive its UI owner on a worker thread. Retain its
// actual OS joins here until they are finished, so a new lease cannot race
// the tail of a detached worker (or claim a timed-out worker released).
struct Admission {
    busy: bool,
    retired: Vec<std::thread::JoinHandle<()>>,
}
static ADMISSION: Mutex<Admission> = Mutex::new(Admission { busy: false, retired: Vec::new() });

/// Caller provides the exact open regular file and a content verification
/// closure that checks the owner-authorized publication digest. The source
/// cannot ask the decoder to open another path, URL or reference.
pub struct LocalFile {
    file: File,
    len: u64,
    ticket: u64,
    verify: Verification,
    selection: Option<SelectionBounds>,
}

enum Verification {
    Image(Box<dyn FnOnce(&[u8]) -> bool + Send>),
    Managed { whole: bool, seal: FileSeal, verify: Box<dyn FnOnce(&mut dyn Read) -> bool + Send> },
}
#[derive(PartialEq, Eq)]
struct FileSeal {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, u32, u32, u32, i64, i64, i64, i64),
    #[cfg(not(unix))]
    created: std::time::SystemTime,
}
impl FileSeal {
    fn capture(file: &File) -> Option<Self> {
        let m = file.metadata().ok()?;
        if !m.is_file() { return None; }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Some(Self {
            len: m.len(), modified: m.modified().ok()?,
            #[cfg(unix)]
            identity: (m.dev(), m.ino(), m.uid(), m.gid(), m.mode(),
                m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()),
            #[cfg(not(unix))]
            created: m.created().ok()?,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SelectionBounds {
    pub(crate) start_us: i64,
    pub(crate) end_us: i64,
}

impl SelectionBounds {
    #[cfg(test)]
    fn new(start_secs: u32, end_secs: u32) -> Option<Self> {
        Self::new_ms(u64::from(start_secs) * 1_000, u64::from(end_secs) * 1_000)
    }

    fn new_ms(start_ms: u64, end_ms: u64) -> Option<Self> {
        if start_ms >= end_ms { return None; }
        // Decode clocks and PCM clipping already use integer microseconds.
        // Reject overflow rather than round or saturate the authorized end.
        let start_us = i64::try_from(start_ms).ok()?.checked_mul(1_000)?;
        let end_us = i64::try_from(end_ms).ok()?.checked_mul(1_000)?;
        Some(Self { start_us, end_us })
    }
    pub(crate) fn contains_seconds(self, seconds: f64) -> bool {
        seconds.is_finite() && seconds >= self.start_us as f64 / 1e6
            && seconds < self.end_us as f64 / 1e6
    }

    pub(crate) fn target_seconds(self, seconds: f64) -> Option<f64> {
        seconds.is_finite().then(|| seconds.clamp(self.start_us as f64 / 1e6,
            (self.end_us - 1) as f64 / 1e6))
    }
}

/// The verified local file lease owns these bounds. The permit is not a
/// durable toggle: only the explicitly restarted decode epoch may emit PCM.
struct SelectionAudio {
    bounds: SelectionBounds,
    available: AtomicBool,
    permitted: AtomicU64, // epoch + 1; zero means no audio permission
}
impl SelectionAudio {
    fn new(bounds: SelectionBounds) -> Self {
        Self { bounds, available: AtomicBool::new(false), permitted: AtomicU64::new(0) }
    }
    fn active(&self, epoch: u64) -> bool {
        self.available.load(Ordering::Acquire)
            && epoch.checked_add(1) == Some(self.permitted.load(Ordering::Acquire))
    }
    fn allow(&self, epoch: u64) -> bool {
        let Some(token) = epoch.checked_add(1) else { return false; };
        if !self.available.load(Ordering::Acquire) { return false; }
        self.permitted.store(token, Ordering::Release);
        true
    }
    fn revoke(&self) {
        self.available.store(false, Ordering::Release);
        self.permitted.store(0, Ordering::Release);
    }
    fn retire(&self, epoch: u64, failed: bool) {
        if let Some(token) = epoch.checked_add(1) {
            let retired = self.permitted.compare_exchange(token, 0, Ordering::AcqRel, Ordering::Acquire);
            // A late error from an older epoch is not evidence about the
            // newer permit. Current initialization errors may have no token.
            if failed && (retired.is_ok() || retired == Err(0)) {
                self.available.store(false, Ordering::Release);
            }
        }
    }
}

impl LocalFile {
    pub fn new(file: File, len: u64, ticket: u64, verify: impl FnOnce(&[u8]) -> bool + Send + 'static)
        -> Result<Self, &'static str>
    {
        if ticket == 0 || len == 0 || len > LOCAL_MAX_BYTES {
            return Err("Unsupported local clip size");
        }
        let md = file.metadata().map_err(|_| "Unavailable recording source")?;
        if !md.is_file() || md.len() != len { return Err("Recording source changed"); }
        Ok(Self { file, len, ticket, verify: Verification::Image(Box::new(verify)), selection: None })
    }

    /// Only a caller-owned, already opened regular recording descriptor. The
    /// verifier must consume the provided forward-only reader through the
    /// complete original publication digest and revalidate owner/identity.
    /// No path, secondary source or decoder-visible data before that proof.
    /// This capability additionally requires an exact finite selection.
    pub fn new_managed_recording(file: File, len: u64, ticket: u64,
        verify: impl FnOnce(&mut dyn Read) -> bool + Send + 'static) -> Result<Self, &'static str> {
        if ticket == 0 || len == 0 || len > LOCAL_MANAGED_MAX_FILE_BYTES
            || usize::try_from(len).is_err() {
            return Err("Unsupported managed recording size");
        }
        let seal = FileSeal::capture(&file).filter(|m| m.len == len)
            .ok_or("Recording source changed")?;
        Ok(Self { file, len, ticket, verify: Verification::Managed { whole: false, seal, verify: Box::new(verify) },
            selection: None })
    }

    /// Explicit whole-recording capability. Never infer it from a missing trim range.
    pub fn new_managed_full_recording(file: File, len: u64, ticket: u64,
        verify: impl FnOnce(&mut dyn Read) -> bool + Send + 'static) -> Result<Self, &'static str> {
        let mut token = Self::new_managed_recording(file, len, ticket, verify)?;
        if let Verification::Managed { whole, .. } = &mut token.verify { *whole = true; }
        Ok(token)
    }

    /// Bind immutable selection bounds, not permission to play sound. The
    /// caller must still submit a current verified frame and request audio.
    pub fn with_selection_bounds(self, start_secs: u32, end_secs: u32) -> Result<Self, &'static str> {
        self.with_selection_bounds_ms(u64::from(start_secs) * 1_000, u64::from(end_secs) * 1_000)
    }

    /// Exact half-open [start,end) milliseconds. This sets only the immutable
    /// decode selection, never the independent audio/replay permission.
    pub fn with_selection_bounds_ms(mut self, start_ms: u64, end_ms: u64) -> Result<Self, &'static str> {
        self.selection = Some(SelectionBounds::new_ms(start_ms, end_ms).ok_or("Invalid local selection")?);
        Ok(self)
    }
}

/// One visible local session. Cancellation only revokes this session's lease.
/// No child process is part of the authorized local decoder boundary.
/// The unique lease is retained through the
/// actual worker lifetimes, even after the UI page has been dropped.
pub(crate) struct LocalControl {
    ticket: u64,
    revoked: AtomicBool,
    seen: Mutex<Instant>,
    workers: AtomicUsize,
    painted: AtomicU64, // epoch + 1; zero means no frame submitted to this viewport
    selection: Option<SelectionAudio>,
    joins: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

impl LocalControl {
    fn acquire(ticket: u64, selection: Option<SelectionBounds>) -> Option<Arc<Self>> {
        let mut gate = ADMISSION.lock().unwrap_or_else(|p| p.into_inner());
        if gate.busy || gate.retired.iter().any(|h| !h.is_finished()) { return None; }
        for handle in gate.retired.drain(..) { let _ = handle.join(); }
        gate.busy = true;
        drop(gate);
        Some(Arc::new(Self {
            ticket, revoked: AtomicBool::new(false), seen: Mutex::new(Instant::now()),
            workers: AtomicUsize::new(0), painted: AtomicU64::new(0),
            selection: selection.map(SelectionAudio::new),
            joins: Mutex::new(Vec::with_capacity(2)),
        }))
    }

    pub(crate) fn live(&self) -> bool {
        if self.revoked.load(Ordering::Acquire) { return false; }
        let last = *self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if last.elapsed() >= VISIBILITY_LEASE {
            self.signal_cancel();
            return false;
        }
        !self.revoked.load(Ordering::Acquire)
    }

    fn renew(&self) -> bool {
        if !self.live() { return false; }
        *self.seen.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
        !self.revoked.load(Ordering::Acquire)
    }

    pub(crate) fn signal_cancel(&self) {
        self.revoked.store(true, Ordering::Release);
        if let Some(selection) = &self.selection { selection.revoke(); }
    }

    pub(crate) fn selection_bounds(&self) -> Option<SelectionBounds> {
        self.selection.as_ref().map(|s| s.bounds)
    }
    pub(crate) fn selection_audio_available(&self) -> bool {
        self.selection.as_ref().is_some_and(|s| s.available.load(Ordering::Acquire))
    }
    pub(crate) fn selection_audio_permitted(&self, epoch: u64, target_us: i64) -> bool {
        self.live() && self.selection.as_ref().is_some_and(|s|
            s.bounds.start_us == target_us && s.active(epoch))
    }
    pub(crate) fn retire_selection_audio(&self, epoch: u64, failed: bool) {
        if let Some(selection) = &self.selection { selection.retire(epoch, failed); }
    }

    fn revoke(&self) { self.signal_cancel(); }

    pub(crate) fn worker(self: &Arc<Self>) -> Worker {
        self.workers.fetch_add(1, Ordering::AcqRel);
        Worker(self.clone())
    }

    pub(crate) fn ticket(&self) -> u64 { self.ticket }

    pub(crate) fn painted(&self, epoch: u64) -> bool {
        epoch.checked_add(1) == Some(self.painted.load(Ordering::Acquire))
    }
    fn retain_join(&self, join: std::thread::JoinHandle<()>) {
        self.joins.lock().unwrap_or_else(|p|p.into_inner()).push(join);
    }
    fn joined(&self) -> bool {
        let mut jobs = self.joins.lock().unwrap_or_else(|p|p.into_inner());
        if self.workers.load(Ordering::Acquire) != 0 || jobs.iter().any(|h| !h.is_finished()) {
            return false;
        }
        for handle in jobs.drain(..) { let _ = handle.join(); }
        true
    }
}

impl Drop for LocalControl {
    fn drop(&mut self) {
        self.revoke();
        let mut gate = ADMISSION.lock().unwrap_or_else(|p| p.into_inner());
        let jobs = self.joins.get_mut().unwrap_or_else(|p| p.into_inner());
        gate.retired.append(jobs);
        gate.busy = false;
    }
}

pub(crate) struct Worker(Arc<LocalControl>);
impl Drop for Worker {
    fn drop(&mut self) { self.0.workers.fetch_sub(1, Ordering::AcqRel); }
}

/// Used by the owning media viewport only after its account/view ticket
/// has been revalidated. Dropping Player still revokes the session.
#[derive(Clone)]
pub struct LocalPlayback(Arc<LocalControl>);

impl LocalPlayback {
    /// Read-only feedback for a rejected launch; acquire still checks under the
    /// same gate and is the sole authority for a new ticket.
    pub fn channel_busy() -> bool {
        let gate = ADMISSION.lock().unwrap_or_else(|e| e.into_inner());
        gate.busy || gate.retired.iter().any(|worker| !worker.is_finished())
    }
    pub fn ticket(&self) -> u64 { self.0.ticket() }
    pub fn renew_visible(&self) -> bool { self.0.renew() }
    pub fn cancel(&self) { self.0.signal_cancel(); }
    /// Only true after both top-level OS threads have actually returned and
    /// joined. The reader owns and joins the scoped audio worker as well.
    pub fn is_quiescent(&self) -> bool { self.0.joined() }
    /// Same-root paint submission, not a claim of physical scanout. The
    /// audio sink must not start on a mere open, decoder init or queued frame.
    pub fn mark_view_frame(&self, frame: &LocalDecodedFrame) -> bool {
        let Some(next) = frame.decode_epoch.checked_add(1) else { return false; };
        if frame.sequence == 0 || frame.ticket != self.ticket() || !self.0.live()
            || self.0.selection_bounds().is_some_and(|bounds| !bounds.contains_seconds(frame.pts_seconds))
        { return false; }
        self.0.painted.store(next, Ordering::Release);
        true
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LocalDecodedFrame {
    pub ticket: u64,
    pub sequence: u64,
    pub decode_epoch: u64,
    pub pts_seconds: f64,
    pub texture: egui::TextureId,
    pub size: egui::Vec2,
}

/// An independent availability check is only a capability hint. A real frame
/// from the decoder and its consumption in the owning viewport establish
/// readiness (not the presence of an executable).
pub fn local_decode_available() -> bool {
    crate::local_codec::supported()
}


// Availability and the explicit restart must agree, even when a container
// clock and the verified frame spans end at different instants.
fn selection_sound_start(bounds: SelectionBounds, duration: f64) -> Option<f64> {
    let start = bounds.start_us as f64 / 1e6;
    let end = bounds.end_us as f64 / 1e6;
    (duration.is_finite() && start >= 0.0 && start < end && end <= duration).then_some(start)
}

fn selection_sound_edge(bounds:SelectionBounds, ticket:u64, frame_ticket:u64, epoch:u64,
    frame_epoch:u64, sequence:u64, painted:bool, live:bool, pts:f64) -> bool
{
    live && painted && ticket!=0 && ticket==frame_ticket && epoch==frame_epoch
        && sequence!=0 && bounds.contains_seconds(pts)
}

impl Player {
    /// Read a single pinned file. The decoder and scoped audio sink run
    /// only from its verified memory; no streaming plan/worker is created.
    pub fn new_local(ctx: &egui::Context, source: LocalFile, mut opts: Options)
        -> Result<(Self, LocalPlayback), &'static str>
    {
        if !local_decode_available() { return Err("Managed local decoder unavailable"); }
        if ctx.viewport_id() != egui::ViewportId::ROOT { return Err("Managed media viewport unavailable"); }
        if let Verification::Managed { whole, .. } = &source.verify
            && *whole != source.selection.is_none() {
            return Err("Managed recording mode does not match selection");
        }
        let control = LocalControl::acquire(source.ticket, source.selection).ok_or("Local player is still stopping")?;
        opts.autoplay = false;
        opts.looping = false;
        // A bounded selection is silent regardless of caller-provided Options.
        if source.selection.is_some() { opts.muted = true; opts.volume = 0.0; }
        let sh = Self::new_shared(ctx, opts, Some(control.clone()));
        if let Some(bounds) = control.selection_bounds() {
            // Never initialize a bounded decoder at zero/preroll. Existing
            // caller seek can still change the target within the selection.
            let mut state = sh.lock();
            state.target = bounds.start_us as f64 / 1e6;
            state.clock = state.target;
        }
        // Watchdog revokes only this local session even when the UI stops
        // polling. Workers must observe cancellation before publishing.
        let watch = control.clone();
        let guard = watch.worker();
        let watch_sh = Arc::downgrade(&sh);
        let watch_job = std::thread::Builder::new().name("local-media-lease".into()).spawn(move || {
            let _guard = guard;
            while watch.live() {
                if watch_sh.strong_count() == 0 { watch.revoke(); break; }
                std::thread::sleep(Duration::from_millis(40));
            }
            watch.revoke();
            if let Some(shared) = watch_sh.upgrade() {
                shared.stop.store(true, Ordering::Release);
                let mut state = shared.lock();
                state.frames.clear();
                state.free_px.clear();
                state.cache.clear();
                state.local_index_tail = None;
                state.local_seek_end = None;
                state.ready = false;
                state.running = false;
                drop(state);
                shared.notify();
                shared.repaint();
            }
        }).map_err(|_| "Could not start local playback guard")?;
        control.retain_join(watch_job);

        let worker = control.worker();
        let load_sh = sh.clone();
        let load_job = std::thread::Builder::new().name("verified-local-media".into()).spawn(move || {
            let _worker = worker;
            let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| load_file(&load_sh, source)));
            match run {
                Ok(Ok(())) => {}
                Ok(Err(message)) if !load_sh.stopped() => load_sh.fail(message),
                Err(_) if !load_sh.stopped() => load_sh.fail("Local decoder worker stopped unexpectedly"),
                _ => {}
            }
        }).map_err(|_| {control.revoke(); "Could not start local playback reader"})?;
        control.retain_join(load_job);
        Ok((Self::from_shared(sh, None), LocalPlayback(control)))
    }

    pub fn local_selection_audio_available(&self) -> bool {
        self.sh.local.as_ref().is_some_and(|c| c.live() && c.selection_audio_available())
    }

    pub fn local_selection_audio_active(&self) -> bool {
        self.sh.local.as_ref().is_some_and(|c| c.live() && c.selection.as_ref()
            .is_some_and(|s| s.active(self.sh.epoch())))
    }

    pub fn local_decode_epoch(&self) -> Option<u64> {
        self.sh.local.as_ref().filter(|c| c.live()).map(|_| self.sh.epoch())
    }

    /// An explicit UI action after its own publication/view check. The old
    /// frame must really be submitted and still current. Restart at the
    /// immutable selection start; the new epoch needs its own submitted
    /// picture before the PCM sink can open. No normal seek retains permission.
    pub fn enable_local_selection_audio(&mut self, lease: &LocalPlayback, frame: &LocalDecodedFrame) -> bool {
        let Some(control) = self.sh.local.as_ref().cloned() else { return false; };
        let Some(selection) = &control.selection else { return false; };
        if !Arc::ptr_eq(&control, &lease.0)
            || !selection_sound_edge(selection.bounds,control.ticket(),frame.ticket,self.sh.epoch(),
                frame.decode_epoch,frame.sequence,control.painted(frame.decode_epoch),control.live(),frame.pts_seconds)
            || self.local_decoded_frame().as_ref() != Some(frame)
        { return false; }
        let mut st = self.sh.lock();
        if !st.ready || st.epoch != frame.decode_epoch || selection.active(st.epoch)
            || !selection.available.load(Ordering::Acquire)
            || st.epoch.checked_add(2).is_none()
        { return false; }
        let Some(start) = selection_sound_start(selection.bounds, st.duration) else { return false };
        st.paused = true;
        st.muted = false;
        st.volume = 0.7;
        st.audio = crate::Audio::Pending;
        st.restart(start);
        // The generic trailer restart backs off 50ms from the file end;
        // an authorized millisecond selection must never borrow that earlier time.
        st.target = start;
        st.clock = start;
        self.sh.epoch.store(st.epoch, Ordering::Release);
        // The worker cannot observe the permitted epoch until this state is
        // unlocked. Cancellation clears the token independently of the UI.
        let permitted = control.live() && selection.allow(st.epoch) && control.live();
        if !permitted {
            selection.retire(st.epoch, false);
            st.muted = true;
            st.volume = 0.0;
            st.audio = crate::Audio::Off;
        }
        drop(st);
        self.status = crate::Status::Loading;
        self.pos = start;
        self.ended_flag = false;
        self.sh.notify();
        self.sh.repaint();
        permitted
    }

    /// This is the actual frame uploaded by Player::poll for the current
    /// local decode epoch. It is not a physical presentation or window proof.
    /// The media owner must independently verify the correct visible root.
    pub fn local_decoded_frame(&self) -> Option<LocalDecodedFrame> {
        let control = self.sh.local.as_ref()?;
        if self.local_sequence == 0 || self.sh.stopped()
            || self.shown_epoch != self.sh.epoch() || !self.shown_pts.is_finite()
            || control.selection_bounds().is_some_and(|bounds| !bounds.contains_seconds(self.shown_pts))
        {
            return None;
        }
        let (texture, size) = self.texture()?;
        (size.x > 0.0 && size.y > 0.0).then_some(LocalDecodedFrame {
            ticket: control.ticket(), sequence: self.local_sequence,
            decode_epoch: self.shown_epoch, pts_seconds: self.shown_pts, texture, size,
        })
    }
}

/// Read only a finite exact regular handle. Authorization is over the actual
/// bytes, not a successful open, format guess, or file name. Parsing/demux
/// remains confined to these exact bytes for both MP4 and recorder Matroska.
fn read_verified(mut file: File, len: u64, verify: Box<dyn FnOnce(&[u8]) -> bool + Send>,
    live: impl Fn() -> bool) -> Result<Vec<u8>, String> {
    if len == 0 || len > LOCAL_MAX_BYTES { return Err("Unsupported local clip size".into()); }
    file.seek(SeekFrom::Start(0)).map_err(|_| "Cannot read recording source")?;
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(len as usize).map_err(|_| "Local clip allocation failed")?;
    let mut scratch = [0u8; 64 * 1024];
    while bytes.len() < len as usize {
        if !live() { return Err("Local clip authorization expired".into()); }
        let room = scratch.len().min(len as usize - bytes.len());
        let n = file.read(&mut scratch[..room]).map_err(|_| "Cannot read recording source")?;
        if n == 0 { return Err("Recording source truncated".into()); }
        bytes.extend_from_slice(&scratch[..n]);
    }
    let mut extra = [0u8; 1];
    if file.read(&mut extra).map_err(|_| "Cannot check recording length")? != 0
        || file.metadata().ok().is_none_or(|m| !m.is_file() || m.len() != len)
        || !live() || !verify(&bytes) || !live()
    {
        return Err("Recording source authorization changed".into());
    }
    Ok(bytes)
}

fn read_verified_managed(mut file: File, len: u64, seal: FileSeal, bounds: SelectionBounds,
    verify: Box<dyn FnOnce(&mut dyn Read) -> bool + Send>, live: impl Fn() -> bool)
    -> Result<(mp4::Movie, Vec<u8>), String> {
    if !live() || FileSeal::capture(&file).as_ref() != Some(&seal) || seal.len != len {
        return Err("Recording source authorization changed".into());
    }
    let len_usize = usize::try_from(len).map_err(|_| "Unsupported managed recording size")?;
    let (index, proof) = matroska::descriptor_index(&mut file, len_usize, &live)?;
    if !live() || FileSeal::capture(&file).as_ref() != Some(&seal) {
        return Err("Recording source changed during indexing".into());
    }
    let window = matroska::selection_window(index, bounds, len_usize, &live)?;
    // The verifier is the existing caller publication check, which must read
    // the entire stream and compare its true hash and identity. The stream's
    // finish independently rejects a partial read, mismatch, mutation or EOF.
    let verified = matroska::verify_window(&mut file, len_usize, proof, window, &live, verify)?;
    if !live() || FileSeal::capture(&file).as_ref() != Some(&seal) {
        return Err("Recording source changed during verification".into());
    }
    Ok(verified)
}

// Decode timestamps use the AAC track clock and its edit/codec delay.
// Intersect each verified packet separately instead of treating a track's
// extent (or the video's duration) as continuous sound. Match local_playback's
// 48 kHz stereo PCM contract and whole-sample rational clipping so a sub-sample
// edge or unsupported shape is never advertised as playable sound.
fn selection_audio_overlaps(
    movie: &mp4::Movie,
    bytes_len: usize,
    bounds: SelectionBounds,
    matroska: bool,
    live: impl Fn() -> bool,
) -> bool {
    let mut audio = movie.tracks.iter().filter(|t| t.is_audio());
    let Some(track) = audio.next() else { return false };
    let mp4::Codec::Aac { rate, channels, .. } = &track.codec else { return false };
    if *rate != crate::local_playback::SELECTION_PCM_RATE
        || *channels != crate::local_playback::SELECTION_PCM_CHANNELS
        || audio.next().is_some() || track.samples.is_empty() || track.timescale == 0
        || track.duration == 0 || bounds.start_us < 0 || bounds.start_us >= bounds.end_us
    {
        return false;
    }

    const US: i128 = 1_000_000;
    const MATROSKA_AAC_MAX_SAMPLES: i128 = 1024;
    let pcm_rate = i128::from(crate::local_playback::SELECTION_PCM_RATE);
    let scale = i128::from(track.timescale);
    let mut overlaps = false;
    for (i, sample) in track.samples.iter().enumerate() {
        if (i % 1024 == 0 && !live()) || sample.duration == 0 || sample.size == 0
            || sample.size > crate::local_codec::MAX_ACCESS_UNIT
            || sample.offset.checked_add(sample.size).is_none_or(|end| end > bytes_len)
        {
            return false;
        }
        let Some(dts) = sample.dts.checked_sub(track.delay) else { return false };
        let Some(pts) = sample.dts.checked_add(sample.cts).and_then(|pts| pts.checked_sub(track.delay))
        else { return false };
        let Some(end) = pts.checked_add(i64::from(sample.duration)) else { return false };
        let (dts_us, pts_us, end_us) = (
            i128::from(dts) * US / scale,
            i128::from(pts) * US / scale,
            i128::from(end) * US / scale,
        );
        let (Ok(_), Ok(pts_us), Ok(_)) = (
            i64::try_from(dts_us),
            i64::try_from(pts_us),
            i64::try_from(end_us),
        ) else {
            return false;
        };
        // The Matroska parser admits one 1024-sample AAC-LC access unit per
        // block; a duration inferred from the next block may include silence.
        // Cap that span without rounding. MP4 retains its per-sample table.
        let declared_frames = (i128::from(sample.duration) * pcm_rate) / scale;
        let frames = if matroska {
            declared_frames.min(MATROSKA_AAC_MAX_SAMPLES)
        } else {
            declared_frames
        };
        overlaps |= crate::local_playback::selection_pcm_overlaps_whole_sample(bounds, pts_us, frames);
        // Do not short circuit on an overlap: malformed later metadata keeps
        // the optional sound unavailable, without invalidating the picture.
    }
    overlaps && live()
}

struct ManagedPackets {
    file: Mutex<File>,
    seal: FileSeal,
    index: matroska::PacketIndex,
}

impl crate::local_playback::PacketRead for ManagedPackets {
    fn packet<'a>(&'a self, sample: &mp4::Sample, scratch: &'a mut Vec<u8>,
        live: &dyn Fn() -> bool) -> Result<&'a [u8], String> {
        let mut fd = self.file.lock().map_err(|_| "Recording source unavailable")?;
        if !live() || FileSeal::capture(&fd).as_ref() != Some(&self.seal) {
            return Err("Recording source changed".into());
        }
        self.index.read(&mut *fd, sample, scratch, live)?;
        if !live() || FileSeal::capture(&fd).as_ref() != Some(&self.seal) {
            return Err("Recording source changed".into());
        }
        Ok(&scratch[..])
    }
}

fn read_verified_full(mut fd: File, len: u64, seal: FileSeal,
    verify: Box<dyn FnOnce(&mut dyn Read) -> bool + Send>, live: impl Fn() -> bool)
    -> Result<(mp4::Movie, ManagedPackets), String> {
    if !live() || seal.len != len || FileSeal::capture(&fd).as_ref() != Some(&seal) {
        return Err("Recording source changed".into());
    }
    let len = usize::try_from(len).map_err(|_| "Unsupported managed recording size")?;
    let (movie, proof) = matroska::descriptor_index(&mut fd, len, &live)?;
    if !live() || FileSeal::capture(&fd).as_ref() != Some(&seal) { return Err("Recording source changed".into()); }
    let (movie, index) = matroska::verify_full(&mut fd, len, movie, proof, &live, verify)?;
    if !live() || FileSeal::capture(&fd).as_ref() != Some(&seal) { return Err("Recording source changed".into()); }
    Ok((movie, ManagedPackets { file: Mutex::new(fd), seal, index }))
}

fn load_file(sh: &Arc<Shared>, source: LocalFile) -> Result<(), String> {
    let control = sh.local.as_ref().ok_or("Missing local playback authorization")?;
    if source.ticket != control.ticket() { return Err("Wrong local playback authorization".into()); }
    let LocalFile { file, len, verify, selection, .. } = source;
    use crate::local_playback::{PacketRead, validate_access_units};
    type Packets = (mp4::Movie, Box<dyn PacketRead>, usize, bool);
    let image = |movie: mp4::Movie, bytes: Vec<u8>, mkv: bool| -> Result<Packets, String> {
        if !movie.video().is_some_and(|t| validate_access_units(t, &bytes, || !sh.stopped())) {
            return Err("Malformed or revoked H.264 access units".into());
        }
        let size = bytes.len();
        Ok((movie, Box::new(bytes), size, mkv))
    };
    let (movie, bytes, size, is_matroska): Packets = match verify {
        Verification::Image(verify) => {
            let bytes = read_verified(file, len, verify, || !sh.stopped())?;
            let is_matroska = bytes.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]);
            let movie = if is_matroska {
                matroska::parse(&bytes, || !sh.stopped())?
            } else {
                mp4::parse_movie(&bytes).map_err(|_| "Unsupported local clip format")?
            };
            image(movie, bytes, is_matroska)?
        }
        Verification::Managed { whole: true, seal, verify } => {
            if selection.is_some() || control.selection_bounds().is_some() { return Err("Wrong local selection".into()); }
            let (movie, packets) = read_verified_full(file, len, seal, verify, || !sh.stopped())?;
            (movie, Box::new(packets), usize::try_from(len).map_err(|_| "Invalid recording size")?, true)
        }
        Verification::Managed { whole: false, seal, verify } => {
            let bounds = selection.ok_or("Managed recording requires an exact selection")?;
            if control.selection_bounds() != Some(bounds) { return Err("Wrong local selection".into()); }
            let (movie, bytes) = read_verified_managed(file, len, seal, bounds, verify, || !sh.stopped())?;
            image(movie, bytes, true)?
        }
    };
    let track = movie.video().filter(|t|
        !t.samples.is_empty() && t.duration > 0 && t.timescale > 0
        && t.width > 0 && t.height > 0 && t.width <= mp4::MAX_DIM && t.height <= mp4::MAX_DIM
    ).ok_or("No supported H.264 video in local file")?;
    let malformed = |t: &mp4::Track| t.samples.is_empty() || t.timescale == 0 || t.duration == 0
        || t.samples.iter().any(|s| s.size == 0 || s.offset.checked_add(s.size).is_none_or(|end| end > size)
            || s.dts.checked_add(s.cts).and_then(|pts| pts.checked_sub(t.delay)).is_none());
    let selection = control.selection_bounds();
    if selection.is_some_and(|b| i128::from(b.end_us) * i128::from(track.timescale)
        > i128::from(track.duration) * 1_000_000) {
        return Err("Local selection exceeds verified recording duration".into());
    }
    let audio_tracks = movie.tracks.iter().filter(|t| t.is_audio()).count();
    if movie.tracks.iter().any(|t| (!t.is_video() && !t.is_audio())
        || ((t.is_video() || selection.is_none()) && malformed(t)))
        || movie.tracks.iter().filter(|t| t.is_video()).count() != 1
        || (selection.is_none() && audio_tracks > 1)
    {
        return Err("Unsupported local clip tracks".into());
    }
    // A missing or invalid optional audio timeline is a silent selection,
    // not permission to guess a clock from packet order.
    let usable_selection_audio = selection.is_some_and(|bounds|
        selection_audio_overlaps(&movie, size, bounds, is_matroska, || !sh.stopped()));
    // Compute the existing presentation table exactly once, on this
    // worker's already-verified bytes, before exposing ready/duration.
    // Managed trim keeps the existing strict half-open coverage gate.
    let (spans, indexed_tail) = crate::local_playback::presentation_timeline(track, || !sh.stopped())
        .ok_or("Invalid local picture timeline")?;
    if selection.is_some_and(|bounds| !crate::local_playback::covered_selection(&spans, bounds)) {
        return Err("No complete picture coverage of authorized selection".into());
    }
    let indexed_tail = indexed_tail.filter(|_| selection.is_none());
    let duration = track.duration as f64 / track.timescale as f64;
    if !duration.is_finite() || duration <= 0.0 || sh.stopped() {
        return Err("Invalid or revoked local clip".into());
    }
    {
        let mut state = sh.lock();
        if sh.stopped() {return Err("Local clip authorization expired".into());}
        state.duration = duration;
        if let Some(selection) = &control.selection {
            selection.available.store(usable_selection_audio
                && selection_sound_start(selection.bounds, duration).is_some(), Ordering::Release);
            state.audio = crate::Audio::Off; // no clock/sink until explicit enable
        } else {
            state.local_index_tail = indexed_tail;
            // A caller can request a seek while the verified source is
            // loading. No decoder has started; use the same fence before
            // either worker takes this epoch and target.
            if let Some(target) = state.ordinary_local_target(state.target) {
                state.target = target;
                state.clock = target;
            }
            state.audio = if movie.audio().is_some() { crate::Audio::Pending } else { crate::Audio::Off };
        }
        state.ready = true;
    }
    sh.notify();
    sh.repaint();
    crate::local_playback::play_verified(sh, &movie, bytes.as_ref(), &spans, indexed_tail)?;
    Ok(())
}

#[cfg(test)]
mod selection_contract {
    use super::*;

    fn synthetic_aac_movie_with_format(
        scale: u32,
        delay: i64,
        rate: u32,
        channels: u16,
        packets: &[(i64, i64, u32)],
    ) -> mp4::Movie {
        let mut video = mp4::Track::local_index(1, 1_000,
            mp4::Codec::H264 { nal_len: 4, sps: vec![], pps: vec![] }, 16, 16).unwrap();
        video.duration = 10_000;
        let mut audio = mp4::Track::local_index(2, scale,
            mp4::Codec::Aac { config: vec![0x11, 0x90], channels, rate }, 0, 0).unwrap();
        audio.delay = delay;
        audio.duration = u64::from(scale) * 2;
        audio.samples.extend(packets.iter().enumerate().map(|(offset, &(dts, cts, duration))|
            mp4::Sample { offset, size: 1, dts, cts, duration, key: true }));
        mp4::Movie { tracks: vec![video, audio] }
    }

    fn synthetic_aac_movie(scale: u32, delay: i64, packets: &[(i64, i64, u32)]) -> mp4::Movie {
        synthetic_aac_movie_with_format(scale, delay, 48_000, 2, packets)
    }

    #[test]
    fn w53_m30ze_selection_audio_overlaps_requires_48khz_stereo_and_whole_sample_boundary() {
        use crate::local_playback::{pcm_shape_valid, selection_pcm_slice};

        let bounds = SelectionBounds::new_ms(1, 2).unwrap(); // [1_000, 2_000) us = 48 stereo frames

        // Non-48kHz and non-stereo tracks are rejected just like pcm_shape_valid.
        for (rate, channels, expected) in [
            (44_100, 2, false),
            (48_000, 1, false),
            (48_000, 6, false),
            (0, 2, false),
            (48_000, 0, false),
            (48_000, 2, true),
        ] {
            assert_eq!(pcm_shape_valid(rate, u32::from(channels), 2048, true), expected);
            let movie = synthetic_aac_movie_with_format(1_000_000, 0, rate, channels, &[(1_000, 0, 21_333)]);
            for matroska in [false, true] {
                assert_eq!(selection_audio_overlaps(&movie, 1, bounds, matroska, || true), expected);
            }
        }

        // Start-boundary 10us / 20us sub-sample overlap rejected; 21us whole-sample boundary accepted.
        for (duration, frames, expected) in [
            (1_010_u32, 48_usize, false),
            (1_020_u32, 48_usize, false),
            (1_021_u32, 49_usize, true),
        ] {
            assert_eq!(selection_pcm_slice(bounds, 0, frames).is_some(), expected);
            let movie = synthetic_aac_movie(1_000_000, 0, &[(0, 0, duration)]);
            for matroska in [false, true] {
                assert_eq!(selection_audio_overlaps(&movie, 1, bounds, matroska, || true), expected);
            }
        }

        // End-boundary 10us / 20us sub-sample overlap rejected; 21us whole-sample boundary accepted.
        for (pts, expected) in [
            (1_990_i64, false),
            (1_980_i64, false),
            (1_979_i64, true),
        ] {
            assert_eq!(selection_pcm_slice(bounds, pts, 1023).is_some(), expected);
            let movie = synthetic_aac_movie(1_000_000, 0, &[(pts, 0, 21_333)]);
            for matroska in [false, true] {
                assert_eq!(selection_audio_overlaps(&movie, 1, bounds, matroska, || true), expected);
            }
        }

        // Matroska 1024-sample access-unit cap rejects sub-sample tail overlap even when
        // inferred block duration spans a later gap, and accepts a whole 1024th sample.
        let mkv_bounds = SelectionBounds::new_ms(22, 23).unwrap();
        for (pts, expected) in [
            (677_i64, false),
            (687_i64, false),
            (688_i64, true),
        ] {
            assert_eq!(selection_pcm_slice(mkv_bounds, pts, 1024).is_some(), expected);
            let movie = synthetic_aac_movie(1_000_000, 0, &[(pts, 0, 2_000_000)]);
            assert_eq!(selection_audio_overlaps(&movie, 1, mkv_bounds, true, || true), expected);
        }

        // 48kHz native timescale aligns with times() microsecond truncation and selection_pcm_slice.
        for (dts, duration, expected) in [
            (47_i64, 2_u32, false),
            (48_i64, 1_u32, true),
            (95_i64, 1_u32, true),
            (96_i64, 1_u32, false),
        ] {
            let pts_us = (i128::from(dts) * 1_000_000 / 48_000) as i64;
            assert_eq!(selection_pcm_slice(bounds, pts_us, duration as usize).is_some(), expected);
            let movie = synthetic_aac_movie(48_000, 0, &[(dts, 0, duration)]);
            assert_eq!(selection_audio_overlaps(&movie, 1, bounds, false, || true), expected);
        }

        // Full-track validation still runs after a valid whole-sample overlap.
        let malformed = synthetic_aac_movie(1_000_000, 0, &[(1_000, 0, 21_333), (2_000, 0, 0)]);
        assert!(!selection_audio_overlaps(&malformed, 2, bounds, false, || true));
    }

    #[test]
    fn w53_quarantined_native_worker_rejects_late_picture_sound_and_new_ticket() {
        use std::sync::mpsc::sync_channel;
        for bounds in [None, SelectionBounds::new_ms(250,750)] {
            let control = LocalControl::acquire(201, bounds).expect("exclusive synthetic test channel");
            let lease = LocalPlayback(control.clone());
            let old = LocalDecodedFrame {ticket:201, sequence:2, decode_epoch:3, pts_seconds:0.5,
                texture:egui::TextureId::Managed(1), size:egui::vec2(16.,16.)};
            assert!(lease.mark_view_frame(&old));
            if let Some(s) = &control.selection {
                s.available.store(true, Ordering::Release);
                assert!(s.allow(3) && control.selection_audio_permitted(3,250_000));
            }
            let (entered,entered_rx) = sync_channel(1);
            let (release,go) = sync_channel(1);
            let (late,observed) = sync_channel(1);
            let worker = control.worker();
            let view = lease.clone();
            let job = std::thread::spawn(move || {
                let _guard = worker;
                entered.send(()).unwrap();
                go.recv_timeout(Duration::from_secs(5)).unwrap();
                late.send((view.mark_view_frame(&old),view.0.selection_audio_permitted(3,250_000))).unwrap();
            });
            control.retain_join(job);
            entered_rx.recv_timeout(Duration::from_secs(5)).unwrap();
            lease.cancel();
            assert!(!lease.is_quiescent() && LocalPlayback::channel_busy());
            drop(lease); drop(control);
            assert!(LocalControl::acquire(202,bounds).is_none());
            release.send(()).unwrap();
            assert_eq!(observed.recv_timeout(Duration::from_secs(5)).unwrap(),(false,false));
            let until=Instant::now()+Duration::from_secs(5);
            while LocalPlayback::channel_busy() && Instant::now() < until { std::thread::yield_now(); }
            let next=LocalPlayback(LocalControl::acquire(202,bounds).expect("retired worker joined"));
            assert_ne!(next.ticket(),old.ticket);
            assert!(!next.mark_view_frame(&old));
        }
    }

    #[test]
    fn w53_selection_sound_covered_tail_and_restart_use_the_same_duration() {
        let bounds = SelectionBounds::new_ms(999, 1_001).unwrap();
        assert!(crate::local_playback::covered_selection(&[(999_000, 1_001_000)], bounds));
        let movie = synthetic_aac_movie(1_000, 0, &[(999, 0, 2)]);
        assert!(selection_audio_overlaps(&movie, 1, bounds, false, || true));
        assert_eq!(selection_sound_start(bounds, 1.000), None); // header ends a millisecond early
        assert_eq!(selection_sound_start(bounds, 1.001), Some(0.999));
        assert_eq!(selection_sound_start(bounds, f64::NAN), None);
    }

    #[test]
    fn trim_sound_follows_aac_not_the_longer_video() {
        let movie = synthetic_aac_movie(1_000, 0, &[(0, 0, 2_000)]);
        let available = |start, end| selection_audio_overlaps(
            &movie, 1, SelectionBounds::new_ms(start, end).unwrap(), false, || true);
        assert!(!available(4_000, 5_000)); // inside 10s video, after 2s audio
        assert!(available(1_500, 2_500)); // overlap suffices; no equal duration requirement
        assert!(!available(2_000, 3_000)); // exclusive packet end
    }

    #[test]
    fn trim_sound_respects_delay_composition_and_exact_gap_edges() {
        let movie = synthetic_aac_movie(1_000, 50, &[(0, 0, 100), (2_100, -50, 100)]);
        let available = |start, end| selection_audio_overlaps(
            &movie, 2, SelectionBounds::new_ms(start, end).unwrap(), false, || true);
        assert!(available(0, 100)); // primed packet spans the origin
        assert!(!available(50, 2_000)); // neither packet includes its touching edge
        assert!(available(2_050, 2_200)); // composed/edited PTS, not unshifted DTS
        assert!(!available(2_100, 2_200));

        let movie = synthetic_aac_movie(48_000, 0, &[(47, 0, 1)]);
        let bounds = SelectionBounds::new_ms(1, 2).unwrap();
        assert!(!selection_audio_overlaps(&movie, 1, bounds, false, || true));
    }

    #[test]
    fn matroska_trim_sound_does_not_fill_a_packet_gap_with_inferred_duration() {
        let movie = synthetic_aac_movie(1_000_000, 0, &[(0, 0, 2_000_000), (2_000_000, 0, 21_333)]);
        let available = |start, end| selection_audio_overlaps(
            &movie, 2, SelectionBounds::new_ms(start, end).unwrap(), true, || true);
        assert!(available(20, 30)); // straddling real AAC frame
        assert!(!available(30, 40)); // next-block PTS must not inflate the first frame
        assert!(available(2_000, 2_010)); // later packet is still usable
    }

    #[test]
    fn malformed_or_revoked_aac_is_unavailable_even_after_an_overlap() {
        let bounds = SelectionBounds::new_ms(0, 1_000).unwrap();
        let movie = synthetic_aac_movie(1_000, 0, &[(0, 0, 100), (500, 0, 0)]);
        assert!(!selection_audio_overlaps(&movie, 2, bounds, false, || true));
        let movie = synthetic_aac_movie(1_000, 0, &[(0, 0, 100), (i64::MAX, 0, 1)]);
        assert!(!selection_audio_overlaps(&movie, 2, bounds, false, || true));
        let mut movie = synthetic_aac_movie(1_000, 0, &[(0, 0, 100)]);
        assert!(!selection_audio_overlaps(&movie, 0, bounds, false, || true));
        assert!(!selection_audio_overlaps(&movie, 1, bounds, false, || false));
        movie.tracks.push(movie.tracks[1].clone());
        assert!(!selection_audio_overlaps(&movie, 1, bounds, false, || true));
    }

    #[test]
    fn w41_local_selection_milliseconds_are_exact_and_half_open() {
        let bounds = SelectionBounds::new_ms(3_001, 3_002).unwrap();
        assert_eq!((bounds.start_us, bounds.end_us), (3_001_000, 3_002_000));
        assert!(bounds.contains_seconds(3.001));
        assert!(bounds.contains_seconds(3.001_999));
        assert!(!bounds.contains_seconds(3.000_999));
        assert!(!bounds.contains_seconds(3.002));
        assert_eq!(bounds.target_seconds(0.0), Some(3.001));
        assert_eq!(bounds.target_seconds(99.0), Some(3.001_999));
        assert!(bounds.target_seconds(f64::NAN).is_none());
        assert!(!bounds.contains_seconds(f64::INFINITY));
        assert!(!bounds.contains_seconds(f64::NAN));
        assert_eq!(SelectionBounds::new(3, 8), SelectionBounds::new_ms(3_000, 8_000));
        assert!(SelectionBounds::new_ms(3, 3).is_none());
        assert!(SelectionBounds::new_ms(4, 3).is_none());
        assert!(SelectionBounds::new_ms(0, u64::MAX).is_none());
        assert!(SelectionBounds::new_ms(0, i64::MAX as u64 / 1_000 + 1).is_none());
    }

    #[test]
    fn bounded_audio_permit_is_explicit_epoch_local_and_revocable() {
        assert!(SelectionBounds::new(8, 8).is_none());
        let bounds = SelectionBounds::new(3, 8).unwrap();
        assert!(bounds.contains_seconds(3.0));
        assert!(bounds.contains_seconds(7.999));
        assert!(!bounds.contains_seconds(8.0));
        assert!(!bounds.contains_seconds(f64::NAN));
        let selection = SelectionAudio::new(bounds);
        assert!(!selection.active(4));
        assert!(!selection.allow(4)); // no validated audio timeline
        selection.available.store(true, Ordering::Release);
        assert!(selection.allow(4));
        assert!(selection.active(4));
        assert!(!selection.active(5)); // seek/restart cannot borrow old permission
        assert!(selection.allow(5));
        selection.retire(4, false); // late old worker cannot retire new epoch
        selection.retire(4, true);
        assert!(selection.active(5));
        selection.retire(5, false);
        assert!(!selection.active(5));
        assert!(selection.allow(6));
        selection.retire(6, true);
        assert!(!selection.active(6));
        assert!(!selection.allow(7));
        assert!(!selection.allow(u64::MAX));
        let fresh=SelectionAudio::new(bounds);
        fresh.available.store(true,Ordering::Release);
        assert!(fresh.allow(2));
        fresh.revoke();
        assert!(!fresh.active(2));
        assert!(!fresh.allow(3));
    }

    #[test]
    fn sound_edge_requires_real_current_painted_view_and_exact_ticket() {
        let b=SelectionBounds::new(3,8).unwrap();
        assert!(selection_sound_edge(b,9,9,4,4,1,true,true,3.0));
        assert!(!selection_sound_edge(b,9,8,4,4,1,true,true,3.0));
        assert!(!selection_sound_edge(b,9,9,4,3,1,true,true,3.0));
        assert!(!selection_sound_edge(b,9,9,4,4,0,true,true,3.0));
        assert!(!selection_sound_edge(b,9,9,4,4,1,false,true,3.0));
        assert!(!selection_sound_edge(b,9,9,4,4,1,true,false,3.0));
        assert!(!selection_sound_edge(b,9,9,4,4,1,true,true,8.0));
    }
}
