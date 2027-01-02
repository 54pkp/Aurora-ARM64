//! Local recording of an explicitly approved managed game surface.
//! The transport is the private v1 compositor game stream; there is no
//! output, desktop, window-title, portal, microphone, or default-sink fallback.
use super::{CaptureGrant, HeldSurfaceFrame, LIVE_SEGMENT_SECS, RecordingEncoderReadback, RecordingQuality, RecordingVideo, ReplayLedger, VideoEncoder, media_command};
use crate::bigpicture::system::recording_audio::{self, GameAudio, WakeFence};
use crate::odin_sway::game_capture::{AR24, GameFrame, GameFrames, StreamStatus, XR24, open_game_frames};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::{fd::{AsRawFd, FromRawFd, OwnedFd, RawFd}, unix::{fs::FileExt, process::CommandExt}},
    path::{Path, PathBuf}, process::{Child, Stdio},
    sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering}},
    thread::{self, JoinHandle}, time::{Duration, Instant},
};

const FPS: u32 = 30;
const TICK: Duration = Duration::from_millis(20);
const TIMEOUT: Duration = Duration::from_secs(3);
const STARTUP: Duration = Duration::from_secs(14);
const FRESH_NS: u64 = 150_000_000;
const MAX_FRAME: usize = 128 * 1024 * 1024;
const MAX_PCM_BYTES: usize = 48_000 * 4 / 10;
const PCM_PRIME_NS:u64=20_000_000; // one real input block; only to start FFmpeg's second demuxer
// One block awaiting the video watermark and one being transferred. This is
// a bounded edge allowance, not a claim of hardware synchronization.
const PCM_EDGE_NS:u64=super::GAME_PCM_EDGE_NS;
type Result<T> = io::Result<T>;

pub(super) enum Target { Manual(PathBuf), Ring(PathBuf, Arc<ReplayLedger>) }
impl Target {
    fn replay(&self)->Option<&Arc<ReplayLedger>>{match self{Self::Ring(_,ledger)=>Some(ledger),_=>None}}
    fn directory(&self)->Option<&Path>{match self{Self::Manual(p)|Self::Ring(p,_)=>p.parent()}}
}

fn encoders(path: &Path) -> Option<Vec<VideoEncoder>> {
    let list=tempfile::tempfile().ok()?;
    let mut query=media_command(path);
    query.args(["-hide_banner","-encoders"]).stdin(Stdio::null())
        .stdout(list.try_clone().ok()?).stderr(Stdio::null());
    if !finish_child(&mut query.spawn().ok()?,TIMEOUT){return None;}
    let size=list.metadata().ok()?.len().min(1024*1024) as usize;
    let mut bytes=vec![0u8;size]; list.read_exact_at(&mut bytes,0).ok()?;
    Some(VideoEncoder::candidates(&String::from_utf8_lossy(&bytes)).collect())
}

// Discovery never opens a game or a hardware device. This is only a candidate
// hint; production runs a real encode + decode for the approved target size.
pub(super) fn probe_encoder(path: &Path) -> Option<VideoEncoder> {
    encoders(path)?.into_iter().next()
}
pub(super) fn probe_software_encoder(path:&Path,current:&impl Fn()->bool)->Option<VideoEncoder>{
    // Unlike the startup discovery hint, this query has an export permit and
    // wake generation. Stop and reap it promptly if either is lost.
    let listing=super::bounded_media_output_while(
        media_command(path).args(["-hide_banner","-encoders"]),TIMEOUT,current)?;
    software_replay_candidate(VideoEncoder::candidates(&listing))
}
fn software_replay_candidate(candidates: impl IntoIterator<Item = VideoEncoder>) -> Option<VideoEncoder> {
    candidates.into_iter().find(|e| *e != VideoEncoder::V4l2)
}
fn finish_child(child: &mut Child, wait: Duration) -> bool {
    drop(child.stdin.take());
    let until = Instant::now() + wait;
    loop {
        match child.try_wait() {
            Ok(Some(s)) => return s.success(),
            Ok(None) if Instant::now() < until => thread::sleep(TICK),
            Err(e) if e.kind() == io::ErrorKind::Interrupted && Instant::now() < until => continue,
            _ => { super::terminate_and_reap(child); return false; }
        }
    }
}


// This is evidence about one worker, not authority to save its output. Never
// expose paths, stderr, or turn an arbitrary encoder exit into a storage fault.
type CaptureEnd = std::result::Result<std::num::NonZeroU64, Option<&'static str>>;

// Only the failed, admission-local PcmFeed constructs this error. In
// particular, matching encoder/OS error text is never proof of a route change.
#[derive(Debug)]
struct ManualPcmFault(&'static str);

impl std::fmt::Display for ManualPcmFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.0) }
}
impl std::error::Error for ManualPcmFault {}

fn pcm_live_error(manual: bool, observed: &'static str) -> io::Error {
    if !manual { return io::Error::other(observed); } // original replay ledger/classification
    let reason = match observed {
        "game playback changed audio output" => super::MANUAL_PCM_OUTPUT_CHANGED,
        "game playback is muted" => super::MANUAL_PCM_MUTED,
        _ => super::MANUAL_PCM_FAILED,
    };
    io::Error::other(ManualPcmFault(reason))
}

fn manual_pcm_reason(error: &io::Error) -> Option<&'static str> {
    error.get_ref()?.downcast_ref::<ManualPcmFault>().map(|fault| fault.0)
}

fn capture_end_receipt(result: Result<u64>) -> CaptureEnd {
    match result {
        Ok(frames) => std::num::NonZeroU64::new(frames).ok_or(None),
        Err(error) => {
            let reason = super::recording_volume_error(&error)
                .filter(|why| super::recording_volume_exhausted(why))
                .or_else(|| matches!(error.kind(), io::ErrorKind::BrokenPipe | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset | io::ErrorKind::TimedOut)
                    .then_some("Recording process exited unexpectedly"))
                .or_else(|| manual_pcm_reason(&error));
            Err(reason)
        }
    }
}

// Only the actual, already-started manual worker can fill this slot. Replay
// retains its own ledger; passive polling never joins a thread or sets Stop.
fn report_worker_end(result: Result<u64>, first_seen: bool, manual: Option<&OnceLock<&'static str>>) -> CaptureEnd {
    let end = capture_end_receipt(result);
    if let (true, Some(cell)) = (first_seen, manual) {
        if let Err(Some(reason)) = end { let _ = cell.set(reason); }
        end
    } else {
        // Startup and the replay worker keep their existing fallback classes.
        end.map_err(|_| None)
    }
}

pub(super) struct Capture {
    stop:Arc<AtomicBool>,ready:Arc<AtomicBool>,worker:Option<JoinHandle<CaptureEnd>>,
    joined:Option<CaptureEnd>,manual_fault:Option<Arc<OnceLock<&'static str>>>,expects_audio:bool,wake:WakeFence,
    actual_encoder:Arc<AtomicU8>,
}
impl Capture {
    pub(super) fn start_pending(path:&Path, _encoder:VideoEncoder,video:RecordingVideo,target:Target,grant:CaptureGrant)->Result<Self>{
        if !grant.valid(){return Err(cancelled());}
        let wake = WakeFence::current()?;
        if let Some(ledger) = target.replay() {
            ledger.bind_capture_wake(wake).map_err(io::Error::other)?;
        }
        let stop=Arc::new(AtomicBool::new(false));let flag=stop.clone();
        let ready=Arc::new(AtomicBool::new(false));let ack=ready.clone();
        let actual_encoder=Arc::new(AtomicU8::new(0));let report_encoder=actual_encoder.clone();
        let bin=path.to_owned();
        let expects_audio=grant.audio.is_some()||grant.audio_intent.is_some();
        let ledger = target.replay().cloned();
        let manual_fault = ledger.is_none().then(|| Arc::new(OnceLock::new()));
        let report_fault = manual_fault.clone();
        let worker=thread::Builder::new().name("aurora-rec-game".into())
            .spawn(move || {
                // Covers early errors before record() enters its common
                // finalizer, without copying raw io errors or path text.
                let mut first_seen = false;
                let result = record(flag.clone(), &bin, video, target, &ack, &report_encoder, &grant, wake, &mut first_seen);
                if let (Err(error), Some(ledger)) = (&result, ledger)
                    && !flag.load(Ordering::Acquire) && grant.valid()
                {
                    let why = if wake.ensure_current().is_err() {
                        "Replay source crossed suspend or wake generation"
                    } else if error.kind() == io::ErrorKind::TimedOut || !ack.load(Ordering::Acquire) {
                        "No first approved recording frame"
                    } else {
                        "Replay capture ended unsuccessfully"
                    };
                    ledger.fail(why);
                }
                report_worker_end(result, first_seen, report_fault.as_deref())
            })?;
        Ok(Self{stop,ready,worker:Some(worker),joined:None,manual_fault,expects_audio,wake,actual_encoder})
    }
    pub(super) fn start(path:&Path,encoder:VideoEncoder,video:RecordingVideo,target:Target,grant:CaptureGrant)->Result<Self>{
        let ledger = target.replay().cloned();
        let lease = grant.clone();
        let mut worker=Self::start_pending(path,encoder,video,target,grant)
            .inspect_err(|_| {
                if lease.valid() && let Some(ledger) = &ledger {
                    ledger.fail("Unable to start replay capture worker");
                }
            })?;
        let until=Instant::now()+STARTUP+TICK;
        while worker.running() && Instant::now()<until {
            if worker.ready(){return Ok(worker);}
            thread::sleep(TICK);
        }
        if lease.valid() && let Some(ledger) = &ledger {
            // A startup timeout cannot be reclassified by Stop/join below.
            ledger.fail(if worker.wake.ensure_current().is_err() {
                "Replay source crossed suspend or wake generation"
            } else { "No first approved recording frame" });
        }
        worker.finish();Err(io::Error::other("approved game recording unavailable"))
    }
    pub(super) fn audio_expected(&self)->bool{self.expects_audio}
    pub(super) fn ready(&self)->bool{
        !self.stop.load(Ordering::Acquire) && self.ready.load(Ordering::Acquire)
            && self.running()
    }
    pub(super) fn encoder_readback(&self) -> Option<RecordingEncoderReadback> {
        if !self.ready() || !self.running() { return None; }
        match self.actual_encoder.load(Ordering::Acquire) {
            1 => Some(RecordingEncoderReadback::Hardware),
            2 => Some(RecordingEncoderReadback::Software),
            _ => None,
        }
    }
    pub(super) fn running(&self)->bool{
        self.worker.as_ref().is_some_and(|h|!h.is_finished()) && self.wake.ensure_current().is_ok()
    }
    #[cfg(test)]
    pub(super) fn synthetic_started_worker(
        expects_audio: bool, work: impl FnOnce(Arc<AtomicBool>) -> Result<u64> + Send + 'static,
    ) -> Self {
        // No capture, encoder, display or game is opened. Only the worker's
        // source is synthetic; report, join, manager and Stop paths are real.
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let ready = Arc::new(AtomicBool::new(true));
        let ack = ready.clone();
        let fault = Arc::new(OnceLock::new());
        let observed = fault.clone();
        let worker = thread::spawn(move || {
            let result = work(flag);
            ack.store(false, Ordering::Release);
            report_worker_end(result, true, Some(&observed))
        });
        Self { stop, ready, worker: Some(worker), joined: None, manual_fault: Some(fault),
            expects_audio, wake: WakeFence::current().expect("read local monotonic clocks"),
            actual_encoder: Arc::new(AtomicU8::new(2)) }
    }
    pub(super) fn manual_terminal_fault(&self) -> Option<&'static str> {
        self.manual_fault.as_ref()?.get().copied()
    }
    pub(super) fn finish_frames(&mut self) -> std::result::Result<u64, &'static str> {
        self.stop.store(true,Ordering::Release);
        let end = *self.joined.get_or_insert_with(|| {
            self.worker.take().and_then(|worker| worker.join().ok()).unwrap_or(Err(None))
        });
        end.map(std::num::NonZeroU64::get)
            .map_err(|reason| reason.unwrap_or("Recording encoder could not finalize the stream"))
    }
    pub(super) fn finish(&mut self)->bool { self.finish_frames().is_ok() }
}
impl Drop for Capture {fn drop(&mut self){self.finish();}}

fn cancelled() -> io::Error { io::Error::new(io::ErrorKind::Interrupted, "recording stopped") }

// Only the actual nonblocking pipe write can convert raw EINTR to a
// no-byte retry. An Interrupted error from a grant, source, clock or
// cancelled() remains an error, even when a private packet is half written.
enum PipeWriteAttempt {
    Written(usize),
    Retry,
}
fn pipe_write_once(write: impl FnOnce() -> Result<usize>) -> Result<PipeWriteAttempt> {
    match write() {
        Err(e) if e.raw_os_error() == Some(libc::EINTR) => Ok(PipeWriteAttempt::Retry),
        result => result.map(PipeWriteAttempt::Written),
    }
}

// One packet, one cursor. Every retry returns to the caller's same
// deadline/freshness/wake/source gate with only the untransferred bytes.
// No packet accounting or new admission occurs here.
fn write_packet_chunks<'a>(
    chunks: impl IntoIterator<Item = &'a [u8]>,
    partial: &mut bool,
    mut attempt: impl FnMut(&[u8], bool) -> Result<PipeWriteAttempt>,
) -> Result<bool> {
    let mut accepted = false;
    for mut bytes in chunks {
        while !bytes.is_empty() {
            match attempt(bytes, accepted)? {
                PipeWriteAttempt::Retry => continue,
                PipeWriteAttempt::Written(0) => return Err(io::ErrorKind::WriteZero.into()),
                PipeWriteAttempt::Written(n) => {
                    accepted = true;
                    *partial = true;
                    bytes = &bytes[n..];
                }
            }
        }
    }
    Ok(accepted)
}

fn check(stop: &AtomicBool, deadline: Instant) -> Result<()> {
    if stop.load(Ordering::Acquire) { Err(cancelled()) }
    else if Instant::now() >= deadline { Err(io::ErrorKind::TimedOut.into()) } else { Ok(()) }
}
fn set_nonblock(fd: RawFd) -> Result<()> {
    // SAFETY: an owned, live descriptor; only its status flags are modified.
    let old = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if old < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, old | libc::O_NONBLOCK) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}
fn poll(fd: RawFd, events: i16) -> Result<i16> {
    let mut p = libc::pollfd { fd, events, revents: 0 };
    // SAFETY: one valid mutable pollfd; bounded waits keep stop responsive.
    if unsafe { libc::poll(&mut p, 1, TICK.as_millis() as i32) } < 0 {
        let e=io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted { return Err(e); }
        return Ok(0);
    }
    if p.revents & (libc::POLLERR|libc::POLLHUP|libc::POLLNVAL) != 0 {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(p.revents)
}
// A tight immutable snapshot is already contiguous, so send one slice
// rather than one write/admission per row. Padded snapshots still expose only
// the exact pixel rows. There is no repack, extra copy or new source.
fn frame_payload_chunks(pixels: &[u8], stride: usize, row: usize)
    -> Result<impl Iterator<Item = &[u8]>> {
    if row == 0 || row > stride || pixels.is_empty() || pixels.len() % stride != 0 {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let (chunk, payload) = if stride == row { (pixels.len(), pixels.len()) } else { (stride, row) };
    Ok(pixels.chunks_exact(chunk).map(move |padded| &padded[..payload]))
}

// Submit whole frames: honoring a stop between rows feeds FFmpeg a truncated
// rawvideo packet at EOF. Once a frame starts, drain it with ONE bounded
// deadline (not a fresh timeout for every padded screen row).
// The native codec roundtrip probe uses this same helper in production.
fn write_frame(pixels: &[u8], stride: usize, row: usize, stop: &AtomicBool,
    mut write: impl FnMut(&[u8]) -> Result<usize>, mut writable: impl FnMut() -> Result<()>) -> Result<()> {
    let deadline = Instant::now() + TIMEOUT;
    check(stop, deadline)?;
    for mut src in frame_payload_chunks(pixels, stride, row)? {
        while !src.is_empty() {
            if Instant::now() >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
            match write(src) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(n) => src = &src[n..],
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => writable()?,
                Err(e) => return Err(e),
            }
        }
    }
    Ok(())
}


#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Spec { format:u32,width:u32,height:u32,stride:u32 }
impl Spec {
    fn of(frame:&GameFrame)->Self{Self{format:frame.format,width:frame.width,height:frame.height,stride:frame.stride}}
    fn pix_fmt(self)->Result<&'static str>{
        if !cfg!(target_endian="little"){return Err(io::Error::other("unsupported frame endianness"));}
        match self.format{XR24=>Ok("bgr0"),AR24=>Ok("bgra"),_=>Err(io::Error::other("unsupported game frame format"))}
    }
    fn row(self)->Result<usize>{
        if self.width==0 || self.height==0 || self.width>16384 || self.height>16384 ||
            self.stride<self.width*4 || self.stride%4!=0 {return Err(io::Error::other("invalid game frame geometry"));}
        Ok(self.width as usize*4)
    }
    fn size(self)->Result<usize>{
        self.pix_fmt()?; self.row()?;
        (self.stride as usize).checked_mul(self.height as usize).filter(|n|*n<=MAX_FRAME)
            .ok_or_else(||io::Error::other("game frame exceeds snapshot limit"))
    }
    // The packet length comes from this exact descriptor's geometry. A whole
    // extra/missing row also passes stride alignment, but must not flow into
    // the next Matroska packet. Never infer a layout from the scratch length.
    fn payload<'a>(self, pixels: &'a [u8]) -> Result<impl Iterator<Item = &'a [u8]>> {
        let row = self.row()?;
        if pixels.len() != self.size()? { return Err(io::ErrorKind::InvalidData.into()); }
        frame_payload_chunks(pixels, self.stride as usize, row)
    }
    fn geometry(self,other:Self)->bool{(self.format,self.width,self.height)==(other.format,other.width,other.height)}
}
// Scratch belongs to a single admitted frame layout. Keep no retired
// allocation on resize, failed/partial reads, or stale frame rejection.
#[derive(Default)]
struct FrameScratch(Vec<u8>);
impl FrameScratch {
    fn retire(&mut self) { self.0 = Vec::new(); }
    fn read_current(&mut self, bytes: usize, previous: u64, pts: u64,
        current: impl FnOnce() -> Result<()>, read: impl FnOnce(&mut [u8]) -> Result<()>,
    ) -> std::result::Result<(), SnapshotReadError> {
        let result = (|| {
            read_continuous_surface(previous, pts, || {
                if bytes == 0 || bytes > MAX_FRAME { return Err(io::ErrorKind::InvalidData.into()); }
                if self.0.len() != bytes {
                    self.retire();
                    self.0.resize(bytes, 0);
                }
                Ok(())
            }).map_err(SnapshotReadError::Surface)?;
            // Changing stride can allocate/initialize a full snapshot. The
            // earlier permission/freshness check predates that work. Admit the
            // read of this held descriptor here, not just the later pipe write.
            current().map_err(SnapshotReadError::Gate)?;
            read(&mut self.0).map_err(SnapshotReadError::Surface)
        })();
        if result.is_err() { self.retire(); }
        result
    }
    fn pixels(&self) -> &[u8] { &self.0 }
}

// A stop or stale timestamp while preparing scratch is not a malformed
// surface. Preserve its ordinary finalization/recycle path.
#[derive(Debug)]
enum SnapshotReadError { Gate(io::Error), Surface(io::Error) }

#[derive(Default)]
struct FrameOrder {
    last: Option<(u64,u64,u64,u64)>,
    retired: bool,
}
impl FrameOrder {
    fn accept(&mut self, epoch:u64,seq:u64,commit:u64,pts:u64)->bool{
        if self.retired||epoch==0||seq==0||commit==0||pts==0||self.last.is_some_and(|(e,s,c,p)|
            epoch!=e||seq<=s||commit<=c||pts<=p){return false;}
        self.last=Some((epoch,seq,commit,pts));true
    }
    fn admitted_size(&mut self, baseline: Option<Spec>, spec: Spec, id: (u64, u64, u64, u64)) -> Result<usize> {
        let result = (|| {
            let size = spec.size()?;
            if baseline.is_some_and(|initial| !initial.geometry(spec)) {
                return Err(io::Error::other("approved game changed layout"));
            }
            if !self.accept(id.0, id.1, id.2, id.3) {
                return Err(io::Error::other("game stream identity changed"));
            }
            Ok(size)
        })();
        // A malformed descriptor is terminal for this encoder generation.
        // A later matching layout or epoch must use a new observation/grant.
        if result.is_err() { self.retired = true; }
        result
    }
}
fn now_monotonic_ns()->Result<u64>{
    let mut value=libc::timespec{tv_sec:0,tv_nsec:0};
    // SAFETY: CLOCK_MONOTONIC and one initialized writable result.
    if unsafe{libc::clock_gettime(libc::CLOCK_MONOTONIC,&mut value)}!=0{return Err(io::Error::last_os_error());}
    Ok((value.tv_sec as u64).saturating_mul(1_000_000_000).saturating_add(value.tv_nsec as u64))
}
#[derive(Clone)]
struct GameStream(Arc<Mutex<GameFrames>>);
impl GameStream {
    fn status(&self) -> StreamStatus {
        self.0.lock().map_or(StreamStatus::Lost, |game| game.status())
    }
    fn is_live(&self) -> bool { self.status() == StreamStatus::Live }
    fn can_recycle(&self, stop: &AtomicBool, wake: WakeFence) -> bool {
        !stop.load(Ordering::Acquire) && wake.epoch_current() && self.is_live()
    }
    fn close(&self) -> StreamStatus {
        match self.0.lock() {
            Ok(game) => game.close(),
            Err(error) => { error.into_inner().close(); StreamStatus::Lost }
        }
    }
    fn lose_source(&self) {
        match self.0.lock() {
            Ok(game) => game.lose_source(),
            Err(error) => error.into_inner().lose_source(),
        }
    }
    fn next_frame(&self)->Result<Option<GameFrame>>{
        self.0.lock().map_err(|_|io::Error::other("game stream unavailable"))?.next_frame(TICK)
    }
}
fn input_lease_current(game:&GameStream,grant:&CaptureGrant,stop:&AtomicBool)->Result<()>{
    let status = game.status();
    if status == StreamStatus::Lost { return Err(status.frame_error()); }
    if stop.load(Ordering::Acquire)||!grant.valid(){return Err(cancelled());}
    stream_end(false,false,status)
}
fn input_current(game:&GameStream,grant:&CaptureGrant,stop:&AtomicBool,pts:u64)->Result<()>{
    input_lease_current(game,grant,stop)?;
    with_fresh_video(pts, now_monotonic_ns, || Ok(()))
}
// Test the original compositor PTS at the actual nonblocking write, after any
// grant/stream lock wait. Retrying or draining one private frame on cover
// neither renews the source clock nor authorizes another frame.
fn with_fresh_video<T>(pts:u64, now:impl FnOnce()->Result<u64>, admit:impl FnOnce()->Result<T>)->Result<T>{
    if !now()?.checked_sub(pts).is_some_and(|age|age<=FRESH_NS) {
        return Err(io::ErrorKind::TimedOut.into());
    }
    admit()
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct VerifiedCodec {
    encode: VideoEncoder,
    hardware_decode: bool,
}

const PROBE_PTS_MS: [u64; 3] = [0, 37, 112];
const MAX_PROBE_REPORT: u64 = 64 * 1024;
const IRIS_FIRST_HEADER_SETTS: &str =
    "setts=pts=PTS:dts=DTS-not(N)*not(DTS)*not(NEXT_DTS)*not(PTS)*not(NEXT_PTS)";

/// Fixed at admission. The unscaled source still owns the frame layout,
/// authorization, and packet sizes; only the encoder may reduce the image.
#[derive(Clone, Copy)]
struct VideoPlan {
    quality: RecordingQuality,
    resize: Option<(u32, u32)>,
}

impl VideoPlan {
    fn new(video: RecordingVideo, spec: Spec) -> Result<Self> {
        spec.size()?;
        let resize = video.resize(spec.width, spec.height);
        if matches!(resize, Some((0, _))) {
            return Err(io::Error::other("game frame too narrow for requested height"));
        }
        Ok(Self { quality: video.quality, resize })
    }

    fn output_size(self, spec: Spec) -> (u32, u32) {
        self.resize.unwrap_or((spec.width.next_multiple_of(2), spec.height.next_multiple_of(2)))
    }
}

fn video_encoding_args(encoder: VideoEncoder, plan: VideoPlan) -> Vec<std::ffi::OsString> {
    // Iris accepts linear NV12. Q08C is an opaque tiled format, not a variant
    // of our BGRA snapshots or a raw NV12 frame. Use the same conversion and
    // encoder options for preflight, manual capture, and the replay ring.
    let pix_fmt = if encoder == VideoEncoder::V4l2 { "nv12" } else { "yuv420p" };
    let filter = match plan.resize {
        Some((w, h)) => format!("scale={w}:{h},setsar=1,format={pix_fmt}"),
        None => format!("pad=ceil(iw/2)*2:ceil(ih/2)*2,format={pix_fmt}"),
    };
    let mut args = Vec::new();
    let mut add = |v: &[&str]| args.extend(v.iter().map(std::ffi::OsString::from));
    add(&["-vf", &filter, "-c:v", encoder.name(), "-pix_fmt", pix_fmt,
        "-fps_mode", "vfr", "-enc_time_base", "1:1000", "-bf", "0"]);
    match encoder {
        VideoEncoder::X264 => add(&["-preset", "ultrafast", "-tune", "zerolatency", "-crf", plan.quality.crf()]),
        _ => add(&["-b:v", &format!("{}k", plan.quality.bitrate_kbps())]),
    }
    if encoder == VideoEncoder::V4l2 {
        // Iris may emit a parameter-only packet before its first picture, both
        // with zero DTS/PTS. Make the first DTS one tick earlier only for that
        // initial duplicate-zero pair. Keep the presentation timeline intact.
        add(&["-bsf:v", IRIS_FIRST_HEADER_SETTS]);
    }
    args
}

struct ProbeGate<'a> {
    stop: &'a AtomicBool,
    allowed: &'a dyn Fn() -> bool,
    until: Instant,
}

impl ProbeGate<'_> {
    fn check(&self) -> Result<()> {
        if self.stop.load(Ordering::Acquire) || !(self.allowed)() {
            return Err(cancelled());
        }
        check(self.stop, self.until)
    }

    fn stage_deadline(&self) -> Instant {
        (Instant::now() + TIMEOUT).min(self.until)
    }
}

fn wait_probe_child(child: &mut Child, gate: &ProbeGate<'_>, deadline: Instant) -> Result<bool> {
    drop(child.stdin.take());
    loop {
        if let Err(e) = gate.check() {
            super::terminate_and_reap(child);
            return Err(e);
        }
        if Instant::now() >= deadline {
            super::terminate_and_reap(child);
            return Err(TargetProbeFault::tool(io::ErrorKind::TimedOut.into()));
        }
        match child.try_wait() {
            Ok(Some(s)) => {
                gate.check()?;
                return Ok(s.success());
            }
            Ok(None) => thread::sleep(TICK.min(deadline.saturating_duration_since(Instant::now()))),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => {
                super::terminate_and_reap(child);
                return Err(TargetProbeFault::tool(error));
            }
        }
    }
}

fn probe_report(cmd: &mut std::process::Command, gate: &ProbeGate<'_>) -> Result<Option<String>> {
    probe_report_with_stderr(cmd, gate, Stdio::null()).map(|(out, _)| out)
}

fn probe_report_with_stderr(
    cmd: &mut std::process::Command,
    gate: &ProbeGate<'_>,
    stderr: Stdio,
) -> Result<(Option<String>, Option<std::process::ExitStatus>)> {
    gate.check()?;
    let report = tempfile::tempfile()?;
    let deadline = gate.stage_deadline();
    let mut child = cmd.stdin(Stdio::null()).stderr(stderr)
        .stdout(report.try_clone()?).spawn().map_err(TargetProbeFault::tool)?;
    let ok = wait_probe_child(&mut child, gate, deadline)?;
    let status = child.try_wait().ok().flatten();
    if !ok {
        return Ok((None, status));
    }
    let size = report.metadata()?.len();
    if size == 0 || size > MAX_PROBE_REPORT {
        return Ok((None, status));
    }
    let mut bytes = vec![0; size as usize];
    report.read_exact_at(&mut bytes, 0)?;
    gate.check()?;
    Ok((String::from_utf8(bytes).ok(), status))
}

fn probe_encode_command(path: &Path, plan: VideoPlan, encoder: VideoEncoder,
    output: &Path) -> std::process::Command {
    let mut cmd = media_command(path);
    cmd.args(["-hide_banner", "-v", "error", "-xerror", "-nostdin", "-n", "-copyts",
        "-protocol_whitelist", "pipe", "-f", "matroska", "-i", "pipe:0", "-map", "0:v:0"]);
    let iris = encoder == VideoEncoder::V4l2;
    if !iris { cmd.args(["-frames:v", "3"]); }
    // Iris drains to EOF after the writer sends the three real probe frames.
    cmd.arg("-an").args(video_encoding_args(encoder, plan));
    if iris { cmd.args(iris_ts_output_args(false)); }
    else { cmd.args(["-f", "matroska"]).arg(output); }
    cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null());
    cmd
}

fn encode_probe(path: &Path, spec: Spec, plan: VideoPlan, encoder: VideoEncoder,
    output: &Path, grant: &CaptureGrant, gate: &ProbeGate<'_>) -> Result<bool> {
    gate.check()?;
    let size = spec.row()?.checked_mul(spec.height as usize)
        .filter(|&n| n <= MAX_FRAME).ok_or(io::ErrorKind::InvalidData)?;
    let header = packet_header(Some(spec))?;
    let sample = vec![128u8; size]; // synthetic, never game or desktop pixels
    let deadline = gate.stage_deadline();
    let iris = encoder == VideoEncoder::V4l2;
    let cmd = probe_encode_command(path, plan, encoder, output);
    gate.check()?;
    let mut children = EncodeChildren::spawn(cmd, path, iris.then_some((output, false))).map_err(TargetProbeFault::tool)?;
    let sent = (|| -> Result<()> {
        let mut input = children.video.stdin.take().ok_or(io::ErrorKind::BrokenPipe)?;
        let fd = input.as_raw_fd();
        set_nonblock(fd)?;
        let mut send = |mut bytes: &[u8]| -> Result<()> {
            while !bytes.is_empty() {
                gate.check()?;
                if Instant::now() >= deadline {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                // Scope checked under the existing lease fence for one
                // nonblocking write, never held across polling or child wait.
                match grant.submit_if_current(|| input.write(bytes)) {
                    Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                    Ok(n) => bytes = &bytes[n..],
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        poll(fd, libc::POLLOUT)?;
                    }
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        };
        send(&header)?;
        for ms in PROBE_PTS_MS {
            send(&packet_prefix(ms, size))?;
            send(&sample)?;
        }
        Ok(())
    })();
    if let Err(error) = sent {
        children.abort();
        gate.check()?;
        // Early codec exit can close its input. An unrelated I/O/tool failure
        // can still fall back, but is not proof that this geometry was rejected.
        return if error.kind() == io::ErrorKind::BrokenPipe { Ok(false) }
            else { Err(TargetProbeFault::tool(error)) };
    }
    let finished = children.finish(deadline, || gate.check());
    let finished = if matches!(finished, Ok(false)) && Instant::now() >= deadline {
        Err(io::ErrorKind::TimedOut.into())
    } else { finished };
    finish_probe_attempt(gate, finished)
}

// A failed encoder/report belongs to this synthetic candidate; it does not
// preclude trying a software candidate. A lost grant or shared deadline does.
fn finish_probe_attempt(gate: &ProbeGate<'_>, settled: Result<bool>) -> Result<bool> {
    gate.check()?;
    match settled {
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(false),
        other => other.map_err(TargetProbeFault::tool),
    }
}

fn probe_pts_match(pts: &[i64]) -> bool {
    pts.len() == PROBE_PTS_MS.len() && pts.iter().zip(PROBE_PTS_MS)
        .all(|(&time, offset)| time.checked_sub(pts[0]) == Some(offset as i64))
}

fn probe_mux_evidence(report: &str, width: u32, height: u32) -> bool {
    let mut geometry_ok = false;
    let mut pts = Vec::new();
    for line in report.lines().filter(|line| !line.is_empty()) {
        let mut parts = line.split('|');
        match parts.next() {
            Some("packet") => {
                let Some(time) = parts.find_map(|v| v.strip_prefix("pts="))
                    .and_then(|v| v.parse().ok()) else { return false };
                if pts.len() == PROBE_PTS_MS.len() { return false }
                pts.push(time);
            }
            Some("stream") if !geometry_ok => {
                let (mut w, mut h, mut tb) = (None, None, None);
                for field in parts {
                    if let Some(v) = field.strip_prefix("width=") { w = v.parse().ok(); }
                    if let Some(v) = field.strip_prefix("height=") { h = v.parse().ok(); }
                    if let Some(v) = field.strip_prefix("time_base=") { tb = Some(v); }
                }
                if (w, h, tb) != (Some(width), Some(height), Some("1/1000")) { return false }
                geometry_ok = true;
            }
            _ => return false,
        }
    }
    geometry_ok && probe_pts_match(&pts)
}

fn iris_h264_header(report: &str) -> bool {
    let first = report.lines().find(|row| row.starts_with("packet|"));
    let video = report.lines().find(|row| row.starts_with("stream|"));
    first.is_some_and(|row| {
        row.split('|').any(|field| field == "pts=0")
            && row.split('|').filter_map(|field| field.strip_prefix("flags="))
                .any(|flags| flags.starts_with('K') && !flags.contains('C'))
    }) && video.is_some_and(|row| {
        row.split('|').any(|field| field == "codec_name=h264")
            && row.split('|').filter_map(|field| field.strip_prefix("extradata_size="))
                .filter_map(|value| value.parse::<u64>().ok())
                .any(|size| size > 7 && size <= MAX_PROBE_REPORT)
    })
}

fn probe_decode_evidence(report: &str, width: u32, height: u32) -> bool {
    let dims = format!("#dimensions 0: {width}x{height}");
    let pixel_bytes = u64::from(width) * u64::from(height) * 3 / 2; // forced yuv420p hash input
    let mut pts = Vec::new();
    let (mut geometry_ok, mut tb_ok) = (false, false);
    for line in report.lines().map(str::trim).filter(|line| !line.is_empty()) {
        if line.starts_with('#') {
            geometry_ok |= line == dims;
            tb_ok |= line == "#tb 0: 1/1000";
            continue;
        }
        let fields: Vec<_> = line.split(',').map(str::trim).collect();
        if fields.len() != 6 || fields[0] != "0" || pts.len() == PROBE_PTS_MS.len()
            || fields[4].parse::<u64>() != Ok(pixel_bytes)
            || fields[5].len() != 64 || !fields[5].bytes().all(|b| b.is_ascii_hexdigit()) {
            return false;
        }
        let Ok(time) = fields[2].parse::<i64>() else { return false };
        pts.push(time);
    }
    geometry_ok && tb_ok && probe_pts_match(&pts)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ProbeDecoder { V4l2, Software }

fn verify_probe_decoding(encoder: VideoEncoder, gate: &ProbeGate<'_>,
    mut verify: impl FnMut(ProbeDecoder) -> Result<bool>) -> Result<Option<VerifiedCodec>> {
    // One encode, one confined artifact. A failed hardware decoder does not
    // invalidate a hardware encode if an independently selected software
    // decoder proves those same bytes.
    gate.check()?;
    let mut tool_failure = None;
    if encoder == VideoEncoder::V4l2 {
        let outcome = verify(ProbeDecoder::V4l2);
        gate.check()?;
        match outcome {
            Ok(true) => return Ok(Some(VerifiedCodec { encode: encoder, hardware_decode: true })),
            Ok(false) => {}
            Err(error) if matches!(TargetProbeFault::of(&error), Some(TargetProbeFault::Tool)) =>
                tool_failure = Some(error),
            Err(error) => return Err(error),
        }
    }
    gate.check()?;
    let verified = verify(ProbeDecoder::Software)?;
    gate.check()?;
    if !verified && let Some(error) = tool_failure { return Err(error); }
    Ok(verified.then_some(VerifiedCodec { encode: encoder, hardware_decode: false }))
}

fn select_probe_codec(available: impl IntoIterator<Item = VideoEncoder>, gate: &ProbeGate<'_>,
    mut attempt: impl FnMut(VideoEncoder) -> Result<Option<VerifiedCodec>>) -> Result<VerifiedCodec> {
    let mut tool_failure = None;
    for codec in available {
        gate.check()?;
        let outcome = attempt(codec);
        gate.check()?;
        match outcome {
            Ok(Some(codec)) => return Ok(codec),
            Ok(None) => {}
            Err(error) if matches!(TargetProbeFault::of(&error), Some(TargetProbeFault::Tool)) =>
                tool_failure = Some(error),
            Err(error) => return Err(error),
        }
    }
    // Includes an empty iterator: a retired source is not a codec verdict.
    gate.check()?;
    Err(tool_failure.unwrap_or_else(|| io::Error::other(TargetProbeFault::Exhausted)))
}

// The recording destination, not a global tempfile or an error's text, owns
// a storage receipt. A tool that could not be run is not a tested codec.
#[derive(Debug)]
enum TargetProbeFault { Exhausted, Directory(&'static str), Tool }
impl TargetProbeFault {
    fn reason(&self) -> &'static str {
        match self {
            Self::Exhausted => "Recording encoder unavailable",
            Self::Directory(reason) => reason,
            Self::Tool => "Approved game recording backend is unavailable",
        }
    }
    fn of(error: &io::Error) -> Option<&Self> { error.get_ref()?.downcast_ref() }
    fn tool(error: io::Error) -> io::Error { io::Error::new(error.kind(), Self::Tool) }
}
impl std::fmt::Display for TargetProbeFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.reason()) }
}
impl std::error::Error for TargetProbeFault {}

fn probe_directory<T>(create: impl FnOnce() -> Result<T>) -> Result<T> {
    create().map_err(|error| match super::recording_volume_error(&error)
        .filter(|why| super::recording_volume_exhausted(why)) {
        Some(reason) => io::Error::new(error.kind(), TargetProbeFault::Directory(reason)),
        None => error,
    })
}

fn target_roundtrip(path: &Path, spec: Spec, plan: VideoPlan, dir: &Path,
    grant: &CaptureGrant, stop: &AtomicBool, until: Instant, game: &GameStream, wake: WakeFence,
    allow_hardware_encoding: bool) -> Result<VerifiedCodec> {
    // The synthetic probe owns no game pixels, but its candidate and deadline
    // still belong to the same live source. Do not spin through fallback
    // codecs after that source (or its wake generation) is already gone.
    let allowed = || grant.valid() && wake.epoch_current() && game.is_live();
    let gate = ProbeGate { stop, allowed: &allowed, until };
    gate.check()?;
    let mut inventory = media_command(path);
    inventory.args(["-hide_banner", "-encoders"]);
    let listing = probe_report(&mut inventory, &gate)?
        .ok_or_else(||io::Error::other("FFmpeg video encoders unavailable"))?;
    let probe = super::find_executable_in_path("ffprobe")
        .ok_or_else(||io::Error::other("FFprobe unavailable"))?;
    spec.size()?;
    let (width, height) = plan.output_size(spec);
    select_probe_codec(VideoEncoder::capture_candidates(&listing, allow_hardware_encoding), &gate, |encoder| {
        let temp = probe_directory(|| tempfile::Builder::new().prefix(".codec-").tempdir_in(dir))?;
        let output = temp.path().join("roundtrip.mkv");
        if !encode_probe(path, spec, plan, encoder, &output, grant, &gate)? {
            return Ok(None);
        }
        let mut inspect = iris_probe_inspection(&probe, &output);
        let Some(report) = probe_report(&mut inspect, &gate)? else { return Ok(None) };
        if !probe_mux_evidence(&report, width, height)
            || (encoder == VideoEncoder::V4l2 && !iris_h264_header(&report)) {
            return Ok(None);
        }
        verify_probe_decoding(encoder, &gate, |decoder| {
            let mut decode = probe_decode_command(path, &output, encoder, decoder);
            Ok(probe_report(&mut decode, &gate)?.is_some_and(|text| probe_decode_evidence(&text, width, height)))
        })
    })
}

fn iris_probe_inspection(probe: &Path, output: &Path) -> std::process::Command {
    let mut inspect = media_command(probe);
    inspect.args(["-v", "error", "-protocol_whitelist", "file", "-f", "matroska",
        "-select_streams", "v:0",
        "-show_entries", "packet=pts,flags:stream=width,height,time_base,codec_name,extradata_size",
        "-of", "compact=p=1:nk=0"]).arg(output);
    inspect
}

fn probe_decode_command(path: &Path, output: &Path, encoder: VideoEncoder, decoder: ProbeDecoder)
    -> std::process::Command {
    let mut decode = media_command(path);
    decode.args(["-nostdin", "-v", "error", "-xerror", "-copyts",
        "-protocol_whitelist", "file", "-f", "matroska"]);
    match decoder {
        ProbeDecoder::V4l2 => decode.args(["-c:v", "h264_v4l2m2m"]),
        ProbeDecoder::Software => {
            let codec = if encoder == VideoEncoder::Mpeg4 { "mpeg4" } else { "h264" };
            decode.args(["-hwaccel", "none", "-c:v", codec])
        }
    };
    decode.arg("-i").arg(output).args(["-map", "0:v:0", "-an", "-pix_fmt", "yuv420p",
        "-fps_mode", "passthrough", "-enc_time_base", "1:1000", "-f", "framehash",
        "-hash", "sha256", "pipe:1"]);
    decode
}

// Single-track streaming Matroska: timestamps are the source monotonic clock,
// not pipe arrival time. A common video origin also anchors the PCM fd3 stream.
// EBML uses an eight-byte size to keep bounded packet framing straightforward.
fn ebml_prefix(out:&mut Vec<u8>, id:u32, size:usize) {
    let bytes=id.to_be_bytes();
    out.extend_from_slice(&bytes[id.leading_zeros() as usize/8..]);
    out.extend_from_slice(&((1u64<<56)|size as u64).to_be_bytes());
}
fn element(out:&mut Vec<u8>,id:u32,data:&[u8]){
    ebml_prefix(out,id,data.len());out.extend_from_slice(data);
}
fn uint(out:&mut Vec<u8>,id:u32,value:u64){
    let b=value.to_be_bytes();let skip=(value.leading_zeros() as usize/8).min(7);
    element(out,id,&b[skip..]);
}
fn packet_header(spec:Option<Spec>)->Result<Vec<u8>>{
    let mut header=Vec::new();
    for (i,v) in [(0x4286,1),(0x42F7,1),(0x42F2,4),(0x42F3,8),(0x4287,4),(0x4285,2)]{uint(&mut header,i,v);}
    element(&mut header,0x4282,b"matroska");
    let mut stream=Vec::new();element(&mut stream,0x1A45DFA3,&header);
    stream.extend_from_slice(&[0x18,0x53,0x80,0x67,0x01,0xff,0xff,0xff,0xff,0xff,0xff,0xff]);
    let mut info=Vec::new();uint(&mut info,0x2AD7B1,1_000_000);
    element(&mut info,0x4D80,b"Aurora");element(&mut info,0x5741,b"Aurora");
    element(&mut stream,0x1549A966,&info);
    let mut track=Vec::new();uint(&mut track,0xD7,1);uint(&mut track,0x73C5,1);
    uint(&mut track,0x9C,0); // no lacing
    if let Some(spec)=spec {
        spec.size()?;uint(&mut track,0x83,1);
        // Nominal video cadence only. Cluster and packet timestamps stay in
        // source-relative milliseconds; audio does not acquire a video duration.
        uint(&mut track,0x23E383,1_000_000_000/u64::from(FPS));
        element(&mut track,0x86,b"V_UNCOMPRESSED");
        let mut video=Vec::new();uint(&mut video,0xB0,spec.width.into());uint(&mut video,0xBA,spec.height.into());
        element(&mut video,0x2EB524,b"BGRA");element(&mut track,0xE0,&video);
    } else {
        uint(&mut track,0x83,2);element(&mut track,0x86,b"A_PCM/INT/LIT");
        let mut audio=Vec::new();element(&mut audio,0xB5,&48000f64.to_be_bytes());
        uint(&mut audio,0x9F,2);uint(&mut audio,0x6264,16);element(&mut track,0xE1,&audio);
    }
    let mut tracks=Vec::new();element(&mut tracks,0xAE,&track);element(&mut stream,0x1654AE6B,&tracks);
    Ok(stream)
}
fn packet_prefix(pts_ms:u64,bytes:usize)->Vec<u8>{
    let mut clock=Vec::new();uint(&mut clock,0xE7,pts_ms);
    let mut result=Vec::new();
    ebml_prefix(&mut result,0x1F43B675,clock.len()+1+8+4+bytes);
    result.extend(clock);ebml_prefix(&mut result,0xA3,4+bytes);
    result.extend_from_slice(&[0x81,0,0,0x80]);result
}
fn relative_pts(origin:u64,pts:u64,previous:Option<u64>)->Result<u64>{
    let ms=pts.checked_sub(origin).ok_or_else(||io::Error::other("packet predates video origin"))?/1_000_000;
    if origin==0||previous.is_some_and(|p|ms<=p){return Err(io::Error::other("packet timestamp did not advance"));}
    Ok(ms)
}
// Matroska's packet clock has millisecond resolution. Two distinct, strictly
// ordered compositor nanosecond timestamps may quantize to the same tick.
// A second packet at that tick is not admissible, but it is not a replaced
// or non-monotonic source. Retire just that held frame before any read.
fn video_packet_pts(origin: u64, completed: u64, pts: u64, previous_ms: Option<u64>) -> Result<Option<u64>> {
    if let Some(previous) = previous_ms {
        // Only the same completed timeline, with strictly advancing real
        // source PTS and intact continuity, may discard a redundant tick.
        // Never coalesce a replay, a backward timestamp, or a source gap.
        if completed == 0 || !source_gap_valid(completed, pts)
            || relative_pts(origin, completed, None)? != previous
        { return Err(io::Error::other("source video timeline interrupted")); }
        if relative_pts(origin, pts, None)? == previous {
            return Ok(None);
        }
    }
    relative_pts(origin, pts, previous_ms).map(Some)
}
fn ffmpeg_args(spec:Spec,encoder:VideoEncoder,plan:VideoPlan,target:&Target,audio:bool)
    ->Result<Vec<std::ffi::OsString>>{
    let mut args=Vec::new();
    let mut add=|v:&[&str]|args.extend(v.iter().map(std::ffi::OsString::from));
    spec.size()?;
    add(&["-hide_banner","-loglevel","error","-xerror","-nostdin","-n","-copyts",
        "-protocol_whitelist","pipe","-thread_queue_size","4","-analyzeduration","0",
        "-probesize","32","-f","matroska","-i","pipe:0"]);
    if audio {
        add(&["-protocol_whitelist","pipe","-thread_queue_size","8","-analyzeduration","0",
            "-probesize","32","-f","matroska","-i","pipe:3","-map","0:v:0","-map","1:a:0",
            "-c:a","aac","-b:a","160k"]);
    }else{add(&["-map","0:v:0","-an"]);}
    // Snapshot rows already describe game presentation, not wl_output transform.
    args.extend(video_encoding_args(encoder,plan));
    if let Target::Ring(_,_) = target {
        let force = format!("expr:gte(t,n_forced*{LIVE_SEGMENT_SECS})");
        let gop = (FPS * LIVE_SEGMENT_SECS).to_string();
        args.extend(["-force_key_frames", force.as_str(), "-g", gop.as_str()]
            .into_iter().map(std::ffi::OsString::from));
    }
    // Iris packet flags at the encoder output do not reliably identify IDR.
    // Send the unchanged coded access units through a continuous TS pipe so
    // the second process can discover their actual key status by demuxing.
    if encoder == VideoEncoder::V4l2 {
        let timeline = if matches!(target, Target::Ring(_, _)) {
            IrisTsTimeline::Ring
        } else {
            IrisTsTimeline::Linear
        };
        args.extend(iris_ts_output_args_for(audio, timeline).into_iter().map(std::ffi::OsString::from));
        return Ok(args);
    }
    let out = match target {
        Target::Manual(out) => {
            args.extend(MANUAL_MUX_ARGS.into_iter().map(std::ffi::OsString::from));
            out
        }
        Target::Ring(out,_) => { args.extend(ring_segment_args(audio)); out }
    };
    args.push(out.as_os_str().to_owned());Ok(args)
}

fn ring_segment_args(software_aac: bool) -> Vec<std::ffi::OsString> {
    let seconds = LIVE_SEGMENT_SECS.to_string();
    // A direct AAC encode can start one priming packet before the first
    // video at zero. Shifting both tracks inside the child TS mux avoids
    // 33-bit wrap without moving the parent segmenter's source-clock CSV.
    // Do not shift video-only or the Iris copy mux (including header DTS).
    let format_options = if software_aac {
        "mpegts_copyts=1:avoid_negative_ts=make_non_negative"
    } else {
        "mpegts_copyts=1:avoid_negative_ts=disabled"
    };
    ["-flush_packets", "1", "-abort_on", "empty_output+empty_output_stream",
        "-avoid_negative_ts", "disabled", "-segment_format_options",
        format_options,
        "-f", "segment", "-segment_time", seconds.as_str(),
        "-segment_start_number", "0", "-segment_list", "pipe:1",
        "-segment_list_type", "csv", "-segment_list_size", "0",
        "-segment_format", "mpegts", "-reset_timestamps", "1"]
        .into_iter().map(std::ffi::OsString::from).collect()
}

fn pcm_pipe()->Result<(OwnedFd,OwnedFd)>{
    let mut fd=[-1;2];
    // SAFETY: two writable ints; successful descriptors are owned immediately.
    if unsafe{libc::pipe2(fd.as_mut_ptr(),libc::O_CLOEXEC)}<0{return Err(io::Error::last_os_error());}
    Ok(unsafe{(OwnedFd::from_raw_fd(fd[0]),OwnedFd::from_raw_fd(fd[1]))})
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum IrisTsTimeline { Linear, Ring }

fn iris_ts_output_args(audio: bool) -> Vec<&'static str> {
    // Linear Manual/probe retains its existing policy.
    iris_ts_output_args_for(audio, IrisTsTimeline::Linear)
}

fn iris_ts_output_args_for(audio: bool, timeline: IrisTsTimeline) -> Vec<&'static str> {
    let mut args = vec!["-f", "mpegts", "-mpegts_copyts", "1", "-muxdelay", "0", "-muxpreload", "0"];
    // The ring CSV must retain the common source origin, even with AAC
    // priming or the first synthetic header DTS one tick before zero.
    // A linear audio recording alone keeps its existing joint track shift.
    let avoid_negative_ts = if audio && timeline == IrisTsTimeline::Linear {
        "make_non_negative"
    } else {
        "disabled"
    };
    args.extend(["-avoid_negative_ts", avoid_negative_ts, "pipe:1"]);
    args
}

fn iris_demux_command(path: &Path, audio: bool) -> std::process::Command {
    let mut cmd = media_command(path);
    // Probe the first TS packets before opening the Matroska muxer. Do not use
    // nobuffer/discardcorrupt/genpts: the first access unit and its timestamps
    // have to survive discovery, not be replaced by a synthesized timeline.
    cmd.args(["-hide_banner", "-loglevel", "error", "-xerror", "-nostdin", "-n", "-copyts",
        "-protocol_whitelist", "pipe", "-probesize", "1048576", "-analyzeduration", "250000",
        "-f", "mpegts", "-i", "pipe:0", "-map", "0:v:0"]);
    if audio {
        // An approved audio source must be present; never silently drop it.
        cmd.args(["-map", "0:a:0"]);
    } else {
        cmd.arg("-an");
    }
    cmd
}

const MANUAL_MUX_ARGS: [&str; 10] = ["-flush_packets", "1", "-abort_on",
    "empty_output+empty_output_stream", "-stats_period", "0.05",
    "-progress", "pipe:1", "-f", "matroska"];

fn iris_mkv_command(path: &Path, output: &Path, audio: bool) -> std::process::Command {
    let mut cmd = iris_demux_command(path, audio);
    cmd.args(["-c", "copy", "-avoid_negative_ts", "disabled"])
        .args(MANUAL_MUX_ARGS).arg(output);
    cmd
}

fn iris_ring_command(path: &Path, output: &Path, audio: bool) -> std::process::Command {
    let mut cmd = iris_demux_command(path, audio);
    // The TS demuxer reads real H.264 pictures. Never cut on non-keyframes
    // or synthesize K flags. Keep both consented tracks in one copy mux.
    // The bridge preserves its existing TS packet timeline. There is no
    // fresh AAC encode here, so do not apply the software priming mux rule.
    cmd.args(["-c", "copy"]).args(ring_segment_args(false)).arg(output);
    cmd
}

// Some FFmpeg stream-copy releases have no positive video frame counter in
// -progress even though a real video packet was muxed. Only this Iris copy
// route can substitute independent evidence from its exact, private output.
// Read a bounded leading region once per growth, never infer video from file
// length, audio, container headers, a duration, or a successful child exit.
const IRIS_VIDEO_PREFIX_LIMIT: usize = 16 * 1024 * 1024;
const EBML_HEADER: u32 = 0x1a45dfa3;
const MKV_SEGMENT: u32 = 0x18538067;
const MKV_TRACKS: u32 = 0x1654ae6b;
const MKV_CLUSTER: u32 = 0x1f43b675;

struct MkvElement<'a> {
    id: u32,
    body: &'a [u8],
    complete: bool,
    unknown: bool,
}

// IDs retain their marker; sizes/track numbers remove it. An incomplete
// header is normal while the writer is active. An invalid leading 0 is not.
fn mkv_vint(input: &[u8], max: usize, retain_marker: bool) -> Result<Option<(usize, u64, bool)>> {
    let Some(&first) = input.first() else { return Ok(None); };
    let width = first.leading_zeros() as usize + 1;
    if width > max { return Err(io::ErrorKind::InvalidData.into()); }
    if input.len() < width { return Ok(None); }
    let mut value = u64::from(if retain_marker { first } else { first & ((0xffu16 >> width) as u8) });
    for &byte in &input[1..width] { value = (value << 8) | u64::from(byte); }
    let unknown = !retain_marker && value == (1u64 << (7 * width)) - 1;
    Ok(Some((width, value, unknown)))
}

// A known-size master may still be being written. Expose only the prefix
// actually present; callers must demand complete leaves before trusting data.
fn mkv_next<'a>(remaining: &mut &'a [u8]) -> Result<Option<MkvElement<'a>>> {
    let input = *remaining;
    let Some((id_width, id, _)) = mkv_vint(input, 4, true)? else { return Ok(None); };
    let Some((size_width, size, unknown)) = mkv_vint(&input[id_width..], 8, false)?
        else { return Ok(None); };
    let data = &input[id_width + size_width..];
    let available = if unknown { data.len() } else { size.min(data.len() as u64) as usize };
    let complete = !unknown && size <= data.len() as u64;
    *remaining = &data[available..];
    Ok(Some(MkvElement { id: id as u32, body: &data[..available], complete, unknown }))
}

fn mkv_uint(bytes: &[u8]) -> Result<u64> {
    if bytes.is_empty() || bytes.len() > 8 { return Err(io::ErrorKind::InvalidData.into()); }
    Ok(bytes.iter().fold(0u64, |n, &b| (n << 8) | u64::from(b)))
}

#[derive(Clone, Copy)]
struct IrisAvcTrack { number: u64, nal_length: usize }

fn iris_avc_track(mut entries: &[u8]) -> Result<Option<IrisAvcTrack>> {
    let mut result = None;
    let mut numbers = std::collections::BTreeSet::new();
    while let Some(entry) = mkv_next(&mut entries)? {
        if !entry.complete { return Err(io::ErrorKind::InvalidData.into()); }
        if entry.id != 0xae { continue; } // TrackEntry
        let mut body = entry.body;
        let (mut number, mut kind, mut codec, mut private) = (None, None, None, None);
        while let Some(field) = mkv_next(&mut body)? {
            if !field.complete { return Err(io::ErrorKind::InvalidData.into()); }
            match field.id {
                0xd7 if number.is_none() => number = Some(mkv_uint(field.body)?),
                0x83 if kind.is_none() => kind = Some(mkv_uint(field.body)?),
                0x86 if codec.is_none() => codec = Some(field.body),
                0x63a2 if private.is_none() => private = Some(field.body),
                0xd7 | 0x83 | 0x86 | 0x63a2 => return Err(io::ErrorKind::InvalidData.into()),
                _ => {}
            }
        }
        if !body.is_empty() { return Err(io::ErrorKind::InvalidData.into()); }
        let number = number.filter(|n| *n > 0).ok_or(io::ErrorKind::InvalidData)?;
        if !numbers.insert(number) || kind.is_none() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        if kind != Some(1) { continue; } // audio (or any other track) is never authority
        if codec != Some(&b"V_MPEG4/ISO/AVC"[..]) || result.is_some() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        // Matroska AVC stores length-prefixed NALs, with length width specified
        // by AVCDecoderConfigurationRecord. No guessed Annex-B/track number.
        let avcc = private.filter(|p| p.len() >= 7 && p[0] == 1)
            .ok_or(io::ErrorKind::InvalidData)?;
        let nal_length = usize::from(avcc[4] & 3) + 1;
        if !matches!(nal_length, 1 | 2 | 4) { return Err(io::ErrorKind::InvalidData.into()); }
        result = Some(IrisAvcTrack { number, nal_length });
    }
    if !entries.is_empty() { return Err(io::ErrorKind::InvalidData.into()); }
    Ok(result)
}

fn iris_avc_picture(block: &[u8], track: IrisAvcTrack) -> Result<bool> {
    let Some((width, number, unknown)) = mkv_vint(block, 8, false)?
        else { return Err(io::ErrorKind::InvalidData.into()); };
    if unknown || number == 0 { return Err(io::ErrorKind::InvalidData.into()); }
    if number != track.number { return Ok(false); }
    // Track number + signed relative timestamp + flags; video is un-laced.
    let flags = *block.get(width + 2).ok_or(io::ErrorKind::InvalidData)?;
    if flags & 0x06 != 0 { return Err(io::ErrorKind::InvalidData.into()); }
    let mut payload = &block[width + 3..];
    let mut picture = false;
    while !payload.is_empty() {
        if payload.len() < track.nal_length { return Err(io::ErrorKind::InvalidData.into()); }
        let size = payload[..track.nal_length].iter().fold(0usize, |n, &b| (n << 8) | usize::from(b));
        payload = &payload[track.nal_length..];
        if size == 0 || size > payload.len() { return Err(io::ErrorKind::InvalidData.into()); }
        let nal = &payload[..size];
        if nal[0] & 0x80 != 0 { return Err(io::ErrorKind::InvalidData.into()); }
        // SPS/PPS/SEI/AUD or header-only NAL cannot serve a video frame.
        // This encoder produces ordinary non-IDR and IDR coded slices.
        picture |= nal.len() > 1 && matches!(nal[0] & 0x1f, 1 | 5);
        payload = &payload[size..];
    }
    Ok(picture)
}

fn iris_mkv_cluster(mut children: &[u8], track: IrisAvcTrack) -> Result<bool> {
    while let Some(child) = mkv_next(&mut children)? {
        match child.id {
            0xa3 if child.complete => { // SimpleBlock
                if iris_avc_picture(child.body, track)? { return Ok(true); }
            }
            0xa0 if child.complete => { // BlockGroup
                let mut group = child.body;
                while let Some(item) = mkv_next(&mut group)? {
                    if !item.complete { return Err(io::ErrorKind::InvalidData.into()); }
                    if item.id == 0xa1 && iris_avc_picture(item.body, track)? { return Ok(true); }
                }
                if !group.is_empty() { return Err(io::ErrorKind::InvalidData.into()); }
            }
            // A streaming unknown-size cluster may be followed by the next
            // cluster in this same prefix; continue iteratively, not recursively.
            MKV_CLUSTER => { children = child.body; }
            _ if child.unknown => return Err(io::ErrorKind::InvalidData.into()),
            _ => {}
        }
    }
    Ok(false)
}

/// Independent proof from the actual completed video Block in the mux file.
/// Partial prefixes are pending. No enumeration, decoding of other tracks,
/// arbitrary source probing or unbounded read of the growing output.
fn iris_mkv_picture_prefix(mut prefix: &[u8]) -> Result<bool> {
    let Some(header) = mkv_next(&mut prefix)? else { return Ok(false); };
    if header.id != EBML_HEADER || header.unknown { return Err(io::ErrorKind::InvalidData.into()); }
    if !header.complete { return Ok(false); }
    let mut fields = header.body;
    let mut matroska = false;
    while let Some(field) = mkv_next(&mut fields)? {
        if !field.complete { return Err(io::ErrorKind::InvalidData.into()); }
        if field.id == 0x4282 { matroska = field.body == b"matroska"; }
    }
    if !fields.is_empty() || !matroska { return Err(io::ErrorKind::InvalidData.into()); }
    let Some(segment) = mkv_next(&mut prefix)? else { return Ok(false); };
    if segment.id != MKV_SEGMENT { return Err(io::ErrorKind::InvalidData.into()); }
    let mut contents = segment.body;
    let mut track = None;
    let mut tracks_seen = false;
    while let Some(element) = mkv_next(&mut contents)? {
        match element.id {
            MKV_TRACKS if element.complete => {
                if tracks_seen { return Err(io::ErrorKind::InvalidData.into()); }
                tracks_seen = true;
                track = iris_avc_track(element.body)?;
            }
            MKV_CLUSTER => {
                if let Some(track) = track && iris_mkv_cluster(element.body, track)? { return Ok(true); }
            }
            _ if element.unknown => return Err(io::ErrorKind::InvalidData.into()),
            _ => {}
        }
    }
    Ok(false)
}

// Bind the exact previously absent output basename in a no-follow directory
// chain before FFmpeg starts. A replaced/symlink/nonregular output cannot
// become a fallback video receipt; no external asset path is ever read.
struct IrisMuxVideoReceipt {
    directory: File,
    name: std::ffi::CString,
    file: Option<File>,
    observed_len: Option<usize>,
    confirmed: bool,
}

impl IrisMuxVideoReceipt {
    fn new(output: &Path) -> Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        use std::path::Component;
        let parent = output.parent().filter(|p| p.is_absolute()).ok_or(io::ErrorKind::InvalidInput)?;
        let basename = output.file_name().ok_or(io::ErrorKind::InvalidInput)?;
        let name = std::ffi::CString::new(basename.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
        let mut directory = File::open("/")?;
        for component in parent.components() {
            let Component::Normal(part) = component else {
                if component == Component::RootDir { continue; }
                return Err(io::ErrorKind::InvalidInput.into());
            };
            let part = std::ffi::CString::new(part.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput)?;
            // SAFETY: each part is one path component, NUL-terminated; only
            // the previously opened directory authorizes the next component.
            let fd = unsafe { libc::openat(directory.as_raw_fd(), part.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC) };
            if fd < 0 { return Err(io::Error::last_os_error()); }
            // SAFETY: successful openat returned a newly owned descriptor.
            directory = unsafe { File::from_raw_fd(fd) };
        }
        let witness = Self { directory, name, file: None, observed_len: None, confirmed: false };
        if witness.stat()?.is_some() { return Err(io::ErrorKind::AlreadyExists.into()); }
        Ok(witness)
    }

    fn stat(&self) -> Result<Option<libc::stat>> {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: stat result is initialized on success; no symlink target
        // or other basename is followed.
        if unsafe { libc::fstatat(self.directory.as_raw_fd(), self.name.as_ptr(),
            st.as_mut_ptr(), libc::AT_SYMLINK_NOFOLLOW) } == 0 {
            return Ok(Some(unsafe { st.assume_init() }));
        }
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::NotFound { Ok(None) } else { Err(error) }
    }

    fn bound_file(&mut self) -> Result<bool> {
        use std::os::unix::fs::MetadataExt;
        let Some(st) = self.stat()? else {
            return if self.file.is_none() { Ok(false) } else { Err(io::ErrorKind::InvalidData.into()) };
        };
        if st.st_mode & libc::S_IFMT != libc::S_IFREG { return Err(io::ErrorKind::InvalidData.into()); }
        if self.file.is_none() {
            // SAFETY: exact private FFmpeg output, checked basename and
            // bound directory; O_NONBLOCK rejects waiting on replacement FIFOs.
            let fd = unsafe { libc::openat(self.directory.as_raw_fd(), self.name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC) };
            if fd < 0 { return Err(io::Error::last_os_error()); }
            // SAFETY: successful openat yielded a fresh owned descriptor.
            self.file = Some(unsafe { File::from_raw_fd(fd) });
        }
        let meta = self.file.as_ref().ok_or(io::ErrorKind::InvalidData)?.metadata()?;
        if !meta.is_file() || meta.dev() != st.st_dev as u64 || meta.ino() != st.st_ino as u64 {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(true)
    }

    fn inspect(&mut self, finished: bool) -> Result<bool> {
        if self.confirmed && !finished { return Ok(true); }
        if !self.bound_file()? { return Ok(false); }
        let file = self.file.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        let len = file.metadata()?.len().min(IRIS_VIDEO_PREFIX_LIMIT as u64) as usize;
        if len == 0 || (!finished && self.observed_len == Some(len)) { return Ok(false); }
        self.observed_len = Some(len);
        let mut prefix = vec![0; len];
        file.read_exact_at(&mut prefix, 0)?;
        let picture = iris_mkv_picture_prefix(&prefix)?;
        // Revalidate after reading rather than credit an unlinked/replaced file.
        self.bound_file()?;
        self.confirmed = picture;
        Ok(picture)
    }
}

#[derive(Default)]
struct MuxProgress {
    line: Vec<u8>,
    video_written: bool,
    #[cfg(test)]
    observed: Vec<u8>,
}

impl MuxProgress {
    fn consume(&mut self, bytes: &[u8]) -> Result<()> {
        #[cfg(test)]
        if self.observed.len() < 1024 {
            let take = (1024 - self.observed.len()).min(bytes.len());
            self.observed.extend_from_slice(&bytes[..take]);
        }
        if self.video_written { return Ok(()); }
        for &byte in bytes {
            if byte == b'\n' {
                if let Some(n) = self.line.strip_prefix(b"frame=") {
                    let raw = std::str::from_utf8(n).map_err(|_| io::ErrorKind::InvalidData)?;
                    self.video_written = raw.trim().parse::<u64>()
                        .map_err(|_| io::ErrorKind::InvalidData)? > 0;
                }
                self.line.clear();
                if self.video_written { break; }
            } else {
                if self.line.len() == 512 { return Err(io::ErrorKind::InvalidData.into()); }
                self.line.push(byte);
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OutputEvidence {
    ProbeFile,
    Progress,
    SegmentReceipts,
}

struct EncodeChildren {
    video: Child,
    remux: Option<Child>,
    evidence: OutputEvidence,
    report: MuxProgress,
    iris_video: Option<IrisMuxVideoReceipt>,
    settled: bool,
}

impl EncodeChildren {
    fn spawn(video: std::process::Command, path: &Path, iris: Option<(&Path, bool)>) -> Result<Self> {
        if let Some((output, audio)) = iris {
            return Self::spawn_iris(video, path, output, audio, Stdio::null());
        }
        Self::spawn_managed(video, None, OutputEvidence::ProbeFile)
    }

    fn spawn_ring(video: std::process::Command, path: &Path, output: &Path, audio: bool) -> Result<Self> {
        Self::spawn_managed(video, Some(iris_ring_command(path, output, audio)),
            OutputEvidence::SegmentReceipts)
    }

    fn spawn_managed(video: std::process::Command, mux: Option<std::process::Command>,
        evidence: OutputEvidence) -> Result<Self> {
        Self::spawn_managed_with_mux_stderr(video, mux, evidence, Stdio::null())
    }

    #[cfg(test)]
    fn spawn_with_remux_stderr(video: std::process::Command, path: &Path,
        (output, audio): (&Path, bool), remux_stderr: Stdio) -> Result<Self> {
        Self::spawn_iris(video, path, output, audio, remux_stderr)
    }

    fn spawn_iris(video: std::process::Command, path: &Path, output: &Path,
        audio: bool, remux_stderr: Stdio) -> Result<Self>
    {
        let receipt = IrisMuxVideoReceipt::new(output)?;
        let mut children = Self::spawn_managed_with_mux_stderr(
            video, Some(iris_mkv_command(path, output, audio)), OutputEvidence::Progress, remux_stderr,
        )?;
        children.iris_video = Some(receipt);
        Ok(children)
    }

    #[cfg(test)]
    fn spawn_ring_with_remux_stderr(video: std::process::Command, path: &Path,
        output: &Path, audio: bool, remux_stderr: Stdio) -> Result<Self> {
        Self::spawn_managed_with_mux_stderr(
            video,
            Some(iris_ring_command(path, output, audio)),
            OutputEvidence::SegmentReceipts,
            remux_stderr,
        )
    }

    fn spawn_managed_with_mux_stderr(mut video: std::process::Command,
        mux: Option<std::process::Command>, evidence: OutputEvidence,
        mux_stderr: Stdio) -> Result<Self> {
        let (video, remux) = if let Some(mut mux_cmd) = mux {
            let (read, write) = pcm_pipe()?;
            // Start the consumer first; the kernel pipe supplies fixed-size
            // backpressure and carries the original TS bytes, not local TCP.
            let mut remux = mux_cmd.stdin(Stdio::from(read))
                .stdout(Stdio::piped()).stderr(mux_stderr).spawn()?;
            drop(mux_cmd); // close the parent's read end before starting sender
            video.stdout(Stdio::from(write));
            let spawned = video.spawn();
            drop(video); // no parent write end may keep the remux input alive
            match spawned {
                Ok(video) => (video, Some(remux)),
                Err(e) => { super::terminate_and_reap(&mut remux); return Err(e); }
            }
        } else {
            if evidence != OutputEvidence::ProbeFile {
                video.stdout(Stdio::piped());
            }
            (video.spawn()?, None)
        };
        let children = Self { video, remux, evidence, report: MuxProgress::default(), iris_video: None, settled: false };
        if evidence == OutputEvidence::Progress {
            let source = children.remux.as_ref().unwrap_or(&children.video);
            let out = source.stdout.as_ref().ok_or(io::ErrorKind::BrokenPipe)?;
            set_nonblock(out.as_raw_fd())?;
        }
        Ok(children)
    }

    // Transfer the sole owning CSV reader. On Iris, only the second process
    // owns output evidence. The manual progress parser never consumes CSV.
    fn take_receipt_pipe(&mut self) -> Result<std::process::ChildStdout> {
        if self.evidence != OutputEvidence::SegmentReceipts {
            return Err(io::Error::other("encoder is not emitting segment close receipts"));
        }
        let source = self.remux.as_mut().unwrap_or(&mut self.video);
        source.stdout.take().ok_or_else(|| io::Error::other("missing segment close receipts"))
    }

    fn read_report(&mut self) -> Result<()> {
        if self.evidence != OutputEvidence::Progress { return Ok(()); }
        let source = self.remux.as_mut().unwrap_or(&mut self.video);
        let out = source.stdout.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        let mut bytes = [0; 1024];
        // Drain even once READY, but never let progress I/O monopolize the
        // caller's capture/revocation/deadline checks.
        for _ in 0..4 {
            match out.read(&mut bytes) {
                Ok(0) => break,
                Ok(n) => self.report.consume(&bytes[..n])?,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn video_evidence(&mut self, finished: bool) -> Result<bool> {
        if let Some(receipt) = self.iris_video.as_mut()
            && (!self.report.video_written || receipt.confirmed)
        {
            // Keep the raw progress counter distinct. If this file admitted
            // capture, revalidate it at finalization even after later progress.
            return receipt.inspect(finished);
        }
        Ok(self.report.video_written)
    }

    fn status(child: &mut Child) -> Result<Option<std::process::ExitStatus>> {
        match child.try_wait() {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => Ok(None),
            status => status,
        }
    }

    fn live_ready(&mut self) -> Result<bool> {
        if Self::status(&mut self.video)?.is_some() {
            // try_wait observed a terminal child before normal finalization;
            // this is an early exit, not evidence of any storage errno.
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "video encoder stopped"));
        }
        if let Some(mux) = self.remux.as_mut() {
            if Self::status(mux)?.is_some() {
                return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "Iris TS consumer stopped"));
            }
        }
        self.read_report()?;
        self.video_evidence(false)
    }

    fn finish(&mut self, until: Instant, mut gate: impl FnMut() -> Result<()>) -> Result<bool> {
        drop(self.video.stdin.take());
        let result: Result<bool> = (|| {
            loop {
                gate()?;
                if Instant::now() >= until { return Ok(false); }
                self.read_report()?;
                let video = Self::status(&mut self.video)?;
                let mux = self.remux.as_mut().map(Self::status).transpose()?.flatten();
                if video.is_some_and(|s| !s.success()) || mux.is_some_and(|s| !s.success()) {
                    return Ok(false);
                }
                if video.is_some() && (self.remux.is_none() || mux.is_some()) {
                    // Cached child status can become visible just after the
                    // preceding read; drain the final progress report too.
                    self.read_report()?;
                    gate()?;
                    // Ring CSV is validated after the dedicated reader joins.
                    // Only the Iris copy mux may use an actual complete
                    // H.264 video block when frame=N progress is missing.
                    if self.evidence != OutputEvidence::Progress { return Ok(true); }
                    if self.iris_video.as_ref().is_some_and(|r| r.confirmed || !self.report.video_written) {
                        let video = self.video_evidence(true)?;
                        gate()?;
                        return Ok(video && Instant::now() < until);
                    }
                    return Ok(self.report.video_written);
                }
                thread::sleep(TICK.min(until.saturating_duration_since(Instant::now())));
            }
        })();
        if matches!(&result, Ok(true)) { self.settled = true; } else { self.abort(); }
        result
    }

    fn abort(&mut self) {
        if self.settled { return; }
        self.settled = true;
        drop(self.video.stdin.take());
        // Signal both before waiting. A failed mux must not leave its encode
        // peer blocked on a full pipe, and a failed encode must not publish.
        let _ = self.video.kill();
        if let Some(mux) = self.remux.as_mut() { let _ = mux.kill(); }
        let _ = super::wait_through_interrupt(|| self.video.wait());
        if let Some(mux) = self.remux.as_mut() {
            let _ = super::wait_through_interrupt(|| mux.wait());
        }
    }
}

impl Drop for EncodeChildren {
    fn drop(&mut self) { self.abort(); }
}

fn read_segment_receipts(mut input:impl Read,ledger:&ReplayLedger){
    let mut chunk=[0u8;1024];let mut row=Vec::new();
    loop{match input.read(&mut chunk){
        Ok(0)=>{if !row.is_empty(){ledger.fail("Incomplete replay segment close receipt");}else{ledger.finish();}return;}
        Ok(n)=>for &byte in &chunk[..n]{
            if byte==b'\n'{
                let result=std::str::from_utf8(&row).map_err(|_|"Invalid replay close receipt").and_then(|line|ledger.append_closed(line));
                if let Err(e)=result{ledger.fail(e);return;}
                row.clear();
            }else{if row.len()>=4096{ledger.fail("Oversized replay close receipt");return;}row.push(byte);}
        },
        Err(e) if e.kind()==io::ErrorKind::Interrupted=>continue,
        Err(_)=>{ledger.fail("Replay close receipt stream interrupted");return;}
    }}
}


// A process being alive is not a playable replay. Only the ledger can
// establish closure, inode/size/time proof and matching accepted source PTS.
fn replay_ring_ready(ledger: &ReplayLedger) -> Result<bool> {
    let state = ledger.state.lock().map_err(|_| io::Error::other("Replay ledger unavailable"))?;
    if state.error.is_some() || state.ended {
        return Err(io::Error::other("replay close receipt timeline invalid"));
    }
    if state.source_stopped { return Ok(false); }
    // Allow the normal two-second first GOP and the same slack as a replay
    // save waiting for seal; reject a stalled close stream even if frames flow.
    let last_closed = state.last_end.unwrap_or(0);
    if state.latest_ms.saturating_sub(last_closed) > (u64::from(LIVE_SEGMENT_SECS) + 4) * 1000 {
        return Err(io::Error::new(io::ErrorKind::TimedOut, "replay segment closure stalled"));
    }
    Ok(state.next_seq > 0 && last_closed > 0 && !state.closed.is_empty())
}

struct Encoder { children:EncodeChildren,finalized:Option<bool>,receipts:Option<JoinHandle<()>>,
    replay:Option<Arc<ReplayLedger>> }
impl Encoder {
    fn start(path:&Path,spec:Spec,e:VideoEncoder,plan:VideoPlan,t:&Target,with_pcm:bool)
        ->Result<(Self,Option<File>)>{
        let mut cmd=media_command(path);
        cmd.args(ffmpeg_args(spec,e,plan,t,with_pcm)?).stdin(Stdio::piped()).stderr(Stdio::null());
        let pcm=with_pcm.then(pcm_pipe).transpose()?;
        let mut pcm_out=None;
        if let Some((read,write))=pcm {
            let fd=read.as_raw_fd();
            set_nonblock(write.as_raw_fd())?;
            // SAFETY: child setup uses only fcntl/dup2; both original pipe ends
            // remain close-on-exec, and only descriptor 3 is inherited by FFmpeg.
            unsafe { cmd.pre_exec(move||{
                if fd==3 {
                    if libc::fcntl(fd,libc::F_SETFD,0)<0{return Err(io::Error::last_os_error());}
                }else if libc::dup2(fd,3)<0{return Err(io::Error::last_os_error());}
                Ok(())
            }); }
            // Keep the read FD alive in the parent until fork/spawn completes.
            pcm_out=Some((read,File::from(write)));
        }
        let replay = t.replay().cloned();
        let mut children = match t {
            Target::Ring(output,_) if e == VideoEncoder::V4l2 =>
                EncodeChildren::spawn_ring(cmd, path, output, with_pcm)?,
            Target::Manual(output) if e == VideoEncoder::V4l2 =>
                EncodeChildren::spawn(cmd,path,Some((output.as_path(),with_pcm)))?,
            Target::Ring(..) => EncodeChildren::spawn_managed(cmd,None,OutputEvidence::SegmentReceipts)?,
            Target::Manual(..) => EncodeChildren::spawn_managed(cmd,None,OutputEvidence::Progress)?,
        };
        let pcm_out=pcm_out.map(|(read,write)|{drop(read);write});
        children.video.stdin.as_ref().ok_or_else(||io::Error::other("missing video pipe"))
            .and_then(|s|set_nonblock(s.as_raw_fd()))?;
        let receipts=if let Some(ledger)=t.replay(){
            let stdout=children.take_receipt_pipe()?;
            let ledger=ledger.clone();
            Some(thread::Builder::new().name("aurora-rec-segment-receipts".into())
                .spawn(move||read_segment_receipts(stdout,&ledger))?)
        } else {None};
        Ok((Self{children,finalized:None,receipts,replay},pcm_out))
    }
    fn live_ready(&mut self)->Result<bool>{
        let ready=self.children.live_ready()?;
        if let Some(ledger)=self.replay.as_ref(){replay_ring_ready(ledger)}else{Ok(ready)}
    }
    fn finish(&mut self, mut gate: impl FnMut() -> Result<()>) -> bool {
        if let Some(finalized) = self.finalized { return finalized; }
        let mut gate_failed = false;
        let ok = self.children.finish(Instant::now()+TIMEOUT,
            || gate().inspect_err(|_| gate_failed = true)).unwrap_or(false);
        if !ok {
            // The failure is already known; do not let a receipt reader keep
            // serving or verifying a previously healthy timeline during join.
            if let Some(ledger) = self.replay.as_ref() {
                ledger.fail(if gate_failed { "Replay source crossed suspend or wake generation" }
                    else { "Replay encoder did not finalize" });
            }
        }
        let receipts=self.receipts.take().is_none_or(|h|h.join().is_ok());
        let closed=self.replay.as_ref().is_none_or(|ledger| ledger.state.lock().is_ok_and(|state|
            state.ended && state.error.is_none() && state.next_seq > 0 && state.last_end.is_some_and(|end| end > 0)));
        let finalized = ok && receipts && closed;
        if !finalized {
            if let Some(ledger) = self.replay.as_ref() { ledger.fail("Replay capture ended unsuccessfully"); }
        }
        self.finalized=Some(finalized);
        finalized
    }
    fn abort(&mut self) {
        // An unfinished worker can unwind without an explicit normal stop.
        // Close admission before killing either child or joining its reader.
        if let Some(ledger) = self.replay.as_ref() { ledger.fail("Replay capture abandoned"); }
        self.children.abort();
        if let Some(h)=self.receipts.take() { let _=h.join(); }
        self.finalized=Some(false);
    }
}
impl Drop for Encoder {
    fn drop(&mut self) {
        if self.finalized.is_none() { self.abort(); }
    }
}

#[derive(Default)]
struct PcmVideoClock {
    origin: AtomicU64,
    latest: AtomicU64,
    completed: AtomicU64,
    pcm_start: AtomicU64,
    pcm_end: AtomicU64,
    pcm_generation:AtomicU64,
    pcm_episode_start:AtomicU64,
}

#[derive(Debug, PartialEq, Eq)]
enum PcmPlacement { BeforeOrigin, WaitForVideo, Packet(u64) }

impl PcmVideoClock {
    fn origin(&self) -> u64 {
        self.origin.load(Ordering::Acquire)
    }

    // Only record() publishes, after FrameOrder has admitted a nonzero PTS.
    // The origin is the one-time readiness signal, never a separate sample.
    fn publish(&self, start: u64, pts: u64, before_first_origin: impl FnOnce()) {
        self.latest.store(pts, Ordering::Release);
        if self.origin.load(Ordering::Relaxed) == 0 {
            before_first_origin();
            // Any consumer acquiring this nonzero origin must see this
            // latest sample or a later one, never the initial zero.
            self.origin.store(start, Ordering::Release);
        }
    }

    // Steady-state PCM can only cover video actually written as a complete
    // packet. A single bounded initial block can unblock FFmpeg's two inputs;
    // it is not final support if the first video never finishes.
    fn completed(&self)->u64 { self.completed.load(Ordering::Acquire) }
    fn complete(&self, pts:u64) {
        self.latest.store(pts,Ordering::Release);
        self.completed.store(pts,Ordering::Release);
    }
    fn validate_pcm_episode(&self,pts:u64,end:u64,generation:u64)->Result<()> {
        let origin=self.origin();
        let prior=self.pcm_end.load(Ordering::Acquire);
        let previous_generation=self.pcm_generation.load(Ordering::Acquire);
        if origin==0 || pts<origin || end<=pts || end-pts>PCM_PRIME_NS
            || (prior==0 && (generation!=0 || pts-origin>PCM_EDGE_NS))
            || (prior!=0 && if generation==previous_generation {pts!=prior}
                else {previous_generation.checked_add(1)!=Some(generation)
                    || pts.checked_sub(prior).is_none_or(|gap|gap>recording_audio::AUDIO_REJOIN_LIMIT_NS)})
        {
            return Err(io::Error::other("unproven game PCM coverage"));
        }
        Ok(())
    }
    // The old watchdog may have expired just before the first complete
    // block of a separately proved rejoin. Require the last *written*
    // generation, original gap/interval and freshness, and cap the existing
    // per-call read tick to the absolute original first-block clock bound.
    // No incomplete initial episode, unknown pause or generation jump.
    fn proved_rejoin_read_budget(&self,proof:recording_audio::ProvedRejoinBlock,now:u64)->Option<Duration>{
        if self.pcm_end.load(Ordering::Acquire)==0
            || self.pcm_generation.load(Ordering::Acquire).checked_add(1)!=Some(proof.generation)
            || proof.end_ns.checked_sub(proof.anchor_ns)!=Some(PCM_PRIME_NS)
            || check_pcm_age(proof.anchor_ns,now).is_err()
            || self.validate_pcm_episode(proof.anchor_ns,proof.end_ns,proof.generation).is_err() {
            return None;
        }
        let remaining=proof.deadline_ns.checked_sub(now)?;
        (remaining!=0).then_some(TICK.min(Duration::from_nanos(remaining)))
    }

    #[cfg(test)]
    fn validate_pcm_interval(&self,pts:u64,end:u64)->Result<()> {self.validate_pcm_episode(pts,end,0)}
    // Only the PCM worker calls this after the complete private packet write.
    // Do not advance the watermark on a partial write, discarded block, or
    // source replacement. The end release also publishes the first interval.
    fn note_pcm_episode(&self,pts:u64,end:u64,generation:u64)->Result<()> {
        self.validate_pcm_episode(pts,end,generation)?;
        let first=self.pcm_end.load(Ordering::Relaxed)==0;
        if first {self.pcm_start.store(pts,Ordering::Relaxed);}
        if first||generation!=self.pcm_generation.load(Ordering::Relaxed) {
            self.pcm_episode_start.store(pts,Ordering::Relaxed);
        }
        self.pcm_end.store(end,Ordering::Release);
        self.pcm_generation.store(generation,Ordering::Release);
        Ok(())
    }
    #[cfg(test)]
    fn note_pcm(&self,pts:u64,end:u64)->Result<()> {self.note_pcm_episode(pts,end,0)}
    fn audio_tail_proven(&self)->bool {
        let end=self.pcm_end.load(Ordering::Acquire);
        let start=self.pcm_start.load(Ordering::Relaxed);
        let origin=self.origin();
        let video=self.completed();
        origin!=0 && start>=origin && start-origin<=PCM_EDGE_NS && end>start
            && end<=video && video-end<=PCM_EDGE_NS
    }

    fn pcm_placement(&self, pts:u64, end:u64, previous:Option<u64>, prime:bool)->Result<PcmPlacement> {
        let start=self.origin();
        if start==0 || pts<start { return Ok(PcmPlacement::BeforeOrigin); }
        if end<=pts || end-pts>PCM_PRIME_NS { return Err(io::Error::other("invalid PCM duration")); }
        let video=self.completed();
        if video==0 {
            // Do not await the second video packet while the initial FFmpeg
            // demuxer needs its audio header. Permit at most one real block,
            // within one block of the same first video origin. At finalize
            // require actual completed video covering that PCM end.
            if prime && pts-start<=PCM_PRIME_NS && end-start<=2*PCM_PRIME_NS {
                return relative_pts(start,pts,previous).map(PcmPlacement::Packet);
            }
            return Ok(PcmPlacement::WaitForVideo);
        }
        if video.saturating_sub(pts)>FRESH_NS || end.saturating_sub(video)>FRESH_NS {
            return Err(io::Error::other("game audio/video phase diverged"));
        }
        if end>video { return Ok(PcmPlacement::WaitForVideo); }
        relative_pts(start,pts,previous).map(PcmPlacement::Packet)
    }
}

fn check_pcm_packet(packet: &recording_audio::TimestampedPcm, epoch: u64, previous: u64) -> Result<()> {
    if packet.epoch != epoch || packet.pts_ns <= previous || packet.pcm.is_empty()
        || packet.pcm.len() > MAX_PCM_BYTES || packet.pcm.len() % 4 != 0 {
        return Err(io::Error::other("invalid current-game PCM packet"));
    }
    Ok(())
}

// A failed packet proof cannot be converted to an ordinary stop by a later
// grant revocation. Record it when observed, before leaving the PCM loop.
fn pcm_proof<T>(result: Result<T>, fault: &mut bool) -> Result<T> {
    result.inspect_err(|_| *fault = true)
}

fn check_pcm_age(pts: u64, now: u64) -> Result<()> {
    if now.checked_sub(pts).is_some_and(|age| age <= FRESH_NS) {
        Ok(())
    } else {
        Err(io::Error::other("stale game PCM source"))
    }
}

fn write_live_pcm<T>(
    pts: u64,
    now: impl FnOnce() -> Result<u64>,
    proof_fault: &mut bool,
    write: impl FnOnce() -> Result<T>,
) -> Result<T> {
    // A nonblocking retry gets no new capture freshness budget. Recheck
    // inside the live lease, even if the pipe has not accepted a first byte.
    pcm_proof(now().and_then(|now| check_pcm_age(pts, now)), proof_fault)?;
    // This callback is inside the original grant and source gates: it is
    // the actual private pipe write, not a rejected admission. Once the
    // transport has failed, a racing Stop cannot certify the older tail.
    // pipe_write_once already converts a raw EINTR to a no-byte retry.
    write().inspect_err(|err| {
        if err.kind() != io::ErrorKind::WouldBlock { *proof_fault = true; }
    })
}

fn await_pcm_pipe(fault: &mut bool, writable: impl FnOnce() -> Result<i16>) -> Result<PipeWriteAttempt> {
    // poll handles EINTR/timeouts without error. HUP/ERR/NVAL describe
    // this very encoder pipe even if Stop has just retired the grant.
    pcm_proof(writable(), fault).map(|_| PipeWriteAttempt::Retry)
}

fn pcm_write_wake_current(current: bool) -> Result<()> {
    if current { Ok(()) } else {
        Err(io::Error::new(io::ErrorKind::PermissionDenied,
            "recording source crossed wake during PCM write"))
    }
}

fn pcm_video_source_unbroken(status: StreamStatus) -> Result<()> {
    if status == StreamStatus::Lost { Err(status.frame_error()) } else { Ok(()) }
}

fn pcm_feed_failed(partial: bool, proof_fault: bool, source_expected: bool) -> bool {
    partial || proof_fault || source_expected
}

fn pcm_feed_failure(
    failed: bool,
    observed_reason: impl FnOnce() -> Option<&'static str>,
) -> Option<&'static str> {
    // Publish only fixed categories tied to this feed; never carry device,
    // process or command output. Lack of route proof is not an observed cause.
    failed.then(|| observed_reason().unwrap_or("Game audio recording failed"))
}

#[cfg(test)]
pub(super) fn synthetic_manual_pcm_end(live: bool, observed: Option<&'static str>) -> Result<u64> {
    // Inject only the feed's failed/observed inputs. Exercise the same live or
    // join conversion, frame finalization, then actual worker receipt/manager.
    let reason = pcm_feed_failure(true, || observed);
    let result = if live { Err(pcm_live_error(true, reason.unwrap())) }
        else { joined_manual_pcm_result(Err(cancelled()), true, true, || reason) };
    capture_end(result, true, true, false).map(|()| 37)
}

#[test]
fn w53_manual_pcm_live_and_join_keep_only_observed_causes() {
    for live in [false, true] {
        for (observed, expected) in [
            (Some("game playback changed audio output"), super::MANUAL_PCM_OUTPUT_CHANGED),
            (Some("game playback is muted"), super::MANUAL_PCM_MUTED),
            (Some("game playback mute could not be verified"), super::MANUAL_PCM_FAILED),
            (Some("game playback identity is ambiguous or changed"), super::MANUAL_PCM_FAILED),
            (None, super::MANUAL_PCM_FAILED),
        ] {
            let slot = OnceLock::new();
            assert_eq!(report_worker_end(synthetic_manual_pcm_end(live, observed), true, Some(&slot)),
                Err(Some(expected)));
            assert_eq!(slot.get().copied(), Some(expected));
        }
    }
    let text = "game playback changed audio output";
    assert_eq!(capture_end_receipt(Err(io::Error::other(text))), Err(None)); // spoofed OS text
    assert_eq!(capture_end_receipt(Err(pcm_live_error(false, text))), Err(None)); // non-manual
    let early = OnceLock::new();
    assert_eq!(report_worker_end(synthetic_manual_pcm_end(true, Some(text)), false, Some(&early)), Err(None));
    assert!(early.get().is_none());
    assert!(joined_manual_pcm_result(Ok(()), true, true, || None).is_ok()); // healthy/no audio
    let cancelled_only = joined_manual_pcm_result(Err(cancelled()), true, true, || None);
    assert!(capture_end(cancelled_only, true, true, true).is_ok());
    assert!(joined_manual_pcm_result(Ok(()), false, true, || panic!("no manual close fence")).is_ok());
    assert!(joined_manual_pcm_result(Ok(()), true, false, || panic!("not a requested close")).is_ok());
    // A first affirmative audio observation racing a real lost video source
    // cannot relabel video loss as a route change.
    let lost = capture_stream_result(Err(pcm_live_error(true, text)), true, true, StreamStatus::Lost);
    let lost = lost.unwrap_err();
    assert_eq!(lost.kind(), io::ErrorKind::UnexpectedEof);
    assert!(manual_pcm_reason(&lost).is_none());
    for kind in [io::ErrorKind::PermissionDenied, io::ErrorKind::StorageFull, io::ErrorKind::BrokenPipe] {
        let err = joined_manual_pcm_result(Err(kind.into()), true, true, || panic!("independent fault first")).unwrap_err();
        assert_eq!(err.kind(), kind);
        assert!(manual_pcm_reason(&err).is_none());
    }
}

#[test]
fn w52_pcm_failure_reads_observed_reason_only_when_feed_has_failed() {
    assert!(pcm_feed_failure(false, || panic!("live/ordinary stop must not report a failure")).is_none());
    assert_eq!(
        pcm_feed_failure(true, || Some("game playback is muted")),
        Some("game playback is muted")
    );
    assert_eq!(
        pcm_feed_failure(true, || Some("game playback changed audio output")),
        Some("game playback changed audio output")
    );
    assert_eq!(
        pcm_feed_failure(true, || None),
        Some("Game audio recording failed")
    );
}

pub(super) struct ReplayAudioReadback {
    clock:Arc<PcmVideoClock>,
    source:recording_audio::PlaybackLossReadback,
}

impl ReplayAudioReadback {
    pub(super) fn rebuilding(&self) -> bool {
        // At least one real PCM episode must have completed a packet on
        // this clock. The original route proof is read-only and unchanged.
        self.clock.origin()!=0 && self.clock.pcm_end.load(Ordering::Acquire)!=0 && self.source.rebuilding()
    }

    pub(super) fn window(&self,allow_stopped:bool)->std::result::Result<Option<super::ReplayAudioWindow>, &'static str> {
        let Some(generation)=self.source.generation_or_loss(allow_stopped)? else { return Ok(None); };
        if self.clock.pcm_generation.load(Ordering::Acquire)!=generation{return Ok(None);}
        let end=self.clock.pcm_end.load(Ordering::Acquire);
        let start=self.clock.pcm_episode_start.load(Ordering::Acquire);
        let origin=self.clock.origin();
        // Read back the same source proof both sides of the PCM snapshot.
        // Terminal loss is not equivalent to a paused or unproved episode.
        if self.source.generation_or_loss(allow_stopped)?!=Some(generation)
            || self.clock.pcm_generation.load(Ordering::Acquire)!=generation
            || origin==0||start<origin||end<=start {return Ok(None);}
        Ok(Some(super::ReplayAudioWindow{generation,origin_ns:origin,start_ns:start,end_ns:end}))
    }
}

// An explicitly fenced tail can only contain complete stereo sample frames
// already buffered by the original receiver. Clip to the final *completed*
// video watermark, never prime, wait for further video, or move timestamps.
fn plan_manual_pcm_tail(packet:&mut recording_audio::TimestampedPcm,epoch:u64,
    previous:u64,previous_ms:Option<u64>,clock:&PcmVideoClock)->Result<Option<(u64,u64)>>{
    check_pcm_packet(packet,epoch,previous)?;
    let video=clock.completed();
    let Some(available)=video.checked_sub(packet.pts_ns)else{packet.pcm.fill(0);return Ok(None);};
    let frames=(u128::from(available)*48_000/1_000_000_000)
        .min((packet.pcm.len()/4) as u128) as usize;
    let bytes=frames*4;
    packet.pcm[bytes..].fill(0);
    packet.pcm.truncate(bytes);
    if bytes==0{return Ok(None);}
    let end=packet.end_ns().ok_or_else(||io::Error::other("invalid PCM end timestamp"))?;
    if end>video{return Err(io::Error::other("game audio/video phase diverged"));}
    clock.validate_pcm_episode(packet.pts_ns,end,packet.source_generation)?;
    let PcmPlacement::Packet(ms)=clock.pcm_placement(packet.pts_ns,end,previous_ms,false)?
        else{return Err(io::Error::other("unproven game PCM coverage"));};
    Ok(Some((ms,end)))
}

// A packet read under the old live gate may still be privately held by
// the worker when Stop arrives. It is disjoint from the receiver's partial
// buffer: no additional read is allowed after the stop fence.
fn select_manual_pcm_tail(
    held: Option<(recording_audio::TimestampedPcm, u64)>,
    buffered: Option<recording_audio::TimestampedPcm>,
    previous: u64,
) -> Result<Option<(recording_audio::TimestampedPcm, u64)>> {
    match (held, buffered) {
        (Some((mut held, _)), Some(mut buffered)) => {
            // A complete unsubmitted packet and another receiver tail
            // cannot coexist in this single-owner, non-prefetching loop.
            held.pcm.fill(0);
            buffered.pcm.fill(0);
            Err(io::Error::other("ambiguous manual PCM tail ownership"))
        }
        (Some(held), None) => Ok(Some(held)),
        (None, Some(buffered)) => Ok(Some((buffered, previous))),
        (None, None) => Ok(None),
    }
}

fn flush_manual_pcm_tail(source:&mut GameAudio,pipe:&mut File,grant:&CaptureGrant,game:&GameStream,
    epoch:u64,clock:&PcmVideoClock,wake:WakeFence,previous:u64,previous_ms:Option<u64>,
    sent_header:bool,partial:&mut bool,proof_fault:&mut bool,
    held:Option<(recording_audio::TimestampedPcm,u64)>)->Result<()> {
    let mut held = held;
    // Still run the original owner/clock/route recheck and join the monitor
    // even when the complete packet is outside the receiver buffer.
    let buffered = (|| {
        if !grant.explicit_pcm_tail_current() || !source.stop_tail_current()
            || game.status()!=StreamStatus::Live{return Err(cancelled());}
        wake.ensure_current()?;
        source.finish_stop_tail()
    })().inspect_err(|_| {
        if let Some((packet, _)) = held.as_mut() { packet.pcm.fill(0); }
    })?;
    let Some((mut packet, previous))=select_manual_pcm_tail(held,buffered,previous)?
        else{return Ok(());};
    let result=(||{
        let Some((ms,end))=plan_manual_pcm_tail(&mut packet,epoch,previous,previous_ms,clock)?
            else{return Ok(());};
        let prefix=packet_prefix(ms,packet.pcm.len());
        let header=if sent_header{Vec::new()}else{packet_header(None)?};
        let until=Instant::now()+Duration::from_nanos(FRESH_NS);
        write_packet_chunks([header.as_slice(),prefix.as_slice(),packet.pcm.as_slice()],partial,|bytes,_|{
            if Instant::now()>=until || !source.stop_tail_current() || game.status()!=StreamStatus::Live {
                return Err(cancelled());
            }
            wake.ensure_current()?;
            // Source fence first, then the same bounded raw-read/stop gate.
            // Neither callback reopens a receiver or extends its deadline.
            let attempt=source.submit_if_source_unbroken(packet.source_generation,true,||
                grant.manual_pcm.write_tail(||write_live_pcm(packet.pts_ns,now_monotonic_ns,proof_fault,
                    ||pipe_write_once(||pipe.write(bytes)))));
            match attempt{
                Ok(PipeWriteAttempt::Written(0))=>Err(io::ErrorKind::WriteZero.into()),
                Err(e) if e.kind()==io::ErrorKind::WouldBlock=>
                    await_pcm_pipe(proof_fault, || poll(pipe.as_raw_fd(),libc::POLLOUT)),
                other=>other,
            }
        })?;
        wake.ensure_current()?;
        if game.status()!=StreamStatus::Live || !source.stop_tail_current(){return Err(cancelled());}
        source.submit_if_source_unbroken(packet.source_generation,true,||
            grant.manual_pcm.write_tail(||clock.note_pcm_episode(packet.pts_ns,end,packet.source_generation)))?;
        *partial=false;
        Ok(())
    })();
    packet.pcm.fill(0);
    result
}

// On an expired watchdog only resume's *same* fixed interval may be sampled
// again. Contention does not enter next_pcm, touch a receiver, refresh a grant,
// or move the last successful write. Stop/cover retains its ordinary exit.
fn expired_rejoin_read_window(clock: &PcmVideoClock,
    mut sample_time: impl FnMut() -> Result<(Instant, u64)>,
    mut live: impl FnMut() -> bool,
    mut sample: impl FnMut(u64, u64) -> recording_audio::RejoinSample,
    mut backoff: impl FnMut(Instant),
) -> Result<Option<(recording_audio::ProvedRejoinBlock, Instant)>> {
    use recording_audio::RejoinSample;
    let generation = clock.pcm_generation.load(Ordering::Acquire);
    let mut fixed = None;
    let mut last = 0;
    loop {
        if !live() { return Ok(None); }
        let (started, now) = sample_time()?;
        if !live() { return Ok(None); }
        if now < last || fixed.is_some_and(|p: recording_audio::ProvedRejoinBlock| now >= p.deadline_ns) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let observed = sample(generation, now);
        if !live() { return Ok(None); }
        let (window, busy) = match observed {
            RejoinSample::Proved(p) => (p, false),
            RejoinSample::Busy(p) => (p, true),
            RejoinSample::Unproved => return Err(io::ErrorKind::TimedOut.into()),
        };
        if fixed.is_some_and(|first| first != window) { return Err(io::ErrorKind::TimedOut.into()); }
        let budget = clock.proved_rejoin_read_budget(window, now).ok_or(io::ErrorKind::TimedOut)?;
        if !busy { return Ok(Some((window, started + budget))); }
        fixed = Some(window);
        last = now;
        backoff(started + budget.min(Duration::from_millis(1)));
    }
}

struct PcmFeed {
    stop:Arc<AtomicBool>,tail_requested:Arc<AtomicBool>, state:Arc<AtomicU8>, worker:Option<JoinHandle<()>>,
    playback_loss: recording_audio::PlaybackLossReadback,
}
// Explicit Stop can join once at the final video watermark and again at
// owner cleanup. An empty handle must not erase the first join's failure.
// State 1 is published only after at least one complete admitted PCM packet.
fn finish_pcm_worker(worker: &mut Option<JoinHandle<()>>, state: &AtomicU8) -> bool {
    if worker.take().is_some_and(|w| w.join().is_err()) {
        state.store(2, Ordering::Release);
    }
    state.load(Ordering::Acquire) == 1
}

impl PcmFeed {
    fn start(mut source:GameAudio,mut pipe:File,grant:CaptureGrant,game:GameStream,epoch:u64,
        clock:Arc<PcmVideoClock>,wake:WakeFence)->Result<Self>{
        let stop=Arc::new(AtomicBool::new(false));let flag=stop.clone();
        let tail_requested=Arc::new(AtomicBool::new(false));let tail=tail_requested.clone();
        let state=Arc::new(AtomicU8::new(0));let status=state.clone();
        let playback_loss=source.playback_loss_readback();
        let worker=thread::Builder::new().name("aurora-rec-game-pcm".into()).spawn(move||{
            let expected=||!flag.load(Ordering::Acquire)&&grant.valid()&&game.is_live();
            let current=|source:&GameAudio|expected()&&source.is_current(epoch);
            let mut previous=0;let mut previous_ms=None;let mut sent_header=false;
            let mut last_accepted=Instant::now();
            let mut partial=false;
            let mut proof_fault=false;
            let mut held_tail=None;
            let tail_current=|source:&GameAudio|grant.explicit_pcm_tail_current()
                && source.stop_tail_current() && !source.source_lost()
                && game.status()==StreamStatus::Live;
            let result=(||->Result<()>{
                'feed: while current(&source){
                    let read_started=Instant::now();
                    let mut rejoin=None;
                    let read_deadline=if clock.origin()!=0 && last_accepted.elapsed()>=TIMEOUT {
                        // Stop/cover can win the race with this observation.
                        // A new read window cannot grant permission to a
                        // closed live admission or claim the Stop tail.
                        let window = pcm_proof(expired_rejoin_read_window(&clock,
                            || Ok((Instant::now(), now_monotonic_ns()?)),
                            || expected() && !source.stop_tail_current(),
                            |generation, now| source.proved_rejoin_block(epoch, generation, now),
                            |until| thread::sleep(until.saturating_duration_since(Instant::now()))),
                            &mut proof_fault)?;
                        let Some((proof, until)) = window else { break 'feed; };
                        rejoin = Some(proof);
                        until
                    } else {read_started+TICK};
                    // Receipt revocation itself can stop the private receiver
                    // during an ordinary cover. Do not classify that stop as a
                    // broken source, but latch an error observed while live.
                    let Some(mut packet)=source.next_pcm(read_deadline, rejoin).inspect_err(|_| {
                        proof_fault |= expected();
                    })? else {continue;};
                    let prior=previous;
                    if !current(&source){
                        if tail_current(&source) { held_tail=Some((packet,prior)); break 'feed; }
                        packet.pcm.fill(0);return Err(cancelled());
                    }
                    if source.superseded_packet(packet.source_generation){packet.pcm.fill(0);continue;}
                    pcm_proof(wake.ensure_current(),&mut proof_fault)?;
                    pcm_proof(check_pcm_packet(&packet,epoch,previous),&mut proof_fault)?;
                    pcm_proof(now_monotonic_ns().and_then(|now|check_pcm_age(packet.pts_ns,now)),&mut proof_fault)?;
                    previous=packet.pts_ns;
                    let end=pcm_proof(packet.end_ns().ok_or_else(||io::Error::other("invalid PCM end timestamp")),&mut proof_fault)?;
                    if rejoin.is_some_and(|proof|!proof.matches_first(packet.source_generation,packet.pts_ns,end)) {
                        packet.pcm.fill(0);
                        return pcm_proof(Err(io::Error::other("unproven first rejoined PCM block")),&mut proof_fault);
                    }
                    let placement=loop {
                        if !current(&source){
                            if tail_current(&source) { held_tail=Some((packet,prior)); break 'feed; }
                            packet.pcm.fill(0);return Err(cancelled());
                        }
                        if source.superseded_packet(packet.source_generation){packet.pcm.fill(0);continue 'feed;}
                        // Never wait on a stale or revoked audio packet, and
                        // never compress a short video gap into repeated audio.
                        pcm_proof(now_monotonic_ns().and_then(|now|check_pcm_age(packet.pts_ns,now)),&mut proof_fault)?;
                        match pcm_proof(clock.pcm_placement(packet.pts_ns,end,previous_ms,!sent_header),&mut proof_fault)? {
                            PcmPlacement::WaitForVideo=>thread::sleep(Duration::from_millis(2)),
                            position=>break position,
                        }
                    };
                    let PcmPlacement::Packet(ms)=placement else {continue;};
                    pcm_proof(clock.validate_pcm_episode(packet.pts_ns,end,packet.source_generation),&mut proof_fault)?;
                    let prefix=packet_prefix(ms,packet.pcm.len());
                    let header=if sent_header{Vec::new()}else{pcm_proof(packet_header(None),&mut proof_fault)?};
                    let until=Instant::now()+Duration::from_nanos(FRESH_NS);
                    // All packet bytes are private already. Only finish this
                    // SAME admitted packet on a trusted ordinary menu cover.
                    let write_result=write_packet_chunks([header.as_slice(),prefix.as_slice(),packet.pcm.as_slice()], &mut partial, |bytes, accepted| {
                        if source.superseded_packet(packet.source_generation){return Err(cancelled());}
                        if Instant::now()>=until{return pcm_proof(Err(io::ErrorKind::TimedOut.into()),&mut proof_fault);}
                        // Exactly like video, the bounded ordinary cover
                        // drain is not a wake exception, even for bytes
                        // already admitted to this private packet.
                        pcm_proof(pcm_write_wake_current(wake.epoch_current()),&mut proof_fault)?;
                        let drain=accepted&&grant.ordinary_cover.load(Ordering::Acquire);
                        let result=if drain {
                            pcm_proof(pcm_video_source_unbroken(game.status()), &mut proof_fault)?;
                            source.submit_if_source_unbroken(packet.source_generation,true, ||
                                write_live_pcm(packet.pts_ns, now_monotonic_ns, &mut proof_fault,
                                    || pipe_write_once(|| pipe.write(bytes))))
                        } else {
                            grant.submit_if_current(||{
                                if flag.load(Ordering::Acquire)||!game.is_live()||!source.is_current(epoch){return Err(cancelled());}
                                source.submit_if_source_unbroken(packet.source_generation,false, ||
                                    write_live_pcm(packet.pts_ns, now_monotonic_ns, &mut proof_fault,
                                        || pipe_write_once(|| pipe.write(bytes))))
                            })
                        };
                        match result {
                            Ok(PipeWriteAttempt::Written(0))=>pcm_proof(Err(io::ErrorKind::WriteZero.into()),&mut proof_fault),
                            Ok(attempt)=>Ok(attempt),
                            Err(e) if e.kind()==io::ErrorKind::WouldBlock=>
                                await_pcm_pipe(&mut proof_fault, || poll(pipe.as_raw_fd(),libc::POLLOUT)),
                            Err(e)=>{
                                if !(e.kind()==io::ErrorKind::Interrupted && !accepted
                                    && (source.superseded_packet(packet.source_generation) || tail_current(&source))) {
                                    proof_fault |= expected();
                                }
                                Err(e)
                            },
                        }
                    });
                    if let Err(error)=write_result {
                        // Recover only an old episode packet that admitted
                        // ZERO bytes. A partial mux packet or failed proof
                        // remains terminal, even if a new episode is ready.
                        if !partial&&!proof_fault&&error.kind()==io::ErrorKind::Interrupted
                            && source.superseded_packet(packet.source_generation) {
                            packet.pcm.fill(0);continue;
                        }
                        if !partial && !proof_fault && error.kind()==io::ErrorKind::Interrupted
                            && tail_current(&source) {
                            held_tail=Some((packet,prior));break 'feed;
                        }
                        packet.pcm.fill(0);return Err(error);
                    }
                    // Do not credit a successfully transferred packet if the
                    // wake/timebase proof failed just after the last write.
                    pcm_proof(wake.ensure_current(),&mut proof_fault)?;
                    pcm_proof(pcm_video_source_unbroken(game.status()), &mut proof_fault)?;
                    pcm_proof(source.submit_if_source_unbroken(packet.source_generation,true, ||
                        clock.note_pcm_episode(packet.pts_ns,end,packet.source_generation)), &mut proof_fault)?;
                    partial=false;sent_header=true;previous_ms=Some(ms);last_accepted=Instant::now();
                    status.store(1,Ordering::Release);
                }
                Ok(())
            })();
            // Stop the read loop immediately at the fence, then await only
            // the owner's final completed-video signal under the original
            // deadline. A source failure never receives this permission.
            if !partial && !proof_fault && !source.source_lost()
                && grant.explicit_pcm_tail_current() && source.stop_tail_current() {
                while !flag.load(Ordering::Acquire) && grant.explicit_pcm_tail_current()
                    && source.stop_tail_current() && game.status()==StreamStatus::Live
                    && wake.ensure_current().is_ok(){
                    thread::sleep(Duration::from_millis(2));
                }
                if flag.load(Ordering::Acquire) && tail.load(Ordering::Acquire)
                    && grant.explicit_pcm_tail_current() && source.stop_tail_current()
                    && game.status()==StreamStatus::Live {
                    if flush_manual_pcm_tail(&mut source,&mut pipe,&grant,&game,epoch,&clock,wake,
                        previous,previous_ms,sent_header,&mut partial,&mut proof_fault,held_tail.take()).is_err(){
                        // Never turn a failed or partial tail write into a
                        // certified close. The previously valid packet count
                        // is retained only as private evidence.
                        proof_fault=true;
                    }
                }
            }
            if let Some((mut packet,_))=held_tail.take(){packet.pcm.fill(0);}
            if pcm_feed_failed(partial,proof_fault || source.source_lost()
                || pcm_video_source_unbroken(game.status()).is_err(),expected()) {
                status.store(2,Ordering::Release);
            }
            source.revoke();
            // Revocation also joins the route monitor. Preserve any loss it
            // latched before normal shutdown won.
            if source.source_lost()
                || source.playback_loss_readback().continuity_generation(true)
                    !=Some(clock.pcm_generation.load(Ordering::Acquire)) {
                // A proved new graph episode with zero completed PCM at Stop
                // cannot silently certify the preceding short tail.
                status.store(2,Ordering::Release);
            }
            if let Err(e)=result && e.kind()!=io::ErrorKind::Interrupted {
                tracing::warn!(kind=?e.kind(),"scoped game PCM stopped");
            }
        })?;
        Ok(Self{stop,tail_requested,state,worker:Some(worker),playback_loss})
    }
    fn ready(&self)->bool{self.state.load(Ordering::Acquire)==1}
    fn failed(&self)->bool{self.state.load(Ordering::Acquire)==2}
    fn failure_reason(&self)->Option<&'static str>{
        pcm_feed_failure(self.failed(), || self.playback_loss.reason())
    }
    fn finish_for_manual_tail(&mut self)->bool{
        self.tail_requested.store(true,Ordering::Release);
        self.finish()
    }
    fn finish(&mut self)->bool{
        self.stop.store(true,Ordering::Release);
        finish_pcm_worker(&mut self.worker, &self.state)
    }
}
impl Drop for PcmFeed{fn drop(&mut self){let _=self.finish();}}

// Keep the frame's capture epoch and the owner's actual video clock paired
// when the authorized receiver moves into the PCM thread.
fn start_capture_pcm(
    source: GameAudio, pipe: File, grant: &CaptureGrant, game: &GameStream,
    epoch: u64, clock: &Arc<PcmVideoClock>, wake: WakeFence,
) -> Result<PcmFeed> {
    PcmFeed::start(source, pipe, grant.clone(), game.clone(), epoch, clock.clone(), wake)
}

// Publish only after the owner has fully submitted and revalidated its
// video packet. A closing PCM worker may inspect the watermark immediately.
fn complete_video_before_pcm_tail(
    clock: &PcmVideoClock, pts_ns: u64, request_tail: impl FnOnce(),
) {
    clock.complete(pts_ns);
    request_tail();
}

fn finish_capture_audio(
    tail_allowed: bool, clock: &PcmVideoClock,
    finish: impl FnOnce(bool) -> Option<bool>,
    retire: impl FnOnce(), close: impl FnOnce() -> StreamStatus,
) -> (StreamStatus, bool) {
    if tail_allowed {
        let audio_ok = finish(true).is_none_or(|finished| finished && clock.audio_tail_proven());
        retire();
        (close(), audio_ok)
    } else {
        retire();
        let status = close();
        let audio_ok = finish(false).is_none_or(|finished| finished && clock.audio_tail_proven());
        (status, audio_ok)
    }
}

fn source_gap_valid(previous:u64,next:u64)->bool {
    next!=0 && (previous==0 || next.checked_sub(previous).is_some_and(|gap|gap>0&&gap<=FRESH_NS))
}

// A later descriptor can be fresh in isolation but too far beyond the last
// completed video packet. Reject a broken recording timeline before reading
// its snapshot, not after copying an entire frame.
fn read_continuous_surface(previous:u64, pts:u64, read:impl FnOnce()->Result<()>)->Result<()> {
    if !source_gap_valid(previous,pts) { return Err(io::Error::other("source video timeline interrupted")); }
    read()
}

fn stream_end(requested: bool, allow_occluded_end: bool, status: StreamStatus) -> Result<()> {
    match status {
        StreamStatus::Live => Ok(()),
        StreamStatus::Closed if requested => Ok(()),
        StreamStatus::Occluded if requested && allow_occluded_end => Ok(()),
        StreamStatus::Closed => Err(io::Error::new(io::ErrorKind::UnexpectedEof,
            "game capture closed before normal stop")),
        StreamStatus::Occluded | StreamStatus::Lost => Err(status.frame_error()),
    }
}

fn capture_stream_result(result: Result<()>, requested: bool,
    allow_occluded_end: bool, status: StreamStatus) -> Result<()> {
    // Preserve concrete faults. Generic cancellation/normal EOF can be
    // reported by a later Stop after the source had already failed.
    if result.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::Interrupted && manual_pcm_reason(e).is_none()) {
        return result;
    }
    // A typed PCM observation cannot overwrite an independent video-source fault.
    stream_end(requested, allow_occluded_end, status).and(result)
}

fn frame_wait_expired(now:Instant,ready:bool,startup:Instant,last_frame:Instant)->bool{
    if ready {now.saturating_duration_since(last_frame)>=TIMEOUT} else {now>=startup}
}

// Only an otherwise clean, explicit manual close after the first A/V may
// acquire a new cause at PCM join. Do not reinterpret an independent fault,
// an unproved tail, or an ordinary cancellation as a specific route change.
fn joined_manual_pcm_result(result: Result<()>, eligible: bool, expected: bool,
    joined_reason: impl FnOnce() -> Option<&'static str>) -> Result<()> {
    if eligible && expected && clean_capture_stop(&result, expected)
        && let Some(reason) = joined_reason()
    {
        return Err(pcm_live_error(true, reason));
    }
    result
}

fn clean_capture_stop(result: &Result<()>, requested: bool) -> bool {
    result.is_ok() || (requested && result.as_ref().is_err_and(|e| e.kind()==io::ErrorKind::Interrupted))
}

// Fail before further blocking joins/flushes, not after a formerly healthy
// ring can admit another reader. A normal complete stop is not a fault; a
// previously observed source/write failure cannot become success on a Stop.
fn latch_capture_fault(ledger: Option<&ReplayLedger>, ready: &AtomicBool, fault: bool, why: &'static str) {
    if fault {
        ready.store(false, Ordering::Release);
        if let Some(ledger) = ledger { ledger.fail(why); }
    }
}

// Concrete source metadata/read/payload faults are not grant cancellation or
// ordinary cover. Invalidate ready and any admitted replay readers before
// unwinding a held descriptor or waiting for the transport and mux children.
fn retire_surface_fault<T>(result: Result<T>, ledger: Option<&ReplayLedger>, ready: &AtomicBool,
    retire: impl FnOnce()) -> Result<T> {
    if result.is_err() {
        latch_capture_fault(ledger, ready, true, "Replay capture ended unsuccessfully");
        retire();
    }
    result
}

// A known failed stage writes only a fixed category to the same ring's
// ledger before a generic teardown can race it. An explicit revoke is not
// a new fault, and a manual source has no ring issue to publish.
fn ring_stage<T>(result: Result<T>, target: &Target, grant: &CaptureGrant,
    stop: &AtomicBool, current_wake: impl FnOnce() -> Result<()>, reason: &'static str) -> Result<T>
{
    if let Err(error) = &result && !stop.load(Ordering::Acquire) && grant.valid()
        && let Some(ledger) = target.replay()
    {
        ledger.fail(if current_wake().is_err() {
            "Replay source crossed suspend or wake generation"
        } else if let Some(probe) = TargetProbeFault::of(error) {
            probe.reason()
        } else { reason });
    }
    result
}

// start_pending can be stopped before its worker runs, or while it waits
// for the original grant lock. Open is not just metadata: it requests the
// first compositor buffer. Check stop/wake *inside* the existing claim fence.
fn claim_live_source<T>(grant: &CaptureGrant, stop: &AtomicBool,
    current_wake: impl FnOnce() -> Result<()>,
    open: impl FnOnce(&super::RecordingScope) -> Result<T>) -> Result<T> {
    grant.claim_game_source(|scope| {
        current_wake()?;
        if stop.load(Ordering::Acquire) { return Err(cancelled()); }
        open(scope)
    })
}

fn record(stop:Arc<AtomicBool>,path:&Path,video:RecordingVideo,target:Target,
    ready:&AtomicBool,actual_encoder:&AtomicU8,grant:&CaptureGrant,wake:WakeFence,first_seen:&mut bool)->Result<u64>{
    if !grant.valid(){return Err(cancelled());}
    wake.ensure_current()?;
    let frames = ring_stage(claim_live_source(grant, &stop, || wake.ensure_current(), open_game_frames),
        &target, grant, &stop, || wake.ensure_current(),
        "Recording source unavailable")?;
    let game = GameStream(Arc::new(Mutex::new(frames)));
    let startup=Instant::now()+STARTUP;
    let mut order=FrameOrder::default();
    let mut codec=None;
    let mut encoder=None::<Encoder>;
    let mut admitted=None::<Spec>;
    let mut audio=None::<PcmFeed>;
    let clock=Arc::new(PcmVideoClock::default());
    let mut prior_ms=None;
    let mut partial=false;
    let mut frames=0u64;
    let mut last_frame=Instant::now();
    let close_intent = || {
        let expected = stop.load(Ordering::Acquire) || !grant.valid();
        // Manual pre-cover can drain one already admitted private packet.
        // A stopped replay can flush old packets, not admit or credit a new one.
        let allow_occluded_end = grant.ordinary_cover.load(Ordering::Acquire) || target.replay().is_some();
        (expected, allow_occluded_end)
    };
    let result=(||{
        // Release the (up to MAX_FRAME) source scratch before joining audio
        // or waiting for encoder flush, on both loss and ordinary stop.
        let mut pixels=FrameScratch::default();
        let ledger=target.replay().map(Arc::as_ref);
        while !stop.load(Ordering::Acquire)&&grant.valid()&&game.is_live(){
            wake.ensure_current()?;
            if target.replay().is_some_and(|l|!l.healthy()){return Err(io::Error::other("replay close receipt timeline invalid"));}
            if let Some(reason)=audio.as_ref().and_then(PcmFeed::failure_reason) {
                return ring_stage(Err(pcm_live_error(ledger.is_none(), reason)), &target, grant, &stop, || wake.ensure_current(), reason);
            }
            if let Some(enc)=encoder.as_mut() {
                let admitted=enc.live_ready()?;
                if frames!=0&&admitted&&audio.as_ref().is_none_or(PcmFeed::ready){
                    *first_seen = true;
                    ready.store(true,Ordering::Release);
                }
            }
            // A stream of rejected/stale descriptors is not progress. Both
            // absolute deadlines apply even if next_frame never returns None.
            if frame_wait_expired(Instant::now(),ready.load(Ordering::Acquire),startup,last_frame){
                return ring_stage(Err(io::ErrorKind::TimedOut.into()), &target, grant, &stop, || wake.ensure_current(),
                    if ready.load(Ordering::Acquire) { "Replay has no live frame timeline yet" }
                    else { "No first approved recording frame" });
            }
            if grant.budget()==0 {
                return ring_stage(Err(io::Error::other("recording quota exhausted")), &target, grant, &stop, || wake.ensure_current(),
                    "Recording storage limit reached");
            }
            if let Target::Manual(p)=&target && std::fs::metadata(p).is_ok_and(|m|m.len()>=grant.budget()){break;}
            let tick=Instant::now();
            let frame=match game.next_frame(){
                // A forced retirement cannot blindly latch Closed: it would
                // mask a replacement before the outer finalizer checks Lost.
                Ok(Some(frame)) => HeldSurfaceFrame::new(frame, || { game.close(); }),
                Ok(None) => continue,
                Err(e) => {
                    let status = game.status();
                    let (requested, allow_occluded_end) = close_intent();
                    if status == StreamStatus::Live { return Err(e); }
                    stream_end(requested, allow_occluded_end, status)?;
                    break;
                },
            };
            // CLOCK_MONOTONIC PTS and frame serials can still look current
            // before the compositor processes a wake. Do not read that frame.
            wake.ensure_current()?;
            let spec = Spec::of(&frame);
            let layout = order.admitted_size(admitted, spec, (frame.epoch, frame.seq, frame.commit, frame.pts_ns));
            if layout.is_err() { pixels.retire(); }
            let size = retire_surface_fault(layout, ledger, ready, || game.lose_source())?;
            match input_current(&game,grant,&stop,frame.pts_ns) {
                Ok(())=>{},
                Err(e) if e.kind()==io::ErrorKind::TimedOut => {
                    pixels.retire();
                    frame.recycle(grant, || game.can_recycle(&stop, wake)); continue;
                }
                Err(e)=>return Err(e),
            }
            if codec.is_none(){
                // Roundtrip uses synthetic bytes at the authorized geometry.
                // Do NOT redeem audio on the metadata/probe frame: negotiation
                // can outlive that frame. First real video must independently
                // pass epoch/order, scope, freshness and layout again.
                frame.recycle(grant, || game.can_recycle(&stop, wake));
                admitted=Some(spec);
                let dir=target.directory().ok_or_else(||io::Error::other("invalid recording directory"))?;
                let plan = VideoPlan::new(video, spec)?;
                let verified = ring_stage(target_roundtrip(path,spec,plan,dir,grant,&stop,startup,&game,wake,video.allow_hardware_encoding),
                    &target, grant, &stop, || wake.ensure_current(), "Approved game recording backend is unavailable")?;
                codec = Some((verified, plan));
                continue;
            }
            if encoder.is_none(){
                let epoch=frame.epoch;
                input_current(&game,grant,&stop,frame.pts_ns)?;
                let receipt=if let Some(intent)=grant.audio_intent.as_ref(){
                    let intent=ring_stage(intent.lock().map_err(|_|cancelled()).and_then(|mut slot|slot.take().ok_or_else(cancelled)),
                        &target, grant, &stop, || wake.ensure_current(), "Game audio authorization unavailable")?;
                    let mut game=game.0.lock().map_err(|_|cancelled())?;
                    Some(ring_stage(game.confirm_game_audio(intent,&frame), &target, grant, &stop, || wake.ensure_current(),
                        "Game audio authorization unavailable")?)
                }else{grant.audio.clone()};
                let audio_src=ring_stage(receipt.as_ref().map(|r|recording_audio::open(&grant.scope,epoch,r)).transpose(),
                    &target, grant, &stop, || wake.ensure_current(), "Game audio authorization unavailable")?;
                let (checked, plan)=codec.as_ref().ok_or_else(cancelled)?;
                wake.ensure_current()?;
                if stop.load(Ordering::Acquire)||!grant.valid()||!game.is_live(){return Err(cancelled());}
                let (enc,pcm)=ring_stage(Encoder::start(path,spec,checked.encode,*plan,&target,audio_src.is_some()),
                    &target, grant, &stop, || wake.ensure_current(), "Approved game recording backend is unavailable")?;
                // Register the child for the common finalize/reap path before
                // rechecking permission, and never feed a stale first packet.
                encoder=Some(enc);
                actual_encoder.store(if checked.encode == VideoEncoder::V4l2 { 1 } else { 2 }, Ordering::Release);
                if stop.load(Ordering::Acquire)||!grant.valid()||!game.is_live(){return Err(cancelled());}
                if let Some(source)=audio_src {
                    if let Some(ledger)=target.replay(){
                        ring_stage(ledger.bind_capture_audio(ReplayAudioReadback{clock:clock.clone(),source:source.playback_loss_readback()})
                            .map_err(io::Error::other),&target,grant,&stop,|| wake.ensure_current(),"Game audio recording failed")?;
                    }
                    let fd=ring_stage(pcm.ok_or_else(||io::Error::other("PCM transport unavailable")),
                        &target, grant, &stop, || wake.ensure_current(), "Game audio recording failed")?;
                    audio=Some(ring_stage(start_capture_pcm(source,fd,grant,&game,epoch,&clock,wake),
                        &target, grant, &stop, || wake.ensure_current(), "Game audio recording failed")?);
                }
            }
            match input_current(&game,grant,&stop,frame.pts_ns){
                Err(e) if e.kind()==io::ErrorKind::TimedOut => {
                    pixels.retire();
                    frame.recycle(grant, || game.can_recycle(&stop, wake)); continue;
                }
                result=>result?,
            }
            wake.ensure_current()?;
            let start=match clock.origin(){0=>frame.pts_ns,v=>v};
            let ms = match video_packet_pts(start, clock.completed(), frame.pts_ns, prior_ms) {
                Ok(Some(ms)) => ms,
                Ok(None) => {
                    // No packet, frame count, audio watermark, replay credit
                    // or last_frame deadline is advanced for this descriptor.
                    pixels.retire();
                    frame.recycle(grant, || game.can_recycle(&stop, wake));
                    continue;
                }
                Err(e) => {
                    pixels.retire();
                    return retire_surface_fault(Err(e), ledger, ready, || game.lose_source());
                }
            };
            match pixels.read_current(size, clock.completed(), frame.pts_ns, || {
                wake.ensure_current()?;
                input_current(&game, grant, &stop, frame.pts_ns)
            }, |bytes| frame.file().read_exact_at(bytes, 0)) {
                Ok(()) => {}
                Err(SnapshotReadError::Gate(e)) if e.kind() == io::ErrorKind::TimedOut => {
                    frame.recycle(grant, || game.can_recycle(&stop, wake)); continue;
                }
                Err(SnapshotReadError::Gate(e)) => return Err(e),
                Err(SnapshotReadError::Surface(e)) =>
                    return retire_surface_fault(Err(e), ledger, ready, || game.lose_source()),
            }
            wake.ensure_current()?;
            match input_current(&game,grant,&stop,frame.pts_ns){
                Err(e) if e.kind()==io::ErrorKind::TimedOut => {
                    pixels.retire();
                    frame.recycle(grant, || game.can_recycle(&stop, wake)); continue;
                }
                result=>result?,
            }
            let captured_at=Instant::now();
            let header=if frames==0{packet_header(Some(spec))?}else{Vec::new()};
            let row=spec.row()?;
            let prefix=packet_prefix(ms,row.checked_mul(spec.height as usize).ok_or(io::ErrorKind::InvalidData)?);
            let payload=retire_surface_fault(spec.payload(pixels.pixels()), ledger, ready, || game.lose_source())?;
            // Only the initial candidate opens a bounded one-block PCM
            // priming window. Later video watermarks advance after full writes.
            if frames==0 { clock.publish(start,frame.pts_ns,||{}); }
            let out=encoder.as_mut().and_then(|e|e.children.video.stdin.as_mut())
                .ok_or_else(||io::Error::other("encoder video pipe closed"))?;
            let fd=out.as_raw_fd();
            // Single admission for this exact, already-copied packet. Safety
            // checks still run before every write in the normal live path.
            // The bounded cover drain is private; no subsequent GameFrame or
            // read of its fd can be obtained after the grant fence.
            let until=captured_at+Duration::from_nanos(FRESH_NS);
            let accepted=write_packet_chunks([header.as_slice(),prefix.as_slice()].into_iter().chain(payload), &mut partial, |bytes, accepted| {
                if Instant::now()>=until{return Err(io::ErrorKind::TimedOut.into());}
                if !wake.epoch_current() {
                    return Err(io::Error::new(io::ErrorKind::PermissionDenied,
                        "recording source crossed wake during video write"));
                }
                let drain=accepted&&grant.ordinary_cover.load(Ordering::Acquire);
                let mut write_fresh=|| with_fresh_video(frame.pts_ns, now_monotonic_ns,
                    || pipe_write_once(|| out.write(bytes)));
                let wrote=if drain {
                    if game.status() == StreamStatus::Lost { return Err(StreamStatus::Lost.frame_error()); }
                    write_fresh()
                } else {
                    input_lease_current(&game,grant,&stop).and_then(|()|
                        grant.submit_if_current(||{
                            if !game.is_live(){return Err(io::Error::new(io::ErrorKind::UnexpectedEof,
                                "game capture disconnected during write"));}
                            if stop.load(Ordering::Acquire) { return Err(cancelled()); }
                            write_fresh()
                        }))
                };
                match wrote{
                    Ok(attempt)=>Ok(attempt),
                    Err(e) if e.kind()==io::ErrorKind::WouldBlock=>{
                        poll(fd,libc::POLLOUT)?;
                        Ok(PipeWriteAttempt::Retry)
                    },
                    Err(e)=>Err(e),
                }
            })?;
            // No ready bit, PCM watermark or replay sample is credited across
            // suspend, including an already-admitted ordinary cover packet.
            wake.ensure_current()?;
            partial=false;
            // Count the complete pipe write before a racing ordinary stop
            // interrupts the post-write lease check. No count escapes on a
            // failed wake, partial write, audio fault or unsuccessful flush.
            frames=frames.checked_add(1).ok_or_else(||io::Error::other("recording frame count overflow"))?;
            // An explicitly fenced manual stop/ordinary cover may drain
            // this already admitted private packet, including its final
            // complete PTS. Do not query/acquire another source frame, or
            // credit a stopped background replay's ledger.
            let manual_tail=target.replay().is_none() && accepted
                && grant.ordinary_cover.load(Ordering::Acquire);
            if !manual_tail {input_current(&game,grant,&stop,frame.pts_ns)?;}
            else if game.status() == StreamStatus::Lost { return Err(StreamStatus::Lost.frame_error()); }
            if let Some(ledger)=target.replay(){ledger.note_source_frame(captured_at,frame.pts_ns).map_err(io::Error::other)?;}
            complete_video_before_pcm_tail(&clock, frame.pts_ns, || {
                prior_ms=Some(ms);
                if manual_tail && grant.explicit_pcm_tail_current() && game.status()==StreamStatus::Live
                    && ready.load(Ordering::Acquire) && wake.ensure_current().is_ok(){
                    if let Some(feed)=audio.as_mut(){let _=feed.finish_for_manual_tail();}
                }
            });
            frame.recycle(grant, || game.can_recycle(&stop, wake));
            last_frame=Instant::now();
            if manual_tail {break;}
            let admitted=encoder.as_mut().ok_or_else(||io::Error::other("missing video encoder"))?
                .live_ready()?;
            if admitted&&audio.as_ref().is_none_or(PcmFeed::ready){*first_seen=true;ready.store(true,Ordering::Release);}
            if let Some(delay)=(tick+Duration::from_nanos(1_000_000_000/FPS as u64)).checked_duration_since(Instant::now()){
                thread::sleep(delay);
            }
        }
        Ok(())
    })();
    // Retire presentation immediately upon leaving the source loop. The
    // already observed first-frame witness is private to finalization;
    // flushing a previous source must not keep its live ready bit visible.
    let first_frame = ready.swap(false, Ordering::AcqRel);
    // Unexpected transport death while authorization is still live is not
    // ordinary Stop. Do not publish a purported successful final replay.
    // Previously authorized ordinary fence/user stop remains separate.
    let observed = game.status();
    let (expected, allow_occluded_end) = close_intent();
    let result = capture_stream_result(result, expected, allow_occluded_end, observed);
    let initial_wake = wake.ensure_current();
    let initial_wake_failed = initial_wake.is_err();
    let result = initial_wake.and(result);
    let ledger = target.replay().map(Arc::as_ref);
    let initial_fault = partial || !first_frame || !clean_capture_stop(&result, expected);
    latch_capture_fault(ledger, ready, initial_fault, if initial_wake_failed {
        "Replay source crossed suspend or wake generation"
    } else if !first_frame && !partial {
        "No first approved recording frame"
    } else { "Replay capture ended unsuccessfully" });
    // Only a clean, explicit current manual stop can drain the donor's
    // already buffered partial PCM before closing its real game identity.
    // Every other exit closes first and hard-retires the tail gate.
    let tail_allowed=!initial_fault && target.replay().is_none()
        && grant.explicit_pcm_tail_current() && observed==StreamStatus::Live;
    let (status,audio_ok)=finish_capture_audio(tail_allowed, &clock,
        |tail| audio.as_mut().map(|feed| if tail { feed.finish_for_manual_tail() } else { feed.finish() }),
        || grant.manual_pcm.retire(), || game.close());
    let result=capture_stream_result(result,expected,allow_occluded_end,status);
    // A complete ordinary stop may flush its admitted packets, but no failed
    // software or Iris pipeline can certify additional closes after a fault.
    let before_flush = wake.ensure_current();
    let wake_failed = initial_wake_failed || before_flush.is_err();
    let result = before_flush.and(result);
    let fault = initial_fault || wake_failed || !audio_ok || !clean_capture_stop(&result,expected);
    latch_capture_fault(ledger, ready, fault, if wake_failed {
        "Replay source crossed suspend or wake generation"
    } else if !audio_ok {
        audio.as_ref().and_then(PcmFeed::failure_reason).unwrap_or("Game audio recording failed")
    } else { "Replay capture ended unsuccessfully" });
    let flushed=encoder.as_mut().is_some_and(|encoder|{
        if fault { encoder.abort(); false }
        else { encoder.finish(|| wake.ensure_current()) }
    });
    let after_flush = wake.ensure_current();
    let crossed_wake = wake_failed || after_flush.is_err();
    // Hard revocation also makes close_intent.expected true, but unlike an
    // admitted Stop it never sets the original cover/stop fence. Do not use
    // that revocation itself to report a PCM cause. Avoid rereading replay.
    let pcm_close = ledger.is_none() && first_frame && !partial && !audio_ok
        && grant.ordinary_cover.load(Ordering::Acquire);
    let result = joined_manual_pcm_result(after_flush.and(result), pcm_close, expected,
        || audio.as_ref().and_then(PcmFeed::failure_reason));
    let end=capture_end(result,expected,first_frame,flushed&&audio_ok);
    latch_capture_fault(ledger, ready, end.is_err(), if crossed_wake {
        "Replay source crossed suspend or wake generation"
    } else { "Replay capture ended unsuccessfully" });
    if let Some(ledger)=ledger {
        if end.is_ok() { ledger.finish(); }
    }
    if let Some((codec, _))=codec {
        tracing::debug!(codec=codec.encode.name(),hardware_decode=codec.hardware_decode,frames,finalized=flushed,
            "approved game recording ended; synthetic target roundtrip path");
    }
    end.map(|()| frames)
}
fn capture_end(result:Result<()>,expected_stop:bool,first_frame:bool,flushed:bool)->Result<()>{
    if !(expected_stop&&result.as_ref().is_err_and(|e|e.kind()==io::ErrorKind::Interrupted)){result?;}
    if !first_frame||!flushed{return Err(io::Error::other("encoder did not finalize an approved recording"));}
    Ok(())
}

#[cfg(test)]
mod tests{
    use super::*;

    fn native(quality: RecordingQuality) -> VideoPlan {
        VideoPlan { quality, resize: None }
    }

    fn read_bounded_stderr(file: &File) -> String {
        let len = file.metadata().ok().map_or(0, |m| m.len().min(4096) as usize);
        let mut buf = vec![0u8; len];
        let _ = file.read_exact_at(&mut buf, 0);
        String::from_utf8_lossy(&buf).into_owned()
    }

    fn probe_report_diag(
        cmd: &mut std::process::Command,
        gate: &ProbeGate<'_>,
    ) -> Result<(Option<String>, Option<std::process::ExitStatus>, String)> {
        let err = tempfile::tempfile()?;
        let (out, status) = probe_report_with_stderr(cmd, gate, Stdio::from(err.try_clone()?))?;
        Ok((out, status, read_bounded_stderr(&err)))
    }

    fn spec(format:u32)->Spec{Spec{format,width:640,height:480,stride:640*4+8}}
    #[test]
    fn w52_stop_before_claim_never_requests_a_first_buffer() {
        let scope = super::super::RecordingScope {
            account: 1, app_id: 2, session: 3, output: "SYNTHETIC".into(),
        };
        let grant = CaptureGrant::new(scope.clone(), Instant::now());
        let stop = AtomicBool::new(true);
        let opens = std::cell::Cell::new(0);
        let open = |actual: &super::super::RecordingScope| {
            assert_eq!(actual, &scope);
            opens.set(opens.get() + 1);
            Ok(())
        };
        let result = claim_live_source(&grant, &stop, || Ok(()), open);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        stop.store(false, Ordering::Release);
        assert!(claim_live_source(&grant, &stop, || Err(io::ErrorKind::PermissionDenied.into()), open).is_err());
        // Stop wins after the caller's outer check and before open.
        let result = claim_live_source(&grant, &stop, || { stop.store(true, Ordering::Release); Ok(()) }, open);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(opens.get(), 0);
        stop.store(false, Ordering::Release);
        claim_live_source(&grant, &stop, || Ok(()), open).unwrap();
        grant.revoke();
        assert!(claim_live_source(&grant, &stop, || Ok(()), open).is_err());
        assert_eq!(opens.get(), 1);
    }

    #[test]
    fn w52_same_byte_count_resize_and_late_surface_never_reach_packet_payload() {
        let first = Spec { format: XR24, width: 2, height: 2, stride: 8 };
        let padded = Spec { stride: 12, ..first };
        let portrait = Spec { width: 1, height: 4, stride: 4, ..first };
        assert_eq!(first.size().unwrap(), portrait.size().unwrap());
        for (next, epoch) in [(portrait, 7), (first, 8)] {
            let mut order = FrameOrder::default();
            assert_eq!(order.admitted_size(None, first, (7, 1, 1, 1)).unwrap(), 16);
            assert!(order.admitted_size(Some(first), next, (epoch, 2, 2, 2)).is_err());
        }
        let mut order = FrameOrder::default();
        order.admitted_size(None, first, (7, 1, 1, 1)).unwrap();
        let mut current = [0xee; 24];
        current[..8].fill(1);
        current[12..20].fill(2);
        assert_eq!(order.admitted_size(Some(first), padded, (7, 2, 2, 2)).unwrap(), current.len());
        assert_eq!(padded.payload(&current).unwrap().collect::<Vec<_>>(), [&current[..8], &current[12..20]]);
        // Both 12 and 36 are full padded rows, but neither is this frame.
        for wrong in [&current[..12], &[0u8; 36][..]] {
            assert!(padded.payload(wrong).is_err());
        }
        assert!(order.admitted_size(Some(first), first, (7, 1, 1, 1)).is_err());
    }

    #[test]
    fn w53_m43h_padded_snapshot_rechecks_stop_and_freshness_before_read() -> Result<()> {
        use std::cell::Cell;
        let tight = Spec { format: XR24, width: 2, height: 2, stride: 8 };
        let padded = Spec { stride: 12, ..tight };
        let mut scratch = FrameScratch::default();
        let reads = Cell::new(0);
        let stop = AtomicBool::new(false);
        let deadline = Instant::now() + TIMEOUT;
        for reason in [io::ErrorKind::Interrupted, io::ErrorKind::TimedOut] {
            stop.store(false, Ordering::Release);
            scratch.read_current(tight.size()?, 0, 1, || check(&stop, deadline), |dst| {
                dst.fill(7);
                Ok(())
            }).unwrap();
            check(&stop, deadline)?; // the outer admission was still current
            let outcome = scratch.read_current(padded.size()?, 1, 2, || {
                if reason == io::ErrorKind::Interrupted {
                    stop.store(true, Ordering::Release);
                    check(&stop, deadline)
                } else {
                    with_fresh_video(2, || Ok(2 + FRESH_NS + 1), || Ok(()))
                }
            }, |_| { reads.set(reads.get() + 1); Ok(()) });
            assert!(matches!(outcome, Err(SnapshotReadError::Gate(e)) if e.kind() == reason));
            assert_eq!(reads.get(), 0);
            assert!(scratch.pixels().is_empty());
            assert_eq!(scratch.0.capacity(), 0);
        }

        // A fresh admission reads only the new padded frame's two pixel rows.
        stop.store(false, Ordering::Release);
        let mut reopened = FrameOrder::default();
        let size = reopened.admitted_size(None, padded, (8, 1, 1, 6))?;
        scratch.read_current(size, 0, 6, || check(&stop, deadline), |dst| {
            assert!(dst.iter().all(|&b| b == 0));
            dst.fill(0xee);
            dst[..8].fill(1);
            dst[12..20].fill(2);
            reads.set(reads.get() + 1);
            Ok(())
        }).unwrap();
        assert_eq!(reads.get(), 1);
        assert_eq!(padded.payload(scratch.pixels())?.flatten().copied().collect::<Vec<_>>(),
            [1,1,1,1,1,1,1,1,2,2,2,2,2,2,2,2]);
        // A supported format switch with identical allocation size is still
        // not a stride change, and a late old-format descriptor cannot recover it.
        let switched = Spec { format: AR24, ..padded };
        assert_eq!(switched.size()?, size);
        assert!(reopened.admitted_size(Some(padded), switched, (8, 2, 2, 7)).is_err());
        assert!(reopened.admitted_size(Some(padded), padded, (8, 3, 3, 8)).is_err());
        Ok(())
    }

    #[test]
    fn w52_m27e_damaged_or_resized_surface_retires_before_manual_or_replay_finalization() -> Result<()> {
        use std::cell::Cell;
        let layout = Spec { format: XR24, width: 2, height: 2, stride: 8 };
        let padded = Spec { stride: 12, ..layout };
        let rotated = Spec { width: 1, height: 4, stride: 4, ..layout };
        for replay in [false, true] {
            let directory = tempfile::tempdir()?;
            let ledger = ReplayLedger::new(directory.path().to_owned(), "ring_1700000010_".into());
            let ledger = replay.then_some(&ledger);
            let ready = AtomicBool::new(true);
            let retired = Cell::new(false);
            let mut order = FrameOrder::default();
            let mut scratch = FrameScratch::default();

            let size = order.admitted_size(None, layout, (7, 1, 1, 1))?;
            scratch.read_current(size, 0, 1, || Ok(()), |bytes| { bytes.fill(4); Ok(()) }).unwrap();
            let size = order.admitted_size(Some(layout), padded, (7, 2, 2, 2))?;
            scratch.read_current(size, 1, 2, || Ok(()), |bytes| {
                assert!(bytes.iter().all(|&b| b == 0)); // new stride, not old storage
                bytes[..8].fill(1);
                bytes[12..20].fill(2);
                Ok(())
            }).unwrap();
            assert_eq!(padded.payload(scratch.pixels())?.flatten().copied().collect::<Vec<_>>(),
                [1,1,1,1,1,1,1,1,2,2,2,2,2,2,2,2]);
            let damaged = scratch.read_current(size, 2, 3, || Ok(()), |bytes| {
                bytes[..3].fill(9); // short/damaged input, never reuse untouched previous rows
                Err(io::ErrorKind::UnexpectedEof.into())
            });
            assert!(scratch.pixels().is_empty());
            assert_eq!(scratch.0.capacity(), 0);
            let Err(SnapshotReadError::Surface(damage)) = damaged else { panic!("expected surface read fault") };
            let failed = retire_surface_fault(Err(damage), ledger, &ready, || {
                assert!(!ready.load(Ordering::Acquire));
                if let Some(ledger) = ledger {
                    assert_eq!(ledger.failure_reason(), Some("Replay capture ended unsuccessfully"));
                }
                retired.set(true);
            });
            assert!(retired.get());
            assert!(!clean_capture_stop(&failed, true));
            assert!(capture_end(failed, true, false, true).is_err());

            // Same number of bytes is not the same source; reject the
            // resize and the late old-geometry callback even with higher IDs.
            let mut order = FrameOrder::default();
            order.admitted_size(None, layout, (7, 1, 1, 1))?;
            assert_eq!(rotated.size()?, layout.size()?);
            assert!(order.admitted_size(Some(layout), rotated, (7, 2, 2, 2)).is_err());
            assert!(order.admitted_size(Some(layout), layout, (7, 3, 3, 3)).is_err());
            // Only a newly admitted source has its own geometry+ordering state.
            let mut replacement = FrameOrder::default();
            assert_eq!(replacement.admitted_size(None, rotated, (8, 1, 1, 4))?, rotated.size()?);
        }
        Ok(())
    }

    #[test]
    fn w52_known_game_source_loss_survives_stop_and_ordinary_cover() {
        for requested in [false, true] {
            for cover in [false, true] {
                let loss = capture_stream_result(Ok(()), requested, cover, StreamStatus::Lost);
                assert_eq!(capture_end(loss, requested, true, true).unwrap_err().kind(),
                    io::ErrorKind::UnexpectedEof);
                let loss = capture_stream_result(Err(cancelled()), requested, cover, StreamStatus::Lost);
                assert_eq!(loss.unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
            }
        }
        assert!(stream_end(true, true, StreamStatus::Occluded).is_ok());
        assert!(stream_end(false, true, StreamStatus::Occluded).is_err());
        assert!(stream_end(true, false, StreamStatus::Occluded).is_err());
    }

    #[test]
    fn native_manual_untyped_exit_does_not_guess_storage_or_replace_startup_failure() {
        let slot = OnceLock::new();
        assert_eq!(report_worker_end(Err(io::Error::other("ENOSPC: private path")), true, Some(&slot)), Err(None));
        assert_eq!(report_worker_end(Ok(0), true, Some(&slot)), Err(None));
        assert_eq!(report_worker_end(Err(io::ErrorKind::StorageFull.into()), false, Some(&slot)), Err(None));
        assert_eq!(report_worker_end(Err(io::ErrorKind::StorageFull.into()), true, None), Err(None));
        assert!(slot.get().is_none());
    }

    #[test]
    fn w52_manual_close_transfers_only_the_complete_worker_count() {
        let worker = |flushed, frames| thread::spawn(move || {
            capture_end_receipt(capture_end(Err(cancelled()), true, true, flushed).map(|()| frames))
        });
        assert_eq!(worker(true, 31).join().unwrap().unwrap().get(), 31);
        assert_eq!(worker(true, 0).join().unwrap(), Err(None));
        assert_eq!(worker(false, 31).join().unwrap(), Err(None));
        assert_eq!(thread::spawn(|| capture_end_receipt(
            capture_end(Err(io::ErrorKind::UnexpectedEof.into()), true, true, true).map(|()| 31)
        )).join().unwrap(), Err(Some("Recording process exited unexpectedly")));
    }

    #[test]
    fn ui_w12_recording_privacy_format_and_explicit_audio_pipe(){
        let ring=Target::Ring("ring_%06d.ts".into(),Arc::new(ReplayLedger::new(PathBuf::new(),"ring_1_".into())));
        for (format,name) in [(AR24,"bgra"),(XR24,"bgr0")]{
            let layout=spec(format);
            assert_eq!(layout.pix_fmt().unwrap(),name);
            assert_eq!(layout.size().unwrap(),(640*4+8)*480);
            for audio in [false,true]{
                let args=ffmpeg_args(layout,VideoEncoder::X264,native(RecordingQuality::Medium),&ring,audio).unwrap();
                let v:Vec<_>=args.iter().map(|s|s.to_str().unwrap()).collect();
                assert!(v.windows(2).any(|p|p==["-f","matroska"]));
                assert!(v.contains(&"-copyts"));assert!(!v.contains(&"-use_wallclock_as_timestamps"));
                assert!(packet_header(Some(layout)).unwrap().windows(4).any(|b|b==b"BGRA"));
                assert!(v.windows(2).any(|p|p==["-segment_list","pipe:1"]));
                assert_eq!(v.contains(&"pipe:3"),audio);
                assert_eq!(v.contains(&"-an"),!audio);
                assert!(!v.contains(&"-segment_wrap"));
            }
        }
        assert!(spec(u32::from_le_bytes(*b"XB24")).size().is_err());
        assert!(Spec{stride:12,..spec(XR24)}.size().is_err());
        assert!(Spec{stride:u32::MAX,..spec(XR24)}.size().is_err());
    }
    #[test]
    fn ui_w13_source_pts_packets_have_common_origin_and_reject_replay(){
        let start=9_000_000_000;
        assert_eq!(relative_pts(start,start,None).unwrap(),0);
        assert_eq!(relative_pts(start,start+37_000_000,Some(0)).unwrap(),37);
        assert_eq!(relative_pts(start,start+112_000_000,Some(37)).unwrap(),112);
        assert!(relative_pts(start,start-1,None).is_err());
        assert!(relative_pts(start,start+37_999_999,Some(37)).is_err());
        assert_ne!(packet_prefix(37,16),packet_prefix(112,16));
        assert!(packet_header(None).unwrap().windows(13).any(|b|b==b"A_PCM/INT/LIT"));
    }
    #[test]
    fn ui_w34_pcm_waits_for_first_video_origin_even_between_stores() {
        use std::sync::Barrier;

        let clock = PcmVideoClock::default();
        let start = 9_000_000_000;
        assert_eq!(clock.pcm_placement(start,start+PCM_PRIME_NS,None,true).unwrap(),PcmPlacement::BeforeOrigin);

        let latest_staged = Barrier::new(2);
        let reader_done = Barrier::new(2);
        thread::scope(|scope| {
            let writer = scope.spawn(|| clock.publish(start,start,|| {
                latest_staged.wait();
                reader_done.wait();
            }));
            latest_staged.wait();
            let latest = clock.latest.load(Ordering::Acquire);
            let origin = clock.origin();
            let pcm = clock.pcm_placement(start,start+PCM_PRIME_NS,None,true);
            // Release the writer before asserting so a regression can't
            // strand the worker at the barrier.
            reader_done.wait();
            writer.join().unwrap();
            assert_eq!(latest,start);
            assert_eq!(origin,0);
            assert_eq!(pcm.unwrap(),PcmPlacement::BeforeOrigin);
        });
        assert_eq!(clock.pcm_placement(start,start+PCM_PRIME_NS,None,true).unwrap(),PcmPlacement::Packet(0));
    }

    #[test]
    fn ui_w34_pcm_clock_keeps_original_origin_and_exact_phase_limit() {
        let clock = PcmVideoClock::default();
        let start = 9_000_000_000;
        let next = start+37_000_000;
        clock.publish(start,start,||{});
        clock.complete(next);
        assert_eq!(clock.origin(),start);
        assert_eq!(clock.pcm_placement(start-1,start+PCM_PRIME_NS-1,None,false).unwrap(),PcmPlacement::BeforeOrigin);
        assert_eq!(clock.pcm_placement(start+17_000_000,next,Some(0),false).unwrap(),PcmPlacement::Packet(17));
        assert_eq!(clock.pcm_placement(next,next+PCM_PRIME_NS,Some(17),false).unwrap(),PcmPlacement::WaitForVideo);
        assert_eq!(clock.pcm_placement(next+FRESH_NS,next+FRESH_NS+1,None,false).unwrap_err().to_string(),
            "game audio/video phase diverged");
        assert!(clock.pcm_placement(start+17_999_999,start+18_000_000,Some(17),false).is_err());
    }

    #[test]
    fn w40_video_gap_uses_original_nanoseconds_and_disconnect_is_not_success() {
        let start=9_000_000_000;
        assert!(source_gap_valid(0,start));
        for off in [37_000_000,112_000_000,FRESH_NS] {
            assert!(source_gap_valid(start,start+off));
        }
        assert!(!source_gap_valid(start,start));
        assert!(!source_gap_valid(start,start-1));
        assert!(!source_gap_valid(start,start+FRESH_NS+1));
        assert!(stream_end(true,false,StreamStatus::Closed).is_ok()); // authorized explicit stop
        assert!(stream_end(false,false,StreamStatus::Live).is_ok()); // supported quota completion
        assert_eq!(stream_end(false,false,StreamStatus::Closed).unwrap_err().kind(),io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn w40_pcm_prime_is_not_complete_and_short_video_gap_does_not_extend_tail() {
        let clock=PcmVideoClock::default();
        let start=9_000_000_000;
        clock.publish(start,start,||{});
        assert_eq!(clock.pcm_placement(start,start+20_000_000,None,true).unwrap(),PcmPlacement::Packet(0));
        clock.note_pcm(start,start+20_000_000).unwrap();
        assert_eq!(clock.pcm_placement(start+20_000_000,start+40_000_000,Some(0),false).unwrap(),PcmPlacement::WaitForVideo);
        assert!(!clock.audio_tail_proven()); // no completed video, regardless of FFmpeg admission.
        clock.complete(start);
        assert!(!clock.audio_tail_proven());
        clock.complete(start+37_000_000);
        assert!(clock.audio_tail_proven());
        assert_eq!(clock.pcm_placement(start+20_000_000,start+40_000_000,Some(0),false).unwrap(),PcmPlacement::WaitForVideo);
        clock.complete(start+112_000_000); // genuine VFR gap; no duplicate pts/count fill
        assert_eq!(clock.pcm_placement(start+20_000_000,start+40_000_000,Some(0),false).unwrap(),PcmPlacement::Packet(20));
        clock.note_pcm(start+20_000_000,start+40_000_000).unwrap();
        assert!(!clock.audio_tail_proven()); // 72ms of completed video has no PCM coverage.
        for offset in [40_000_000,60_000_000,80_000_000] {
            clock.note_pcm(start+offset,start+offset+PCM_PRIME_NS).unwrap();
        }
        assert!(clock.audio_tail_proven()); // actual contiguous 100ms PCM, not a guessed tail.
    }

    #[test]
    fn w43_pcm_edge_proof_tracks_fractional_and_high_rate_video_without_inventing_samples() {
        let origin=9_000_000_000;
        for (num,den) in [(30_000u64,1001u64),(60,1),(120,1)] {
            let clock=PcmVideoClock::default();
            clock.publish(origin,origin,||{});
            let mut pcm=origin;
            for frame in 0..num/den+1 {
                let video=origin+frame*den*1_000_000_000/num;
                clock.complete(video);
                while pcm+PCM_PRIME_NS<=video {
                    clock.validate_pcm_interval(pcm,pcm+PCM_PRIME_NS).unwrap();
                    clock.note_pcm(pcm,pcm+PCM_PRIME_NS).unwrap();
                    pcm+=PCM_PRIME_NS;
                }
            }
            assert!(clock.audio_tail_proven());
            assert!(clock.validate_pcm_interval(pcm+PCM_PRIME_NS,pcm+2*PCM_PRIME_NS).is_err()); // a dropped block
            assert!(clock.validate_pcm_interval(pcm-1,pcm+PCM_PRIME_NS-1).is_err()); // overlap/clock reversal
            clock.complete(pcm+PCM_EDGE_NS+1);
            assert!(!clock.audio_tail_proven()); // no fabricated silence, even when video keeps flowing
            assert_eq!(clock.pcm_end.load(Ordering::Acquire),pcm);
        }
        let late=PcmVideoClock::default();
        late.publish(origin,origin,||{});
        late.complete(origin+100_000_000);
        assert!(late.validate_pcm_interval(origin+PCM_EDGE_NS+1,origin+PCM_EDGE_NS+1+PCM_PRIME_NS).is_err());
        assert!(!late.audio_tail_proven());
    }

    #[test]
    fn w52_pcm_verified_rejoin_preserves_video_origin_and_real_timeline_gap() {
        let clock=PcmVideoClock::default();
        let origin=9_000_000_000;
        clock.publish(origin,origin,||{});
        clock.complete(origin+40_000_000);
        clock.note_pcm_episode(origin,origin+20_000_000,0).unwrap();
        let resume=origin+400_000_000;
        clock.complete(resume+40_000_000);
        assert!(!clock.audio_tail_proven());
        assert!(clock.validate_pcm_episode(resume,resume+20_000_000,0).is_err());
        assert!(clock.validate_pcm_episode(resume,resume+20_000_000,2).is_err());
        assert!(clock.validate_pcm_episode(origin+19_000_000,origin+39_000_000,1).is_err());
        assert_eq!(clock.pcm_placement(resume,resume+20_000_000,Some(0),false).unwrap(),PcmPlacement::Packet(400));
        clock.note_pcm_episode(resume,resume+20_000_000,1).unwrap();
        assert_eq!(clock.origin(),origin);
        assert_eq!(clock.pcm_episode_start.load(Ordering::Acquire),resume);
        assert_eq!(clock.pcm_generation.load(Ordering::Acquire),1);
        assert_eq!(clock.pcm_end.load(Ordering::Acquire),resume+20_000_000);
        assert!(clock.audio_tail_proven());
        assert!(clock.validate_pcm_episode(resume+40_000_000,resume+60_000_000,1).is_err());
        clock.note_pcm_episode(resume+20_000_000,resume+40_000_000,1).unwrap();
        assert!(clock.audio_tail_proven());
    }

    #[test]
    fn w53_expired_feed_resamples_busy_metadata_before_the_original_deadline() -> Result<()> {
        use std::cell::Cell;
        let ms = 1_000_000;
        let origin = 980*ms;
        let anchor = 3995*ms;
        let first = 4008*ms;
        let cutoff = 4055*ms;
        assert!(Duration::from_nanos(first - 1007*ms) >= TIMEOUT);
        for (fresh, stop, retry_at, delivered, expected_bytes) in [
            (true, false, first+1, 4015*ms, 3840),
            (true, false, first+1, cutoff-1, 3840),
            (true, false, first+1, cutoff, 0),
            (true, false, first+1, cutoff+1, 0),
            (true, false, cutoff, cutoff, 0),
            (true, false, cutoff+1, cutoff+1, 0),
            (false, false, first+1, 4015*ms, 0),
            (true, true, first+1, 4015*ms, 0),
        ] {
            let clock = PcmVideoClock::default();
            clock.publish(origin, origin, || {});
            clock.note_pcm_episode(origin, 1000*ms, 0)?;
            clock.complete(4015*ms);
            recording_audio::with_contended_rejoin_fixture(1100*ms, anchor, fresh, |probe, release, deliver| -> Result<()> {
                let base = Instant::now();
                let now = Cell::new(first);
                let gate = recording_audio::ManualPcmFence::default();
                let waits = Cell::new(0);
                let mut reads = 0;
                let mut sink = Vec::new();
                let window = expired_rejoin_read_window(&clock,
                    || Ok((base + Duration::from_nanos(now.get()-first), now.get())),
                    || gate.live(),
                    |generation, t| {
                        let sample = probe(generation, t);
                        if t == first && fresh { assert!(matches!(sample, recording_audio::RejoinSample::Busy(_))); }
                        sample
                    },
                    |until| {
                        assert_eq!(clock.pcm_generation.load(Ordering::Acquire), 0);
                        assert_eq!(clock.pcm_end.load(Ordering::Acquire), 1000*ms);
                        assert!(until > base && until <= base + Duration::from_nanos(cutoff-first));
                        assert_eq!(waits.replace(1), 0, "fixed metadata retry only");
                        release(); now.set(retry_at);
                        if stop { assert!(gate.begin_tail(base, base + TIMEOUT)); }
                    });
                if !fresh || (!stop && retry_at >= cutoff) {
                    assert_eq!(window.unwrap_err().kind(), io::ErrorKind::TimedOut);
                } else if stop {
                    assert!(window?.is_none(), "ordinary Stop/cover is not a proof fault");
                } else {
                    let (proof, until) = window?.expect("same route; first expired check was transiently busy");
                    assert_eq!((proof.generation, proof.anchor_ns, proof.deadline_ns), (1, anchor, cutoff));
                    assert!(until <= base + Duration::from_nanos(cutoff-first));
                    reads += 1;
                    let packet = deliver(proof, 4015*ms, delivered, &mut sink);
                    if delivered >= cutoff {
                        assert_eq!(packet.err().unwrap().kind(), io::ErrorKind::TimedOut);
                    } else {
                        let packet = packet?;
                        let end = packet.end_ns().unwrap();
                        assert!(proof.matches_first(packet.source_generation, packet.pts_ns, end));
                        assert_eq!(clock.pcm_placement(packet.pts_ns,end,Some(0),false)?,PcmPlacement::Packet(3015));
                        clock.note_pcm_episode(packet.pts_ns, end, packet.source_generation)?;
                    }
                }
                assert_eq!(waits.get(), u8::from(fresh));
                assert_eq!(reads, usize::from(fresh && !stop && retry_at < cutoff));
                assert_eq!(sink.len(), expected_bytes);
                assert!(sink.iter().all(|b| *b == 0x35));
                assert_eq!(clock.pcm_generation.load(Ordering::Acquire), u64::from(expected_bytes != 0));
                assert_eq!(clock.pcm_end.load(Ordering::Acquire), if expected_bytes == 0 {1000*ms} else {4015*ms});
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn w53_continuously_busy_feed_stops_at_the_same_deadline_without_a_read() -> Result<()> {
        use std::cell::Cell;
        let first = 4_008_000_000;
        let deadline = 4_055_000_000;
        let clock = PcmVideoClock::default();
        clock.publish(980_000_000, 980_000_000, || {});
        clock.note_pcm_episode(980_000_000, 1_000_000_000, 0)?;
        recording_audio::with_contended_rejoin_fixture(1_100_000_000, 3_995_000_000, true, |probe, release, _read| {
            let base = Instant::now();
            let now = Cell::new(first);
            let mut seen = Vec::new();
            let mut schedule = [deadline-1, deadline].into_iter();
            let got = expired_rejoin_read_window(&clock,
                || Ok((base + Duration::from_nanos(now.get()-first), now.get())), || true,
                |g, t| { seen.push(t); probe(g, t) },
                |until| {
                    assert!(until <= base + Duration::from_nanos(deadline-first));
                    now.set(schedule.next().expect("never move the deadline while busy"));
                });
            assert_eq!(got.unwrap_err().kind(), io::ErrorKind::TimedOut);
            assert_eq!(seen, [first, deadline-1]);
            release();
            assert_eq!(probe(0, deadline), recording_audio::RejoinSample::Unproved);
            assert_eq!(clock.pcm_generation.load(Ordering::Acquire), 0);
            assert_eq!(clock.pcm_end.load(Ordering::Acquire), 1_000_000_000);
        });
        Ok(())
    }

    #[test]
    fn w53_proved_pcm_rejoin_near_limit_waits_for_first_full_block() -> Result<()> {
        // Pure timestamps only: previous real completed PCM at relative
        // 1000ms, write at 1007ms. A valid same-pin pause then fresh drain at
        // 3995ms means the first 20ms block completes at 4015ms.
        let ms=1_000_000;
        let origin=980*ms;
        let pause=1100*ms;
        let anchor=3995*ms;
        let observed=4008*ms;
        let end=4015*ms;
        assert!(Duration::from_nanos(observed-1007*ms)>=TIMEOUT,
            "old pipe completion watchdog would already terminate");
        let clock=PcmVideoClock::default();
        clock.publish(origin,origin,||{});
        clock.complete(1000*ms);
        clock.note_pcm_episode(origin,1000*ms,0)?;
        let proof=recording_audio::proved_rejoin_block_fixture(pause,anchor,observed,0,true,true)
            .expect("actual proved paused/resumed source fence");
        assert_eq!(clock.proved_rejoin_read_budget(proof,observed),Some(TICK));
        assert_eq!(clock.proved_rejoin_read_budget(proof,4015*ms),Some(TICK));
        assert_eq!(clock.proved_rejoin_read_budget(proof,4050*ms),Some(Duration::from_millis(5)));
        assert!(clock.proved_rejoin_read_budget(proof,4055*ms).is_none(),"absolute original first clock bound");
        assert!(!proof.matches_first(0,anchor,end),"late old episode");
        assert!(!proof.matches_first(1,anchor,end-1),"not a complete first block");
        assert!(!proof.matches_first(1,anchor+ms,end+ms),"later shifted block is not the first");
        assert!(proof.matches_first(1,anchor,end));
        assert!(recording_audio::proved_rejoin_block_fixture(pause,anchor,observed,0,false,true).is_none(),
            "unknown/idle pause cannot extend");
        assert!(recording_audio::proved_rejoin_block_fixture(pause,anchor,observed,0,true,false).is_none(),
            "current route absent, changed, or no live proof");
        assert!(recording_audio::proved_rejoin_block_fixture(pause,pause+recording_audio::AUDIO_REJOIN_LIMIT_NS+1,
            pause+recording_audio::AUDIO_REJOIN_LIMIT_NS+2,0,true,true).is_none(),"pause beyond original 3s");
        let out_of_gap=4000*ms+1;
        let too_late=recording_audio::proved_rejoin_block_fixture(pause,out_of_gap,out_of_gap+ms,0,true,true)
            .expect("source pause age alone may still fit");
        assert!(clock.proved_rejoin_read_budget(too_late,out_of_gap+ms).is_none(),
            "original completed PCM source gap is separately enforced");
        let no_pcm=PcmVideoClock::default();
        no_pcm.publish(origin,origin,||{});
        assert!(no_pcm.proved_rejoin_read_budget(proof,observed).is_none());

        // A completed first new block still cannot skip the existing real
        // video watermark; neither the old origin nor the gap is compressed.
        clock.complete(anchor);
        assert_eq!(clock.pcm_placement(anchor,end,Some(0),false)?,PcmPlacement::WaitForVideo);
        clock.complete(end);
        assert_eq!(clock.pcm_placement(anchor,end,Some(0),false)?,PcmPlacement::Packet(3015));
        check_pcm_age(anchor,end)?;
        clock.note_pcm_episode(anchor,end,proof.generation)?;
        assert_eq!(clock.origin(),origin);
        assert_eq!(clock.pcm_end.load(Ordering::Acquire),end);
        assert_eq!(clock.pcm_generation.load(Ordering::Acquire),1);
        assert!(clock.proved_rejoin_read_budget(proof,end).is_none(),"one first block only, then original watchdog");
        assert!(clock.audio_tail_proven());
        Ok(())
    }

    #[test]
    fn w52_replay_rejoined_audio_and_video_do_not_cross_a_late_surface() -> Result<()> {
        let base=9_000_000_000;
        let layout=Spec{format:XR24,width:2,height:2,stride:8};
        let rotated=Spec{width:1,height:4,stride:4,..layout};
        let surface=[0u8;16];
        let mut order=FrameOrder::default();
        let clock=PcmVideoClock::default();
        clock.publish(base,base,||{});
        let mut previous_ms=None;
        let window=|| super::super::ReplayAudioWindow {
            generation:clock.pcm_generation.load(Ordering::Acquire),
            origin_ns:clock.origin(),
            start_ns:clock.pcm_episode_start.load(Ordering::Acquire),
            end_ns:clock.pcm_end.load(Ordering::Acquire),
        };
        // Thirty-second replay on a longer original timeline. Audio is absent for 100 ms:
        // positive proof starts a new episode; there are no synthetic samples
        // inserted into that gap.
        for i in 0u64..=2255 {
            let pts=base+i*PCM_PRIME_NS;
            assert_eq!(order.admitted_size(Some(layout),layout,(7,i+1,i+1,pts))?,surface.len());
            read_continuous_surface(clock.completed(),pts,||Ok(()))?;
            clock.complete(pts);
            if i==0 || (751..=755).contains(&i) {continue;}
            let start=pts-PCM_PRIME_NS;
            let generation=if i>=756 {1} else {0};
            let PcmPlacement::Packet(ms)=clock.pcm_placement(start,pts,previous_ms,false)? else {panic!("ready video");};
            assert_eq!(ms,(i-1)*20);
            clock.note_pcm_episode(start,pts,generation)?;
            previous_ms=Some(ms);
            if i==1500 {
                assert!(!window().covers(base,0,30_000,30_000,false)); // spans the gap
            }
            if i==2254 {
                assert!(!window().covers(base,15_100,45_100,30_000,false)); // last block absent
            }
        }
        let end=base+45_100_000_000;
        assert!(window().covers(base,15_100,45_100,30_000,false));
        assert_eq!(clock.origin(),base);
        assert_eq!(clock.completed(),end);
        assert_eq!(clock.pcm_episode_start.load(Ordering::Acquire),base+755*PCM_PRIME_NS);
        assert_eq!(clock.pcm_end.load(Ordering::Acquire),end);
        // A changed resolution with the very same byte count is not admitted;
        // the next same-sized frame after a long video gap is not read either.
        assert_eq!(rotated.size()?,surface.len());
        let mut reads=0;
        for (spec,pts) in [(rotated,end+PCM_PRIME_NS),(layout,end+FRESH_NS+1)] {
            let mut branch=FrameOrder {last:order.last,retired:order.retired}; // independent terminal outcomes from the same good tail
            let result=branch.admitted_size(Some(layout),spec,(7,2257,2257,pts)).and_then(|_|
                read_continuous_surface(clock.completed(),pts,||{reads+=1; Ok(())}));
            assert!(result.is_err());
            assert_eq!(clock.completed(),end);
        }
        assert_eq!(reads,0);
        assert!(clock.audio_tail_proven()); // previously admitted tail only
        Ok(())
    }

    #[test]
    fn w52_video_write_retry_never_renews_the_compositor_timestamp() -> Result<()> {
        let pts=40_000_000_000;
        let blank=[0u8;4];
        for accepted_first_byte in [false,true] {
            let mut partial=false;
            let mut writes=0;
            let mut times=[pts+FRESH_NS,pts+FRESH_NS+1].into_iter();
            let err=write_packet_chunks([blank.as_slice()],&mut partial,|_,accepted| {
                let now=times.next().unwrap();
                with_fresh_video(pts,||Ok(now),||{
                    writes+=1;
                    assert!(!accepted);
                    Ok(if accepted_first_byte {PipeWriteAttempt::Written(1)} else {PipeWriteAttempt::Retry})
                })
            }).unwrap_err();
            assert_eq!(err.kind(),io::ErrorKind::TimedOut);
            assert_eq!(partial,accepted_first_byte);
            assert_eq!(writes,1);
        }
        // Future compositor PTS must also fail without touching the writer.
        assert!(with_fresh_video(pts,||Ok(pts-1),||->Result<()> {panic!("future frame")}).is_err());
        Ok(())
    }

    #[test]
    fn m52w_parent_commits_the_completed_video_before_tail_notification() {
        let c = PcmVideoClock::default();
        let origin = 5_000_000_000;
        c.publish(origin, origin, || {});
        c.complete(origin + 20_000_000);
        c.note_pcm(origin, origin + 20_000_000).unwrap();
        complete_video_before_pcm_tail(&c, origin + 35_000_000, || {
            assert_eq!(c.completed(), origin + 35_000_000);
            assert_eq!(c.pcm_end.load(Ordering::Acquire), origin + 20_000_000);
            assert_eq!(c.pcm_placement(origin + 20_000_000, origin + 40_000_000, Some(0), false).unwrap(),
                PcmPlacement::WaitForVideo);
        });
    }

    #[test]
    fn m52w_parent_joins_before_retiring_only_an_admitted_stop() {
        use std::cell::RefCell;
        let c = PcmVideoClock::default();
        let origin = 5_000_000_000;
        c.publish(origin, origin, || {});
        c.complete(origin + 35_000_000);
        c.note_pcm(origin, origin + 20_000_000).unwrap();
        for (allowed, worker, expected_order, expected_ok) in [
            (true, Some(true), ["tail", "retire", "close"], true),
            (true, Some(false), ["tail", "retire", "close"], false),
            (false, Some(true), ["retire", "close", "join"], true),
            (false, Some(false), ["retire", "close", "join"], false),
        ] {
            let events = RefCell::new(Vec::new());
            let (status, ok) = finish_capture_audio(allowed, &c, |tail| {
                events.borrow_mut().push(if tail { "tail" } else { "join" });
                worker
            }, || events.borrow_mut().push("retire"), || {
                events.borrow_mut().push("close");
                StreamStatus::Closed
            });
            assert_eq!(status, StreamStatus::Closed);
            assert_eq!(ok, expected_ok);
            assert_eq!(events.into_inner(), expected_order);
        }
        let no_watermark = PcmVideoClock::default();
        assert!(!finish_capture_audio(true, &no_watermark, |_| Some(true), || {}, || StreamStatus::Closed).1);
        assert!(finish_capture_audio(true, &no_watermark, |_| None, || {}, || StreamStatus::Closed).1);
    }

    #[test]
    fn m52n_manual_held_full_packet_uses_prior_pts_and_final_video_watermark(){
        let c=PcmVideoClock::default();
        let start=5_000_000_000;
        c.publish(start,start,||{});c.complete(start+35_000_000);
        c.note_pcm(start,start+20_000_000).unwrap();
        let packet=||recording_audio::TimestampedPcm{epoch:7,source_generation:0,
            pts_ns:start+20_000_000,pcm:vec![9;960*4]};
        // previous may have advanced on the held live attempt; its prior
        // PTS is the only correct preceding packet for this one-shot tail.
        let (mut tail,prior)=select_manual_pcm_tail(Some((packet(),start)),None,start+20_000_000)
            .unwrap().unwrap();
        let (ms,end)=plan_manual_pcm_tail(&mut tail,7,prior,Some(0),&c).unwrap().unwrap();
        assert_eq!((ms,end,tail.pcm.len()),(20,start+35_000_000,720*4));
        assert_eq!(c.pcm_end.load(Ordering::Acquire),start+20_000_000);
        c.note_pcm_episode(tail.pts_ns,end,tail.source_generation).unwrap();
        assert!(c.audio_tail_proven());
        // Cannot submit the same interval twice or cross capture epochs.
        let mut duplicate=packet();
        assert!(plan_manual_pcm_tail(&mut duplicate,7,prior,Some(ms),&c).is_err());
        let mut foreign=packet();foreign.epoch=8;
        assert!(plan_manual_pcm_tail(&mut foreign,7,prior,Some(0),&c).is_err());
        assert!(select_manual_pcm_tail(Some((packet(),prior)),Some(packet()),prior).is_err());
        assert!(select_manual_pcm_tail(None,None,prior).unwrap().is_none());
        assert_eq!(select_manual_pcm_tail(None,Some(packet()),prior).unwrap().unwrap().1,prior);
    }

    #[test]
    fn m27u_pcm_tail_keeps_only_complete_frames_at_frozen_video_watermark(){
        let c=PcmVideoClock::default();
        let start=5_000_000_000;
        c.publish(start,start,||{});
        c.complete(start+35_000_000);
        c.note_pcm(start,start+20_000_000).unwrap();
        let mut tail=recording_audio::TimestampedPcm{epoch:7,source_generation:0,pts_ns:start+20_000_000,
            pcm:vec![9;960*4]};
        let Some((ms,end))=plan_manual_pcm_tail(&mut tail,7,start,Some(0),&c).unwrap()else{panic!("complete partial tail")};
        assert_eq!(ms,20);
        assert_eq!(end,start+35_000_000);
        assert_eq!(tail.pcm.len(),720*4);
        assert_eq!(c.pcm_end.load(Ordering::Acquire),start+20_000_000); // plan alone no credit
        c.note_pcm_episode(tail.pts_ns,end,tail.source_generation).unwrap();
        assert!(c.audio_tail_proven());
        let mut future=recording_audio::TimestampedPcm{epoch:7,source_generation:0,pts_ns:end+1,
            pcm:vec![8;16]};
        assert!(plan_manual_pcm_tail(&mut future,7,tail.pts_ns,Some(ms),&c).unwrap().is_none());
        assert!(future.pcm.iter().all(|&sample|sample==0));
        let mut foreign=recording_audio::TimestampedPcm{epoch:8,source_generation:0,pts_ns:end+1,
            pcm:vec![1;16]};
        assert!(plan_manual_pcm_tail(&mut foreign,7,tail.pts_ns,Some(ms),&c).is_err());
    }

    #[test]
    fn w51_pcm_failed_proof_remains_failed_after_ordinary_cover_with_good_prior_tail() {
        let origin=9_000_000_000;
        let clock=PcmVideoClock::default();
        clock.publish(origin,origin,||{});
        clock.complete(origin+40_000_000);
        clock.note_pcm(origin,origin+20_000_000).unwrap();
        assert!(clock.audio_tail_proven());
        let mut fault=false;
        // A later bad interval is a true source proof failure, even though
        // the old complete PCM tail is still acceptable and stop occurred.
        assert!(pcm_proof(clock.validate_pcm_interval(origin+21_000_000,origin+40_000_000),&mut fault).is_err());
        assert!(clock.audio_tail_proven());
        assert!(pcm_feed_failed(false,fault,false));
        assert!(!pcm_feed_failed(false,false,false)); // clean ordinary stop
        assert!(pcm_feed_failed(true,false,false)); // incomplete packet
        assert!(pcm_feed_failed(false,false,true)); // unexpected live source exit
    }

    #[test]
    fn w52_pipe_write_eintr_retries_only_the_remaining_packet_and_credits_once() -> Result<()> {
        for pcm in [false, true] {
            let pts = 9_000_000_000;
            let clock = PcmVideoClock::default();
            clock.publish(pts, pts, || {});
            let mut proof_fault = false;
            let mut partial = false;
            let mut script = [None, Some(1), None, Some(1), Some(2), None, Some(2)].into_iter();
            let mut observed = Vec::new();
            let mut sink = Vec::new();
            let mut gate_passes = 0;
            let accepted = write_packet_chunks([&b"ab"[..], &b"cdef"[..]], &mut partial, |bytes, accepted| {
                gate_passes += 1; // every write attempt, even after raw EINTR
                observed.push((bytes.to_vec(), accepted));
                assert_eq!(clock.completed(), 0);
                assert_eq!(clock.pcm_end.load(Ordering::Acquire), 0);
                let write = || {
                    match script.next().expect("only scripted writes") {
                        None => Err(io::Error::from_raw_os_error(libc::EINTR)),
                        Some(count) => {
                            sink.extend_from_slice(&bytes[..count]);
                            Ok(count)
                        }
                    }
                };
                if pcm {
                    write_live_pcm(pts, || Ok(pts + FRESH_NS), &mut proof_fault, || pipe_write_once(write))
                } else {
                    pipe_write_once(write)
                }
            })?;
            assert!(accepted && partial && !proof_fault);
            assert_eq!(observed, [
                (b"ab".to_vec(), false), (b"ab".to_vec(), false),
                (b"b".to_vec(), true), (b"b".to_vec(), true),
                (b"cdef".to_vec(), true), (b"ef".to_vec(), true), (b"ef".to_vec(), true),
            ]);
            assert_eq!(gate_passes, 7);
            assert!(script.next().is_none());
            assert_eq!(sink.as_slice(), b"abcdef");
            // As in the workers, accounting is once, outside the complete
            // packet transfer, never per retry, header, prefix or short write.
            if pcm {
                clock.note_pcm(pts, pts + PCM_PRIME_NS)?;
                assert_eq!(clock.pcm_start.load(Ordering::Relaxed), pts);
                assert_eq!(clock.pcm_end.load(Ordering::Acquire), pts + PCM_PRIME_NS);
                assert!(clock.note_pcm(pts, pts + PCM_PRIME_NS).is_err());
                assert_eq!(clock.completed(), 0);
            } else {
                clock.complete(pts);
                assert_eq!(clock.completed(), pts);
                assert_eq!(clock.pcm_end.load(Ordering::Acquire), 0);
            }
        }
        Ok(())
    }

    #[test]
    fn w52_pipe_write_eintr_respects_deadline_cancel_broken_pipe_and_gate_errors() {
        let mut partial = false;
        let deadline = 3;
        let mut now = 0;
        let mut actual_writes = 0;
        let error = write_packet_chunks([&b"x"[..]], &mut partial, |_, accepted| {
            assert!(!accepted);
            if now >= deadline { return Err(io::ErrorKind::TimedOut.into()); }
            now += 1; // deterministic clock, deadline is never replaced
            pipe_write_once(|| {
                actual_writes += 1;
                Err(io::Error::from_raw_os_error(libc::EINTR))
            })
        }).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(actual_writes, 3);
        assert!(!partial);

        for gate_errno in [None, Some(libc::EINTR)] {
            let mut attempts = 0;
            let mut written = Vec::new();
            let mut partial = false;
            let error = write_packet_chunks([&b"xy"[..]], &mut partial, |bytes, accepted| {
                attempts += 1;
                if accepted {
                    // A gate may return Interrupted, even a raw errno. It
                    // has not entered the pipe write and must never be retried.
                    assert_eq!(bytes, b"y");
                    return Err(gate_errno.map_or_else(cancelled, io::Error::from_raw_os_error));
                }
                pipe_write_once(|| { written.push(bytes[0]); Ok(1) })
            }).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::Interrupted);
            assert_eq!(error.raw_os_error(), gate_errno);
            assert_eq!(attempts, 2);
            assert_eq!(written.as_slice(), b"x");
            assert!(partial); // incomplete packet must remain a fault
        }

        for errno in [None, Some(libc::EPIPE)] {
            let mut writes = 0;
            let mut partial = false;
            let error = write_packet_chunks([&b"x"[..]], &mut partial, |_, _| {
                pipe_write_once(|| {
                    writes += 1;
                    Err(errno.map_or_else(cancelled, io::Error::from_raw_os_error))
                })
            }).unwrap_err();
            assert_eq!(error.kind(), if errno.is_none() { io::ErrorKind::Interrupted } else { io::ErrorKind::BrokenPipe });
            assert_eq!(writes, 1);
            assert!(!partial);
        }
        let mut partial = false;
        let result = write_packet_chunks([&b"xy"[..]], &mut partial, |_, accepted| {
            pipe_write_once(|| if accepted { Err(io::Error::from_raw_os_error(libc::EPIPE)) } else { Ok(1) })
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
        assert!(partial);
        let mut partial = false;
        assert_eq!(write_packet_chunks([&b"x"[..]], &mut partial, |_, _|
            pipe_write_once(|| Ok(0))).unwrap_err().kind(), io::ErrorKind::WriteZero);
        assert!(!partial);
    }

    #[test]
    fn w52_pipe_write_eintr_rechecks_pcm_freshness_and_wake_before_another_byte() {
        let pts = 9_000_000_000;
        let clock = PcmVideoClock::default();
        clock.publish(pts, pts, || {});
        let mut attempts = 0;
        let mut writes = 0;
        let mut fault = false;
        let mut partial = false;
        let result = write_packet_chunks([&b"x"[..]], &mut partial, |_, accepted| {
            assert!(!accepted);
            let now = pts + FRESH_NS + u64::from(attempts != 0);
            attempts += 1;
            write_live_pcm(pts, || Ok(now), &mut fault, || pipe_write_once(|| {
                writes += 1;
                Err(io::Error::from_raw_os_error(libc::EINTR))
            }))
        });
        assert!(result.is_err() && fault && !partial);
        assert_eq!((attempts, writes), (2, 1));
        assert_eq!(clock.pcm_end.load(Ordering::Acquire), 0);

        let mut attempts = 0;
        let mut fault = false;
        let mut partial = false;
        let result = write_packet_chunks([&b"x"[..]], &mut partial, |_, _| {
            attempts += 1;
            write_live_pcm::<PipeWriteAttempt>(pts, || Err(io::Error::from_raw_os_error(libc::EINTR)), &mut fault,
                || panic!("clock error must not enter the actual PCM pipe write"))
        });
        assert_eq!(result.unwrap_err().raw_os_error(), Some(libc::EINTR));
        assert_eq!(attempts, 1);
        assert!(fault && !partial);

        let mut attempts = 0;
        let mut writes = 0;
        let mut partial = false;
        let result = write_packet_chunks([&b"xy"[..]], &mut partial, |bytes, accepted| {
            attempts += 1;
            pcm_write_wake_current(attempts < 3)?;
            pipe_write_once(|| {
                writes += 1;
                if accepted {
                    assert_eq!(bytes, b"y");
                    Err(io::Error::from_raw_os_error(libc::EINTR))
                } else {
                    Ok(1)
                }
            })
        });
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert_eq!((attempts, writes), (3, 2));
        assert!(partial);
        assert_eq!(clock.completed(), 0);
    }

    #[test]
    fn w52_pcm_write_retry_does_not_renew_source_freshness() {
        let pts = 9_000_000_000;
        let mut fault = false;
        let blocked = write_live_pcm::<usize>(pts, || Ok(pts + FRESH_NS), &mut fault, || {
            Err(io::ErrorKind::WouldBlock.into())
        });
        assert_eq!(blocked.unwrap_err().kind(), io::ErrorKind::WouldBlock);
        assert!(!fault); // backpressure, not a failed proof
        let retry = write_live_pcm::<usize>(pts, || Ok(pts + FRESH_NS + 1), &mut fault, || {
            panic!("expired PCM must not reach the encoder, even on its first write")
        });
        assert!(retry.is_err());
        assert!(pcm_feed_failed(false, fault, false)); // a later stop cannot clear it

        let mut valid_fault = false;
        assert_eq!(write_live_pcm::<usize>(pts, || Ok(pts + FRESH_NS), &mut valid_fault, || Ok(1)).unwrap(), 1);
        assert!(!valid_fault);
    }

    #[test]
    fn w53_pcm_private_pipe_loss_beats_stop_even_with_an_older_complete_tail() {
        let pts = 9_000_000_000;
        let clock = PcmVideoClock::default();
        clock.publish(pts, pts, || {});
        clock.complete(pts + PCM_PRIME_NS);
        clock.note_pcm(pts, pts + PCM_PRIME_NS).unwrap();
        assert!(clock.audio_tail_proven());

        for bytes_admitted in [false, true] {
            for error_at_poll in [false, true] {
                let mut fault = false;
                let mut partial = false;
                let mut first = true;
                let written = write_packet_chunks([&[1u8,2][..]], &mut partial, |_, _| {
                    let outcome = write_live_pcm(pts, || Ok(pts), &mut fault, || pipe_write_once(|| {
                        if bytes_admitted && std::mem::take(&mut first) { return Ok(1); }
                        Err(if error_at_poll { io::ErrorKind::WouldBlock } else { io::ErrorKind::BrokenPipe }.into())
                    }));
                    match outcome {
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            assert!(!fault);
                            await_pcm_pipe(&mut fault, || Err(io::ErrorKind::BrokenPipe.into()))
                        },
                        other => other,
                    }
                });
                assert_eq!(written.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
                assert_eq!(partial, bytes_admitted);
                assert!(pcm_feed_failed(partial, fault, false)); // Stop won the next liveness check
            }
        }
        let mut fault = false;
        assert!(matches!(await_pcm_pipe(&mut fault, || Ok(0)), Ok(PipeWriteAttempt::Retry)));
        assert!(!fault);
    }

    #[test]
    fn w53_pcm_double_close_requires_a_completed_track_and_preserves_failed_join() {
        for initial in [0, 1, 2] {
            let state = AtomicU8::new(initial);
            let mut worker = Some(thread::spawn(|| {}));
            assert_eq!(finish_pcm_worker(&mut worker, &state), initial == 1);
            assert_eq!(finish_pcm_worker(&mut worker, &state), initial == 1);
        }
        #[cfg(panic = "unwind")]
        {
            let state = AtomicU8::new(1);
            let mut worker = Some(thread::spawn(|| panic!("synthetic PCM worker failure")));
            assert!(!finish_pcm_worker(&mut worker, &state));
            assert!(!finish_pcm_worker(&mut worker, &state));
            assert_eq!(state.load(Ordering::Acquire), 2);
        }
    }

    #[test]
    fn w52_pcm_cover_and_watermark_reject_known_display_source_loss() {
        for status in [StreamStatus::Live, StreamStatus::Closed, StreamStatus::Occluded] {
            assert!(pcm_video_source_unbroken(status).is_ok());
        }
        let mut fault = false;
        assert!(pcm_proof(pcm_video_source_unbroken(StreamStatus::Lost), &mut fault).is_err());
        assert!(pcm_feed_failed(false, fault, false)); // even if a complete older tail existed
    }

    #[test]
    fn w51_pcm_wake_fault_cannot_admit_or_credit_an_ordinary_cover_packet() {
        let mut fault=false;
        assert!(pcm_proof(pcm_write_wake_current(true),&mut fault).is_ok());
        assert!(!fault);
        assert_eq!(pcm_proof(pcm_write_wake_current(false),&mut fault).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied);
        // No bytes or watermark are credited after the fence. A later stop
        // or successful proof must not erase the already observed fault.
        assert!(pcm_proof(pcm_write_wake_current(true),&mut fault).is_ok());
        assert!(pcm_feed_failed(false,fault,false));
        assert!(pcm_feed_failed(true,fault,false));
    }

    #[test]
    fn ui_w34_ready_pcm_clock_cannot_admit_old_epoch_or_revoked_grant() {
        let clock = PcmVideoClock::default();
        let start = 9_000_000_000;
        clock.publish(start,start,||{});
        let packet = recording_audio::TimestampedPcm { epoch: 7, source_generation:0, pts_ns: start, pcm: vec![0; 4] };
        assert!(check_pcm_packet(&packet,7,0).is_ok());
        assert!(check_pcm_packet(&packet,8,0).is_err());

        let grant = CaptureGrant::new(super::super::RecordingScope {
            account: 1, app_id: 2, session: 3, output: "SYNTHETIC".into(),
        },Instant::now());
        grant.revoke();
        assert_eq!(clock.pcm_placement(packet.pts_ns,packet.end_ns().unwrap(),None,true).unwrap(),PcmPlacement::Packet(0));
        assert!(!grant.valid());
        assert_eq!(grant.submit_if_current::<()>(|| panic!("revoked PCM write")).unwrap_err().kind(),
            io::ErrorKind::Interrupted);
    }

    #[test]
    fn ui_w15_stale_frames_or_silence_cannot_renew_source_deadlines(){
        let t=Instant::now();
        assert!(!frame_wait_expired(t+Duration::from_millis(20),true,t+STARTUP,t));
        assert!(frame_wait_expired(t+TIMEOUT,true,t+STARTUP,t));
        assert!(frame_wait_expired(t+STARTUP,false,t+STARTUP,t));
    }
    #[test]
    fn w51_capture_tail_fault_is_latched_before_cleanup_and_cannot_be_cancelled_into_success() {
        let old=ReplayLedger::new(PathBuf::new(),"synthetic_old_".into());
        let ready=AtomicBool::new(true);
        old.note_source_frame(Instant::now(),1_000_000_000).unwrap();
        assert!(old.healthy());
        let fault=Err(io::ErrorKind::UnexpectedEof.into());
        assert!(!clean_capture_stop(&fault,false));
        assert!(!clean_capture_stop(&fault,true));
        latch_capture_fault(Some(&old), &ready, !clean_capture_stop(&fault,false), "synthetic fault");
        assert!(!ready.load(Ordering::Acquire));
        assert!(!old.healthy());
        assert!(old.note_source_frame(Instant::now(),1_020_000_000).is_err());
        old.stop_source();
        old.finish();
        assert_eq!(old.state.lock().unwrap().error,Some("synthetic fault"));
        assert!(capture_end(fault,true,true,true).is_err());
        // A new capture owns a new ledger, not the failed previous source.
        let fresh=ReplayLedger::new(PathBuf::new(),"synthetic_new_".into());
        let ready=AtomicBool::new(true);
        fresh.note_source_frame(Instant::now(),2_000_000_000).unwrap();
        let stopped=Err(cancelled());
        assert!(clean_capture_stop(&stopped,true));
        assert!(!clean_capture_stop(&stopped,false));
        latch_capture_fault(Some(&fresh),&ready,!clean_capture_stop(&stopped,true),"unexpected failure");
        assert!(ready.load(Ordering::Acquire));
        assert!(fresh.healthy());
        fresh.stop_source();
        assert!(fresh.state.lock().unwrap().error.is_none());
    }

    #[test]
    fn w51_contiguous_payload_has_single_slice_and_preserves_exact_padded_rows() {
        let tight=[1,2,3,4,5,6,7,8];
        let padded=[1,2,3,4,99,99,5,6,7,8,99,99];
        let chunks:Vec<_>=frame_payload_chunks(&tight,4,4).unwrap().collect();
        assert_eq!(chunks,vec![&tight[..]]);
        assert_eq!(chunks[0].as_ptr(),tight.as_ptr());
        let chunks:Vec<_>=frame_payload_chunks(&padded,6,4).unwrap().collect();
        assert_eq!(chunks,vec![&padded[..4],&padded[6..10]]);
        assert!(frame_payload_chunks(&padded,0,0).is_err());
        assert!(frame_payload_chunks(&padded,5,4).is_err());
        assert!(frame_payload_chunks(&[],4,4).is_err());
        let stop=AtomicBool::new(false);
        let mut writes=0;
        write_frame(&tight,4,4,&stop,|bytes| {
            writes+=1;
            assert_eq!(bytes,&tight[..]);
            Ok(bytes.len())
        },||panic!("not a blocked write")).unwrap();
        assert_eq!(writes,1);
    }

    #[test]
    fn w52_stride_can_change_only_as_current_frame_padding_not_layout_or_epoch() {
        let initial = Spec { format: XR24, width: 1, height: 2, stride: 4 };
        let padded = Spec { stride: 8, ..initial };
        assert!(initial.geometry(padded));
        assert!(!initial.geometry(Spec { height: 3, ..padded }));
        let bytes = [1, 2, 3, 4, 99, 99, 99, 99, 5, 6, 7, 8, 99, 99, 99, 99];
        assert_eq!(padded.size().unwrap(), bytes.len());
        let payload = frame_payload_chunks(&bytes, padded.stride as usize, padded.row().unwrap())
            .unwrap().flatten().copied().collect::<Vec<_>>();
        assert_eq!(payload, [1, 2, 3, 4, 5, 6, 7, 8]);
        let mut order = FrameOrder::default();
        assert!(order.accept(1, 1, 1, 1));
        assert!(!order.accept(2, 2, 2, 2)); // replacement cannot reuse the old timeline
    }

    #[test]
    fn w53_m46f_odd_stride_with_exact_bytes_retires_layout_until_new_admission() -> Result<()> {
        // A near-boundary non-pixel-aligned stride has a whole descriptor's
        // worth of bytes. Buffer length alone must not legitimize it.
        let origin = 9_000_000_000;
        let tight = Spec { format: XR24, width: 3, height: 2, stride: 12 };
        let padded = Spec { stride: 16, ..tight };
        for stride in [11, 13, 15] {
            let odd = Spec { stride, ..tight };
            let raw = vec![0xee; stride as usize * odd.height as usize];
            assert!(odd.payload(&raw).is_err());
            let mut order = FrameOrder::default();
            let mut scratch = FrameScratch::default();
            let size = order.admitted_size(None, tight, (7, 1, 1, origin))?;
            scratch.read_current(size, 0, origin, || Ok(()), |dst| {
                dst.fill(1); Ok(())
            }).unwrap();
            let size = order.admitted_size(Some(tight), padded, (7, 2, 2, origin + 20_000_000))?;
            scratch.read_current(size, origin, origin + 20_000_000, || Ok(()), |dst| {
                dst.fill(0xee);
                dst[..12].fill(2);
                dst[16..28].fill(3);
                Ok(())
            }).unwrap();
            assert_eq!(padded.payload(scratch.pixels())?.flatten().copied().collect::<Vec<_>>(),
                [vec![2; 12], vec![3; 12]].concat());
            let layout = order.admitted_size(Some(tight), odd, (7, 3, 3, origin + 40_000_000));
            // This is the record loop's real malformed-layout retirement.
            if layout.is_err() { scratch.retire(); }
            assert!(layout.is_err());
            assert!(scratch.pixels().is_empty());
            assert_eq!(scratch.0.capacity(), 0);
            assert!(order.admitted_size(Some(tight), padded, (7, 4, 4, origin + 60_000_000)).is_err());

            // A separate admission can record rotated geometry; even if its
            // clock is newly initialized, retired scratch must not reappear.
            let portrait = Spec { width: 2, height: 3, stride: 8, ..tight };
            let mut replacement = FrameOrder::default();
            let size = replacement.admitted_size(None, portrait, (8, 1, 1, origin))?;
            scratch.read_current(size, 0, origin, || Ok(()), |dst| {
                assert!(dst.iter().all(|&b| b == 0));
                dst.fill(4);
                Ok(())
            }).unwrap();
            assert_eq!(portrait.payload(scratch.pixels())?.flatten().copied().collect::<Vec<_>>(), vec![4; 24]);
            assert!(replacement.admitted_size(Some(portrait), portrait, (8, 2, 2, origin - 1)).is_err());
            assert!(replacement.admitted_size(Some(portrait), portrait, (8, 3, 3, origin + 20_000_000)).is_err());
        }
        Ok(())
    }

    #[test]
    fn w53_m48r_late_stride_frame_does_not_advance_the_completed_video_timeline() -> Result<()> {
        // Match the capture loop: descriptor ordering is distinct from the
        // last completed packet. No producer/hardware or codec is opened.
        let start = 9_000_000_000;
        let tight = Spec { format: XR24, width: 2, height: 2, stride: 8 };
        let padded = Spec { stride: 12, ..tight };
        let mut order = FrameOrder::default();
        let mut scratch = FrameScratch::default();
        let mut bytes = Vec::new();
        let mut completed = 0;
        let mut previous_ms = None;
        let mut frames = 0;
        for (seq, offset, spec, tag, late) in [
            (1, 0, tight, 1, false),
            (2, 33_333_333, tight, 2, false),
            (3, 83_333_333, padded, 9, true),
            (5, 183_333_333, padded, 3, false),
        ] {
            let pts = start + offset;
            let size = order.admitted_size(Some(tight), spec, (7, seq, seq, pts))?;
            let observed = pts + if late { FRESH_NS + 1 } else { 0 };
            let read = scratch.read_current(size, completed, pts, || {
                with_fresh_video(pts, || Ok(observed), || Ok(()))
            }, |dst| {
                assert!(!late, "stale descriptor reached its snapshot read");
                dst.fill(0xee);
                dst[..8].fill(tag);
                dst[spec.stride as usize..spec.stride as usize + 8].fill(tag + 10);
                Ok(())
            });
            if late {
                assert!(matches!(read, Err(SnapshotReadError::Gate(e))
                    if e.kind() == io::ErrorKind::TimedOut));
                assert_eq!(scratch.0.capacity(), 0);
                assert_eq!((completed, previous_ms, frames),
                    (start + 33_333_333, Some(33), 2));
                continue;
            }
            read.unwrap();
            let ms = relative_pts(start, pts, previous_ms)?;
            let prefix = packet_prefix(ms, spec.row()? * spec.height as usize);
            let mut partial = false;
            assert!(write_packet_chunks(
                [prefix.as_slice()].into_iter().chain(spec.payload(scratch.pixels())?),
                &mut partial, |data, _| {
                    // A short write cannot add row padding or another packet.
                    let count = data.len().min(3);
                    bytes.extend_from_slice(&data[..count]);
                    Ok(PipeWriteAttempt::Written(count))
                },
            )?);
            assert!(partial);
            completed = pts;
            previous_ms = Some(ms);
            frames += 1;
        }

        // The skipped/absent frames did not get duplicated to fit nominal FPS.
        // Decode the actual bytes with the module's existing Matroska reader.
        let mut stream = bytes.as_slice();
        for (ms, tag) in [(0, 1), (33, 2), (183, 3)] {
            let cluster = mkv_next(&mut stream)?.unwrap();
            assert_eq!(cluster.id, 0x1f43b675);
            let mut body = cluster.body;
            let timecode = mkv_next(&mut body)?.unwrap();
            assert_eq!(timecode.id, 0xe7);
            assert_eq!(mkv_uint(timecode.body)?, ms);
            let block = mkv_next(&mut body)?.unwrap();
            assert_eq!(block.id, 0xa3);
            assert_eq!(&block.body[..4], &[0x81, 0, 0, 0x80]);
            assert_eq!(&block.body[4..], [vec![tag; 8], vec![tag + 10; 8]].concat());
            assert!(body.is_empty());
        }
        assert!(stream.is_empty());
        assert_eq!(frames, 3);

        // A descriptor can be new, well-sized and fresh in isolation while
        // arriving beyond the last completed packet's continuity horizon.
        let pts = completed + FRESH_NS + 1;
        let size = order.admitted_size(Some(tight), padded, (7, 6, 6, pts))?;
        let result = scratch.read_current(size, completed, pts, || {
            panic!("broken timeline reached freshness/read admission");
        }, |_| panic!("broken timeline reached its snapshot read"));
        let Err(SnapshotReadError::Surface(err)) = result else {
            panic!("expected a terminal surface gap");
        };
        assert_eq!(scratch.0.capacity(), 0);
        assert_eq!(capture_end(Err(err), true, true, true).unwrap_err().to_string(),
            "source video timeline interrupted");
        Ok(())
    }

    #[test]
    fn m51l_duplicate_completed_packet_cannot_reuse_stride_scratch_or_get_success() -> Result<()> {
        let tight = Spec { format: XR24, width: 2, height: 2, stride: 8 };
        let padded = Spec { stride: 12, ..tight };
        let origin = 9_000_000_000;
        let mut current = FrameOrder::default();
        let mut scratch = FrameScratch::default();
        let mut completed = 0;
        for (spec, seq, tag) in [(tight, 1, 1u8), (padded, 2, 2u8)] {
            let pts = origin + seq * 20_000_000;
            let bytes = current.admitted_size(Some(tight), spec, (7, seq, seq, pts))?;
            scratch.read_current(bytes, completed, pts, || Ok(()), |dst| {
                dst.fill(0xee);
                dst[..8].fill(tag);
                dst[spec.stride as usize..spec.stride as usize+8].fill(tag + 10);
                Ok(())
            }).unwrap();
            let mut encoded = Vec::new();
            let mut partial = false;
            let result = write_packet_chunks(spec.payload(scratch.pixels())?, &mut partial,
                |data, _| {
                    let count = data.len().min(3);
                    encoded.extend_from_slice(&data[..count]);
                    Ok(PipeWriteAttempt::Written(count))
                })?;
            assert!(result && partial);
            assert_eq!(encoded, [vec![tag; 8], vec![tag+10; 8]].concat());
            completed = pts;
        }
        // A duplicate callback has plausible updated PTS but the same sequence
        // and commit as an already transmitted packet; it earns no new bytes.
        let duplicate = current.admitted_size(Some(tight), padded, (7, 2, 2, completed+1));
        if duplicate.is_err() { scratch.retire(); } // actual record-loop retirement
        assert!(duplicate.is_err());
        assert!(scratch.pixels().is_empty());
        assert_eq!(scratch.0.capacity(), 0);
        assert!(current.admitted_size(Some(tight), tight, (7, 3, 3, completed+2)).is_err());
        assert!(capture_stream_result(Err(cancelled()), true, true, StreamStatus::Lost).is_err());
        assert!(capture_end(duplicate.map(|_| ()), true, true, true).is_err());

        // A fresh encoder generation may use a rotated geometry with the
        // same byte count, but has no old allocation, ordering or packet PTS.
        let portrait = Spec { width: 1, height: 4, stride: 4, ..tight };
        let mut replacement = FrameOrder::default();
        let size = replacement.admitted_size(None, portrait, (8, 1, 1, origin))?;
        scratch.read_current(size, 0, origin, || Ok(()), |dst| {
            assert!(dst.iter().all(|&b| b == 0));
            dst.fill(3);
            Ok(())
        }).unwrap();
        assert_eq!(portrait.payload(scratch.pixels())?.flatten().copied().collect::<Vec<_>>(),
            vec![3; 16]);
        Ok(())
    }

    #[test]
    fn ui_w12_recording_rejects_foreign_epoch_replay_and_out_of_order_timestamp(){
        let mut order=FrameOrder::default();
        assert!(!order.accept(0,1,1,1));
        assert!(order.accept(7,1,11,21));
        assert!(!order.accept(8,2,12,22));
        assert!(!order.accept(7,1,13,23));
        assert!(!order.accept(7,2,11,24));
        assert!(!order.accept(7,2,12,21));
        assert!(order.accept(7,2,12,22));
    }
    #[test]
    fn w47_recording_wake_fault_cannot_be_reported_as_ordinary_stop() {
        let wake = io::Error::new(io::ErrorKind::PermissionDenied, "wake discontinuity");
        assert_eq!(capture_end(Err(wake), true, true, true).unwrap_err().kind(),
            io::ErrorKind::PermissionDenied);
        assert!(capture_end(Err(cancelled()), true, true, true).is_ok());
    }

    #[test]
    fn ui_w12_recording_revocation_requires_a_frame_and_verified_mux(){
        assert!(capture_end(Err(cancelled()),true,true,true).is_ok());
        assert!(capture_end(Err(cancelled()),true,false,true).is_err());
        assert!(capture_end(Err(cancelled()),true,true,false).is_err());
        assert!(capture_end(Err(cancelled()),false,true,true).is_err());
        assert!(capture_end(Err(io::ErrorKind::PermissionDenied.into()),true,true,true).is_err());
    }

    #[test]
    fn stop_does_not_truncate_a_started_padded_frame() {
        let stop = AtomicBool::new(false);
        let mut bytes = Vec::new();
        write_frame(&[1,2,0,3,4,0], 3, 2, &stop, |src| {
            bytes.push(src[0]); stop.store(true, Ordering::Release); Ok(1)
        }, || Ok(())).unwrap();
        assert_eq!(bytes, [1,2,3,4]);
        assert_eq!(write_frame(&[5,6], 2, 2, &stop, |_| panic!(), || Ok(())).unwrap_err().kind(),
            io::ErrorKind::Interrupted);
    }

    #[test]
    fn w15_native_probe_write_frame_retries_nonblocking_without_truncating_payload() {
        let stop = AtomicBool::new(false);
        let mut bytes = Vec::new();
        let mut attempts = 0;
        let mut waits = 0;
        write_frame(&[1, 2, 99, 3, 4, 99], 3, 2, &stop, |src| {
            attempts += 1;
            if attempts == 1 { return Err(io::ErrorKind::WouldBlock.into()); }
            bytes.push(src[0]);
            Ok(1)
        }, || { waits += 1; Ok(()) }).unwrap();
        assert_eq!(bytes, [1, 2, 3, 4]);
        assert_eq!(waits, 1);
        assert_eq!(write_frame(&[], 2, 2, &stop, |_| panic!("invalid frame wrote bytes"),
            || panic!("invalid frame waited")).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(write_frame(&[1, 2], 2, 2, &stop, |_| Ok(0),
            || panic!("zero write waited")).unwrap_err().kind(), io::ErrorKind::WriteZero);
    }

    #[test] fn encoder_eof_flush_and_stalled_encoder_are_both_reaped() {
        let sh=Path::new("/bin/sh");
        let mut flush=media_command(sh).args(["-c","read unused || exit 0"])
            .stdin(Stdio::piped()).spawn().unwrap();
        assert!(finish_child(&mut flush,TIMEOUT));assert!(flush.try_wait().unwrap().is_some());
        let mut stuck=media_command(sh).args(["-c","exec sleep 30"]).spawn().unwrap();
        assert!(!finish_child(&mut stuck,Duration::from_millis(1)));
        assert!(stuck.try_wait().unwrap().is_some());
    }

    #[test]
    fn w52_recording_height_probe_and_both_live_paths_require_matching_output() {
        let source = Spec { format: XR24, width: 1920, height: 1080, stride: 1920 * 4 + 8 };
        let video = RecordingVideo { quality: RecordingQuality::High, max_height: 720, allow_hardware_encoding: true };
        let plan = VideoPlan::new(video, source).unwrap();
        assert_eq!(plan.output_size(source), (1280, 720));
        assert_eq!(source.row().unwrap(), 1920 * 4);
        assert!(VideoPlan::new(video, Spec { width: 1, ..source }).is_err());
        assert!(VideoPlan::new(video, Spec { stride: 1280 * 4, ..source }).is_err());
        let native_source = spec(XR24);
        let unchanged = VideoPlan::new(video, native_source).unwrap();
        assert_eq!(unchanged.resize, None);
        assert_eq!(unchanged.output_size(native_source), (640, 480));

        let manual = Target::Manual("manual.mkv".into());
        let ring = Target::Ring("ring_%06d.ts".into(),
            Arc::new(ReplayLedger::new(PathBuf::new(), "ring_1_".into())));
        for (codec, fmt) in [(VideoEncoder::V4l2, "nv12"), (VideoEncoder::X264, "yuv420p"),
                             (VideoEncoder::OpenH264, "yuv420p"), (VideoEncoder::Mpeg4, "yuv420p")] {
            let policy = video_encoding_args(codec, plan);
            assert_eq!(policy[1].to_str().unwrap(), format!("scale=1280:720,setsar=1,format={fmt}"));
            let cmd = probe_encode_command(Path::new("ffmpeg"), plan, codec, Path::new("probe.mkv"));
            let probe: Vec<_> = cmd.get_args().map(|s| s.to_owned()).collect();
            assert!(probe.windows(policy.len()).any(|p| p == policy.as_slice()));
            for target in [&manual, &ring] {
                for audio in [true, false] {
                    let live = ffmpeg_args(source, codec, plan, target, audio).unwrap();
                    assert_eq!(live.iter().filter(|s| s.to_str() == Some("-vf")).count(), 1);
                    assert!(live.windows(policy.len()).any(|p| p == policy.as_slice()));
                }
            }
        }
        let mux = "packet|pts=0\npacket|pts=37\npacket|pts=112\nstream|width=1280|height=720|time_base=1/1000\n";
        assert!(probe_mux_evidence(mux, 1280, 720));
        assert!(!probe_mux_evidence(mux, source.width, source.height));
        let mut decoded = String::from("#tb 0: 1/1000\n#dimensions 0: 1280x720\n");
        for pts in PROBE_PTS_MS {
            decoded.push_str(&format!("0, {pts}, {pts}, 1, 1382400, {}\n", "a".repeat(64)));
        }
        assert!(probe_decode_evidence(&decoded, 1280, 720));
        assert!(!probe_decode_evidence(&decoded, source.width, source.height));
    }

    #[test]
    fn ui_w19_iris_live_and_preflight_share_linear_nv12_and_even_geometry() {
        let odd = Spec { format: XR24, width: 641, height: 479, stride: 641*4+4 };
        assert_eq!(odd.row().unwrap(), 641*4);
        let manual = Target::Manual("manual.mkv".into());
        let ring = Target::Ring("ring_%06d.ts".into(), Arc::new(ReplayLedger::new(PathBuf::new(),"ring_1_".into())));
        for (codec, fmt) in [(VideoEncoder::V4l2, "nv12"), (VideoEncoder::X264, "yuv420p"),
                             (VideoEncoder::OpenH264, "yuv420p"), (VideoEncoder::Mpeg4, "yuv420p")] {
            let policy = video_encoding_args(codec, native(RecordingQuality::Medium));
            let strings: Vec<_> = policy.iter().map(|s| s.to_str().unwrap()).collect();
            assert!(strings.windows(2).any(|p| p == ["-pix_fmt",fmt]));
            assert_eq!(strings[1], format!("pad=ceil(iw/2)*2:ceil(ih/2)*2,format={fmt}"));
            assert!(!strings.iter().any(|s| s.contains("Q08C")));
            for target in [&manual, &ring] {
                for audio in [true, false] {
                    let stream = ffmpeg_args(odd, codec, native(RecordingQuality::Medium), target, audio).unwrap();
                    assert!(stream.windows(policy.len()).any(|args| args == policy.as_slice()));
                }
            }
        }
        let (w,h) = (odd.width.next_multiple_of(2), odd.height.next_multiple_of(2));
        assert_eq!((w,h),(642,480));
        let mux = "packet|pts=0\npacket|pts=37\npacket|pts=112\nstream|width=642|height=480|time_base=1/1000\n";
        assert!(probe_mux_evidence(mux,w,h));
        assert!(!probe_mux_evidence(mux,641,479));
        assert!(!probe_mux_evidence(&mux.replace("pts=112","pts=111"),w,h));
    }

    #[test]
    fn ui_int14_codec_probe_uses_actual_capture_quality_options() {
        let manual = Target::Manual("manual.mkv".into());
        let ring = Target::Ring("ring_%06d.ts".into(), Arc::new(ReplayLedger::new(PathBuf::new(),"ring_1_".into())));
        for encoder in [VideoEncoder::X264, VideoEncoder::V4l2, VideoEncoder::OpenH264, VideoEncoder::Mpeg4] {
            for (quality, rate, crf) in [
                (RecordingQuality::Low, "4000k", "28"),
                (RecordingQuality::Medium, "8000k", "23"),
                (RecordingQuality::High, "16000k", "18"),
            ] {
                // W22 appends the Iris initial duplicate-zero DTS correction
                // immediately after the V4L2 bitrate. Keep exact suffix checks
                // for every encoder (not just "bitrate occurs somewhere").
                let probe_policy = video_encoding_args(encoder, native(quality));
                let probe: Vec<_> = probe_policy.iter().map(|s| s.to_str().unwrap()).collect();
                let iris = encoder == VideoEncoder::V4l2;
                // Independent expected expression: preserve PTS and adjust
                // only the initial duplicate-zero header DTS.
                let iris_header =
                    "setts=pts=PTS:dts=DTS-not(N)*not(DTS)*not(NEXT_DTS)*not(PTS)*not(NEXT_PTS)";
                let (key, value, unused) = if encoder == VideoEncoder::X264 {
                    assert!(probe.ends_with(&["-preset", "ultrafast", "-tune", "zerolatency", "-crf", crf]));
                    ("-crf", crf, "-b:v")
                } else if iris {
                    assert!(probe.ends_with(&["-b:v", rate, "-bsf:v", iris_header]));
                    ("-b:v", rate, "-crf")
                } else {
                    assert!(probe.ends_with(&["-b:v", rate]));
                    ("-b:v", rate, "-crf")
                };

                // Inspect the *actual* Command arguments without spawning a
                // process. Require one contiguous video policy, one quality
                // value, no alternative quality mode, and exactly one Iris
                // bitstream filter (none in software encoders) in every route.
                let route_policy_end = |args: &[&str]| {
                    let starts: Vec<_> = args.windows(probe.len()).enumerate()
                        .filter_map(|(i, window)| (window == probe.as_slice()).then_some(i))
                        .collect();
                    assert_eq!(starts.len(), 1, "one exact video policy in each command");
                    let values: Vec<_> = args.windows(2)
                        .filter_map(|pair| (pair[0] == key).then_some(pair[1])).collect();
                    assert_eq!(values, vec![value]);
                    assert!(!args.contains(&unused));
                    let encoders: Vec<_> = args.windows(2)
                        .filter_map(|pair| (pair[0] == "-c:v").then_some(pair[1])).collect();
                    assert_eq!(encoders, vec![encoder.name()]);
                    let filters: Vec<_> = args.windows(2)
                        .filter_map(|pair| (pair[0] == "-bsf:v").then_some(pair[1])).collect();
                    assert_eq!(args.iter().copied().filter(|arg| *arg == "-bsf:v").count(), usize::from(iris));
                    assert_eq!(filters, if iris { vec![iris_header] } else { Vec::new() });
                    let end = starts[0] + probe.len();
                    if iris {
                        assert_eq!(&args[end - 4..end], &["-b:v", rate, "-bsf:v", iris_header]);
                    }
                    end
                };

                let command = probe_encode_command(Path::new("ffmpeg"), native(quality), encoder, Path::new("probe.mkv"));
                let actual_probe: Vec<_> = command.get_args().map(|s| s.to_str().unwrap()).collect();
                let probe_end = route_policy_end(&actual_probe);
                assert_eq!(actual_probe[probe_end - probe.len() - 1], "-an");
                assert_eq!(actual_probe.get(probe_end), Some(&"-f"));
                if iris {
                    assert_eq!(actual_probe.get(probe_end + 1), Some(&"mpegts"));
                } else {
                    assert_eq!(&actual_probe[probe_end..], &["-f", "matroska", "probe.mkv"]);
                }

                for target in [&manual, &ring] {
                    for audio in [true, false] {
                        let live = ffmpeg_args(spec(XR24), encoder, native(quality), target, audio).unwrap();
                        assert!(live.windows(probe_policy.len()).any(|args| args == probe_policy.as_slice()));
                        let args: Vec<_> = live.iter().map(|s| s.to_str().unwrap()).collect();
                        let end = route_policy_end(&args);
                        // The V4L2 filter belongs to the video encoder, never
                        // after Ring's keyframe options or the output format.
                        assert_eq!(args.get(end), Some(&if target.replay().is_some() {
                            "-force_key_frames"
                        } else if iris { "-f" } else { "-flush_packets" }));
                    }
                }
            }
        }
    }

    #[test]
    fn m44p_probe_latches_only_witnessed_codec_or_destination_faults() {
        use super::super::{RecordingScope, RECORDING_VOLUME_FULL, RECORDING_FILESYSTEM_QUOTA};
        let owner = RecordingScope { account: 1, app_id: 2, session: 3, output: "SYNTHETIC".into() };
        let stop = AtomicBool::new(false);
        let gate = ProbeGate { stop: &stop, allowed: &|| true, until: Instant::now() + TIMEOUT };
        let fallback = "Approved game recording backend is unavailable";
        let codec = "Recording encoder unavailable";
        let latch = |outcome: Result<VerifiedCodec>, expected| {
            let grant = CaptureGrant::new(owner.clone(), Instant::now());
            let ledger = Arc::new(ReplayLedger::new(PathBuf::new(), "synthetic_".into()));
            let target = Target::Ring(PathBuf::new(), ledger.clone());
            assert!(ring_stage(outcome, &target, &grant, &stop, || Ok(()), fallback).is_err());
            assert_eq!(ledger.failure_reason(), Some(expected));
            ledger.fail("No first approved recording frame");
            assert_eq!(ledger.failure_reason(), Some(expected)); // worker teardown cannot replace it
        };
        latch(select_probe_codec([], &gate, |_| panic!("empty inventory")), codec);
        let mut attempts = Vec::new();
        latch(select_probe_codec([VideoEncoder::V4l2, VideoEncoder::X264], &gate, |encoder| {
            attempts.push(encoder);
            verify_probe_decoding(encoder, &gate, |_| Ok(false))
        }), codec);
        assert_eq!(attempts, [VideoEncoder::V4l2, VideoEncoder::X264]);
        // No filesystem allocation: inject the creation operation's actual error type.
        let mut errors = vec![(io::ErrorKind::StorageFull.into(), RECORDING_VOLUME_FULL),
            (io::ErrorKind::QuotaExceeded.into(), RECORDING_FILESYSTEM_QUOTA)];
        #[cfg(target_os = "linux")]
        errors.extend([(io::Error::from_raw_os_error(libc::ENOSPC), RECORDING_VOLUME_FULL),
            (io::Error::from_raw_os_error(libc::EDQUOT), RECORDING_FILESYSTEM_QUOTA)]);
        for (error, reason) in errors {
            let mut error = Some(error);
            latch(select_probe_codec([VideoEncoder::X264, VideoEncoder::Mpeg4], &gate, |_| {
                probe_directory(|| Err(error.take().expect("destination failure must stop fallback")))
            }), reason);
        }
        for error in [io::Error::other("ENOSPC at private path"), io::ErrorKind::StorageFull.into(),
            io::ErrorKind::NotFound.into()] {
            let mut error = Some(error);
            latch(select_probe_codec([VideoEncoder::X264], &gate, |_| Err(error.take().unwrap())), fallback);
        }
        latch(select_probe_codec([VideoEncoder::X264], &gate, |_| {
            finish_probe_attempt(&gate, Err(io::ErrorKind::StorageFull.into()))
                .map(|_| None)
        }), fallback); // unknown tool/report volume is not the recording destination
        let decoded = verify_probe_decoding(VideoEncoder::V4l2, &gate, |decoder| match decoder {
            ProbeDecoder::V4l2 => Err(TargetProbeFault::tool(io::ErrorKind::NotFound.into())),
            ProbeDecoder::Software => Ok(true),
        }).unwrap().unwrap();
        assert_eq!(decoded, VerifiedCodec { encode: VideoEncoder::V4l2, hardware_decode: false });
        // Unknown tool evidence survives later negative candidates, but never vetoes a real fallback.
        for valid_fallback in [false, true] {
            let outcome = select_probe_codec([VideoEncoder::V4l2, VideoEncoder::X264], &gate, |encoder| {
                if encoder == VideoEncoder::V4l2 { return Err(TargetProbeFault::tool(io::ErrorKind::NotFound.into())); }
                Ok(valid_fallback.then_some(VerifiedCodec { encode: encoder, hardware_decode: false }))
            });
            if valid_fallback {
                let grant = CaptureGrant::new(owner.clone(), Instant::now());
                let ledger = Arc::new(ReplayLedger::new(PathBuf::new(), "synthetic_".into()));
                let target = Target::Ring(PathBuf::new(), ledger.clone());
                assert_eq!(ring_stage(outcome, &target, &grant, &stop, || Ok(()), fallback).unwrap().encode,
                    VideoEncoder::X264);
                assert_eq!(ledger.failure_reason(), None);
            } else { latch(outcome, fallback); }
        }
    }

    #[test]
    fn m44p_probe_retirement_wins_before_or_during_candidate() {
        use super::super::RecordingScope;
        let owner = RecordingScope { account: 1, app_id: 2, session: 3, output: "SYNTHETIC".into() };
        for event in ["cancel", "wake", "revoke"] {
            let grant = CaptureGrant::new(owner.clone(), Instant::now());
            let stop = AtomicBool::new(false);
            let wake = std::cell::Cell::new(true);
            let allowed = || grant.valid() && wake.get();
            let gate = ProbeGate { stop: &stop, allowed: &allowed, until: Instant::now() + TIMEOUT };
            let outcome = select_probe_codec([VideoEncoder::V4l2, VideoEncoder::X264], &gate, |_| {
                match event {
                    "cancel" => stop.store(true, Ordering::Release),
                    "wake" => wake.set(false),
                    _ => grant.revoke(),
                }
                probe_directory(|| Err(io::ErrorKind::StorageFull.into()))
            });
            assert_eq!(outcome.unwrap_err().kind(), io::ErrorKind::Interrupted);
            let empty = select_probe_codec([], &gate, |_| panic!("no admission"));
            assert_eq!(empty.as_ref().unwrap_err().kind(), io::ErrorKind::Interrupted);
            let ledger = Arc::new(ReplayLedger::new(PathBuf::new(), "synthetic_".into()));
            let target = Target::Ring(PathBuf::new(), ledger.clone());
            assert!(ring_stage(empty, &target, &grant, &stop, || {
                if wake.get() { Ok(()) } else { Err(io::ErrorKind::PermissionDenied.into()) }
            }, "Approved game recording backend is unavailable").is_err());
            assert_eq!(ledger.failure_reason(), (event == "wake")
                .then_some("Replay source crossed suspend or wake generation"));
        }
    }

    #[test]
    fn m44p_probe_capability_requires_new_authorization_and_witnessed_frame() {
        use super::super::{BackendCaps, Capture as ManagedCapture, RecordingConfig, RecordingManager,
            RecordingMode, RecordingReadbackPhase as Phase, RecordingScope, RingCapture};
        for (case, reason) in [
            ("empty", "Recording encoder unavailable"), ("geometry", "Recording encoder unavailable"),
            ("space", super::super::RECORDING_VOLUME_FULL), ("quota", super::super::RECORDING_FILESYSTEM_QUOTA),
            ("tool", "Approved game recording backend is unavailable"),
        ] {
            let scope = RecordingScope { account: 1, app_id: 2, session: 3, output: "SYNTHETIC".into() };
            let mut manager = RecordingManager::in_memory_for_test(RecordingConfig {
                mode: RecordingMode::Background, ..Default::default()
            }, BackendCaps::default());
            manager.observe_running_scope(Some(scope.clone()));
            let dir = Arc::new(tempfile::tempdir().unwrap()); // empty isolated fixture; never launch a tool
            let video = manager.config.video();
            let new_ring = || {
                let ledger = Arc::new(ReplayLedger::new(dir.path().to_owned(), "synthetic_".into()));
                (RingCapture { limits: Arc::new(Mutex::new((20, 1024))), stop_flag: Arc::new(AtomicBool::new(false)),
                    video, expected_audio: false, started_unix_secs: 7, worker: None, directory: dir.clone(),
                    children: Arc::new(Mutex::new(vec![ManagedCapture::FrozenFixture])), ledger: ledger.clone() }, ledger)
            };
            let stop = AtomicBool::new(false);
            let old = manager.authorize_scope(&scope).unwrap();
            let (ring, failed) = new_ring();
            old.bind_replay_source(&failed).unwrap();
            manager.ring = Some(ring);
            manager.readback_scope = Some((scope.clone(), RecordingMode::Background));
            let allowed = || old.valid();
            let gate = ProbeGate { stop: &stop, allowed: &allowed, until: Instant::now() + TIMEOUT };
            let target = Target::Ring(PathBuf::new(), failed.clone());
            let error = match case {
                "empty" => select_probe_codec([], &gate, |_| panic!("no codec to run")),
                "geometry" => select_probe_codec([VideoEncoder::X264, VideoEncoder::Mpeg4], &gate,
                    |encoder| verify_probe_decoding(encoder, &gate, |_| Ok(false))),
                "space" | "quota" => select_probe_codec([VideoEncoder::X264], &gate, |_| probe_directory(||
                    Err(if case == "space" { io::ErrorKind::StorageFull } else { io::ErrorKind::QuotaExceeded }.into()))),
                _ => select_probe_codec([VideoEncoder::X264], &gate, |_| Err(io::Error::other("ENOSPC at private path"))),
            };
            assert!(ring_stage(error, &target, &old, &stop, || Ok(()), "Approved game recording backend is unavailable").is_err());
            failed.fail("No first approved recording frame");
            let failed_phase = Phase::Failed { reason };
            let read = |mgr: &RecordingManager| mgr.scope_capability_readback(&scope).unwrap();
            assert_eq!(read(&manager).phase, failed_phase);
            assert_eq!(read(&manager).sealed_replay_ms, Some(0));
            assert!(failed.note_source_frame(Instant::now(), 1_000_000).is_err());
            assert_eq!(read(&manager).phase, failed_phase); // same grant cannot revive its failed ring
            manager.revoke_capture();
            drop(manager.ring.take());
            assert!(!old.valid());
            assert_eq!(read(&manager).phase, Phase::Idle);
            let new = manager.authorize_scope(&scope).unwrap();
            let (ring, fresh) = new_ring();
            new.bind_replay_source(&fresh).unwrap();
            manager.ring = Some(ring);
            assert_eq!(read(&manager).phase, Phase::Starting);
            assert!(old.submit_if_current(|| fresh.note_source_frame(Instant::now(), 2_000_000)
                .map_err(io::Error::other)).is_err());
            assert_eq!(read(&manager).phase, Phase::Starting);
            new.submit_if_current(|| fresh.note_source_frame(Instant::now(), 3_000_000)
                .map_err(io::Error::other)).unwrap();
            assert_eq!(read(&manager).phase, Phase::Healthy { started_unix_secs: 7 });
            assert_eq!(read(&manager).sealed_replay_ms, Some(0)); // no closed/savable segment
        }
    }

    #[test]
    fn ui_w19_iris_verified_software_decode_keeps_hardware_encode_and_no_false_receipt() {
        let gate = ProbeGate { stop: &AtomicBool::new(false), allowed: &|| true,
            until: Instant::now() + TIMEOUT };
        let mut calls = Vec::new();
        let got = verify_probe_decoding(VideoEncoder::V4l2, &gate, |decoder| {
            calls.push(decoder);
            Ok(decoder == ProbeDecoder::Software)
        }).unwrap();
        assert_eq!(calls, [ProbeDecoder::V4l2, ProbeDecoder::Software]);
        assert_eq!(got, Some(VerifiedCodec { encode:VideoEncoder::V4l2, hardware_decode:false }));
        assert_eq!(verify_probe_decoding(VideoEncoder::V4l2, &gate, |d| {
            assert_eq!(d, ProbeDecoder::V4l2);
            Ok(true)
        }).unwrap(), Some(VerifiedCodec { encode:VideoEncoder::V4l2, hardware_decode:true }));
        let mut candidates = Vec::new();
        let selected = select_probe_codec([VideoEncoder::V4l2, VideoEncoder::X264], &gate, |codec| {
            candidates.push(codec);
            verify_probe_decoding(codec, &gate, |d| {
                Ok(codec == VideoEncoder::X264 && d == ProbeDecoder::Software)
            })
        }).unwrap();
        assert_eq!(candidates, [VideoEncoder::V4l2, VideoEncoder::X264]);
        assert_eq!(selected, VerifiedCodec { encode: VideoEncoder::X264, hardware_decode:false });
    }

    #[test]
    fn ui_w19_iris_rejects_empty_or_wrong_geometry_decode_and_pts() {
        let prefix = "#tb 0: 1/1000\n#dimensions 0: 642x480\n";
        let hash = "a".repeat(64);
        let row = |pts: u64| format!("0, {pts}, {pts}, 1, 462240, {hash}\n");
        let reports = |last| format!("{prefix}{}{}{}",row(0),row(37),row(last));
        assert!(probe_decode_evidence(&reports(112),642,480));
        assert!(!probe_decode_evidence(prefix,642,480));
        assert!(!probe_decode_evidence(&reports(111),642,480));
        assert!(!probe_decode_evidence(&reports(112),640,480));
        assert!(!probe_decode_evidence(&format!("{}{}",reports(112),row(150)),642,480));
        assert!(!probe_decode_evidence(&reports(112).replace(&hash,&"!".repeat(64)),642,480));
        assert!(!probe_mux_evidence("stream|width=642|height=480|time_base=1/1000\n",642,480));
    }

    #[test]
    fn ui_w19_iris_revocation_cancels_without_decoder_or_encoder_fallback() {
        let grant = AtomicBool::new(true);
        let stop = AtomicBool::new(false);
        let allowed = || grant.load(Ordering::Acquire);
        let gate = ProbeGate { stop: &stop, allowed: &allowed, until: Instant::now()+TIMEOUT };
        let mut decoders = Vec::new();
        let mut attempts = Vec::new();
        let err = select_probe_codec([VideoEncoder::V4l2,VideoEncoder::X264],&gate,|codec| {
            attempts.push(codec);
            verify_probe_decoding(codec,&gate,|decoder| {
                decoders.push(decoder);
                grant.store(false,Ordering::Release);
                Ok(false)
            })
        }).unwrap_err();
        assert_eq!(err.kind(),io::ErrorKind::Interrupted);
        assert_eq!(attempts,[VideoEncoder::V4l2]);
        assert_eq!(decoders,[ProbeDecoder::V4l2]);
        grant.store(true,Ordering::Release);
        let expired = ProbeGate { until:Instant::now(), ..gate };
        let err = select_probe_codec([VideoEncoder::V4l2],&expired,|_| panic!("expired probe started"))
            .unwrap_err();
        assert_eq!(err.kind(),io::ErrorKind::TimedOut);
    }

    #[test]
    fn ui_w36_bad_preflight_mux_report_can_fallback_but_cancellation_cannot() {
        let stop = AtomicBool::new(false);
        let gate = ProbeGate { stop:&stop, allowed:&|| true, until:Instant::now()+TIMEOUT };
        let mut attempted = Vec::new();
        let choice = select_probe_codec([VideoEncoder::V4l2,VideoEncoder::X264],&gate,|codec|{
            attempted.push(codec);
            let mux = if codec == VideoEncoder::V4l2 {
                MuxProgress::default().consume(b"frame=bad\n").map(|()|true)
            } else { Ok(true) };
            Ok(finish_probe_attempt(&gate,mux)?.then_some(VerifiedCodec{encode:codec,hardware_decode:false}))
        }).unwrap();
        assert_eq!(choice.encode,VideoEncoder::X264);
        assert_eq!(attempted,[VideoEncoder::V4l2,VideoEncoder::X264]);
        stop.store(true,Ordering::Release);
        assert_eq!(finish_probe_attempt(&gate,Err(io::ErrorKind::InvalidData.into()))
            .unwrap_err().kind(),io::ErrorKind::Interrupted);
    }

    #[test]
    fn ui_w22_iris_first_packet_policy() {
        let layout = spec(XR24);
        let nominal_30fps = b"\x23\xe3\x83\x01\x00\x00\x00\x00\x00\x00\x04\x01\xfc\xa0\x55";
        assert!(packet_header(Some(layout)).unwrap().windows(nominal_30fps.len())
            .any(|v| v == nominal_30fps));
        assert!(!packet_header(None).unwrap().windows(nominal_30fps.len())
            .any(|v| v == nominal_30fps));
        let dst = Path::new("private manual.part");
        let manual = Target::Manual(dst.into());
        let ring = Target::Ring("ring_%06d.ts".into(),
            Arc::new(ReplayLedger::new(PathBuf::new(), "ring_".into())));
        for audio in [false, true] {
            let args = ffmpeg_args(layout, VideoEncoder::V4l2, native(RecordingQuality::Medium),
                &manual, audio).unwrap();
            let args: Vec<_> = args.iter().map(|s| s.to_str().unwrap()).collect();
            assert!(args.ends_with(&iris_ts_output_args(audio)));
            assert!(args.windows(2).any(|p| p == ["-fps_mode", "vfr"]));
            assert!(args.windows(2).any(|p| p == ["-enc_time_base", "1:1000"]));
            assert_eq!(args.contains(&"pipe:3"), audio);
            assert!(!args.contains(&dst.to_str().unwrap())); // only mux may hold the file

            let mux = iris_mkv_command(Path::new("ffmpeg"), dst, audio);
            let args: Vec<_> = mux.get_args().map(|s| s.to_str().unwrap()).collect();
            assert!(args.windows(2).any(|p| p == ["-map", "0:v:0"]));
            assert!(args.windows(2).any(|p| p == ["-c", "copy"]));
            assert_eq!(args.windows(2).any(|p| p == ["-map", "0:a:0"]), audio);
            assert_eq!(args.contains(&"-an"), !audio);
            assert!(args.ends_with(&["-f", "matroska", dst.to_str().unwrap()]));
            assert!(!args.contains(&"0:a:0?")); // missing consented track fails closed
            assert!(!args.contains(&"-c:v") && !args.contains(&"-c:a"));

            let direct = ffmpeg_args(layout, VideoEncoder::X264, native(RecordingQuality::Medium),
                &manual, audio).unwrap();
            let direct: Vec<_> = direct.iter().map(|s| s.to_str().unwrap()).collect();
            assert!(direct.ends_with(&["-f", "matroska", dst.to_str().unwrap()]));
            assert!(direct.windows(2).any(|p| p == ["-progress", "pipe:1"]));
            assert!(direct.windows(2).any(|p| p == ["-abort_on", "empty_output+empty_output_stream"]));
            assert_eq!(direct.windows(2).any(|p| p == ["-map", "1:a:0"]), audio);
            let software_ring = ffmpeg_args(layout, VideoEncoder::X264, native(RecordingQuality::Medium),
                &ring, audio).unwrap();
            let software_ring: Vec<_> = software_ring.iter().map(|s| s.to_str().unwrap()).collect();
            assert!(software_ring.windows(2).any(|p| p == ["-segment_list", "pipe:1"]));
            assert!(!software_ring.contains(&"-progress"));
            let ring_args = ffmpeg_args(layout, VideoEncoder::V4l2, native(RecordingQuality::Medium),
                &ring, audio).unwrap();
            let ring_args: Vec<_> = ring_args.iter().map(|s| s.to_str().unwrap()).collect();
            assert!(ring_args.ends_with(&iris_ts_output_args_for(audio, IrisTsTimeline::Ring)));
            assert_eq!(ring_args.contains(&"pipe:3"), audio);
            assert_eq!(ring_args.windows(2).any(|p| p == ["-map", "1:a:0"]), audio);
            assert_eq!(ring_args.contains(&"-an"), !audio);
            assert!(ring_args.windows(2).any(|p| p == ["-force_key_frames", "expr:gte(t,n_forced*2)"]));
            assert!(ring_args.windows(2).any(|p| p == ["-g", "60"]));
            assert!(!ring_args.contains(&"-segment_list") && !ring_args.contains(&"ring_%06d.ts"));
            let copy = iris_ring_command(Path::new("ffmpeg"), Path::new("ring_%06d.ts"), audio);
            let ring: Vec<_> = copy.get_args().map(|s| s.to_str().unwrap()).collect();
            assert!(ring.windows(2).any(|p| p == ["-f", "mpegts"]));
            assert!(ring.windows(2).any(|p| p == ["-map", "0:v:0"]));
            assert_eq!(ring.windows(2).any(|p| p == ["-map", "0:a:0"]), audio);
            assert!(ring.windows(2).any(|p| p == ["-c", "copy"]));
            assert!(ring.windows(2).any(|p| p == ["-segment_list", "pipe:1"]));
            assert!(ring.ends_with(&["-segment_format", "mpegts", "-reset_timestamps", "1", "ring_%06d.ts"]));
            for forbidden in ["-progress", "-c:v", "-c:a", "-force_key_frames", "-break_non_keyframes", "0:a:0?"] {
                assert!(!ring.contains(&forbidden));
            }
        }
    }

    #[test]
    fn ui_w22_iris_header_dts_policy_is_scoped_to_all_three_v4l2_routes() {
        let layout = spec(XR24);
        let dst = Path::new("manual.part");
        let manual = Target::Manual(dst.into());
        let ring = Target::Ring("ring_%06d.ts".into(),
            Arc::new(ReplayLedger::new(PathBuf::new(), "ring_".into())));
        let filter = ["-bsf:v",
            "setts=pts=PTS:dts=DTS-not(N)*not(DTS)*not(NEXT_DTS)*not(PTS)*not(NEXT_PTS)"];
        let count = |args: &[&str], pair: [&str; 2]| args.windows(2).filter(|p| *p == pair).count();
        for codec in [VideoEncoder::V4l2, VideoEncoder::X264, VideoEncoder::OpenH264, VideoEncoder::Mpeg4] {
            let iris = codec == VideoEncoder::V4l2;
            let probe = probe_encode_command(Path::new("ffmpeg"), native(RecordingQuality::Medium), codec, dst);
            let args: Vec<_> = probe.get_args().map(|s| s.to_str().unwrap()).collect();
            assert_eq!(count(&args, filter), iris as usize);
            assert_eq!(count(&args, ["-frames:v", "3"]), (!iris) as usize);
            assert_eq!(args.contains(&"-frames:v"), !iris);
            assert!(args.contains(&"-xerror") && args.contains(&"-copyts"));
            assert_eq!(count(&args, ["-avoid_negative_ts", "disabled"]), iris as usize);
            assert_eq!(count(&args, ["-avoid_negative_ts", "make_non_negative"]), 0);
            for target in [&manual, &ring] {
                for audio in [false, true] {
                    let live = ffmpeg_args(layout, codec, native(RecordingQuality::Medium), target, audio).unwrap();
                    let args: Vec<_> = live.iter().map(|s| s.to_str().unwrap()).collect();
                    assert_eq!(count(&args, filter), iris as usize);
                    assert!(args.contains(&"-xerror") && args.contains(&"-copyts"));
                    let ring_target = target.replay().is_some();
                    assert_eq!(count(&args, ["-avoid_negative_ts", "disabled"]),
                        (ring_target || (iris && !audio)) as usize);
                    assert_eq!(count(&args, ["-avoid_negative_ts", "make_non_negative"]),
                        (iris && !ring_target && audio) as usize);
                    assert_eq!(count(&args, ["-map", "1:a:0"]), audio as usize);
                    assert_eq!(count(&args, ["-c:a", "aac"]), audio as usize);
                    assert_eq!(args.contains(&"pipe:3"), audio);
                    assert_eq!(args.contains(&"-an"), !audio);
                    if ring_target {
                        assert_eq!(count(&args, ["-segment_list", "pipe:1"]), (!iris) as usize);
                        assert_eq!(count(&args, ["-segment_list_type", "csv"]), (!iris) as usize);
                        assert_eq!(count(&args, ["-segment_format_options",
                            "mpegts_copyts=1:avoid_negative_ts=disabled"]), (!iris && !audio) as usize);
                        assert_eq!(count(&args, ["-segment_format_options",
                            "mpegts_copyts=1:avoid_negative_ts=make_non_negative"]),
                            (!iris && audio) as usize);
                        if iris {
                            let copy=iris_ring_command(Path::new("ffmpeg"), Path::new("ring_%06d.ts"), audio);
                            let copy:Vec<_>=copy.get_args().map(|s|s.to_str().unwrap()).collect();
                            assert_eq!(count(&copy, filter), 0);
                            assert_eq!(count(&copy, ["-avoid_negative_ts", "disabled"]), 1);
                            assert_eq!(count(&copy, ["-avoid_negative_ts", "make_non_negative"]), 0);
                            assert_eq!(count(&copy, ["-segment_format_options",
                                "mpegts_copyts=1:avoid_negative_ts=disabled"]), 1);
                            assert_eq!(count(&copy, ["-segment_list_type", "csv"]), 1);
                            assert_eq!(count(&copy, ["-map", "0:a:0"]), audio as usize);
                            assert_eq!(copy.contains(&"-an"), !audio);
                            assert!(!copy.contains(&"0:a:0?"));
                            assert!(copy.contains(&"-xerror") && copy.contains(&"-copyts"));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn ui_w22_iris_ring_no_optimistic_ready_or_unbounded_missing_close() {
        let ledger=ReplayLedger::new(PathBuf::new(),"ring_".into());
        assert!(!replay_ring_ready(&ledger).unwrap());
        let origin=1_000_000_000u64;
        for frame in 0..=20 {
            ledger.note_source_frame(Instant::now(),origin+frame*100_000_000).unwrap();
        }
        assert!(!replay_ring_ready(&ledger).unwrap()); // first GOP does not prove closure
        for frame in 21..=61 {
            ledger.note_source_frame(Instant::now(),origin+frame*100_000_000).unwrap();
        }
        assert_eq!(replay_ring_ready(&ledger).unwrap_err().kind(),io::ErrorKind::TimedOut);
        ledger.stop_source();
        assert!(!replay_ring_ready(&ledger).unwrap());
        let bad=ReplayLedger::new(PathBuf::new(),"ring_".into());
        read_segment_receipts(&b"malformed\n"[..],&bad);
        assert!(replay_ring_ready(&bad).is_err());
    }

    #[test]
    fn m49r_replay_late_first_close_cannot_poison_replacement_tail_retry() -> Result<()> {
        use super::super::{REPLAY_SEGMENT_REQUESTED, ReplayReadLease, ReplaySegmentSave};

        const OLD: &str = "ring_1700000041_";
        const NEW: &str = "ring_1700000042_";
        const OLD_ORIGIN_NS: u64 = 1_000_000_000;
        const NEW_ORIGIN_NS: u64 = 120_000_000_000;
        let dir = tempfile::tempdir()?;
        let retired = Arc::new(ReplayLedger::new(dir.path().to_owned(), OLD.into()));
        let live = Arc::new(ReplayLedger::new(dir.path().to_owned(), NEW.into()));
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let source_frame = |ledger: &ReplayLedger, origin, ms| {
            ledger
                .note_source_frame(at(ms), origin + ms * 1_000_000)
                .map_err(io::Error::other)
        };
        assert_eq!(
            retired.admit_at(30, at(0)).err(),
            Some("Replay has no live frame timeline yet")
        );
        source_frame(&retired, OLD_ORIGIN_NS, 0)?;
        assert_eq!(
            retired.admit_at(30, at(0)).err(),
            Some("Replay has no live frame timeline yet")
        );
        source_frame(&retired, OLD_ORIGIN_NS, 100)?;
        assert!(!replay_ring_ready(&retired)?);
        let old_read = retired.admit_at(30, at(100)).map_err(io::Error::other)?;
        let pending = |lease: &ReplayReadLease| -> Result<()> {
            let ticket = lease.ticket.as_ref().unwrap();
            let now = Instant::now();
            ticket
                .deadline
                .set(now + Duration::from_secs(u64::from(LIVE_SEGMENT_SECS) + 4))
                .unwrap();
            assert!(
                ticket
                    .proved_segments(&lease.ledger.state.lock().unwrap(), now)
                    .map_err(io::Error::other)?
                    .is_none()
            );
            Ok(())
        };
        pending(&old_read)?;

        // Capture exits before a first approved closed segment. Its late work
        // cannot warm the fresh ring, even with the same relative frame times.
        let ready = AtomicBool::new(false);
        latch_capture_fault(
            Some(&retired),
            &ready,
            true,
            "No first approved recording frame",
        );
        assert_eq!(
            old_read.wait_closed().err(),
            Some("No first approved recording frame")
        );
        drop(old_read);
        assert_eq!(retired.state.lock().unwrap().readers, 0);
        assert!(!replay_ring_ready(&live)?);
        let old_name = format!("{OLD}000000.ts");
        std::fs::write(dir.path().join(&old_name), b"synthetic retired segment")?;
        let old_row = format!("{old_name},0.000,2.000");
        assert!(retired.append_closed(&old_row).is_err());
        assert_eq!(live.append_closed(&old_row), Err("Foreign replay segment"));
        assert_eq!(
            live.admit_at(30, at(100)).err(),
            Some("Replay has no live frame timeline yet")
        );

        let close = |seq, start_ms, end_ms| {
            let name = format!("{NEW}{seq:06}.ts");
            std::fs::write(dir.path().join(&name), b"synthetic current segment")?;
            live.append_closed(&format!(
                "{name},{}.{:03},{}.{:03}",
                start_ms / 1000,
                start_ms % 1000,
                end_ms / 1000,
                end_ms % 1000
            ))
            .map_err(io::Error::other)
        };
        for ms in (0..=30_000).step_by(100) {
            source_frame(&live, NEW_ORIGIN_NS, ms)?;
            if ms > 0 && ms % 2000 == 0 {
                close(ms / 2000 - 1, ms - 2000, ms)?;
            }
        }
        assert!(replay_ring_ready(&live)?);
        source_frame(&live, NEW_ORIGIN_NS, 30_100)?;
        let a = live.admit_at(30, at(30_100)).map_err(io::Error::other)?;
        source_frame(&live, NEW_ORIGIN_NS, 30_200)?;
        let b = live.admit_at(30, at(30_200)).map_err(io::Error::other)?;
        assert_eq!((a.begin, a.end, b.begin, b.end), (100, 30_100, 200, 30_200));
        pending(&a)?;
        pending(&b)?;

        for ms in (30_300..=32_000).step_by(100) {
            source_frame(&live, NEW_ORIGIN_NS, ms)?;
        }
        close(15, 30_000, 32_000)?;
        let a_parts = a.wait_closed().map_err(io::Error::other)?;
        let b_parts = b.wait_closed().map_err(io::Error::other)?;
        assert_eq!(
            a_parts.iter().map(|p| p.seq).collect::<Vec<_>>(),
            (0..=15).collect::<Vec<_>>()
        );
        assert_eq!(
            b_parts.iter().map(|p| p.seq).collect::<Vec<_>>(),
            (0..=15).collect::<Vec<_>>()
        );
        let cuts_are_frozen = |read: &ReplayReadLease| {
            let coverage = &read.coverage.as_ref().unwrap().pts_ms;
            assert_eq!(coverage.len(), 300);
            assert_eq!((coverage[0], coverage[299]), (read.begin, read.end - 100));
        };
        cuts_are_frozen(&a);
        cuts_are_frozen(&b);
        let a_tail = a_parts.last().unwrap();
        let b_tail = b_parts.last().unwrap();
        assert_eq!(a_tail.path, dir.path().join(format!("{NEW}000015.ts")));
        assert_eq!(a_tail.path, b_tail.path);
        // Distinct admitted windows converge on this identical physical
        // tail. The export's pre-link failure drops only its own claim.
        let fail_before_link = || {
            let _claim = ReplaySegmentSave::claim(&live, a_tail.seq)?;
            assert_eq!(
                ReplaySegmentSave::claim(&live, b_tail.seq).err(),
                Some(REPLAY_SEGMENT_REQUESTED)
            );
            assert_eq!(
                live.admit_at(30, at(32_000)).err(),
                Some(REPLAY_SEGMENT_REQUESTED)
            );
            Err::<(), _>("synthetic export failed before link")
        };
        assert_eq!(
            fail_before_link(),
            Err("synthetic export failed before link")
        );
        drop(a);
        drop(b);
        assert_eq!(live.state.lock().unwrap().readers, 0);

        let retry = live.admit_at(30, at(32_000)).map_err(io::Error::other)?;
        assert_eq!((retry.begin, retry.end), (2000, 32_000));
        cuts_are_frozen(&retry);
        let retry_parts = retry.wait_closed().map_err(io::Error::other)?;
        assert_eq!(
            retry_parts.iter().map(|p| p.seq).collect::<Vec<_>>(),
            (1..=15).collect::<Vec<_>>()
        );
        let mut winner = ReplaySegmentSave::claim(&live, retry_parts.last().unwrap().seq)
            .map_err(io::Error::other)?;
        winner.mark_linked(); // state transition only; no publishing or encoder
        drop(winner);
        drop(retry);
        assert_eq!(
            live.admit_at(30, at(32_000)).err(),
            Some(REPLAY_SEGMENT_REQUESTED)
        );
        assert!(
            retired
                .state
                .lock()
                .unwrap()
                .saved_replay_segments
                .is_empty()
        );
        assert_eq!(live.state.lock().unwrap().readers, 0);
        Ok(())
    }

    #[test]
    fn ui_w22_iris_first_packet_evidence_fails_closed() {
        let good = "packet|pts=0|flags=K__\npacket|pts=37|flags=___\npacket|pts=112|flags=___\nstream|codec_name=h264|width=64|height=48|time_base=1/1000|extradata_size=38\n";
        assert!(probe_mux_evidence(good, 64, 48) && iris_h264_header(good));
        let header_only = good.replace("packet|pts=37|flags=___\npacket|pts=112|flags=___\n", "");
        assert!(iris_h264_header(&header_only));
        assert!(!probe_mux_evidence(&header_only, 64, 48));
        assert!(!probe_decode_evidence("#tb 0: 1/1000\n#dimensions 0: 64x48\n", 64, 48));
        for (key, bad) in [("K__", "___"), ("K__", "K_C"), ("pts=0", "pts=1"),
                           ("extradata_size=38", "extradata_size=7"), ("h264", "mpeg4")] {
            assert!(!iris_h264_header(&good.replace(key, bad)));
        }

        let mut status = MuxProgress::default();
        status.consume(b"frame=0\nprogress=continue\nfra").unwrap();
        assert!(!status.video_written);
        status.consume(b"me=1").unwrap();
        assert!(!status.video_written);
        status.consume(b"\nprogress=continue\n").unwrap();
        assert!(status.video_written);
        assert!(MuxProgress::default().consume(b"frame=N/A\n").is_err());
        assert!(MuxProgress::default().consume(&[b'X'; 513]).is_err());
    }

    // Structural synthetic blocks for the receipt parser, not claimed as
    // decoded pictures. The existing full codec matrix below also checks the
    // same receipt against real libx264->TS->Matroska output and decodes it.
    fn m29sh_avc_fixture(block_id: u32, number: u8, payload: &[u8], video_track: bool) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut header = Vec::new();
        element(&mut header, 0x4282, b"matroska");
        element(&mut bytes, EBML_HEADER, &header);
        bytes.extend_from_slice(&[0x18, 0x53, 0x80, 0x67, 0x01, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]);
        let mut audio = Vec::new();
        uint(&mut audio, 0xd7, 2);
        uint(&mut audio, 0x83, 2);
        element(&mut audio, 0x86, b"A_AAC");
        let mut tracks = Vec::new();
        element(&mut tracks, 0xae, &audio);
        if video_track {
            let mut video = Vec::new();
            uint(&mut video, 0xd7, 1);
            uint(&mut video, 0x83, 1);
            element(&mut video, 0x86, b"V_MPEG4/ISO/AVC");
            element(&mut video, 0x63a2, &[1, 0x64, 0, 0x1f, 0xff, 0xe1, 0]);
            element(&mut tracks, 0xae, &video);
        }
        element(&mut bytes, MKV_TRACKS, &tracks);
        let mut cluster = Vec::new();
        uint(&mut cluster, 0xe7, 0);
        if block_id != 0 {
            let mut block = vec![0x80 | number, 0, 0, 0x80];
            block.extend_from_slice(payload);
            if block_id == 0xa3 { element(&mut cluster, block_id, &block); }
            else {
                let mut group = Vec::new();
                element(&mut group, 0xa1, &block);
                element(&mut cluster, 0xa0, &group);
            }
        }
        element(&mut bytes, MKV_CLUSTER, &cluster);
        bytes
    }

    #[test]
    fn m29sh_iris_muxed_video_receipt_needs_complete_h264_picture() -> Result<()> {
        let vcl = [0, 0, 0, 2, 0x65, 0x80];
        let good = m29sh_avc_fixture(0xa3, 1, &vcl, true);
        for i in 0..good.len() {
            assert!(!iris_mkv_picture_prefix(&good[..i])?, "partial block at byte {i} is not a muxed picture");
        }
        assert!(iris_mkv_picture_prefix(&good)?);
        assert!(iris_mkv_picture_prefix(&m29sh_avc_fixture(0xa0, 1, &vcl, true))?);
        assert!(!iris_mkv_picture_prefix(&m29sh_avc_fixture(0, 1, &[], true))?);
        assert!(!iris_mkv_picture_prefix(&m29sh_avc_fixture(0xa3, 2, &vcl, true))?,
            "video-looking bytes in an audio block are not video");
        assert!(!iris_mkv_picture_prefix(&m29sh_avc_fixture(0xa3, 2, &vcl, false))?);
        let headers = [0, 0, 0, 2, 0x67, 0x80, 0, 0, 0, 2, 0x68, 0x80, 0, 0, 0, 2, 0x09, 0xf0];
        assert!(!iris_mkv_picture_prefix(&m29sh_avc_fixture(0xa3, 1, &headers, true))?);
        assert!(!iris_mkv_picture_prefix(&m29sh_avc_fixture(0xa3, 1, &[0, 0, 0, 1, 0x65], true))?);
        assert!(iris_mkv_picture_prefix(&m29sh_avc_fixture(0xa3, 1, &[0, 0, 0, 9, 0x65, 0x80], true)).is_err());
        assert!(iris_mkv_picture_prefix(&m29sh_avc_fixture(0xa3, 1, &[0, 0, 0, 2, 0xe5, 0x80], true)).is_err());
        assert!(iris_mkv_picture_prefix(b"not a Matroska output").is_err());
        Ok(())
    }

    #[test]
    fn m29sh_iris_zero_progress_requires_real_bound_video_and_successful_children() -> Result<()> {
        // Real pipe/child/finish path with deliberately zero progress,
        // synthetic immutable block fixture, no real capture or FFmpeg
        // version guessing. The unchanged codec matrix verifies real video.
        for (block, track, producer_exit, mux_exit, cancel, expected) in [
            (0xa3, 1, 0, 0, false, true),
            (0, 1, 0, 0, false, false),
            (0xa3, 2, 0, 0, false, false),
            (0xa3, 1, 1, 0, false, false),
            (0xa3, 1, 0, 1, false, false),
            (0xa3, 1, 0, 0, true, false),
        ] {
            let dir = tempfile::tempdir()?;
            let source = dir.path().join("synthetic-block.mkv");
            let output = dir.path().join("private-output.part");
            std::fs::write(&source, m29sh_avc_fixture(block, track, &[0, 0, 0, 2, 0x65, 0x80], true))?;
            let receipt = IrisMuxVideoReceipt::new(&output)?;
            let mut producer = std::process::Command::new("sh");
            producer.args(["-c", "printf x; exit \"$1\"", "synthetic-producer"])
                .arg(producer_exit.to_string()).stdin(Stdio::null()).stderr(Stdio::null());
            let mut mux = std::process::Command::new("sh");
            mux.args(["-c", "cat >/dev/null; cat \"$1\" > \"$2\"; printf 'frame=0\\nprogress=end\\n'; exit \"$3\"", "synthetic-mux"])
                .arg(&source).arg(&output).arg(mux_exit.to_string());
            let mut pair = EncodeChildren::spawn_managed(producer, Some(mux), OutputEvidence::Progress)?;
            pair.iris_video = Some(receipt);
            let result = pair.finish(Instant::now() + TIMEOUT, || if cancel { Err(cancelled()) } else { Ok(()) });
            if cancel {
                assert_eq!(result.unwrap_err().kind(), io::ErrorKind::Interrupted);
            } else {
                assert_eq!(result?, expected, "block={block:#x}, track={track}, producer_exit={producer_exit}, mux_exit={mux_exit}");
            }
            assert!(!pair.report.video_written, "zero FFmpeg progress remains separately tracked");
            assert_eq!(pair.iris_video.as_ref().unwrap().confirmed, expected);
            assert!(pair.video.try_wait()?.is_some() && pair.remux.as_mut().unwrap().try_wait()?.is_some());
        }
        Ok(())
    }

    #[test]
    fn m29sh_iris_live_zero_progress_waits_for_a_complete_video_block() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let initial = dir.path().join("synthetic-incomplete.mkv");
        let tail = dir.path().join("synthetic-tail");
        let output = dir.path().join("private-live.part");
        let picture = m29sh_avc_fixture(0xa3, 1, &[0, 0, 0, 2, 0x65, 0x80], true);
        let split = picture.len() - 1;
        std::fs::write(&initial, &picture[..split])?;
        std::fs::write(&tail, &picture[split..])?;
        let receipt = IrisMuxVideoReceipt::new(&output)?;
        let mut producer = std::process::Command::new("sh");
        producer.args(["-c", "cat", "synthetic-producer"]).stdin(Stdio::piped()).stderr(Stdio::null());
        let mut mux = std::process::Command::new("sh");
        mux.args(["-c", "cat \"$1\" > \"$2\"; printf 'frame=0\\nprogress=continue\\n'; IFS= read -r go || exit 1; cat \"$3\" >> \"$2\"; printf 'frame=0\\nprogress=continue\\n'; cat >/dev/null; printf 'frame=0\\nprogress=end\\n'", "synthetic-mux"])
            .arg(&initial).arg(&output).arg(&tail);
        let mut pair = EncodeChildren::spawn_managed(producer, Some(mux), OutputEvidence::Progress)?;
        pair.iris_video = Some(receipt);
        let until = Instant::now() + TIMEOUT;
        loop {
            assert!(!pair.live_ready()?, "partial leaf may not admit live video");
            if std::fs::metadata(&output).is_ok_and(|m| m.len() == split as u64) { break; }
            if Instant::now() >= until { return Err(io::ErrorKind::TimedOut.into()); }
            thread::sleep(TICK);
        }
        assert!(!pair.live_ready()?, "observed truncated block on disk must still be pending");
        pair.video.stdin.as_mut().ok_or(io::ErrorKind::BrokenPipe)?.write_all(b"complete\n")?;
        while !pair.live_ready()? {
            if Instant::now() >= until { return Err(io::ErrorKind::TimedOut.into()); }
            thread::sleep(TICK);
        }
        assert!(pair.iris_video.as_ref().unwrap().confirmed);
        assert!(!pair.report.video_written && pair.video.stdin.is_some(),
            "actual completed video receipt, not progress or EOF");
        assert!(pair.finish(Instant::now() + TIMEOUT, || Ok(()))?);
        assert!(pair.video.try_wait()?.unwrap().success() && pair.remux.as_mut().unwrap().try_wait()?.unwrap().success());
        Ok(())
    }

    #[test]
    fn m29sh_iris_output_receipt_rejects_preexisting_replaced_or_truncated_output() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let output = dir.path().join("private-output.part");
        let moved = dir.path().join("retired-output.part");
        let header_only = m29sh_avc_fixture(0, 1, &[], true);
        let picture = m29sh_avc_fixture(0xa3, 1, &[0, 0, 0, 2, 0x65, 0x80], true);
        let mut receipt = IrisMuxVideoReceipt::new(&output)?;
        std::fs::write(&output, &header_only)?;
        assert!(!receipt.inspect(false)?);
        std::fs::write(&output, &picture)?;
        assert!(receipt.inspect(false)?);
        // A previously admitted first packet cannot authorize a truncated
        // physical file at the finalization gate.
        std::fs::write(&output, &header_only)?;
        assert!(!receipt.inspect(true)?);
        assert!(IrisMuxVideoReceipt::new(&output).is_err());
        std::fs::rename(&output, &moved)?;
        std::fs::write(&output, &picture)?;
        assert!(receipt.inspect(true).is_err(), "a replacement inode is not the admitted output");
        let other = dir.path().join("symlink-output.part");
        std::os::unix::fs::symlink(&output, &other)?;
        assert!(IrisMuxVideoReceipt::new(&other).is_err());
        Ok(())
    }

    // This is an offline, software-only fixture, not verification of Iris on an
    // Odin. The transport, child lifecycle, remux, probe and decoder are shared
    // with production; the synthetic origin is exactly 0/37/112 ms.
    #[test]
    #[ignore = "requires local FFmpeg/FFprobe and libx264; no hardware, network, mic or desktop source"]
    fn ui_w22_iris_synthetic_ts_bridge_and_failed_peers() -> Result<()> {
        let ffmpeg = super::super::find_executable_in_path("ffmpeg")
            .ok_or_else(|| io::Error::other("fixture FFmpeg required"))?;
        let probe = super::super::find_executable_in_path("ffprobe")
            .ok_or_else(|| io::Error::other("fixture FFprobe required"))?;
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("fixture-raw.mkv");
        let pcm = dir.path().join("fixture-silence.mkv");
        let bad = dir.path().join("fixture-invalid.mkv");
        let layout = Spec { format: XR24, width: 64, height: 48, stride: 64 * 4 };
        {
            let mut file = File::create(&video)?;
            file.write_all(&packet_header(Some(layout))?)?;
            for (pts, bgra) in PROBE_PTS_MS.into_iter().zip([32u8, 128, 224]) {
                let pixels = vec![bgra; layout.size()?];
                file.write_all(&packet_prefix(pts, pixels.len()))?;
                file.write_all(&pixels)?;
            }
            let mut audio = File::create(&pcm)?;
            audio.write_all(&packet_header(None)?)?;
            let silence = [0; 960 * 4]; // 20 ms at 48 kHz, stereo s16
            for pts in [37, 57, 77, 97] {
                audio.write_all(&packet_prefix(pts, silence.len()))?;
                audio.write_all(&silence)?;
            }
            std::fs::write(&bad, b"intentionally invalid standalone synthetic matroska")?;
        }

        let build_encoder = |src: &Path, with_audio: bool, iris_header_fix: bool,
                             stderr: Stdio| -> std::process::Command {
            let mut encoder = media_command(&ffmpeg);
            encoder.args(["-hide_banner", "-loglevel", "error", "-xerror", "-nostdin", "-n", "-copyts",
                "-protocol_whitelist", "file", "-f", "matroska", "-i"]).arg(src);
            if with_audio {
                encoder.args(["-protocol_whitelist", "file", "-f", "matroska", "-i"]).arg(&pcm)
                    .args(["-map", "0:v:0", "-map", "1:a:0", "-c:a", "aac", "-b:a", "160k"]);
            } else { encoder.args(["-map", "0:v:0", "-an"]); }
            encoder.args(video_encoding_args(VideoEncoder::X264, native(RecordingQuality::Medium)));
            if iris_header_fix { encoder.args(["-bsf:v", IRIS_FIRST_HEADER_SETTS]); }
            encoder.args(iris_ts_output_args(with_audio)).stdin(Stdio::null()).stderr(stderr);
            encoder
        };

        // Combined libx264 access units have no duplicate header packet. The
        // Iris filter must not disturb their pictures, timestamps or AAC phase.
        for with_audio in [false, true] {
            let mut unfiltered = None;
            for iris_header_fix in [false, true] {
                let combo = format!("with_audio={with_audio}, iris_header_fix={iris_header_fix}");
                let output = dir.path().join(match (with_audio, iris_header_fix) {
                    (false, false) => "video-only.part",
                    (false, true) => "video-only-with-bsf.part",
                    (true, false) => "with-audio.part",
                    (true, true) => "with-audio-with-bsf.part",
                });
                let enc_err = tempfile::tempfile()?;
                let remux_err = tempfile::tempfile()?;
                let encoder = build_encoder(
                    &video,
                    with_audio,
                    iris_header_fix,
                    Stdio::from(enc_err.try_clone()?),
                );
                let mut pair = EncodeChildren::spawn_with_remux_stderr(
                    encoder,
                    &ffmpeg,
                    (&output, with_audio),
                    Stdio::from(remux_err.try_clone()?),
                )?;
                let finish_result = pair.finish(Instant::now() + TIMEOUT, || Ok(()));
                if !matches!(finish_result, Ok(true)) {
                    let video_status = pair.video.try_wait().ok().flatten();
                    let remux_status = pair.remux.as_mut().and_then(|c| c.try_wait().ok().flatten());
                    let output_len = std::fs::metadata(&output).ok().map(|m| m.len());
                    let progress = String::from_utf8_lossy(&pair.report.observed);
                    panic!(
                        "stage=bridge_finish ({combo}) failed: result={finish_result:?}, \
                         video={video_status:?}, remux={remux_status:?}, video_written={}, \
                         muxed_picture_receipt={}, output_len={output_len:?}, progress={progress:?}, \
                         encoder_stderr={:?}, remux_stderr={:?}",
                        pair.report.video_written,
                        pair.iris_video.as_ref().is_some_and(|receipt| receipt.confirmed),
                        read_bounded_stderr(&enc_err),
                        read_bounded_stderr(&remux_err),
                    );
                }
                assert!(
                    pair.video.try_wait()?.unwrap().success(),
                    "stage=bridge_video_status ({combo}) encoder_stderr={:?}",
                    read_bounded_stderr(&enc_err),
                );
                assert!(
                    pair.remux.as_mut().unwrap().try_wait()?.unwrap().success(),
                    "stage=bridge_remux_status ({combo}) remux_stderr={:?}",
                    read_bounded_stderr(&remux_err),
                );
                // Prove the independent receipt on the actual output for all
                // four combinations even on FFmpeg versions with frame=3.
                assert!(pair.iris_video.as_mut().unwrap().inspect(true)?,
                    "missing muxed H264 VCL receipt, audio={with_audio}, setts={iris_header_fix}");
                let stop = AtomicBool::new(false);
                let gate = ProbeGate { stop: &stop, allowed: &|| true, until: Instant::now() + STARTUP };
                let (report, inspect_status, inspect_err) =
                    probe_report_diag(&mut iris_probe_inspection(&probe, &output), &gate)?;
                let report = report.unwrap_or_else(|| panic!(
                    "stage=probe_inspection ({combo}) returned None: status={inspect_status:?}, \
                     stderr={inspect_err:?}, encoder_stderr={:?}, remux_stderr={:?}",
                    read_bounded_stderr(&enc_err),
                    read_bounded_stderr(&remux_err),
                ));
                assert!(
                    probe_mux_evidence(&report, 64, 48) && iris_h264_header(&report),
                    "stage=probe_inspection ({combo}, stderr={inspect_err:?}): {report}",
                );
                let mut decode = probe_decode_command(&ffmpeg, &output, VideoEncoder::V4l2, ProbeDecoder::Software);
                let (decode, decode_status, decode_err) = probe_report_diag(&mut decode, &gate)?;
                let decode = decode.unwrap_or_else(|| panic!(
                    "stage=software_decode ({combo}) returned None: status={decode_status:?}, \
                     stderr={decode_err:?}",
                ));
                assert!(
                    probe_decode_evidence(&decode, 64, 48),
                    "stage=software_decode ({combo}, stderr={decode_err:?}): {decode}",
                );
                let hashes: std::collections::HashSet<_> = decode.lines().filter(|row| !row.starts_with('#'))
                    .filter_map(|row| row.rsplit(',').next()).map(str::trim).collect();
                assert_eq!(
                    hashes.len(),
                    PROBE_PTS_MS.len(),
                    "stage=software_decode_hashes ({combo}): {decode}",
                );
                let mut audio = media_command(&probe);
                audio.args(["-v", "error", "-protocol_whitelist", "file", "-f", "matroska",
                    "-select_streams", "a:0", "-show_entries", "packet=pts", "-of", "csv=p=0"])
                    .arg(&output);
                let (report, audio_status, audio_err) = probe_report_diag(&mut audio, &gate)?;
                if with_audio {
                    let report = report.unwrap_or_else(|| panic!(
                        "stage=audio_probe ({combo}) returned None: status={audio_status:?}, \
                         stderr={audio_err:?}",
                    ));
                    let pts: Vec<i64> = report.lines().map(|line| line.parse().unwrap()).collect();
                    // AAC priming is ~21 ms before the synthetic 37 ms first PCM
                    // timestamp, not a second independently zeroed audio clock.
                    assert!(
                        pts.len() >= 2 && (14..=18).contains(&pts[0]),
                        "stage=audio_probe_origin ({combo}, stderr={audio_err:?}): {report}",
                    );
                    assert!(
                        pts.windows(2).all(|p| (21..=22).contains(&(p[1] - p[0]))),
                        "stage=audio_probe_cadence ({combo}, stderr={audio_err:?}): {report}",
                    );
                } else {
                    assert!(
                        report.is_none(),
                        "stage=audio_probe_absent ({combo}, status={audio_status:?}, \
                         stderr={audio_err:?}): {report:?}",
                    );
                }
                if iris_header_fix {
                    assert_eq!(
                        unfiltered.as_deref(),
                        Some(decode.as_str()),
                        "stage=setts_parity ({combo})",
                    );
                } else {
                    unfiltered = Some(decode);
                }
            }
        }

        for (src, expected_audio, cancel, name) in [
            (&bad, false, false, "invalid.part"),
            (&video, true, false, "missing-required-audio.part"),
            (&video, false, true, "cancelled.part"),
        ] {
            let combo = format!("peer={name}, expected_audio={expected_audio}, cancel={cancel}");
            let output = dir.path().join(name);
            let enc_err = tempfile::tempfile()?;
            let remux_err = tempfile::tempfile()?;
            let encoder = build_encoder(src, false, true, Stdio::from(enc_err.try_clone()?));
            let mut pair = EncodeChildren::spawn_with_remux_stderr(
                encoder,
                &ffmpeg,
                (&output, expected_audio),
                Stdio::from(remux_err.try_clone()?),
            )?;
            let result = pair.finish(Instant::now() + TIMEOUT, || {
                if cancel { Err(cancelled()) } else { Ok(()) }
            });
            let diag = |pair: &mut EncodeChildren| -> String {
                format!(
                    "stage=failed_peer ({combo}), video={:?}, remux={:?}, video_written={}, \
                     progress={:?}, encoder_stderr={:?}, remux_stderr={:?}",
                    pair.video.try_wait().ok().flatten(),
                    pair.remux.as_mut().and_then(|c| c.try_wait().ok().flatten()),
                    pair.report.video_written,
                    String::from_utf8_lossy(&pair.report.observed),
                    read_bounded_stderr(&enc_err),
                    read_bounded_stderr(&remux_err),
                )
            };
            if cancel {
                match result {
                    Err(err) => assert_eq!(err.kind(), io::ErrorKind::Interrupted, "{}", diag(&mut pair)),
                    Ok(ok) => panic!("expected Interrupted, got Ok({ok}); {}", diag(&mut pair)),
                }
            } else {
                match result {
                    Ok(ok) => assert!(!ok, "{}", diag(&mut pair)),
                    Err(err) => panic!("unexpected err {err:?}; {}", diag(&mut pair)),
                }
            }
            assert!(pair.video.try_wait()?.is_some(), "stage=failed_peer_reap_video ({combo})");
            assert!(pair.remux.as_mut().unwrap().try_wait()?.is_some(), "stage=failed_peer_reap_remux ({combo})");
            assert!(
                capture_end(Ok(()), false, pair.report.video_written, false).is_err(),
                "stage=failed_peer_capture_end ({combo})",
            );
        }
        Ok(())
    }

    #[test]
    fn w52_surface_rotation_fake_ffmpeg_ring_preserves_only_the_bound_30s() -> Result<()> {
        // Same shell-backed child/receipt boundary as the Iris abort fixture.
        // Opaque synthetic blocks, not decodable media. No device or codec.
        // Match RecordingManager's ring_<numeric session>_<six-digit index>.ts
        // contract exactly. A named fixture session is rejected by the real
        // concat/receipt basename guard before checking any source timestamps.
        const PREFIX: &str = "ring_1700000000_";
        let fake = r#"
set -eu
i=0
while [ "$i" -lt 15 ]; do
  name=$(printf '%s%06d.ts' "$2" "$i")
  dd bs=1 count=320 of="$1/$name" 2>/dev/null
  i=$((i + 1))
done
dd bs=1 count=16 of=/dev/null 2>/dev/null
IFS= read -r ready
[ "$ready" = "close" ]
i=0
while [ "$i" -lt 15 ]; do
  printf '%s%06d.ts,%d.000000,%d.000000\n' "$2" "$i" "$((i * 2))" "$(((i + 1) * 2))"
  i=$((i + 1))
done
cat >/dev/null
"#;
        for lost in [false, true] {
            let dir = tempfile::tempdir()?;
            let ledger = Arc::new(ReplayLedger::new(dir.path().to_owned(), PREFIX.into()));
            let mut cmd = media_command(Path::new("/bin/sh"));
            cmd.args(["-c", fake, "--"]).arg(dir.path()).arg(PREFIX)
                .stdin(Stdio::piped()).stderr(Stdio::null());
            let mut children = EncodeChildren::spawn_managed(cmd, None, OutputEvidence::SegmentReceipts)?;
            let pipe = children.take_receipt_pipe()?;
            let read = ledger.clone();
            let reader = thread::spawn(move || read_segment_receipts(pipe, &read));
            let mut encoder = Encoder { children, finalized: None, receipts: Some(reader), replay: Some(ledger.clone()) };
            assert!(!replay_ring_ready(&ledger)?); // source/process alone is not a close receipt
            let out = encoder.children.video.stdin.as_mut().unwrap();
            let baseline = Spec { format: XR24, width: 2, height: 2, stride: 8 };
            let pts0 = 1_000_000_000;
            let mut order = FrameOrder::default();
            // Probe metadata is released; its pixels are never the first encoded frame.
            order.admitted_size(None, baseline, (7, 1, 1, pts0 - 100_000_000))?;
            let mut expected = Vec::new();
            let mut at = Instant::now();
            for i in 0..=300u64 {
                let rotated = i >= 150;
                let spec = Spec { stride: if rotated { 12 } else { 8 }, ..baseline };
                let corners = if rotated { [4u8, 3, 2, 1] } else { [1u8, 2, 3, 4] };
                let pts = pts0 + i * 100_000_000;
                let bytes = order.admitted_size(Some(baseline), spec, (7, i + 2, i + 2, pts))?;
                let mut surface = vec![0xfa; bytes]; // distinguish row padding from content
                for (k, tag) in corners.into_iter().enumerate() {
                    let offset = (k / 2) * spec.stride as usize + (k % 2) * 4;
                    surface[offset..offset + 4].fill(tag);
                    if i < 300 { expected.extend_from_slice(&[tag; 4]); }
                }
                for row in frame_payload_chunks(&surface, spec.stride as usize, spec.row()?)? {
                    out.write_all(row)?;
                }
                at = Instant::now();
                ledger.note_source_frame(at, pts).map_err(io::Error::other)?;
            }
            out.write_all(b"close\n")?;
            // Wait for the real CSV reader; do not race a 30s Save against
            // an unfinished synthetic mux or rely on fixed scheduling sleeps.
            let state = ledger.state.lock().unwrap();
            let (state, _) = ledger.changed.wait_timeout_while(state, Duration::from_secs(8),
                |s| s.next_seq < 15 && !s.ended && s.error.is_none()).unwrap();
            assert_eq!((state.error, state.next_seq), (None, 15));
            drop(state);
            assert!(replay_ring_ready(&ledger)?);
            // Freeze before EOF; the last sample is the excluded half-open edge.
            let read = ledger.admit_at(30, at).map_err(io::Error::other)?;
            assert_eq!((read.begin, read.end), (0, 30_000));
            if lost {
                let err = order.admitted_size(Some(baseline), baseline, (8, 303, 303, pts0 + 30_100_000_000)).unwrap_err();
                let result = capture_stream_result(Err(err), true, true, StreamStatus::Lost);
                latch_capture_fault(Some(&ledger), &AtomicBool::new(true), !clean_capture_stop(&result, true), "synthetic replacement");
                encoder.abort();
                assert!(read.wait_closed().is_err());
                assert!(capture_end(result, true, true, true).is_err());
            } else {
                let segments = read.wait_closed().map_err(io::Error::other)?;
                assert_eq!(segments.len(), 15);
                let mut saved = Vec::new();
                for (index, segment) in segments.into_iter().enumerate() {
                    let index = index as u64;
                    assert_eq!(segment.seq, index);
                    assert_eq!((segment.start_ms, segment.end_ms), (index * 2000, (index + 1) * 2000));
                    assert_eq!(segment.path, dir.path().join(format!("{PREFIX}{index:06}.ts")));
                    saved.extend_from_slice(&std::fs::read(segment.path)?);
                }
                assert_eq!(saved, expected); // first frame, row order, padding, and excluded tail
                let stop = capture_stream_result(Err(cancelled()), true, true, StreamStatus::Occluded);
                capture_end(stop, true, true, encoder.finish(|| Ok(())))?;
            }
            assert!(encoder.children.video.try_wait()?.is_some());
            assert!(encoder.receipts.is_none());
        }
        Ok(())
    }

    #[test]
    fn w52_ring_close_reader_rejects_non_numeric_and_foreign_session() -> Result<()> {
        // Equal CSV shape/timing cannot authorize a nonnumeric or foreign
        // session basename. Neither case is accepted/readied or published.
        let dir = tempfile::tempdir()?;
        for (prefix, name, error) in [
            ("ring_syn_", "ring_syn_000000.ts", "Invalid replay segment receipt"),
            ("ring_1700000000_", "ring_1700000001_000000.ts", "Foreign replay segment"),
        ] {
            // A real, non-empty synthetic file does not confer ownership.
            std::fs::write(dir.path().join(name), [0u8; 320])?;
            let ledger = ReplayLedger::new(dir.path().to_owned(), prefix.into());
            let now = Instant::now();
            for i in 0..=20u64 {
                ledger.note_source_frame(now, 1_000_000_000 + i * 100_000_000).map_err(io::Error::other)?;
            }
            let csv = format!("{name},0.000000,2.000000\n");
            read_segment_receipts(csv.as_bytes(), &ledger);
            {
                let state = ledger.state.lock().unwrap();
                assert_eq!((state.error, state.next_seq), (Some(error), 0));
                assert!(state.closed.is_empty());
            }
            assert!(replay_ring_ready(&ledger).is_err());
        }
        Ok(())
    }

    #[test]
    fn ui_w22_iris_ring_csv_is_single_owner_and_abort_reaps_both() -> Result<()> {
        let sh=Path::new("/bin/sh");
        let mut video=media_command(sh);
        video.args(["-c","exec sleep 30"]).stdin(Stdio::piped()).stderr(Stdio::null());
        let mut mux=media_command(sh);
        mux.args(["-c","exec sleep 30"]);
        let mut children=EncodeChildren::spawn_managed(video,Some(mux),OutputEvidence::SegmentReceipts)?;
        let stdout=children.take_receipt_pipe()?;
        assert!(children.take_receipt_pipe().is_err());
        assert!(!children.live_ready()?); // process status is not a close receipt
        assert!(children.read_report().is_ok()); // no progress reader on CSV
        children.abort();
        drop(stdout);
        assert!(children.video.try_wait()?.is_some());
        assert!(children.remux.as_mut().unwrap().try_wait()?.is_some());
        Ok(())
    }

    #[test]
    fn w53_iris_ring_receipt_requires_numeric_session_prefix() -> Result<()> {
        // Match RecordingManager's ring_<numeric session>_<six-digit index>.ts
        // contract: a bare "ring_" receipt fails validation and closes the
        // source timeline, whereas a numeric session prefix admits live closed
        // segments while source frames continue arriving.
        let dir = tempfile::tempdir()?;
        let now = Instant::now();

        let bad_name = "ring_000000.ts";
        std::fs::write(dir.path().join(bad_name), [0u8; 320])?;
        let bad = ReplayLedger::new(dir.path().to_owned(), "ring_".into());
        for i in 0..=60u64 {
            let ms = i * 1000 / u64::from(FPS);
            bad.note_source_frame(now, 1_000_000_000 + ms * 1_000_000).map_err(io::Error::other)?;
        }
        let bad_csv = format!("{bad_name},0.000000,2.000000\n");
        read_segment_receipts(bad_csv.as_bytes(), &bad);
        {
            let state = bad.state.lock().unwrap();
            assert_eq!((state.error, state.ended, state.next_seq), (Some("Invalid replay segment receipt"), true, 0));
            assert!(state.closed.is_empty());
        }
        assert_eq!(
            bad.note_source_frame(now, 1_000_000_000 + 2_033_000_000),
            Err("Replay segment timeline closed"),
        );
        assert!(replay_ring_ready(&bad).is_err());

        const PREFIX: &str = "ring_1700000000_";
        let good_name = format!("{PREFIX}000000.ts");
        std::fs::write(dir.path().join(&good_name), [0u8; 320])?;
        let good = ReplayLedger::new(dir.path().to_owned(), PREFIX.into());
        for i in 0..=60u64 {
            let ms = i * 1000 / u64::from(FPS);
            good.note_source_frame(now, 1_000_000_000 + ms * 1_000_000).map_err(io::Error::other)?;
        }
        good.append_closed(&format!("{good_name},0.000000,2.000000")).map_err(io::Error::other)?;
        assert!(replay_ring_ready(&good)?);
        {
            let state = good.state.lock().unwrap();
            assert_eq!((state.error, state.ended, state.next_seq, state.closed.len()), (None, false, 1, 1));
        }
        good.note_source_frame(now, 1_000_000_000 + 2_033_000_000).map_err(io::Error::other)?;
        Ok(())
    }

    #[test]
    fn w53_m42v_replay_receipts_keep_original_cut_and_rebuild_thirty_seconds() -> Result<()> {
        struct ReceiptStream<F>(F);
        impl<F: FnMut(&mut [u8]) -> Result<usize>> Read for ReceiptStream<F> {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
                (self.0)(buf)
            }
        }

        const PREFIX: &str = "ring_1700000042_";
        const ORIGIN_NS: u64 = 1_000_000_000;
        let dir = tempfile::tempdir()?;
        let ledger = Arc::new(ReplayLedger::new(dir.path().to_owned(), PREFIX.into()));
        // A visible file is not proof it has closed. Use only synthetic bytes.
        for seq in 0..=31 {
            std::fs::write(dir.path().join(format!("{PREFIX}{seq:06}.ts")), [0u8; 320])?;
        }
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut next_ms = 0;
        let mut feed = |end| -> Result<()> {
            for ms in (next_ms..=end).step_by(100) {
                ledger.note_source_frame(at(ms), ORIGIN_NS + ms * 1_000_000)
                    .map_err(io::Error::other)?;
            }
            next_ms = end + 100;
            Ok(())
        };
        let closed_ms = || super::super::current_recently_closed_replay_ms(&ledger.state.lock().unwrap());
        let check_pending = |read: &super::super::ReplayReadLease| -> Result<()> {
            let ticket = read.ticket.as_ref().unwrap();
            let check = Instant::now();
            // Inspect the proof directly, without sleeping or moving the cut.
            ticket.deadline.set(check + Duration::from_secs(u64::from(LIVE_SEGMENT_SECS) + 4)).unwrap();
            assert!(ticket.proved_segments(&ledger.state.lock().unwrap(), check)
                .map_err(io::Error::other)?.is_none());
            Ok(())
        };
        let check_cut = |read: &super::super::ReplayReadLease, first_start, expected| {
            assert_eq!(super::super::replay_export_cut(
                read.coverage.as_ref().unwrap(), read.begin, read.end, first_start, false), Some(expected));
        };
        let mut seq = 0;
        let (mut pending_gap, mut pending_full) = (None, None);
        let mut stream = |buf: &mut [u8]| -> Result<usize> {
            match seq {
                0 => {
                    feed(1000)?;
                    assert!(!replay_ring_ready(&ledger)?);
                    assert_eq!(closed_ms(), 0);
                }
                1 => {
                    assert!(replay_ring_ready(&ledger)?);
                    assert_eq!(closed_ms(), 1000);
                    let short = ledger.admit_at(30, at(1000)).map_err(io::Error::other)?;
                    let parts = short.wait_closed().map_err(io::Error::other)?;
                    assert_eq!((short.begin, short.end, parts.len(), parts[0].seq), (0, 1000, 1, 0));
                }
                16 => {
                    assert_eq!(closed_ms(), 30_000);
                    feed(31_100)?;
                    let waiting = ledger.admit_at(30, at(31_100)).map_err(io::Error::other)?;
                    assert_eq!((waiting.begin, waiting.end), (1100, 31_100));
                    check_pending(&waiting)?;
                    pending_gap = Some(waiting);
                }
                17 => {
                    // A tolerated 10 ms CSV jump still cannot bridge the gap,
                    // extend the ticket, or silently turn it into a short clip.
                    let rejected = pending_gap.take().unwrap();
                    assert_eq!(rejected.wait_closed().err(), Some("Requested replay interval contains a gap"));
                    assert_eq!((rejected.begin, rejected.end), (1100, 31_100));
                    assert_eq!(closed_ms(), 1990);
                }
                31 => {
                    assert_eq!(closed_ms(), 29_990);
                    let short = ledger.admit_at(30, at(61_000)).map_err(io::Error::other)?;
                    let parts = short.wait_closed().map_err(io::Error::other)?;
                    assert_eq!((short.begin, short.end, parts[0].seq), (31_010, 61_000, 16));
                    check_cut(&short, parts[0].start_ms, (0, 29_990));
                    feed(62_500)?;
                    assert_eq!(closed_ms(), 29_990);
                    let waiting = ledger.admit_at(30, at(62_500)).map_err(io::Error::other)?;
                    check_pending(&waiting)?;
                    pending_full = Some(waiting);
                }
                32 => {
                    assert_eq!(closed_ms(), 30_000);
                    let recovered = pending_full.take().unwrap();
                    assert_eq!((recovered.begin, recovered.end), (32_500, 62_500));
                    let parts = recovered.wait_closed().map_err(io::Error::other)?;
                    assert_eq!(parts.iter().map(|p| p.seq).collect::<Vec<_>>(), (16..=31).collect::<Vec<_>>());
                    check_cut(&recovered, parts[0].start_ms, (1490, 30_000));
                    assert_eq!(recovered.wait_closed_while(&|| false).err(),
                        Some("Recording publication authorization revoked"));
                    return Ok(0);
                }
                _ => {}
            }
            let (start, end) = if seq == 0 {
                (0, 1000)
            } else {
                let start = 1000 + 2000 * (seq - 1);
                (if seq == 16 { start + 10 } else { start }, start + 2000)
            };
            feed(end)?;
            let receipt = format!("{PREFIX}{seq:06}.ts,{}.{:03},{}.{:03}\n",
                start / 1000, start % 1000, end / 1000, end % 1000);
            seq += 1;
            buf[..receipt.len()].copy_from_slice(receipt.as_bytes());
            Ok(receipt.len())
        };
        read_segment_receipts(ReceiptStream(&mut stream), &ledger);
        let state = ledger.state.lock().unwrap();
        assert_eq!((seq, state.next_seq, state.ended, state.error), (32, 32, true, None));
        Ok(())
    }
    #[test]
    fn w53_m43v_chunked_ring_receipts_keep_exact_segment_cut() -> Result<()> {
        struct Chunks<F>(F);
        impl<F: FnMut(&mut [u8]) -> Result<usize>> Read for Chunks<F> {
            fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
                (self.0)(buf)
            }
        }

        const PREFIX: &str = "ring_1700000061_";
        const ORIGIN: u64 = 1_000_000_000;
        let dir = tempfile::tempdir()?;
        let ledger = Arc::new(ReplayLedger::new(dir.path().to_owned(), PREFIX.into()));
        for seq in 0..=16 {
            // An existing file is not a closed/keyframe-validated segment.
            std::fs::write(dir.path().join(format!("{PREFIX}{seq:06}.ts")), [0; 320])?;
        }
        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let (mut next, mut previous) = (0, None);
        let mut feed = |end| -> Result<()> {
            for ms in (next..=end).step_by(100) {
                let pts = ORIGIN + ms * 1_000_000;
                let actual = relative_pts(ORIGIN, pts, previous)?;
                assert_eq!(actual, ms);
                if previous.is_some() {
                    // A distinct compositor tick in the same quantized packet
                    // millisecond cannot enter the encoder or the ring ledger.
                    assert!(relative_pts(ORIGIN, pts + 1, Some(actual)).is_err());
                }
                ledger.note_source_frame(at(ms), pts).map_err(io::Error::other)?;
                previous = Some(actual);
            }
            next = end + 100;
            Ok(())
        };
        let mut read_step = 0;
        let mut pending = None;
        let mut read = |buf: &mut [u8]| -> Result<usize> {
            let step = read_step;
            read_step += 1;
            let chunk = match step {
                0 => {
                    feed(2_000)?;
                    format!("{PREFIX}000000.ts,0.000,1.999")
                }
                1 => {
                    assert!(!replay_ring_ready(&ledger)?);
                    assert_eq!(ledger.state.lock().unwrap().next_seq, 0);
                    return Err(io::ErrorKind::Interrupted.into());
                }
                2 => {
                    assert!(!replay_ring_ready(&ledger)?);
                    "\r\n".into()
                }
                3..=17 => {
                    let seq = step - 2;
                    if seq == 1 {
                        assert!(replay_ring_ready(&ledger)?);
                        assert_eq!(super::super::proved_closed_replay_end(
                            &ledger.state.lock().unwrap()), Some(2_000));
                        let short = ledger.admit_at(30, at(2_000)).map_err(io::Error::other)?;
                        let spans = short.wait_closed().map_err(io::Error::other)?;
                        assert_eq!((short.begin, short.end, spans.len(), spans[0].seq),
                            (0, 2_000, 1, 0));
                        assert_eq!(super::super::replay_export_cut(
                            short.coverage.as_ref().unwrap(), short.begin, short.end,
                            spans[0].start_ms, false), Some((0, 2_000)));
                    }
                    feed(2_000 * (seq + 1))?;
                    format!("{PREFIX}{seq:06}.ts,{start}.000,{last}.999\r\n",
                        start = 2 * seq, last = 2 * seq + 1)
                }
                18 => {
                    let full = ledger.admit_at(99, at(32_000)).map_err(io::Error::other)?;
                    let spans = full.wait_closed().map_err(io::Error::other)?;
                    let coverage = full.coverage.as_ref().unwrap();
                    assert_eq!((full.begin, full.end), (2_000, 32_000));
                    assert_eq!(spans.iter().map(|s| s.seq).collect::<Vec<_>>(),
                        (1..=15).collect::<Vec<_>>());
                    assert_eq!((coverage.pts_ms.first().copied(), coverage.pts_ms.last().copied()),
                        (Some(2_000), Some(31_900)));
                    assert_eq!(super::super::replay_export_cut(
                        coverage, full.begin, full.end, spans[0].start_ms, false),
                        Some((0, 30_000)));

                    feed(32_100)?;
                    let later = ledger.admit_at(30, at(32_100)).map_err(io::Error::other)?;
                    assert_eq!((later.begin, later.end), (2_100, 32_100));
                    pending = Some(later);
                    // Without its line terminator, even a fully populated
                    // row cannot make the new cut saveable.
                    format!("{PREFIX}000016.ts,32.000,32.100")
                }
                19 => {
                    let state = ledger.state.lock().unwrap();
                    assert_eq!((state.next_seq, state.last_end), (16, Some(31_999)));
                    return Ok(0);
                }
                _ => unreachable!(),
            };
            buf[..chunk.len()].copy_from_slice(chunk.as_bytes());
            Ok(chunk.len())
        };
        read_segment_receipts(Chunks(&mut read), &ledger);
        assert_eq!(read_step, 20);
        assert_eq!(pending.unwrap().wait_closed().err(),
            Some("Incomplete replay segment close receipt"));
        assert!(replay_ring_ready(&ledger).is_err());
        let state = ledger.state.lock().unwrap();
        assert_eq!((state.ended, state.next_seq, state.last_end), (true, 16, Some(31_999)));
        Ok(())
    }

    // Software-only synthetic source; exercise the actual managed Ring route
    // (including EOF-independent CSV) without access to Iris or real content.
    #[test]
    #[ignore = "requires local FFmpeg and libx264; no device, live media or network"]
    fn ui_w22_iris_ring_synthetic_transport_closes_while_input_is_open() -> Result<()> {
        const PREFIX: &str = "ring_1700000000_";
        let ffmpeg=super::super::find_executable_in_path("ffmpeg")
            .ok_or_else(||io::Error::other("fixture FFmpeg required"))?;
        let dir=tempfile::tempdir()?;
        let layout=Spec{format:XR24,width:64,height:48,stride:64*4};
        let output=dir.path().join(format!("{PREFIX}%06d.ts"));
        let ledger=Arc::new(ReplayLedger::new(dir.path().to_owned(),PREFIX.into()));
        let target=Target::Ring(output.clone(),ledger.clone());
        let mut args=ffmpeg_args(layout,VideoEncoder::V4l2,native(RecordingQuality::Medium),&target,false)?;
        let hw=video_encoding_args(VideoEncoder::V4l2,native(RecordingQuality::Medium));
        let at=args.windows(hw.len()).position(|v|v==hw.as_slice()).unwrap();
        let mut sw=video_encoding_args(VideoEncoder::X264,native(RecordingQuality::Medium));
        sw.extend(["-bsf:v",IRIS_FIRST_HEADER_SETTS].into_iter().map(std::ffi::OsString::from));
        args.splice(at..at+hw.len(),sw); // only replace encoder, never output route
        let enc_err = tempfile::tempfile()?;
        let remux_err = tempfile::tempfile()?;
        let mut command=media_command(&ffmpeg);
        command.args(args).stdin(Stdio::piped()).stderr(Stdio::from(enc_err.try_clone()?));
        let mut children=EncodeChildren::spawn_ring_with_remux_stderr(
            command,
            &ffmpeg,
            &output,
            false,
            Stdio::from(remux_err.try_clone()?),
        )?;
        let stdout=children.take_receipt_pipe()?;
        assert!(children.take_receipt_pipe().is_err());
        let copy=ledger.clone();
        let receipt=thread::Builder::new().spawn(move||read_segment_receipts(stdout,&copy))?;
        let mut encoder=Encoder{children,finalized:None,receipts:Some(receipt),replay:Some(ledger.clone())};
        assert!(!replay_ring_ready(&ledger)?);
        let stop=AtomicBool::new(false);
        let until=Instant::now()+STARTUP;
        let header=packet_header(Some(layout))?;
        let mut pixels=vec![128u8;layout.size()?];
        for index in 0u64..216 {
            let ms=index*1000/u64::from(FPS);
            pixels[0]=(index%251) as u8;
            let write_res: Result<()> = (|| {
                let input=encoder.children.video.stdin.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
                let fd=input.as_raw_fd();
                set_nonblock(fd)?;
                let mut send=|mut bytes:&[u8]|->Result<()> {
                    while !bytes.is_empty(){
                        check(&stop,until)?;
                        match input.write(bytes){
                            Ok(0)=>return Err(io::ErrorKind::WriteZero.into()),
                            Ok(n)=>bytes=&bytes[n..],
                            Err(e) if e.kind()==io::ErrorKind::Interrupted=>continue,
                            Err(e) if e.kind()==io::ErrorKind::WouldBlock=>{poll(fd,libc::POLLOUT)?;},
                            Err(e)=>return Err(e),
                        }
                    }
                    Ok(())
                };
                if index==0{send(&header)?;}
                send(&packet_prefix(ms,pixels.len()))?;
                send(&pixels)?;
                Ok(())
            })();
            if let Err(err) = write_res {
                let video_status = encoder.children.video.try_wait().ok().flatten();
                let remux_status = encoder.children.remux.as_mut().and_then(|c| c.try_wait().ok().flatten());
                panic!(
                    "stage=ring_stdin_write (prefix={PREFIX}, index={index}, ms={ms}) \
                     failed: err={err:?}, video={video_status:?}, remux={remux_status:?}, \
                     encoder_stderr={:?}, remux_stderr={:?}",
                    read_bounded_stderr(&enc_err),
                    read_bounded_stderr(&remux_err),
                );
            }
            if let Err(err) = ledger.note_source_frame(Instant::now(),1_000_000_000+ms*1_000_000) {
                let (ledger_err, ended, next_seq) = {
                    let s = ledger.state.lock().unwrap();
                    (s.error, s.ended, s.next_seq)
                };
                let video_status = encoder.children.video.try_wait().ok().flatten();
                let remux_status = encoder.children.remux.as_mut().and_then(|c| c.try_wait().ok().flatten());
                panic!(
                    "stage=ring_note_source_frame (prefix={PREFIX}, index={index}, ms={ms}) \
                     failed: err={err}, video={video_status:?}, remux={remux_status:?}, \
                     ledger_error={ledger_err:?}, ended={ended}, next_seq={next_seq}, \
                     encoder_stderr={:?}, remux_stderr={:?}",
                    read_bounded_stderr(&enc_err),
                    read_bounded_stderr(&remux_err),
                );
            }
            // Hold stdin open at nearly 4s. A broken segment-at-EOF-only
            // pipeline cannot satisfy this gate.
            if index==119 {
                loop {
                    match encoder.live_ready() {
                        Ok(true) => break,
                        Ok(false) => {
                            if let Err(err) = check(&stop, until) {
                                let video_status = encoder.children.video.try_wait().ok().flatten();
                                let remux_status = encoder.children.remux.as_mut().and_then(|c| c.try_wait().ok().flatten());
                                panic!(
                                    "stage=ring_live_ready_timeout (prefix={PREFIX}, index={index}) \
                                     failed: err={err:?}, video={video_status:?}, remux={remux_status:?}, \
                                     encoder_stderr={:?}, remux_stderr={:?}",
                                    read_bounded_stderr(&enc_err),
                                    read_bounded_stderr(&remux_err),
                                );
                            }
                            thread::sleep(TICK);
                        }
                        Err(err) => {
                            let video_status = encoder.children.video.try_wait().ok().flatten();
                            let remux_status = encoder.children.remux.as_mut().and_then(|c| c.try_wait().ok().flatten());
                            panic!(
                                "stage=ring_live_ready (prefix={PREFIX}, index={index}) \
                                 failed: err={err:?}, video={video_status:?}, remux={remux_status:?}, \
                                 encoder_stderr={:?}, remux_stderr={:?}",
                                read_bounded_stderr(&enc_err),
                                read_bounded_stderr(&remux_err),
                            );
                        }
                    }
                }
                assert!(encoder.children.video.stdin.is_some());
                assert!(ledger.state.lock().unwrap().next_seq>0);
            }
        }
        // Match the production stop fence: no new ledger credit after stop;
        // the mux still closes its final permitted fragment and drains CSV.
        ledger.stop_source();
        if !encoder.finish(|| Ok(())) {
            let (ledger_err, ended, next_seq, last_end) = {
                let s = ledger.state.lock().unwrap();
                (s.error, s.ended, s.next_seq, s.last_end)
            };
            let video_status = encoder.children.video.try_wait().ok().flatten();
            let remux_status = encoder.children.remux.as_mut().and_then(|c| c.try_wait().ok().flatten());
            panic!(
                "stage=ring_finish (prefix={PREFIX}) failed: video={video_status:?}, \
                 remux={remux_status:?}, ledger_error={ledger_err:?}, ended={ended}, \
                 next_seq={next_seq}, last_end={last_end:?}, encoder_stderr={:?}, remux_stderr={:?}",
                read_bounded_stderr(&enc_err),
                read_bounded_stderr(&remux_err),
            );
        }
        for (index,expected) in [60usize,60,60,36].into_iter().enumerate(){
            let segment=dir.path().join(format!("{PREFIX}{index:06}.ts"));
            let stop=AtomicBool::new(false);
            let gate=ProbeGate{stop:&stop,allowed:&||true,until:Instant::now()+STARTUP};
            let mut decode=media_command(&ffmpeg);
            decode.args(["-nostdin","-v","error","-xerror","-protocol_whitelist","file",
                "-f","mpegts","-hwaccel","none","-c:v","h264","-i"]).arg(&segment)
                .args(["-map","0:v:0","-an","-pix_fmt","yuv420p","-fps_mode","passthrough",
                    "-f","framehash","-hash","sha256","pipe:1"]);
            let (report, decode_status, decode_err) = probe_report_diag(&mut decode, &gate)?;
            let report = report.unwrap_or_else(|| panic!(
                "stage=ring_segment_decode (prefix={PREFIX}, segment={index}) returned None: \
                 status={decode_status:?}, stderr={decode_err:?}",
            ));
            let rows:Vec<_>=report.lines().filter(|line|!line.starts_with('#')&&!line.is_empty()).collect();
            assert_eq!(rows.len(),expected,"stage=ring_segment_decode (prefix={PREFIX}, segment={index}, stderr={decode_err:?}): {report}");
            assert!(report.lines().any(|line|line=="#dimensions 0: 64x48"));
        }
        assert!(!dir.path().join(format!("{PREFIX}000004.ts")).exists());
        Ok(())
    }

    // A synthetic negative first DTS is the exact circumstance that would pull
    // both tracks one millisecond forward if either Ring TS mux shifted them.
    // This is software-only; the production split header/real Iris picture
    // witness remains the separate hardware QA. Test the actual Ring argument
    // builder and consumer with generated PCM, not an audio=false surrogate.
    #[test]
    #[ignore = "requires local FFmpeg/FFprobe and libx264; no hardware, live media or network"]
    fn ui_w22_iris_audio_ring_preserves_source_csv_origin() -> Result<()> {
        let ffmpeg = super::super::find_executable_in_path("ffmpeg")
            .ok_or_else(|| io::Error::other("fixture FFmpeg required"))?;
        let probe = super::super::find_executable_in_path("ffprobe")
            .ok_or_else(|| io::Error::other("fixture FFprobe required"))?;
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("fixture-video.mkv");
        let pcm = dir.path().join("fixture-pcm.mkv");
        let output = dir.path().join("ring_%06d.ts");
        let layout = Spec { format: XR24, width: 64, height: 48, stride: 64 * 4 };
        {
            let mut file = File::create(&video)?;
            file.write_all(&packet_header(Some(layout))?)?;
            let mut pixels = vec![128u8; layout.size()?];
            for index in 0u64..180 {
                let pts = index * 1000 / u64::from(FPS);
                pixels[0] = (index % 251) as u8;
                file.write_all(&packet_prefix(pts, pixels.len()))?;
                file.write_all(&pixels)?;
            }
            let mut audio = File::create(&pcm)?;
            audio.write_all(&packet_header(None)?)?;
            let silence = [0u8; 960 * 4]; // 20 ms, stereo s16 at 48 kHz
            for index in 0u64..298 {
                audio.write_all(&packet_prefix(37 + index * 20, silence.len()))?;
                audio.write_all(&silence)?;
            }
        }
        let ledger = Arc::new(ReplayLedger::new(dir.path().to_owned(), "ring_".into()));
        let target = Target::Ring(output.clone(), ledger);
        let mut args = ffmpeg_args(layout, VideoEncoder::V4l2, native(RecordingQuality::Medium), &target, true)?;
        // Substitute fixture files and a software encoder only. Retain the
        // production Ring keyframe, VFR, copyts, real maps, and TS arguments.
        for index in 1..args.len() {
            let replacement = match (args[index-1].to_str(), args[index].to_str()) {
                (Some("-protocol_whitelist"), Some("pipe")) => Some("file".into()),
                (Some("-i"), Some("pipe:0")) => Some(video.as_os_str().to_owned()),
                (Some("-i"), Some("pipe:3")) => Some(pcm.as_os_str().to_owned()),
                _ => None,
            };
            if let Some(value) = replacement { args[index] = value; }
        }
        let hw = video_encoding_args(VideoEncoder::V4l2, native(RecordingQuality::Medium));
        let at = args.windows(hw.len()).position(|v| v == hw.as_slice()).unwrap();
        let mut sw = video_encoding_args(VideoEncoder::X264, native(RecordingQuality::Medium));
        // Synthetic stand-in for the already-observed first header DTS -1.
        // The production initial-double-zero-only bitstream filter is not
        // changed; combined libx264 packets need this fixture-only injection.
        sw.extend(["-bsf:v", "setts=pts=PTS:dts=DTS-not(N)"].into_iter().map(std::ffi::OsString::from));
        args.splice(at..at+hw.len(), sw);
        let mut encoder = media_command(&ffmpeg);
        encoder.args(args).stdin(Stdio::null()).stderr(Stdio::null());
        let mut children = EncodeChildren::spawn_ring(encoder, &ffmpeg, &output, true)?;
        let mut stdout = children.take_receipt_pipe()?;
        // Three bounded fixture CSV rows cannot fill the pipe, but drain
        // concurrently just as the production ring does.
        let reader = thread::Builder::new().spawn(move || -> Result<String> {
            let mut csv = String::new();
            stdout.read_to_string(&mut csv)?;
            Ok(csv)
        })?;
        assert!(children.finish(Instant::now() + STARTUP, || Ok(()))?);
        let csv = reader.join().map_err(|_| io::Error::other("fixture CSV reader failed"))??;
        let rows: Vec<_> = csv.lines().collect();
        assert_eq!(rows.len(), 3, "{csv}");
        for (index, row) in rows.iter().enumerate() {
            let mut fields = row.rsplitn(3, ',');
            let end: f64 = fields.next().unwrap().parse().unwrap();
            let start: f64 = fields.next().unwrap().parse().unwrap();
            let expected = (index * 2) as f64;
            assert!((start - expected).abs() < 0.000001 && end > start, "{csv}");
            let segment = dir.path().join(format!("ring_{index:06}.ts"));
            let stop = AtomicBool::new(false);
            let gate = ProbeGate { stop: &stop, allowed: &|| true, until: Instant::now() + STARTUP };
            let mut inspect = media_command(&probe);
            inspect.args(["-v", "error", "-protocol_whitelist", "file", "-f", "mpegts",
                "-select_streams", "v:0", "-show_entries", "packet=pts,flags", "-of", "compact=p=1:nk=0"]).arg(&segment);
            let report = probe_report(&mut inspect, &gate)?.ok_or_else(|| io::Error::other("fixture video absent"))?;
            let first = report.lines().find(|line| line.starts_with("packet|")).unwrap();
            assert!(first.split('|').any(|field| field == "pts=0"), "{first}");
            assert!(first.split('|').filter_map(|field| field.strip_prefix("flags="))
                .any(|flags| flags.starts_with('K') && !flags.contains('C')), "{first}");
            let mut audio = media_command(&probe);
            audio.args(["-v", "error", "-protocol_whitelist", "file", "-f", "mpegts",
                "-select_streams", "a:0", "-show_entries", "packet=pts", "-of", "compact=p=1:nk=0"]).arg(&segment);
            let report = probe_report(&mut audio, &gate)?.ok_or_else(|| io::Error::other("fixture audio absent"))?;
            let first = report.lines().find(|line| line.starts_with("packet|"))
                .and_then(|line| line.split('|').find_map(|field| field.strip_prefix("pts=")))
                .and_then(|value| value.parse::<i64>().ok()).unwrap();
            if index == 0 {
                // MPEG-TS 90 kHz ticks: AAC priming remains ~21 ms before
                // first input PCM at +37 ms, not an independently reset clock.
                assert!((14 * 90..=18 * 90).contains(&first), "{report}");
            }
        }
        Ok(())
    }

    // Exercise the direct Ring route with the real video and PCM packet
    // headers. Only substitute offline files for the two capture pipes.
    #[test]
    #[ignore = "requires local FFmpeg/FFprobe and libx264; synthetic only"]
    fn w52_software_ring_keeps_first_aac_priming_and_source_receipts() -> Result<()> {
        let ffmpeg = super::super::find_executable_in_path("ffmpeg")
            .ok_or_else(|| io::Error::other("fixture FFmpeg required"))?;
        let probe = super::super::find_executable_in_path("ffprobe")
            .ok_or_else(|| io::Error::other("fixture FFprobe required"))?;
        let dir = tempfile::tempdir()?;
        let video = dir.path().join("fixture-video.mkv");
        let layout = Spec { format: XR24, width: 64, height: 48, stride: 64 * 4 };
        {
            let mut file = File::create(&video)?;
            file.write_all(&packet_header(Some(layout))?)?;
            let mut pixels = vec![128u8; layout.size()?];
            for index in 0u64..165 {
                pixels[0] = (index % 251) as u8;
                file.write_all(&packet_prefix(index * 1000 / u64::from(FPS), pixels.len()))?;
                file.write_all(&pixels)?;
            }
        }
        for (label, pcm_start) in [("zero", Some(0)), ("early", Some(7)), ("late", Some(37)), ("silent", None)] {
            let pcm = dir.path().join(format!("{label}.mka"));
            if let Some(start) = pcm_start {
                let mut audio = File::create(&pcm)?;
                audio.write_all(&packet_header(None)?)?;
                let silence = [0u8; 960 * 4]; // 20 ms, stereo s16 at 48 kHz
                for index in 0..270 {
                    audio.write_all(&packet_prefix(start + index * 20, silence.len()))?;
                    audio.write_all(&silence)?;
                }
            }
            let output = dir.path().join(format!("{label}_%06d.ts"));
            let ledger = Arc::new(ReplayLedger::new(dir.path().to_owned(), format!("{label}_")));
            let target = Target::Ring(output, ledger);
            let mut args = ffmpeg_args(layout, VideoEncoder::X264, native(RecordingQuality::Medium), &target, pcm_start.is_some())?;
            for arg in &mut args {
                match arg.to_str() {
                    Some("pipe") => *arg = "file".into(),
                    Some("pipe:0") => *arg = video.as_os_str().to_owned(),
                    Some("pipe:3") => *arg = pcm.as_os_str().to_owned(),
                    _ => {}
                }
            }
            let stop = AtomicBool::new(false);
            let gate = ProbeGate { stop: &stop, allowed: &|| true, until: Instant::now() + STARTUP };
            let csv = probe_report(media_command(&ffmpeg).args(args), &gate)?
                .ok_or_else(|| io::Error::other("missing fixture close receipts"))?;
            let rows: Vec<_> = csv.lines().collect();
            assert_eq!(rows.len(), 3, "{csv}");
            for (index, row) in rows.iter().enumerate() {
                let mut fields = row.rsplitn(3, ',');
                let end = fields.next().unwrap().parse::<f64>().unwrap();
                let start = fields.next().unwrap().parse::<f64>().unwrap();
                let expected = [0.0, 2.0, 4.0][index];
                assert!((start - expected).abs() < 0.000001 && end > start, "{csv}");

                let segment = dir.path().join(format!("{label}_{index:06}.ts"));
                let inspect = |selector: &str| -> Result<Option<String>> {
                    let mut command = media_command(&probe);
                    command.args(["-v", "error", "-protocol_whitelist", "file",
                        "-f", "mpegts", "-select_streams", selector, "-show_entries",
                        "packet=pts,flags:format=duration", "-of", "compact=p=1:nk=0"]).arg(&segment);
                    probe_report(&mut command, &gate)
                };
                let packets = |report: &str| -> Vec<i64> {
                    report.lines().filter(|line| line.starts_with("packet|")).map(|line|
                        line.split('|').find_map(|field| field.strip_prefix("pts="))
                            .unwrap().parse::<i64>().unwrap()).collect()
                };
                let v = inspect("v:0")?.ok_or_else(|| io::Error::other("missing fixture video"))?;
                let video_pts = packets(&v);
                assert_eq!(video_pts.len(), [60, 60, 45][index], "{v}");
                assert!(v.lines().find(|line| line.starts_with("packet|")).unwrap()
                    .split('|').filter_map(|field| field.strip_prefix("flags="))
                    .any(|flags| flags.starts_with('K') && !flags.contains('C')), "{v}");
                assert!(video_pts.windows(2).all(|p| p[0] < p[1]), "{v}");
                let duration = v.lines().find_map(|line| line.strip_prefix("format|duration="))
                    .unwrap().parse::<f64>().unwrap();
                assert!((duration - (end - start)).abs() <= 0.25, "{v}");
                let a = inspect("a:0")?.ok_or_else(|| io::Error::other("missing fixture format"))?;
                let audio_pts = packets(&a);
                if let Some(pcm_start) = pcm_start {
                    assert!(!audio_pts.is_empty(), "{a}");
                    // 1024 samples / 48 kHz at the TS clock, with one ms
                    // allowed for the production Matroska input time base.
                    assert!(audio_pts.windows(2).all(|p| (p[1] - p[0] - 1920).abs() <= 90), "{a}");
                    assert!(audio_pts.iter().all(|pts| (0..=207_000).contains(pts)), "{a}");
                    if index == 0 {
                        // 1024 AAC priming samples are one 1920-tick packet.
                        // Relative phase is unchanged, allowing 1 ms rounding
                        // from the video encoder time base.
                        assert!((audio_pts[0] - video_pts[0] - (pcm_start as i64 * 90 - 1920)).abs() <= 90, "{v}\n{a}");
                        if pcm_start * 90 < 1920 {
                            assert_eq!(audio_pts[0], 0, "{a}");
                            assert!((1..=1980).contains(&video_pts[0]), "{v}");
                        }
                    }
                } else {
                    assert!(audio_pts.is_empty(), "{a}");
                }
                if index > 0 || !pcm_start.is_some_and(|ms| ms * 90 < 1920) {
                    assert_eq!(video_pts[0], 0, "{v}");
                }

                let mut decode = media_command(&ffmpeg);
                decode.args(["-v", "error", "-xerror", "-nostdin", "-protocol_whitelist", "file",
                    "-f", "mpegts", "-i"]).arg(&segment).args(["-map", "0:v:0"]);
                if pcm_start.is_some() { decode.args(["-map", "0:a:0"]); }
                decode.args(["-abort_on", "empty_output+empty_output_stream",
                    "-progress", "pipe:1", "-f", "null", "-"]);
                let decoded = probe_report(&mut decode, &gate)?
                    .ok_or_else(|| io::Error::other("fixture strict decode failed"))?;
                assert!(decoded.lines().any(|line| line == "progress=end"), "{decoded}");
            }
        }
        Ok(())
    }

    #[test]
    fn ui_w19_iris_replay_export_candidate_is_software_only() {
        let listing = " V..... h264_v4l2m2m\n V..... libx264\n V..... libopenh264\n";
        assert_eq!(software_replay_candidate(VideoEncoder::candidates(listing)),Some(VideoEncoder::X264));
        assert_eq!(software_replay_candidate([VideoEncoder::V4l2]),None);
    }
}

#[cfg(test)]
mod m56c_capture_dma_tests {
    use super::*;

    #[test]
    fn same_millisecond_advancing_descriptor_recycles_without_advancing_completed_timeline() -> Result<()> {
        let origin = 9_000_000_000;
        let tight = Spec { format: XR24, width: 2, height: 2, stride: 8 };
        let padded = Spec { stride: 12, ..tight };
        let mut order = FrameOrder::default();
        let mut scratch = FrameScratch::default();
        let mut completed = 0;
        let mut previous_ms = None;
        let mut reads = 0;
        let mut recycled = 0;
        let mut packets = Vec::new();
        let mut writes = 0;
        for (seq, offset, spec, tag, skip) in [
            (1, 0, tight, 1, false),
            (2, 33_333_333, padded, 2, false),
            (3, 33_999_999, tight, 9, true),
            // Seq 4 is absent; a subsequent valid source tick can progress.
            (5, 67_000_000, padded, 3, false),
        ] {
            let pts = origin + offset;
            let size = order.admitted_size(Some(tight), spec, (7, seq, seq, pts))?;
            with_fresh_video(pts, || Ok(pts), || Ok(()))?;
            let before = (completed, previous_ms, reads, writes);
            let ms = video_packet_pts(origin, completed, pts, previous_ms)?;
            if ms.is_none() {
                assert!(skip);
                scratch.retire();
                recycled += 1;
                assert_eq!(scratch.0.capacity(), 0);
                assert_eq!((completed, previous_ms, reads, writes), before);
                continue;
            }
            assert!(!skip, "an unrepresentable duplicate tick must never read its descriptor");
            let ms = ms.unwrap();
            scratch.read_current(size, completed, pts, || Ok(()), |dst| {
                if seq == 5 { assert!(dst.iter().all(|&b| b == 0), "old retired scratch was reused"); }
                reads += 1;
                dst.fill(0xee);
                dst[..8].fill(tag);
                dst[spec.stride as usize..spec.stride as usize+8].fill(tag+10);
                Ok(())
            }).unwrap();
            let prefix = packet_prefix(ms, spec.row()? * spec.height as usize);
            let mut partial = false;
            let accepted = write_packet_chunks(
                [prefix.as_slice()].into_iter().chain(spec.payload(scratch.pixels())?),
                &mut partial, |data, _| {
                    let n=data.len().min(3);
                    packets.extend_from_slice(&data[..n]);
                    Ok(PipeWriteAttempt::Written(n))
                },
            )?;
            assert!(accepted && partial);
            writes += 1;
            completed=pts; previous_ms=Some(ms);
            recycled += 1;
        }
        assert_eq!((reads,writes,recycled),(3,3,4));
        let mut stream = packets.as_slice();
        for (ms,tag) in [(0,1),(33,2),(67,3)] {
            let cluster=mkv_next(&mut stream)?.unwrap();
            assert_eq!(cluster.id,0x1f43b675);
            let mut body=cluster.body;
            let tc=mkv_next(&mut body)?.unwrap();
            assert_eq!((tc.id,mkv_uint(tc.body)?),(0xe7,ms));
            let block=mkv_next(&mut body)?.unwrap();
            assert_eq!(block.id,0xa3);
            assert_eq!(&block.body[..4], &[0x81,0,0,0x80]);
            assert_eq!(&block.body[4..],[vec![tag;8],vec![tag+10;8]].concat());
            assert!(body.is_empty());
        }
        assert!(stream.is_empty());
        Ok(())
    }

    #[test]
    fn coalescing_never_licenses_replayed_time_or_old_layout_and_new_capture_is_independent() -> Result<()> {
        let origin=9_000_000_000;
        let first=Spec { format: XR24, width:2, height:2, stride:8 };
        let rotated=Spec { width:1,height:4,stride:4,..first };
        assert_eq!(first.size()?,rotated.size()?);
        let completed=origin+33_333_333;
        for pts in [completed-1,completed,completed+FRESH_NS+1] {
            assert!(video_packet_pts(origin,completed,pts,Some(33)).is_err());
        }
        assert!(video_packet_pts(origin,completed,completed+1,Some(32)).is_err());
        assert!(video_packet_pts(origin,0,completed+1,Some(33)).is_err());
        assert_eq!(video_packet_pts(origin,completed,completed+1,Some(33))?,None);
        let mut old=FrameOrder::default();
        let mut scratch=FrameScratch::default();
        let n=old.admitted_size(None,first,(7,1,1,origin))?;
        scratch.read_current(n,0,origin,||Ok(()),|b|{b.fill(9);Ok(())}).unwrap();
        let n=old.admitted_size(Some(first),first,(7,2,2,completed))?;
        let err=scratch.read_current(n,origin,completed,||Ok(()),|b|{
            b[..4].fill(0xdd); Err(io::ErrorKind::UnexpectedEof.into())
        });
        assert!(matches!(err,Err(SnapshotReadError::Surface(e)) if e.kind()==io::ErrorKind::UnexpectedEof));
        assert!(scratch.pixels().is_empty());
        assert_eq!(scratch.0.capacity(),0);
        let bad=old.admitted_size(Some(first),rotated,(7,3,3,completed+1));
        assert!(bad.is_err());
        assert!(old.admitted_size(Some(first),first,(7,4,4,completed+2)).is_err());
        let mut fresh=FrameOrder::default();
        let new_origin=origin+FRESH_NS;
        let n=fresh.admitted_size(None,rotated,(8,1,1,new_origin))?;
        assert_eq!(video_packet_pts(new_origin,0,new_origin,None)?,Some(0));
        scratch.read_current(n,0,new_origin,||Ok(()),|dst|{
            assert!(dst.iter().all(|&b|b==0));
            dst.fill(4); Ok(())
        }).unwrap();
        assert_eq!(rotated.payload(scratch.pixels())?.flatten().copied().collect::<Vec<_>>(),vec![4;16]);
        let late=fresh.admitted_size(Some(rotated),first,(7,5,5,new_origin+1));
        assert!(late.is_err());
        scratch.retire();
        assert!(scratch.pixels().is_empty());
        Ok(())
    }
}
