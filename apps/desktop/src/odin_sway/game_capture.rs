//! Authenticated, metadata-only game capture observation and single-frame stream.
//! No output capture fallback. Only an explicit current recording or
//! one-shot game screenshot grant caller may open the exact observed epoch.
use super::recording_scope::{self, Key, ManagedPeer, VerifiedCandidate};
use crate::bigpicture::system::{recording::RecordingScope, recording_audio::RecordingAudioReceipt};
use std::{
    fs::File, io,
    os::fd::{AsFd, AsRawFd, OwnedFd},
    sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU8, Ordering}, mpsc},
    thread,
    time::{Duration, Instant},
};
use tokio::runtime::Builder;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum,
    protocol::{wl_callback, wl_registry}};

mod protocol {
    use wayland_client;
    use wayland_client::protocol::*;
    pub mod __interfaces {
        use wayland_client::protocol::__interfaces::*;
        wayland_scanner::generate_interfaces!("../../packaging/odin3/experiments/aurora-game-capture-v1.xml");
    }
    use self::__interfaces::*;
    wayland_scanner::generate_client_code!("../../packaging/odin3/experiments/aurora-game-capture-v1.xml");
}
use protocol::aurora_game_capture_v1::{AuroraGameCaptureV1 as Capture, Event as Notice, Reason};

const TICK: Duration = Duration::from_millis(20);
const MAX_DRAIN_ROUNDS: usize = 16;
const OBSERVE: Duration = Duration::from_millis(250);
const LEASE: Duration = Duration::from_millis(650);
const START_TIMEOUT: Duration = Duration::from_secs(2);
const AUDIO_INTENT_TTL: Duration = Duration::from_secs(3);

// Only the lease checks under test share this thread-local clock; a real
// observer, producer or unrelated test always uses the platform clock.
#[cfg(test)]
thread_local! {
    static TEST_LEASE_NOW: std::cell::Cell<Option<Instant>> = const { std::cell::Cell::new(None) };
}

fn lease_now() -> Instant {
    #[cfg(test)]
    if let Some(now) = TEST_LEASE_NOW.with(std::cell::Cell::get) {
        return now;
    }
    Instant::now()
}
const MAX_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const XR24: u32 = u32::from_le_bytes(*b"XR24");
pub(crate) const AR24: u32 = u32::from_le_bytes(*b"AR24");

fn invalid() -> io::Error { io::Error::other("game capture unavailable or revoked") }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum StreamStatus {
    Live,
    Closed,
    Occluded,
    Lost,
}

impl StreamStatus {
    pub(crate) fn frame_error(self) -> io::Error {
        match self {
            Self::Closed => io::Error::new(io::ErrorKind::Interrupted, "game capture was closed"),
            Self::Occluded => io::Error::new(io::ErrorKind::UnexpectedEof, "approved game capture is no longer visible"),
            Self::Live | Self::Lost => io::Error::new(io::ErrorKind::UnexpectedEof, "approved game capture source was lost"),
        }
    }
}

/// Same token for the observation, producer and consumer. Closing after a
/// fault must not overwrite the first terminal reason or restart this token.
#[derive(Default)]
struct Liveness(AtomicU8);
impl Liveness {
    fn decode(value: u8) -> StreamStatus {
        match value {
            0 => StreamStatus::Live,
            1 => StreamStatus::Closed,
            2 => StreamStatus::Occluded,
            _ => StreamStatus::Lost,
        }
    }
    fn status(&self) -> StreamStatus { Self::decode(self.0.load(Ordering::Acquire)) }
    fn active(&self) -> bool { self.status() == StreamStatus::Live }
    // Return the immediate predecessor even when close wins the race.
    fn end(&self, status: StreamStatus) -> StreamStatus {
        debug_assert_ne!(status, StreamStatus::Live);
        let previous = self.0.compare_exchange(StreamStatus::Live as u8, status as u8,
            Ordering::AcqRel, Ordering::Acquire);
        match previous { Ok(value) | Err(value) => Self::decode(value) }
    }
}
fn pair(n: u64) -> (u32, u32) { ((n >> 32) as u32, n as u32) }
fn join(hi: u32, lo: u32) -> u64 { (u64::from(hi) << 32) | u64::from(lo) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Eligible { epoch: u64, width: u32, height: u32 }
impl Eligible {
    fn new(epoch: u64, width: u32, height: u32) -> Option<Self> {
        (epoch != 0 && frame_size(width, height, width.checked_mul(4)?, XR24).is_some())
            .then_some(Self { epoch, width, height })
    }
}

fn frame_size(width: u32, height: u32, stride: u32, format: u32) -> Option<u64> {
    if !cfg!(target_endian = "little") || !matches!(format, XR24 | AR24)
        || width == 0 || height == 0 || width > 16384 || height > 16384
        || stride < width.checked_mul(4)? || stride % 4 != 0 {
        return None;
    }
    u64::from(stride).checked_mul(u64::from(height)).filter(|n| *n <= MAX_BYTES)
}

fn snapshot_file(fd: OwnedFd, bytes: u64) -> io::Result<File> {
    let file = File::from(fd);
    let fd = file.as_raw_fd();
    // SAFETY: read-only fcntl operations on a live owned descriptor.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    let seals = unsafe { libc::fcntl(fd, libc::F_GET_SEALS) };
    let required = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK;
    if flags < 0 || flags & libc::O_ACCMODE != libc::O_RDONLY
        || seals < 0 || seals & required != required {
        return Err(invalid());
    }
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() != bytes { return Err(invalid()); }
    Ok(file)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Meta {
    epoch: u64, seq: u64, commit: u64, pts_ns: u64,
    width: u32, height: u32, stride: u32, format: u32,
}

type FrameIdentity = (u64,u64,u64,u64);

fn frame_follows(previous: Option<FrameIdentity>, next: FrameIdentity) -> bool {
    let (epoch,seq,commit,pts)=next;
    epoch!=0 && seq!=0 && commit!=0 && pts!=0 &&
        previous.is_none_or(|(old_epoch,old_seq,old_commit,old_pts)|
            epoch==old_epoch && seq>old_seq && commit>old_commit && pts>old_pts)
}
fn monotonic_start_ns() -> io::Result<u64> {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: CLOCK_MONOTONIC, with one initialized writable timespec.
    if unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if ts.tv_sec < 0 || !(0..1_000_000_000).contains(&ts.tv_nsec) {
        return Err(invalid());
    }
    (ts.tv_sec as u64)
        .checked_mul(1_000_000_000)
        .and_then(|ns| ns.checked_add(ts.tv_nsec as u64))
        .filter(|&ns| ns != 0)
        .ok_or_else(invalid)
}
impl Meta {
    fn identity(self) -> FrameIdentity { (self.epoch,self.seq,self.commit,self.pts_ns) }
}

#[derive(Default)]
struct Sequence {
    last: Option<Meta>,
    outstanding: Option<u64>,
    published: bool,
}
impl Sequence {
    fn admit(&mut self, eligible: Eligible, started_at_ns: u64, m: Meta) -> Option<u64> {
        if m.epoch != eligible.epoch || m.width != eligible.width || m.height != eligible.height
            || started_at_ns == 0 || m.pts_ns <= started_at_ns
            || self.outstanding.is_some()
            || !frame_follows(self.last.map(Meta::identity), m.identity())
        { return None; }
        let bytes = frame_size(m.width, m.height, m.stride, m.format)?;
        self.last = Some(m);
        self.outstanding = Some(m.seq);
        self.published = false;
        Some(bytes)
    }
    // Only a frame handed to the one consumer may earn a release. The worker
    // sets this before its nonblocking send; an unsuccessful send retires it.
    fn publish(&mut self, seq:u64)->bool {
        if self.outstanding!=Some(seq) || self.published {return false;}
        self.published=true;
        true
    }
    fn release(&mut self, seq: u64) -> bool {
        if self.outstanding != Some(seq) || !self.published { return false; }
        self.outstanding = None;
        self.published = false;
        true
    }
}

struct Observation {
    scope: RecordingScope,
    eligible: Eligible,
    candidate: Arc<VerifiedCandidate>,
    // Time the two-snapshot witness began, not time the worker woke up to
    // publish it. A slow observation cannot extend a previously expired lease.
    at: Instant,
}

impl Observation {
    fn fresh_at(&self, now: Instant) -> bool {
        self.candidate.geometry.is_some()
            && now.checked_duration_since(self.at).is_some_and(|age| age <= LEASE)
    }

    fn matches_at(&self, scope: &RecordingScope, eligible: Eligible,
        candidate: &Arc<VerifiedCandidate>, now: Instant) -> bool {
        self.fresh_at(now) && &self.scope == scope && self.eligible == eligible
            && Arc::ptr_eq(&self.candidate, candidate)
    }

    fn install_at(slot: &mut Option<Self>, next: Self, now: Instant) -> bool {
        if !next.fresh_at(now) || slot.as_ref().is_some_and(|old|
            next.at < old.at || !old.matches_at(&next.scope, next.eligible, &next.candidate, now))
        {
            return false;
        }
        *slot = Some(next);
        true
    }
}

#[derive(Clone)]
struct CaptureBinding {
    scope: RecordingScope,
    eligible: Eligible,
    candidate: Arc<VerifiedCandidate>,
    live: Arc<Liveness>,
    heartbeat: Arc<Mutex<Instant>>,
    observed: Arc<Mutex<Option<Observation>>>,
}

impl CaptureBinding {
    fn same_stream(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.live, &other.live)
            && Arc::ptr_eq(&self.candidate, &other.candidate)
            && self.scope == other.scope
            && self.eligible == other.eligible
    }

    fn is_live(&self) -> bool { is_live(&self.live, &self.heartbeat) }

    fn is_current(&self) -> bool {
        self.is_live()
            && self.observed.lock().is_ok_and(|sample| sample.as_ref().is_some_and(|o|
                o.matches_at(&self.scope, self.eligible, &self.candidate, lease_now())))
            && self.is_live()
    }

    // The timestamp comes from the start of the caller's double snapshot.
    // Existing grants must still be continuous at *both* edges of that I/O.
    fn verify_observation(&self, require_existing: bool,
        verify: impl FnOnce() -> io::Result<Instant>) -> io::Result<Instant> {
        if require_existing && !self.is_current() {
            self.live.end(StreamStatus::Lost);
            return Err(invalid());
        }
        let at = verify()?;
        if !self.is_live() { return Err(invalid()); }
        let sample = Observation { scope: self.scope.clone(), eligible: self.eligible,
            candidate: self.candidate.clone(), at };
        let mut slot = self.observed.lock().map_err(|_| invalid())?;
        if !self.live.active() || (require_existing && slot.is_none())
            || !Observation::install_at(&mut slot, sample, lease_now()) {
            self.live.end(StreamStatus::Lost);
            return Err(invalid());
        }
        Ok(at)
    }
}

/// Opaque, non-Clone and consumed even on failure. Creating it does not
/// request frames or audio; it cannot authorize another worker or epoch.
pub(crate) struct RecordingAudioIntent {
    binding: CaptureBinding,
    expires: Instant,
    still_allowed: Arc<dyn Fn() -> bool + Send + Sync>,
    manual_pcm: Option<Arc<crate::bigpicture::system::recording_audio::ManualPcmFence>>,
}

// Shared ownership of the existing one-slot receiver lets the observer
// revoke it without waiting for an encoder to drop its GameFrames wrapper.
// Retirement never waits on the consumer's bounded recv_timeout: a contended
// receiver rechecks the latched live flag immediately after that wait.
#[derive(Default)]
struct FrameInbox {
    receiver: Mutex<Option<mpsc::Receiver<GameFrame>>>,
}
impl FrameInbox {
    fn install(&self, live:&Liveness, receiver:mpsc::Receiver<GameFrame>) -> io::Result<()> {
        let mut slot=self.receiver.lock().map_err(|_|invalid())?;
        if !live.active() || slot.is_some(){return Err(invalid());}
        *slot=Some(receiver);
        if !live.active(){*slot=None;return Err(invalid());}
        Ok(())
    }
    fn retire(&self) {
        use std::sync::TryLockError;
        // Drop after releasing the lock; queued descriptors never release a
        // producer slot during revocation (live was latched false first).
        let old=match self.receiver.try_lock(){
            Ok(mut slot)=>slot.take(),
            Err(TryLockError::Poisoned(error))=>error.into_inner().take(),
            Err(TryLockError::WouldBlock)=>None,
        };
        drop(old);
    }
    fn receive(&self, timeout:Duration)->Result<GameFrame,mpsc::RecvTimeoutError> {
        let slot=self.receiver.lock().map_err(|_|mpsc::RecvTimeoutError::Disconnected)?;
        slot.as_ref().ok_or(mpsc::RecvTimeoutError::Disconnected)?.recv_timeout(timeout)
    }
}
fn retire_stream(live:&Liveness,inbox:&FrameInbox,status:StreamStatus) -> StreamStatus {
    let previous = live.end(status);
    inbox.retire();
    previous
}

pub(super) struct Worker {
    live: Arc<Liveness>,
    inbox: Arc<FrameInbox>,
    heartbeat: Arc<Mutex<Instant>>,
    observed: Arc<Mutex<Option<Observation>>>,
    claimed: AtomicBool,
    audio_intended: AtomicBool,
    commands: mpsc::Sender<Command>,
}
impl Worker {
    pub(super) fn spawn(key: Key) -> io::Result<Self> {
        let (commands, incoming) = mpsc::channel();
        let live = Arc::new(Liveness::default());
        let inbox = Arc::new(FrameInbox::default());
        let heartbeat = Arc::new(Mutex::new(Instant::now()));
        let observed = Arc::new(Mutex::new(None));
        let owner = Work {
            key, live: live.clone(), inbox:inbox.clone(), heartbeat: heartbeat.clone(), observed: observed.clone(),
            commands: commands.clone(), incoming,
        };
        thread::Builder::new().name("aurora-game-capture".into()).spawn(move || {
            let _ = owner.run();
        })?;
        Ok(Self { live, inbox, heartbeat, observed, claimed: AtomicBool::new(false),
            audio_intended: AtomicBool::new(false), commands })
    }
    pub(super) fn live(&self) -> bool {
        if !is_live(&self.live, &self.heartbeat) {
            self.inbox.retire();
            return false;
        }
        // A new worker can have no observation while probing; after its first
        // witness the observer must expose a dead worker, not a refreshable gap.
        if !self.observed.lock().is_ok_and(|sample|
            sample.as_ref().is_none_or(|o| o.fresh_at(lease_now())))
        {
            self.lose_source();
        }
        self.live.active()
    }
    pub(super) fn touch(&self) {
        if self.live() {
            if let Ok(mut at) = self.heartbeat.lock() { *at = lease_now(); }
        }
    }
    pub(super) fn scope_and_owner(&self) -> Option<(RecordingScope, recording_scope::NativeOwner)> {
        if !self.live() { return None; }
        let observed = self.observed.lock().ok()?.as_ref()
            .filter(|m| m.fresh_at(lease_now())).map(|m| {
                (m.scope.clone(), recording_scope::NativeOwner {
                    pid: m.candidate.scene.view.pid, born: m.candidate.scene.started,
                })
            })?;
        self.live().then_some(observed)
    }
    fn cancel(&self) { retire_stream(&self.live,&self.inbox,StreamStatus::Closed); }
    #[cfg(test)]
    fn scope(&self) -> Option<RecordingScope> {
        self.scope_and_owner().map(|(scope, _)| scope)
    }
    pub(super) fn lose_source(&self) { retire_stream(&self.live,&self.inbox,StreamStatus::Lost); }
    pub(super) fn cancel_for_resolution_change(&self,pid:u32,birth:u64)->bool {
        let Ok(observed)=self.observed.lock() else { self.lose_source();return true; };
        if observed.as_ref().is_some_and(|o|o.candidate.scene.view.pid!=pid || o.candidate.scene.started!=birth) {
            return false; // unrelated or replaced process; never cancel its lease
        }
        self.lose_source(); true
    }
    fn binding(&self, scope: &RecordingScope) -> io::Result<CaptureBinding> {
        if !self.live() { return Err(invalid()); }
        let observed = self.observed.lock().map_err(|_| invalid())?;
        let sample = observed.as_ref().filter(|o| o.fresh_at(lease_now()) && &o.scope == scope)
            .ok_or_else(invalid)?;
        Ok(CaptureBinding { scope: sample.scope.clone(), eligible: sample.eligible,
            candidate: sample.candidate.clone(), live: self.live.clone(), heartbeat: self.heartbeat.clone(),
            observed: self.observed.clone() })
    }

    pub(super) fn begin_audio_intent(&self, scope: &RecordingScope,
        still_allowed: Arc<dyn Fn() -> bool + Send + Sync>) -> io::Result<RecordingAudioIntent> {
        self.begin_audio_intent_with_fence(scope,still_allowed,None)
    }
    pub(super) fn begin_audio_intent_with_fence(&self,scope:&RecordingScope,
        still_allowed:Arc<dyn Fn()->bool+Send+Sync>,
        manual_pcm:Option<Arc<crate::bigpicture::system::recording_audio::ManualPcmFence>>,
    )->io::Result<RecordingAudioIntent>{
        let binding = self.binding(scope)?;
        if self.claimed.load(Ordering::Acquire) || self.audio_intended.swap(true, Ordering::AcqRel) {
            return Err(invalid());
        }
        Ok(RecordingAudioIntent { binding, expires: Instant::now() + AUDIO_INTENT_TTL, still_allowed, manual_pcm })
    }

    /// Only called with the observer mutex held, shared with open and
    /// begin_audio_intent. An existing recording reservation wins; a rejected
    /// screenshot must not cancel, redeem or change another consumer's stream.
    pub(super) fn open_snapshot(&self, scope: &RecordingScope) -> io::Result<GameSnapshot> {
        if self.audio_intended.load(Ordering::Acquire) {
            return Err(invalid());
        }
        Ok(GameSnapshot { frames: self.open(scope)?, frame: None })
    }

    pub(super) fn open(&self, scope: &RecordingScope) -> io::Result<GameFrames> {
        let binding = self.binding(scope)?;
        if self.claimed.swap(true, Ordering::AcqRel) { return Err(invalid()); }
        let (tx, rx) = mpsc::sync_channel(1);
        if !binding.is_current() || self.inbox.install(&self.live,rx).is_err()
            || !binding.is_current()
            || self.commands.send(Command::Start { epoch: binding.eligible.epoch, frames: tx }).is_err() {
            self.lose_source(); return Err(self.live.status().frame_error());
        }
        Ok(GameFrames { binding, frames: self.inbox.clone(), delivered: None, audio_consumed: false })
    }
}
impl Drop for Worker { fn drop(&mut self) { self.cancel(); } }

fn is_live(live: &Liveness, heartbeat: &Mutex<Instant>) -> bool {
    if !live.active() { return false; }
    if !heartbeat.lock().is_ok_and(|at| lease_now().saturating_duration_since(*at) <= LEASE) {
        live.end(StreamStatus::Lost);
        return false;
    }
    live.active()
}

enum Command {
    Start { epoch: u64, frames: mpsc::SyncSender<GameFrame> },
    Release(u64),
}

/// Open only after the caller has obtained an explicit, current CaptureGrant.
/// Eligibility alone performs no frame requests. No retargeting on failure.
pub(crate) fn open_game_frames(scope: &RecordingScope) -> io::Result<GameFrames> {
    recording_scope::open(scope)
}

/// Exclusive one-buffer consumer, only after an explicit, current screenshot
/// grant. Eligibility is not authorization. Never interrupts an existing claim
/// or a reserved recording audio intent and cannot redeem audio.
pub(crate) fn open_game_snapshot_frames(scope: &RecordingScope) -> io::Result<GameSnapshot> {
    recording_scope::open_snapshot(scope)
}

/// Single consumer. An expired UI heartbeat, local cancel, compositor revoke,
/// disconnect or invalid frame permanently retires this stream.
pub(crate) struct GameFrames {
    binding: CaptureBinding,
    frames: Arc<FrameInbox>,
    delivered: Option<FrameIdentity>,
    audio_consumed: bool,
}
impl GameFrames {
    pub(crate) fn status(&self) -> StreamStatus {
        if !self.binding.is_current() { self.retire(StreamStatus::Lost); }
        self.binding.live.status()
    }
    pub(crate) fn is_live(&self) -> bool { self.status() == StreamStatus::Live }
    pub(crate) fn cancel(&self) { self.retire(StreamStatus::Closed); }
    /// Consumer discovered a concrete malformed layout or unreadable frame.
    /// Retire only its original binding; unlike a normal close, never classify
    /// known source failure as successful manual or replay finalization.
    pub(crate) fn lose_source(&self) { self.retire(StreamStatus::Lost); }
    pub(crate) fn close(&self) -> StreamStatus {
        // Revalidate first, then atomically close and read the terminal state:
        // a source fault won just before close must prevent finalization.
        self.status();
        retire_stream(&self.binding.live,&self.frames,StreamStatus::Closed)
    }
    fn retire(&self, status: StreamStatus) { retire_stream(&self.binding.live,&self.frames,status); }

    /// Redeem only on the exact current immutable frame selected to start
    /// encoding. The transport's first delivered frame may have been released
    /// for an offline codec probe. It grants no audio and is never reopened.
    pub(crate) fn confirm_game_audio(&mut self, intent: RecordingAudioIntent,
        first_encoded_frame: &GameFrame) -> io::Result<RecordingAudioReceipt> {
        let RecordingAudioIntent { binding, expires, still_allowed, manual_pcm } = intent;
        let epoch = self.binding.eligible.epoch;
        if std::mem::replace(&mut self.audio_consumed, true) { return Err(invalid()); }
        if Instant::now() >= expires || !self.binding.same_stream(&binding)
            || self.delivered != Some(first_encoded_frame.identity())
            || !Arc::ptr_eq(&first_encoded_frame.live, &self.binding.live)
            || first_encoded_frame.epoch != epoch || !binding.is_current()
        { return Err(invalid()); }

        let owner = binding.candidate.playback_owner.clone();
        let latched = AtomicBool::new(true);
        let still_current = Arc::new(move || {
            if !latched.load(Ordering::Acquire) || !still_allowed() || !binding.is_current() {
                latched.store(false, Ordering::Release);
                return false;
            }
            latched.load(Ordering::Acquire)
        });
        RecordingAudioReceipt::confirm_with_manual_fence(&self.binding.scope,epoch,owner,true,still_current,manual_pcm)
    }
    pub(crate) fn next_frame(&mut self, timeout: Duration) -> io::Result<Option<GameFrame>> {
        let end = Instant::now().checked_add(timeout).ok_or_else(invalid)?;
        loop {
            let status = self.status();
            if status != StreamStatus::Live { return Err(status.frame_error()); }
            let remaining = end.saturating_duration_since(Instant::now());
            let received=self.frames.receive(remaining.min(TICK));
            // A producer exit or revocation during this wait is not an ordinary
            // empty timeout. Check the lease immediately before any valid
            // delivery, or before returning a timeout, without extra hot-path
            // observation copies or repeated lock acquisition for valid frames.
            match received {
                Ok(mut frame) if Arc::ptr_eq(&frame.live, &self.binding.live)
                    && frame.epoch == self.binding.eligible.epoch
                    && frame.width == self.binding.eligible.width && frame.height == self.binding.eligible.height
                    && frame_follows(self.delivered,frame.identity())
                    && frame.file.is_some()
                    && frame_size(frame.width,frame.height,frame.stride,frame.format).is_some()
                    && self.is_live() => {
                    self.delivered = Some(frame.identity());
                    // Queuing is not consumption. Arm the one release only after
                    // the consumer verifies its own still-current surface.
                    frame.release_on_drop = true;
                    return Ok(Some(frame));
                }
                Ok(frame) => {
                    self.retire(StreamStatus::Lost);
                    frame.discard();
                    return Err(self.binding.live.status().frame_error());
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.retire(StreamStatus::Lost);
                    return Err(self.binding.live.status().frame_error());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let status = self.status();
                    if status != StreamStatus::Live { return Err(status.frame_error()); }
                    if Instant::now()>=end{return Ok(None);}
                }
            }
        }
    }
}
impl Drop for GameFrames { fn drop(&mut self) { self.cancel(); } }

/// A single held immutable frame. Cancel the lease BEFORE dropping the frame;
/// a release acknowledgement would authorize the producer to acquire another.
pub(crate) struct GameSnapshot {
    frames: GameFrames,
    frame: Option<GameFrame>,
}
impl GameSnapshot {
    pub(crate) fn is_live(&self) -> bool { self.frames.is_live() }

    pub(crate) fn wait_frame(&mut self, timeout: Duration) -> io::Result<bool> {
        if self.frame.is_some() {
            self.frames.cancel();
            self.frame.take();
            return Err(invalid());
        }
        self.frame = self.frames.next_frame(timeout)?;
        Ok(self.frame.is_some())
    }

    pub(crate) fn frame(&self) -> Option<&GameFrame> {
        if !self.is_live(){return None;}
        self.frame.as_ref()
    }
}
impl Drop for GameSnapshot {
    fn drop(&mut self) {
        self.frames.cancel();
    }
}

/// Exactly one verified immutable game buffer. The consumer must check both
/// its CaptureGrant and GameFrames::is_live before reading/encoding and drop
/// this object before receiving another frame. Do not clone or retain the FD.
pub(crate) struct GameFrame {
    pub(crate) epoch: u64,
    pub(crate) seq: u64,
    pub(crate) commit: u64,
    pub(crate) pts_ns: u64,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) stride: u32,
    pub(crate) format: u32,
    file: Option<File>,
    release_on_drop: bool,
    commands: mpsc::Sender<Command>,
    live: Arc<Liveness>,
}
impl GameFrame {
    fn pending(m: Meta, file: File, commands: mpsc::Sender<Command>, live: Arc<Liveness>) -> Self {
        Self { epoch: m.epoch, seq: m.seq, commit: m.commit, pts_ns: m.pts_ns,
            width: m.width, height: m.height, stride: m.stride, format: m.format,
            file: Some(file), release_on_drop: false, commands, live }
    }
    fn identity(&self)->FrameIdentity{ (self.epoch,self.seq,self.commit,self.pts_ns) }
    pub(crate) fn file(&self) -> &File { self.file.as_ref().expect("one owned immutable game descriptor") }
    // An invalid/foreign or never published descriptor earns no acknowledgement,
    // without changing a separate stream's liveness bit.
    fn discard(mut self){drop(self.file.take());}
}
impl Drop for GameFrame {
    fn drop(&mut self) {
        // Close the exact descriptor BEFORE acknowledging its one producer
        // slot. This moves/drops the File; no payload copy or FD clone.
        let file=self.file.take();
        let owned=file.is_some();
        drop(file);
        if owned && self.release_on_drop && self.live.active() { let _ = self.commands.send(Command::Release(self.seq)); }
    }
}

struct Work {
    key: Key,
    live: Arc<Liveness>,
    inbox:Arc<FrameInbox>,
    heartbeat: Arc<Mutex<Instant>>,
    observed: Arc<Mutex<Option<Observation>>>,
    commands: mpsc::Sender<Command>,
    incoming: mpsc::Receiver<Command>,
}
impl Drop for Work {
    fn drop(&mut self) {
        // Caller cancellation already closed the token. Any other exit is a
        // source failure, even if the channel disconnects before the consumer polls.
        retire_stream(&self.live,&self.inbox,StreamStatus::Lost);
        if let Ok(mut m) = self.observed.lock() { *m = None; }
    }
}

struct State {
    app: u32, pid: u32,
    global: Option<u32>,
    proxy: Option<Capture>,
    registry_done: bool,
    probed: bool,
    eligible: Option<Eligible>,
    started_at_ns: Option<u64>,
    live: Arc<Liveness>,
    sequence: Sequence,
    pending: Option<(Meta, File)>,
}
impl State {
    fn revoke(&mut self) { self.retire(StreamStatus::Lost); }

    fn retire(&mut self, status: StreamStatus) {
        self.live.end(status);
        self.pending = None;
        self.eligible = None;
    }

    fn compositor_revoke(&mut self, epoch: u64, reason: WEnum<Reason>) {
        let status = if matches!(reason, WEnum::Value(Reason::Occluded))
            && self.eligible.is_some_and(|e| e.epoch == epoch)
        { StreamStatus::Occluded } else { StreamStatus::Lost };
        self.retire(status);
    }

    fn publish(&mut self, sender:&mpsc::SyncSender<GameFrame>, frame:GameFrame)->io::Result<()>{
        let exact=self.sequence.last.is_some_and(|m|m.identity()==frame.identity()
            && (m.width,m.height,m.stride,m.format)==(frame.width,frame.height,frame.stride,frame.format));
        if !self.live.active() || !Arc::ptr_eq(&self.live,&frame.live)
            || !exact || frame.file.is_none() || !self.sequence.publish(frame.seq) {
            self.revoke(); frame.discard(); return Err(invalid());
        }
        match sender.try_send(frame) {
            Ok(())=>Ok(()),
            Err(mpsc::TrySendError::Full(frame)|mpsc::TrySendError::Disconnected(frame))=>{
                // Full/disconnected may return the frame in TrySendError.
                // Retire BEFORE dropping it so an unexported frame never acks.
                self.revoke();
                frame.discard();
                Err(invalid())
            }
        }
    }
}
impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(s: &mut Self, registry: &wl_registry::WlRegistry, event: wl_registry::Event,
        _: &(), _: &Connection, q: &QueueHandle<Self>) {
        match event {
            wl_registry::Event::Global { name, interface, version }
                if interface == "aurora_game_capture_v1" => {
                if version < 1 || s.global.is_some() { s.revoke(); return; }
                s.global = Some(name);
                s.proxy = Some(registry.bind(name, 1, q, ()));
            }
            wl_registry::Event::GlobalRemove { name } if s.global == Some(name) => s.revoke(),
            _ => {}
        }
    }
}
impl Dispatch<wl_callback::WlCallback, ()> for State {
    fn event(s: &mut Self, _: &wl_callback::WlCallback, _: wl_callback::Event,
        _: &(), _: &Connection, _: &QueueHandle<Self>) { s.registry_done = true; }
}
impl Dispatch<Capture, ()> for State {
    fn event(s: &mut Self, proxy: &Capture, event: Notice, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if !s.live.active() { return; }
        if s.proxy.as_ref() != Some(proxy) { s.revoke(); return; }
        match event {
            Notice::Eligible { epoch_hi, epoch_lo, app_id, game_pid, width, height }
                if s.probed && s.started_at_ns.is_none() && s.eligible.is_none() && app_id == s.app && game_pid == s.pid => {
                s.eligible = Eligible::new(join(epoch_hi, epoch_lo), width, height);
                if s.eligible.is_none() { s.revoke(); }
            }
            Notice::Frame { epoch_hi, epoch_lo, seq_hi, seq_lo, commit_hi, commit_lo,
                pts_hi, pts_lo, width, height, stride, format, fd } => {
                let m = Meta { epoch: join(epoch_hi, epoch_lo), seq: join(seq_hi, seq_lo),
                    commit: join(commit_hi, commit_lo), pts_ns: join(pts_hi, pts_lo), width, height, stride, format };
                let Some((eligible, started_at_ns)) = s.eligible.zip(s.started_at_ns) else {
                    s.revoke(); return;
                };
                let Some(bytes) = s.sequence.admit(eligible, started_at_ns, m) else {
                    s.revoke(); return;
                };
                match snapshot_file(fd, bytes) {
                    Ok(file) => s.pending = Some((m, file)),
                    Err(_) => s.revoke(),
                }
            }
            Notice::Revoked { epoch_hi, epoch_lo, reason } =>
                s.compositor_revoke(join(epoch_hi, epoch_lo), reason),
            // Includes duplicate eligibility, unknown reasons and unavailable.
            // No retry of this object.
            _ => s.revoke(),
        }
    }
}

// No unbounded roundtrip. Dispatch ALL received notices before a pending frame
// may be exported to the encoder (including revoke in the same socket batch).
fn pump(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State) -> io::Result<()> {
    pump_ready(conn,queue,state,TICK)
}

fn poll_wait_ms(wait_allowed:bool,deadline:Instant,now:Instant)->i32 {
    if !wait_allowed{return 0;}
    deadline.saturating_duration_since(now).as_millis().min(TICK.as_millis()) as i32
}

fn pump_ready(conn:&Connection,queue:&mut EventQueue<State>,state:&mut State,wait:Duration)->io::Result<()>{
    let deadline=Instant::now().checked_add(wait).ok_or_else(invalid)?;
    let mut wait_allowed=!wait.is_zero();
    for _ in 0..MAX_DRAIN_ROUNDS {
        let dispatched=queue.dispatch_pending(state).map_err(|_|{state.revoke();invalid()})?;
        if dispatched!=0 || state.pending.is_some(){wait_allowed=false;}
        if !state.live.active(){return Err(invalid());}
        queue.flush().map_err(|_|{state.revoke();invalid()})?;
        let Some(guard)=queue.prepare_read() else {
            // The pinned API requires dispatch_pending before another read
            // attempt: None is not proof that a pending frame is safe.
            wait_allowed=false;
            continue;
        };
        let mut poll=libc::pollfd{fd:conn.as_fd().as_raw_fd(),events:libc::POLLIN,revents:0};
        let millis=poll_wait_ms(wait_allowed,deadline,Instant::now());
        // SAFETY: one valid live descriptor, at most the remaining TICK.
        let ready=unsafe{libc::poll(&mut poll,1,millis)};
        if ready<0 {
            let e=io::Error::last_os_error();
            drop(guard);
            // An interrupted wait is not an empty queue. Retry within this
            // same bounded drain, never publish over a possible revoke.
            if e.kind()==io::ErrorKind::Interrupted{continue;}
            state.revoke(); return Err(e);
        }
        if ready==0 {
            drop(guard);
            if state.live.active(){return Ok(());}
            return Err(invalid());
        }
        if poll.revents!=libc::POLLIN{state.revoke();return Err(invalid());}
        guard.read().map_err(|_|{state.revoke();invalid()})?;
        // Drain every currently ready notice before handing a descriptor over.
        // After a packet, or before export, do not wait another artificial
        // TICK for a producer that cannot emit a second unacknowledged frame.
        wait_allowed=false;
    }
    state.revoke();
    Err(invalid())
}

impl Work {
    fn run(&self) -> io::Result<()> {
        let rt = Builder::new_current_thread().enable_io().enable_time().build()?;
        let peer = ManagedPeer::current().ok_or_else(invalid)?;
        let candidate = Arc::new(rt.block_on(recording_scope::inspect_capture(self.key, &peer)).ok_or_else(invalid)?);
        let scope = RecordingScope { account: self.key.owner, app_id: self.key.app,
            session: self.key.launch, output: candidate.scene.output.clone() };
        let socket = rt.block_on(peer.connect_display()).ok_or_else(invalid)?;
        let conn = Connection::from_socket(socket).map_err(|_| invalid())?;
        let mut queue = conn.new_event_queue::<State>();
        let handle = queue.handle();
        let _registry = conn.display().get_registry(&handle, ());
        conn.display().sync(&handle, ());
        let mut s = State { app: self.key.app, pid: candidate.scene.view.pid,
            global: None, proxy: None, registry_done: false, probed: false,
            eligible: None, started_at_ns: None, live: self.live.clone(),
            sequence: Sequence::default(), pending: None };
        let limit = Instant::now() + START_TIMEOUT;
        while !s.registry_done {
            if !is_live(&self.live, &self.heartbeat) || Instant::now() >= limit { return Err(invalid()); }
            pump(&conn, &mut queue, &mut s)?;
        }
        let proxy = s.proxy.clone().ok_or_else(invalid)?;
        s.probed = true;
        proxy.probe(self.key.app, candidate.scene.view.pid);
        while s.eligible.is_none() {
            if !is_live(&self.live, &self.heartbeat) || Instant::now() >= limit { return Err(invalid()); }
            pump(&conn, &mut queue, &mut s)?;
        }
        let eligible = s.eligible.ok_or_else(invalid)?;
        let verify = |queue: &mut EventQueue<State>, s: &mut State| -> io::Result<Instant> {
            let at = Instant::now();
            let next = rt.block_on(recording_scope::inspect_capture(self.key, &peer));
            if next.as_ref().is_some_and(|observed| observed != candidate.as_ref()) {
                s.revoke();
                return Err(invalid());
            }
            // For a missing IPC witness, prefer any already-ready matching
            // compositor notice (ordinary occlusion has separate handling).
            // An actual replacement or geometry change above never renews.
            pump_ready(&conn, queue, s, Duration::ZERO)?;
            if next.is_some() { Ok(at) } else { s.revoke(); Err(invalid()) }
        };
        let binding = CaptureBinding { scope, eligible, candidate: candidate.clone(),
            live: self.live.clone(), heartbeat: self.heartbeat.clone(), observed: self.observed.clone() };
        let require_current = |s: &mut State| -> io::Result<()> {
            if !binding.is_current() { s.revoke(); return Err(invalid()); }
            Ok(())
        };
        let renew = |queue: &mut EventQueue<State>, s: &mut State, require_existing| {
            binding.verify_observation(require_existing, || verify(queue, s)).inspect_err(|_| s.revoke())
        };
        let mut next = renew(&mut queue, &mut s, false)? + OBSERVE;
        let mut frames = None;
        let mut start_deadline = None;
        while is_live(&self.live, &self.heartbeat) {
            pump(&conn, &mut queue, &mut s)?;
            if Instant::now() >= next {
                // Check the old witness both before and after the asynchronous
                // verification. Do not repair an elapsed gap on this worker.
                next = renew(&mut queue, &mut s, true)? + OBSERVE;
            }
            if !is_live(&self.live, &self.heartbeat) { break; }
            while let Ok(command) = self.incoming.try_recv() {
                if !is_live(&self.live, &self.heartbeat) { break; }
                match command {
                    Command::Start { epoch, frames: tx } if s.started_at_ns.is_none() && epoch == eligible.epoch => {
                        // Start verifies and installs a continuous observation just like a
                        // periodic renewal; never discard its newly established timestamp.
                        next = renew(&mut queue, &mut s, true)? + OBSERVE;
                        if !is_live(&self.live, &self.heartbeat) { break; }
                        require_current(&mut s)?;
                        let (hi, lo) = pair(epoch);
                        // The compositor stamps actual buffer commits in
                        // CLOCK_MONOTONIC. Recheck this request's boundary
                        // before accepting any fd, even for the first frame.
                        s.started_at_ns = Some(monotonic_start_ns()?);
                        proxy.start(hi, lo);
                        frames = Some(tx);
                        start_deadline = Some(Instant::now() + START_TIMEOUT);
                    }
                    Command::Release(seq) if s.started_at_ns.is_some() => {
                        // An acknowledgement can trigger the next producer
                        // acquisition. Don't send it past an already queued revoke.
                        pump_ready(&conn, &mut queue, &mut s, Duration::ZERO)?;
                        if !is_live(&self.live,&self.heartbeat){break;}
                        require_current(&mut s)?;
                        if !s.sequence.release(seq) { s.revoke(); return Err(invalid()); }
                        let (hi, lo) = pair(seq);
                        proxy.release(hi, lo);
                    }
                    _ => return Err(invalid()),
                }
            }
            if !is_live(&self.live, &self.heartbeat) { break; }
            if let Some((m, file)) = s.pending.take() {
                // Drain queued/currently readable revocations before export.
                // Pending cannot be replaced: one exact unacknowledged sequence.
                // Do not add a speculative 20ms wait after each verified frame.
                pump_ready(&conn,&mut queue,&mut s,Duration::ZERO)?;
                if !is_live(&self.live, &self.heartbeat) { break; }
                if start_deadline.is_some_and(|end| Instant::now() >= end) { s.revoke(); return Err(invalid()); }
                // Do not export a pending immutable descriptor with an
                // expired/superseded geometry observation, even while the
                // UI heartbeat is live. This is a local lock check, not IPC
                // per frame; the private producer still validates each commit.
                require_current(&mut s)?;
                let Some(sender)=frames.as_ref() else {s.revoke();return Err(invalid());};
                let frame = GameFrame::pending(m, file, self.commands.clone(), self.live.clone());
                s.publish(sender,frame)?;
                start_deadline = None;
            }
            if start_deadline.is_some_and(|end| Instant::now() >= end) { s.revoke(); return Err(invalid()); }
        }
        // Disconnect also revokes; the explicit stop is best effort on local
        // cancellation, never reuses a revoked epoch.
        if s.started_at_ns.is_some() {
            let (hi, lo) = pair(eligible.epoch);
            proxy.stop(hi, lo);
        }
        proxy.destroy();
        let _ = queue.flush();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn meta() -> Meta { Meta { epoch: 0x1_00000002, seq: 1, commit: 2, pts_ns: 3,
        width: 640, height: 480, stride: 2560, format: XR24 } }
    #[test]
    fn ui_w12_game_capture_sequence_and_geometry() {
        let a = meta();
        let e = Eligible::new(a.epoch, a.width, a.height).unwrap();
        assert_eq!(join(pair(a.epoch).0, pair(a.epoch).1), a.epoch);
        let mut s = Sequence::default();
        assert_eq!(s.admit(e, 1, a), Some(1228800));
        assert!(s.admit(e, 1, Meta { seq: 2, commit: 3, pts_ns: 4, ..a }).is_none());
        assert!(!s.release(2)); assert!(!s.release(1));
        assert!(s.publish(1)); assert!(!s.publish(1));
        assert!(s.release(1)); assert!(!s.release(1));
        for m in [a, Meta { epoch: 9, ..a }, Meta { seq: 2, commit: 2, pts_ns: 5, ..a },
            Meta { seq: 2, commit: 3, pts_ns: 3, ..a }, Meta { seq: 2, commit: 3, pts_ns: 5, width: 639, ..a },
            Meta { seq: 2, commit: 3, pts_ns: 5, format: 0, ..a },
            Meta { seq: 2, commit: 3, pts_ns: 5, stride: u32::MAX, ..a }] {
            assert!(s.admit(e, 1, m).is_none());
        }
        assert!(s.admit(e, 1, Meta { seq: 2, commit: 3, pts_ns: 4, format: AR24, ..a }).is_some());
        assert!(Eligible::new(0, 640, 480).is_none());
        assert!(frame_size(16384, 16384, 65536, XR24).is_none());
    }
    #[test]
    fn w52_capture_rejects_pre_start_and_boundary_timestamp_before_admitting_fd() {
        let a = meta();
        let e = Eligible::new(a.epoch, a.width, a.height).unwrap();
        let start = 200;
        let mut seq = Sequence::default();
        for pts_ns in [199, 200] {
            assert!(seq.admit(e, start, Meta { pts_ns, ..a }).is_none());
            assert!(seq.last.is_none());
            assert!(!seq.publish(a.seq));
            assert!(!seq.release(a.seq));
        }
        assert!(seq.admit(e, 0, Meta { pts_ns: 201, ..a }).is_none());
        assert!(seq.admit(e, start, Meta { pts_ns: 201, ..a }).is_some());
        assert!(seq.publish(a.seq));
        assert!(seq.release(a.seq));
        let next = Meta { seq: 2, commit: 3, pts_ns: 201, ..a };
        assert!(seq.admit(e, start, next).is_none());
        assert!(seq.admit(e, start, Meta { pts_ns: 202, ..next }).is_some());
    }
    // Synthetic anonymous sealed memfd only: no game/session/actual image I/O.
    fn synthetic_file(size: u64, seal: bool) -> File {
        use std::os::fd::FromRawFd;
        // SAFETY: NUL-terminated constant name; returned descriptor is owned.
        let fd = unsafe { libc::memfd_create(c"aurora-capture-fixture".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING) };
        assert!(fd >= 0);
        let f = unsafe { File::from_raw_fd(fd) };
        f.set_len(size).unwrap();
        if seal {
            let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
            assert_eq!(unsafe { libc::fcntl(fd, libc::F_ADD_SEALS, seals) }, 0);
        }
        f
    }
    fn readonly(f: &File) -> OwnedFd {
        File::open(format!("/proc/self/fd/{}", f.as_raw_fd())).unwrap().into()
    }
    #[test]
    fn ui_w12_game_capture_fd_is_readonly_immutable_and_exact_size() {
        let f = synthetic_file(64, true);
        assert!(snapshot_file(readonly(&f), 64).is_ok());
        assert!(snapshot_file(readonly(&f), 63).is_err());
        assert!(snapshot_file(f.into(), 64).is_err()); // sealed but original writer FD
        let writable = synthetic_file(64, false);
        assert!(snapshot_file(readonly(&writable), 64).is_err());
    }
    #[test]
    fn ui_w12_game_capture_revoked_batch_discards_pending_snapshot() {
        let m = meta();
        let live = Arc::new(Liveness::default());
        let f = synthetic_file(64, true);
        let mut s = State { app: 7, pid: 100, global: None, proxy: None, registry_done: true,
            probed: true, eligible: Eligible::new(m.epoch, m.width, m.height), started_at_ns: Some(1),
            live: live.clone(), sequence: Sequence::default(),
            pending: Some((m, snapshot_file(readonly(&f), 64).unwrap())) };
        s.revoke();
        assert!(s.pending.is_none());
        assert!(s.eligible.is_none());
        assert!(!live.active());
    }

    #[test]
    fn w52_only_exact_compositor_occlusion_remains_distinct_from_source_loss() {
        let m = meta();
        for (epoch, reason, expected) in [
            (m.epoch, Reason::Occluded, StreamStatus::Occluded),
            (m.epoch + 1, Reason::Occluded, StreamStatus::Lost),
            (m.epoch, Reason::SourceLost, StreamStatus::Lost),
        ] {
            let live = Arc::new(Liveness::default());
            let mut s = State { app: 7, pid: 100, global: None, proxy: None, registry_done: true,
                probed: true, eligible: Eligible::new(m.epoch, m.width, m.height), started_at_ns: Some(1),
                live: live.clone(), sequence: Sequence::default(),
                pending: Some((m, synthetic_file(64, true))) };
            s.compositor_revoke(epoch, WEnum::Value(reason));
            assert_eq!(live.status(), expected);
            assert!(s.pending.is_none() && s.eligible.is_none());
            assert!(!live.active());
        }
    }

    struct ScopedLeaseClock(Option<Instant>);
    impl ScopedLeaseClock {
        fn start(now: Instant) -> Self {
            Self(TEST_LEASE_NOW.with(|slot| slot.replace(Some(now))))
        }
        fn set(&self, now: Instant) {
            TEST_LEASE_NOW.with(|slot| slot.set(Some(now)));
        }
    }
    impl Drop for ScopedLeaseClock {
        fn drop(&mut self) {
            TEST_LEASE_NOW.with(|slot| slot.set(self.0));
        }
    }

    #[test]
    fn w41_capture_live_heartbeat_does_not_extend_retired_observation() {
        let start = Instant::now();
        let clock = ScopedLeaseClock::start(start);
        let (worker,scope)=fixture_worker();
        let (_tx,rx)=mpsc::sync_channel(1);
        let mut frames=GameFrames { binding:worker.binding(&scope).unwrap(),frames:fixture_inbox(rx),delivered:None,audio_consumed:false };
        assert!(frames.is_live());

        // A heartbeat at the last valid instant is accepted, but it renews
        // only the heartbeat, never the timestamp of the observed witness.
        let boundary = start + LEASE;
        clock.set(boundary);
        worker.touch();
        assert!(worker.live());
        assert!(frames.is_live());
        assert_eq!(*worker.heartbeat.lock().unwrap(), boundary);
        assert_eq!(worker.observed.lock().unwrap().as_ref().unwrap().at, start);

        clock.set(boundary + TICK);
        // The heartbeat alone is still fresh. The frozen witness fence now
        // retires the worker itself on touch, before the consumer checks it.
        assert!(is_live(&worker.live, &worker.heartbeat));
        worker.touch();
        assert!(!worker.live());
        assert_eq!(worker.live.status(), StreamStatus::Lost);
        assert_eq!(*worker.heartbeat.lock().unwrap(), boundary);
        assert!(!frames.is_live());
        worker.observed.lock().unwrap().as_mut().unwrap().at=lease_now();
        worker.touch();
        assert_eq!(*worker.heartbeat.lock().unwrap(), boundary);
        assert!(!frames.is_live());
        assert!(frames.next_frame(TICK).is_err());
        assert!(!worker.live());
        assert!(worker.scope().is_none());
        assert!(worker.binding(&scope).is_err());
        assert_eq!(worker.live.status(), StreamStatus::Lost);
        let (worker,scope)=fixture_worker();
        let (_tx,rx)=mpsc::sync_channel(1);
        let frames=GameFrames { binding:worker.binding(&scope).unwrap(),frames:fixture_inbox(rx),delivered:None,audio_consumed:false };
        assert!(!worker.cancel_for_resolution_change(20,56));
        assert!(frames.is_live());
        assert!(worker.cancel_for_resolution_change(20,55));
        assert!(!frames.is_live());
    }

    fn fixture_worker() -> (Worker, RecordingScope) {
        use crate::{odin_sway::focus::{RecordingCandidate, View},
            bigpicture::system::recording_audio::GamePlaybackOwner};
        let live = Arc::new(Liveness::default());
        let now = lease_now();
        let heartbeat = Arc::new(Mutex::new(now));
        let scope = RecordingScope { account: 1, app_id: 7, session: 9, output: "DSI-1".into() };
        let m = meta();
        let candidate = Arc::new(VerifiedCandidate {
            scene: RecordingCandidate { view: View {id: 9, pid: 20}, started: 55,
                output: scope.output.clone(), mode: (640, 480, Some(60_000)), workspace: 2 },
            playback_owner: GamePlaybackOwner::new(20, 55, "/app-aurora-game7-10.scope/nested".into()).unwrap(),
            geometry: Some(recording_scope::GeometryWitness::synthetic()),
        });
        let observed = Arc::new(Mutex::new(Some(Observation { scope: scope.clone(),
            eligible: Eligible::new(m.epoch, m.width, m.height).unwrap(), candidate, at: now })));
        let (commands, _) = mpsc::channel();
        (Worker { live, inbox:Arc::new(FrameInbox::default()), heartbeat, observed, claimed: AtomicBool::new(false),
            audio_intended: AtomicBool::new(false), commands }, scope)
    }

    fn fixture_observation(binding: &CaptureBinding, at: Instant) -> Observation {
        Observation { scope: binding.scope.clone(), eligible: binding.eligible,
            candidate: binding.candidate.clone(), at }
    }

    #[test]
    fn w53_start_verify_renews_continuous_observation_without_repairing_gap() {
        let origin = Instant::now();
        let clock = ScopedLeaseClock::start(origin);
        let (worker, scope) = fixture_worker();
        let binding = worker.binding(&scope).unwrap();
        let begin = origin + Duration::from_millis(500);
        clock.set(begin);
        worker.touch();
        assert_eq!(binding.verify_observation(true, || {
            clock.set(origin + LEASE); // last valid tick of previous observation
            Ok(begin)
        }).unwrap(), begin);
        clock.set(origin + LEASE + TICK);
        assert!(binding.is_current(), "first frame can arrive beyond the old lease");
        assert_eq!(binding.observed.lock().unwrap().as_ref().unwrap().at, begin);

        for gap_before_verify in [true, false] {
            clock.set(origin);
            let (worker, scope) = fixture_worker();
            let binding = worker.binding(&scope).unwrap();
            clock.set(begin);
            worker.touch();
            let after_gap = origin + LEASE + TICK;
            if gap_before_verify { clock.set(after_gap); }
            let mut invoked = false;
            assert!(binding.verify_observation(true, || {
                invoked = true;
                clock.set(after_gap);
                Ok(begin)
            }).is_err());
            assert_eq!(invoked, !gap_before_verify);
            assert_eq!(binding.live.status(), StreamStatus::Lost);
            assert_eq!(binding.observed.lock().unwrap().as_ref().unwrap().at, origin);
        }

        for geometry_change in [false, true] {
            clock.set(origin);
            let (worker, scope) = fixture_worker();
            let binding = worker.binding(&scope).unwrap();
            let mut current = binding.observed.lock().unwrap();
            let other = Arc::make_mut(&mut current.as_mut().unwrap().candidate);
            if geometry_change { other.geometry = None; } else { other.scene.view.id += 1; }
            drop(current);
            assert!(binding.verify_observation(true, || panic!("retired candidate must not be verified")).is_err());
            assert_eq!(binding.live.status(), StreamStatus::Lost);
        }
    }

    #[test]
    fn w52_capture_witness_cannot_renew_after_a_gap_or_from_the_future() {
        let (worker, scope) = fixture_worker();
        let binding = worker.binding(&scope).unwrap();
        let start = Instant::now();
        let on_time = start + LEASE;
        let late = on_time + Duration::from_millis(1);
        let mut slot = None;

        assert!(!Observation::install_at(&mut slot, fixture_observation(&binding, late), on_time));
        assert!(Observation::install_at(&mut slot, fixture_observation(&binding, start), start));
        assert!(!Observation::install_at(&mut slot, fixture_observation(&binding, on_time), late));
        assert!(!Observation::install_at(&mut slot, fixture_observation(&binding, late), late));
        assert_eq!(slot.as_ref().unwrap().at, start);
        let mut continuous = Some(fixture_observation(&binding, start));
        assert!(Observation::install_at(&mut continuous, fixture_observation(&binding, on_time), on_time));
        assert!(!Observation::install_at(&mut continuous, fixture_observation(&binding, start), on_time));
        assert_eq!(continuous.as_ref().unwrap().at, on_time);
    }

    #[test]
    fn w52_capture_witness_cannot_inherit_same_title_view_or_changed_output() {
        let (worker, scope) = fixture_worker();
        let binding = worker.binding(&scope).unwrap();
        let now = Instant::now();
        let mut slot = Some(fixture_observation(&binding, now));
        for change in 0..7 {
            let mut next = fixture_observation(&binding, now);
            match change {
                0 => next.scope.output.push_str("-replacement"),
                1 => next.eligible.epoch += 1,
                2 => next.eligible.width += 1,
                3 => Arc::make_mut(&mut next.candidate).scene.view.id += 1,
                4 => Arc::make_mut(&mut next.candidate).scene.mode.0 += 1,
                5 => Arc::make_mut(&mut next.candidate).geometry = None,
                _ => next.candidate = Arc::new(binding.candidate.as_ref().clone()),
            }
            assert!(!Observation::install_at(&mut slot, next, now), "change {change}");
        }
        assert!(slot.unwrap().matches_at(&binding.scope, binding.eligible, &binding.candidate, now));
    }

    #[test]
    fn w52_expired_witness_retires_queued_frame_even_with_live_ui_heartbeat() {
        let (mut worker, scope) = fixture_worker();
        let (commands, incoming) = mpsc::channel();
        worker.commands = commands;
        let mut consumer = worker.open(&scope).unwrap();
        let Command::Start { frames: sender, .. } = incoming.try_recv().unwrap() else {
            panic!("expected one exclusive start");
        };
        let mut queued = fixture_frame(&consumer.binding);
        queued.commands = worker.commands.clone();
        sender.send(queued).unwrap();
        worker.observed.lock().unwrap().as_mut().unwrap().at = Instant::now() - LEASE - TICK;
        *worker.heartbeat.lock().unwrap() = Instant::now();
        worker.touch();

        assert_eq!(worker.live.status(), StreamStatus::Lost);
        assert!(worker.inbox.receiver.lock().unwrap().is_none());
        assert!(incoming.try_recv().is_err()); // No Release or second Start.
        assert!(consumer.next_frame(Duration::ZERO).is_err());
        assert!(worker.open(&scope).is_err());
    }

    fn fixture_inbox(rx:mpsc::Receiver<GameFrame>)->Arc<FrameInbox>{
        Arc::new(FrameInbox{receiver:Mutex::new(Some(rx))})
    }
    fn fixture_frame(binding: &CaptureBinding) -> GameFrame {
        let m = meta();
        let (commands, _) = mpsc::channel();
        GameFrame::pending(m, synthetic_file(64, true), commands, binding.live.clone())
    }

    #[test]
    fn w13_game_audio_intent_requires_original_current_delivered_frame_and_is_one_shot() {
        let (worker, scope) = fixture_worker();
        let mut wrong = scope.clone();
        wrong.session += 1;
        assert!(worker.begin_audio_intent(&wrong, Arc::new(|| true)).is_err());
        let intent = worker.begin_audio_intent(&scope, Arc::new(|| true)).unwrap();
        assert!(worker.begin_audio_intent(&scope, Arc::new(|| true)).is_err());
        let (tx, frames) = mpsc::sync_channel(1);
        let mut native = GameFrames { binding: worker.binding(&scope).unwrap(), frames:fixture_inbox(frames),
            delivered:None, audio_consumed:false };
        tx.send(fixture_frame(&native.binding)).unwrap();
        // Actual producer's first delivery is released for codec negotiation.
        let probe = native.next_frame(TICK).unwrap().unwrap();
        let mut next = fixture_frame(&native.binding);
        next.seq += 1; next.commit += 1; next.pts_ns += 37_000_000;
        drop(probe);
        tx.send(next).unwrap();
        let frame = native.next_frame(TICK).unwrap().unwrap();
        let receipt = native.confirm_game_audio(intent, &frame).unwrap();
        receipt.revoke(); // No PipeWire, device, game or PCM is opened.

        for failure in ["late-frame", "foreign-epoch-source", "wrong-epoch", "expired", "scope-revoked",
            "declined", "stale-observation", "wrong-candidate"] {
            let (worker, scope) = fixture_worker();
            let allowed = Arc::new(AtomicBool::new(true));
            let check = allowed.clone();
            let mut intent = worker.begin_audio_intent(&scope, Arc::new(move || check.load(Ordering::Acquire))).unwrap();
            let (tx, frames) = mpsc::sync_channel(1);
            let mut native = GameFrames { binding: worker.binding(&scope).unwrap(), frames:fixture_inbox(frames),
                delivered:None, audio_consumed:false };
            tx.send(fixture_frame(&native.binding)).unwrap();
            let mut frame = native.next_frame(TICK).unwrap().unwrap();
            match failure {
                "late-frame" => frame.seq += 1, // not the actual delivered buffer
                "foreign-epoch-source" => frame.live = Arc::new(Liveness::default()),
                "wrong-epoch" => frame.epoch += 1,
                "stale-observation" => worker.observed.lock().unwrap().as_mut().unwrap().at = Instant::now() - LEASE - TICK,
                "wrong-candidate" => {
                    let mut sample = worker.observed.lock().unwrap();
                    let sample = sample.as_mut().unwrap();
                    let mut other = sample.candidate.as_ref().clone();
                    other.scene.started += 1;
                    sample.candidate = Arc::new(other);
                }
                "expired" => intent.expires = Instant::now() - Duration::from_secs(1),
                "scope-revoked" => worker.cancel(),
                "declined" => allowed.store(false, Ordering::Release),
                _ => unreachable!(),
            }
            assert!(native.confirm_game_audio(intent, &frame).is_err(), "{failure}");
        }
    }

    #[test]
    fn w50_snapshot_does_not_take_reserved_recording_or_existing_claim() {
        let (mut worker, scope) = fixture_worker();
        let (commands, incoming) = mpsc::channel();
        worker.commands = commands;
        let _intent = worker.begin_audio_intent(&scope, Arc::new(|| true)).unwrap();
        assert!(worker.open_snapshot(&scope).is_err());
        assert!(!worker.claimed.load(Ordering::Acquire));
        assert!(worker.live());
        assert!(incoming.try_recv().is_err());
        let recorder = worker.open(&scope).unwrap();
        assert!(matches!(incoming.try_recv(), Ok(Command::Start { .. })));
        assert!(worker.open_snapshot(&scope).is_err());
        assert!(recorder.is_live());
        assert!(incoming.try_recv().is_err());
    }

    #[test]
    fn w50_snapshot_holds_one_frame_and_retires_without_release() {
        let (mut worker, scope) = fixture_worker();
        let (commands, incoming) = mpsc::channel();
        worker.commands = commands;
        let mut snapshot = worker.open_snapshot(&scope).unwrap();
        let Command::Start { frames, .. } = incoming.try_recv().unwrap() else {
            panic!("expected one exclusive start");
        };
        assert!(worker.open_snapshot(&scope).is_err());
        assert!(worker.open(&scope).is_err());
        assert!(worker.begin_audio_intent(&scope, Arc::new(|| true)).is_err());
        let mut frame = fixture_frame(&snapshot.frames.binding);
        let bytes = frame_size(frame.width, frame.height, frame.stride, frame.format).unwrap();
        let sealed = synthetic_file(bytes, true);
        frame.file = Some(snapshot_file(readonly(&sealed), bytes).unwrap());
        frame.commands = worker.commands.clone();
        frames.send(frame).unwrap();
        assert!(snapshot.wait_frame(TICK).unwrap());
        assert!(snapshot.frame().is_some());
        assert!(snapshot.is_live());
        drop(snapshot);
        assert!(!worker.live());
        assert!(incoming.try_recv().is_err()); // Never sends Release.
        assert!(worker.open_snapshot(&scope).is_err());
    }

    #[test]
    fn w51_game_capture_revocation_closes_queued_single_slot_without_release() {
        let (mut worker,scope)=fixture_worker();
        let (commands,incoming)=mpsc::channel();
        worker.commands=commands;
        let mut consumer=worker.open(&scope).unwrap();
        let Command::Start{frames:sender,..}=incoming.try_recv().unwrap() else {panic!("one start")};
        let mut queued=fixture_frame(&consumer.binding);
        queued.commands=worker.commands.clone();
        sender.send(queued).unwrap();
        worker.cancel();
        // Revoking the observer closes the receiver immediately while the
        // consumer object is still alive. No stale queued Release or delivery.
        assert!(worker.inbox.receiver.lock().unwrap().is_none());
        assert!(incoming.try_recv().is_err());
        assert!(consumer.next_frame(Duration::ZERO).is_err());
        let mut late=fixture_frame(&consumer.binding);
        late.commands=worker.commands.clone();
        assert!(matches!(sender.try_send(late),Err(mpsc::TrySendError::Disconnected(_))));
        assert!(incoming.try_recv().is_err());
    }

    #[test]
    fn w51_game_capture_one_successful_publication_releases_exactly_once_on_drop() {
        let (worker,scope)=fixture_worker();
        let binding=worker.binding(&scope).unwrap();
        let (commands,incoming)=mpsc::channel();
        let mut frame=fixture_frame(&binding);
        frame.commands=commands;
        let mut state=State{app:7,pid:20,global:None,proxy:None,registry_done:true,probed:true,
            eligible:Some(binding.eligible),started_at_ns:Some(1),live:binding.live.clone(),
            sequence:Sequence::default(),pending:None};
        assert!(state.sequence.admit(binding.eligible,1,meta()).is_some());
        let (sender,receiver)=mpsc::sync_channel(1);
        state.publish(&sender,frame).unwrap();
        assert!(incoming.try_recv().is_err());
        let mut consumer=GameFrames { binding, frames:fixture_inbox(receiver), delivered:None, audio_consumed:false };
        let held=consumer.next_frame(TICK).unwrap().unwrap();
        assert!(incoming.try_recv().is_err());
        let seq=held.seq;
        drop(held);
        assert!(matches!(incoming.try_recv(),Ok(Command::Release(n)) if n==seq));
        assert!(state.sequence.release(seq));
        assert!(!state.sequence.release(seq));
        assert!(incoming.try_recv().is_err());
    }

    #[test]
    fn m51l_duplicate_completion_after_stride_change_retires_only_original_stream() {
        use std::io::Read;
        let _clock = ScopedLeaseClock::start(Instant::now());
        for duplicate_before_delivery in [false, true] {
            let (worker, scope) = fixture_worker();
            let binding = worker.binding(&scope).unwrap();
            let eligible = binding.eligible;
            let (commands, acknowledgements) = mpsc::channel();
            let mut state = State { app: scope.app_id, pid: 20, global: None, proxy: None,
                registry_done: true, probed: true, eligible: Some(eligible), started_at_ns: Some(1),
                live: binding.live.clone(), sequence: Sequence::default(), pending: None };
            let (send, recv) = mpsc::sync_channel(1);
            let mut consumer = GameFrames { binding, frames: fixture_inbox(recv),
                delivered: None, audio_consumed: false };
            let first = meta();
            let first_bytes = frame_size(first.width, first.height, first.stride, first.format).unwrap();
            assert_eq!(state.sequence.admit(eligible, 1, first), Some(first_bytes));
            let pixels = vec![0x11; first_bytes as usize];
            state.publish(&send, GameFrame::pending(first, synthetic_pixels(&pixels),
                commands.clone(), state.live.clone())).unwrap();
            assert!(acknowledgements.try_recv().is_err());
            let mut held = consumer.next_frame(Duration::ZERO).unwrap().unwrap();
            let mut seen = Vec::new();
            held.file.as_mut().unwrap().read_to_end(&mut seen).unwrap();
            assert_eq!(seen, pixels);
            drop(held);
            assert!(matches!(acknowledgements.try_recv(), Ok(Command::Release(seq)) if seq == first.seq));
            assert!(state.sequence.release(first.seq));
            assert!(!state.sequence.release(first.seq));
            assert!(acknowledgements.try_recv().is_err());

            // A legal stride change is a new descriptor, not a second completion
            // of the released frame. Its pixel/padding bytes are distinct.
            let second = Meta { seq: first.seq + 1, commit: first.commit + 1,
                pts_ns: first.pts_ns + 1, stride: first.stride + 4, ..first };
            let second_bytes = frame_size(second.width, second.height, second.stride, second.format).unwrap();
            assert_eq!(state.sequence.admit(eligible, 1, second), Some(second_bytes));
            let padded = vec![0x22; second_bytes as usize];
            state.publish(&send, GameFrame::pending(second, synthetic_pixels(&padded),
                commands.clone(), state.live.clone())).unwrap();
            let outstanding = if duplicate_before_delivery { None } else {
                let mut delivered = consumer.next_frame(Duration::ZERO).unwrap().unwrap();
                assert_eq!(delivered.stride, second.stride);
                let mut received = Vec::new();
                delivered.file.as_mut().unwrap().read_to_end(&mut received).unwrap();
                assert_eq!(received, padded);
                Some(delivered)
            };
            assert!(acknowledgements.try_recv().is_err());
            assert!(state.publish(&send, GameFrame::pending(second, synthetic_pixels(&padded),
                commands.clone(), state.live.clone())).is_err());
            assert_eq!(consumer.status(), StreamStatus::Lost);
            drop(outstanding);
            assert!(consumer.next_frame(Duration::ZERO).is_err());
            assert!(consumer.frames.receiver.lock().unwrap().is_none());
            assert_eq!(consumer.close(), StreamStatus::Lost);
            assert!(acknowledgements.try_recv().is_err());

            // New token, same numeric epoch and geometry are not old ownership.
            let (replacement, replacement_scope) = fixture_worker();
            let fresh = replacement.binding(&replacement_scope).unwrap();
            assert_eq!(fresh.eligible, eligible);
            let (fresh_send, fresh_recv) = mpsc::sync_channel(1);
            let (fresh_cmd, fresh_acks) = mpsc::channel();
            let mut snapshot = GameSnapshot { frames: GameFrames { binding: fresh.clone(),
                frames: fixture_inbox(fresh_recv), delivered: None, audio_consumed: false }, frame: None };
            let replacement_pixels = vec![0x33; first_bytes as usize];
            fresh_send.send(GameFrame::pending(first, synthetic_pixels(&replacement_pixels),
                fresh_cmd.clone(), fresh.live.clone())).unwrap();
            assert!(snapshot.wait_frame(Duration::ZERO).unwrap());
            let mut got = Vec::new();
            snapshot.frame.as_mut().unwrap().file.as_mut().unwrap().read_to_end(&mut got).unwrap();
            assert_eq!(got, replacement_pixels);
            assert!(snapshot.wait_frame(Duration::ZERO).is_err(), "duplicate one-shot completion must retire");
            assert!(snapshot.frame().is_none());
            assert_eq!(fresh.live.status(), StreamStatus::Closed);
            assert!(fresh_acks.try_recv().is_err(), "one-shot must not request another frame");
            assert!(acknowledgements.try_recv().is_err(), "new completion cannot acknowledge old lease");
        }
    }

    #[test]
    fn w51_game_capture_pre_export_poll_has_no_artificial_wait() {
        let now=Instant::now();
        let end=now+TICK;
        assert_eq!(poll_wait_ms(true,end,now),20);
        assert_eq!(poll_wait_ms(true,end,now+Duration::from_millis(12)),8);
        assert_eq!(poll_wait_ms(true,end,end+TICK),0);
        assert_eq!(poll_wait_ms(false,end,now),0);
    }

    #[test]
    fn w51_game_capture_failed_publication_never_releases_unexported_sequence() {
        for disconnected in [false,true] {
            let (worker,scope)=fixture_worker();
            let binding=worker.binding(&scope).unwrap();
            let (commands,incoming)=mpsc::channel();
            let mut frame=fixture_frame(&binding);
            frame.commands=commands;
            let m=meta();
            let mut state=State{app:7,pid:20,global:None,proxy:None,registry_done:true,probed:true,
                eligible:Some(binding.eligible),started_at_ns:Some(1),live:binding.live.clone(),
                sequence:Sequence::default(),pending:None};
            assert!(state.sequence.admit(binding.eligible,1,m).is_some());
            let (sender,receiver)=mpsc::sync_channel(0);
            let _receiver=if disconnected {drop(receiver);None}else{Some(receiver)};
            assert!(state.publish(&sender,frame).is_err());
            assert!(!state.live.active());
            assert!(state.eligible.is_none());
            assert!(incoming.try_recv().is_err());
        }
    }

    #[test]
    fn w51_game_capture_consumer_retires_old_epoch_order_and_dimensions() {
        for invalid in [0,1,2,3,4,5] {
            let (worker,scope)=fixture_worker();
            let (tx,rx)=mpsc::sync_channel(1);
            let mut stream=GameFrames{binding:worker.binding(&scope).unwrap(),frames:fixture_inbox(rx),
                delivered:None,audio_consumed:false};
            tx.send(fixture_frame(&stream.binding)).unwrap();
            drop(stream.next_frame(TICK).unwrap().unwrap());
            let mut frame=fixture_frame(&stream.binding);
            frame.seq+=1;frame.commit+=1;frame.pts_ns+=37_000_000;
            match invalid {
                0=>frame.epoch+=1,
                1=>frame.seq=0,
                2=>frame.commit=2,
                3=>frame.pts_ns=2,
                4=>frame.width+=1,
                _=>frame.height+=1,
            }
            tx.send(frame).unwrap();
            assert!(stream.next_frame(TICK).is_err());
            assert!(!worker.live());
            assert!(stream.frames.receiver.lock().unwrap().is_none());
        }
    }

    // An actual sealed, read-only synthetic descriptor. No compositor or real capture.
    fn synthetic_pixels(pixels: &[u8]) -> File {
        use std::os::unix::fs::FileExt;
        let writer = synthetic_file(pixels.len() as u64, false);
        writer.write_all_at(pixels, 0).unwrap();
        let seals = libc::F_SEAL_WRITE | libc::F_SEAL_GROW | libc::F_SEAL_SHRINK | libc::F_SEAL_SEAL;
        // SAFETY: live synthetic memfd; no mappings or outstanding writes.
        assert_eq!(unsafe { libc::fcntl(writer.as_raw_fd(), libc::F_ADD_SEALS, seals) }, 0);
        snapshot_file(readonly(&writer), pixels.len() as u64).unwrap()
    }

    #[test]
    fn w53_m43j_retiring_old_inbox_cannot_release_an_unread_live_foreign_frame() {
        let old = Liveness::default();
        let other = Arc::new(Liveness::default());
        let inbox = FrameInbox::default();
        let (frames, receiver) = mpsc::sync_channel(1);
        inbox.install(&old, receiver).unwrap();
        let (commands, acks) = mpsc::channel();
        let m = Meta { width: 1, height: 1, stride: 4, ..meta() };
        frames.send(GameFrame::pending(m, synthetic_pixels(&[42, 23, 51, 255]),
            commands.clone(), other.clone())).unwrap();
        // The old owner retires before next_frame can reject this late descriptor.
        retire_stream(&old, &inbox, StreamStatus::Lost);
        assert!(inbox.receiver.lock().unwrap().is_none());
        assert!(other.active());
        assert!(matches!(acks.try_recv(), Err(mpsc::TryRecvError::Empty)),
            "discarding unread late pixels acknowledged a different live producer");
    }

    #[test]
    fn w53_m43j_snapshot_rebuild_and_resize_keep_old_pixels_out_of_new_lease() {
        use std::io::Read;
        let clock = ScopedLeaseClock::start(Instant::now());
        let origin = lease_now();
        for (new_width, next_game) in [(1, true), (2, false)] {
            clock.set(origin);
            let open = |width: u32, next_game: bool| {
                let (mut worker, mut scope) = fixture_worker();
                if next_game { scope.app_id += 1; scope.session += 1; }
                {
                    let mut slot = worker.observed.lock().unwrap();
                    let o = slot.as_mut().unwrap();
                    o.scope = scope.clone();
                    o.eligible = Eligible::new(meta().epoch, width, 1).unwrap();
                    if next_game { Arc::make_mut(&mut o.candidate).scene.view.id += 1; }
                }
                let (cmd, acks) = mpsc::channel();
                worker.commands = cmd;
                let shot = worker.open_snapshot(&scope).unwrap();
                let Command::Start { frames, .. } = acks.try_recv().unwrap() else { panic!("one start") };
                (worker, shot, frames, acks)
            };
            let pending = |width: u32, pixels: &[u8], worker: &Worker| {
                let m = Meta { width, height: 1, stride: width * 4, ..meta() };
                assert_eq!(frame_size(m.width, m.height, m.stride, m.format), Some(pixels.len() as u64));
                GameFrame::pending(m, synthetic_pixels(pixels), worker.commands.clone(), worker.live.clone())
            };
            let (old, mut prior, late, old_acks) = open(1, false);
            let before = [42, 23, 51, 255];
            late.send(pending(1, &before, &old)).unwrap();
            assert!(prior.wait_frame(Duration::ZERO).unwrap());
            let mut seen = [0; 4];
            prior.frame().unwrap().file().read_exact(&mut seen).unwrap();
            assert_eq!(seen, before);
            assert!(!old.cancel_for_resolution_change(20, 56)); // unrelated process birth
            assert!(prior.frame().is_some());
            assert!(old.cancel_for_resolution_change(20, 55));
            assert!(prior.frame().is_none());

            clock.set(origin + TICK);
            let (new, mut current, producer, new_acks) = open(new_width, next_game);
            assert!(!current.wait_frame(Duration::ZERO).unwrap());
            assert!(current.frame().is_none()); // no fabricated black success while waiting
            assert!(late.try_send(pending(1, &before, &old)).is_err());
            drop(prior);
            assert!(current.is_live());
            let black = vec![0; (new_width * 4) as usize]; // a real black commit is legitimate
            producer.send(pending(new_width, &black, &new)).unwrap();
            assert!(current.wait_frame(Duration::ZERO).unwrap());
            let frame = current.frame().unwrap();
            assert_eq!(frame.width, new_width);
            let mut pixels = Vec::new();
            frame.file().read_to_end(&mut pixels).unwrap();
            assert_eq!(pixels, black);
            drop(current);
            assert!(old_acks.try_recv().is_err() && new_acks.try_recv().is_err());
        }
    }

    #[test]
    fn w53_m46z_overlay_focus_loss_and_close_retire_one_shot_before_or_after_delivery() {
        use std::io::Read;
        // Freeze only the fixture's lease clock; no game, device, account or capture.
        let _clock = ScopedLeaseClock::start(Instant::now());
        for expected in [StreamStatus::Occluded, StreamStatus::Lost, StreamStatus::Closed] {
            for already_held in [false, true] {
                let (mut worker, scope) = fixture_worker();
                let m = Meta { width: 1, height: 1, stride: 4, ..meta() };
                let eligible = Eligible::new(m.epoch, 1, 1).unwrap();
                worker.observed.lock().unwrap().as_mut().unwrap().eligible = eligible;
                let (commands, starts) = mpsc::channel();
                worker.commands = commands;
                let mut shot = worker.open_snapshot(&scope).unwrap();
                let Command::Start { epoch, frames } = starts.try_recv().unwrap() else {
                    panic!("expected the original one-shot grant");
                };
                assert_eq!(epoch, m.epoch);
                assert!(!shot.wait_frame(Duration::ZERO).unwrap());
                assert!(shot.frame().is_none()); // no fabricated image or old output fallback
                let mut state = State { app: scope.app_id, pid: 20, global: None, proxy: None,
                    registry_done: true, probed: true, eligible: Some(eligible), started_at_ns: Some(1),
                    live: worker.live.clone(), sequence: Sequence::default(), pending: None };
                assert_eq!(state.sequence.admit(eligible, 1, m), Some(4));
                // The frame owns the only sender of this probe: Empty vs Disconnected
                // distinguishes an outstanding frame from one dropped without Release.
                let (probe, releases) = mpsc::channel();
                let pixels = [29, 13, 71, 255];
                state.publish(&frames, GameFrame::pending(m, synthetic_pixels(&pixels),
                    probe, worker.live.clone())).unwrap();
                if already_held {
                    assert!(shot.wait_frame(Duration::ZERO).unwrap());
                    let mut actual = [0; 4];
                    shot.frame().unwrap().file().read_exact(&mut actual).unwrap();
                    assert_eq!(actual, pixels);
                }
                assert!(matches!(releases.try_recv(), Err(mpsc::TryRecvError::Empty)));
                match expected {
                    StreamStatus::Occluded => state.compositor_revoke(epoch, WEnum::Value(Reason::Occluded)),
                    StreamStatus::Lost => state.compositor_revoke(epoch, WEnum::Value(Reason::SourceLost)),
                    StreamStatus::Closed => worker.cancel(),
                    StreamStatus::Live => unreachable!(),
                }
                assert!(!shot.is_live() && shot.frame().is_none());
                if !already_held {
                    assert_eq!(shot.wait_frame(Duration::ZERO).unwrap_err().kind(), expected.frame_error().kind());
                    assert!(matches!(releases.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
                }
                assert_eq!(worker.live.status(), expected);
                assert!(worker.open_snapshot(&scope).is_err()); // no implicit reopen
                drop(shot);
                assert_eq!(worker.live.status(), expected); // Drop cannot overwrite the original reason
                assert!(matches!(releases.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
                assert!(starts.try_recv().is_err());
            }
        }
    }

    #[test]
    fn w51_game_capture_foreign_descriptor_does_not_ack_or_revoke_other_stream(){
        let (worker,scope)=fixture_worker();
        let (other,other_scope)=fixture_worker();
        let (tx,rx)=mpsc::sync_channel(1);
        let mut stream=GameFrames{binding:worker.binding(&scope).unwrap(),frames:fixture_inbox(rx),
            delivered:None,audio_consumed:false};
        let (commands,incoming)=mpsc::channel();
        let mut frame=fixture_frame(&other.binding(&other_scope).unwrap());
        frame.commands=commands;
        tx.send(frame).unwrap();
        assert!(stream.next_frame(TICK).is_err());
        assert!(!worker.live() && other.live());
        assert!(incoming.try_recv().is_err());
    }

    #[test]
    fn w52_lost_game_source_drops_pending_frame_and_cannot_be_closed_successfully_later() {
        let (mut worker, scope) = fixture_worker();
        let (commands, incoming) = mpsc::channel();
        worker.commands = commands;
        let mut stream = worker.open(&scope).unwrap();
        let Command::Start { frames, .. } = incoming.try_recv().unwrap() else { panic!("one start"); };
        let mut old = fixture_frame(&stream.binding);
        old.commands = worker.commands.clone();
        frames.send(old).unwrap();

        assert!(worker.cancel_for_resolution_change(20, 55));
        assert_eq!(stream.close(), StreamStatus::Lost); // a later Stop cannot replace the fault
        let error = stream.next_frame(Duration::ZERO).err().expect("retired source is an error");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(stream.status(), StreamStatus::Lost);
        assert!(stream.frames.receiver.lock().unwrap().is_none());
        assert!(incoming.try_recv().is_err()); // no acknowledgement of the old buffer

        // Even if a replacement has identical numeric metadata, the retired
        // stream's frame cannot be handed out under the new lease.
        let (replacement, replacement_scope) = fixture_worker();
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut new = GameFrames { binding: replacement.binding(&replacement_scope).unwrap(),
            frames: fixture_inbox(receiver), delivered: None, audio_consumed: false };
        assert_eq!(stream.binding.eligible, new.binding.eligible);
        sender.send(fixture_frame(&stream.binding)).unwrap();
        let error = new.next_frame(Duration::ZERO).err().expect("old token is an error");
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
        assert_eq!(new.status(), StreamStatus::Lost);
        assert!(new.delivered.is_none());
    }

    #[test]
    fn w52_m27e_consumer_surface_fault_drops_queued_descriptor_without_releasing_old_epoch() {
        let (mut worker, scope) = fixture_worker();
        let (commands, incoming) = mpsc::channel();
        worker.commands = commands;
        let mut stream = worker.open(&scope).unwrap();
        let Command::Start { frames, .. } = incoming.try_recv().unwrap() else { panic!("one start"); };
        let mut old = fixture_frame(&stream.binding);
        old.commands = worker.commands.clone();
        frames.send(old).unwrap();
        stream.lose_source();
        assert_eq!(stream.close(), StreamStatus::Lost);
        assert_eq!(stream.next_frame(Duration::ZERO).err().unwrap().kind(), io::ErrorKind::UnexpectedEof);
        assert!(stream.frames.receiver.lock().unwrap().is_none());
        assert!(worker.scope().is_none());
        assert!(incoming.try_recv().is_err());
    }

    #[test]
    fn w52_game_capture_terminal_reason_is_one_way() {
        for first in [StreamStatus::Closed, StreamStatus::Occluded, StreamStatus::Lost] {
            let live = Liveness::default();
            assert_eq!(live.end(first), StreamStatus::Live);
            for later in [StreamStatus::Lost, StreamStatus::Occluded, StreamStatus::Closed] {
                assert_eq!(live.end(later), first);
                assert_eq!(live.status(), first);
                assert!(!live.active());
            }
        }
    }

    #[test]
    fn w51_game_capture_receiver_contention_never_blocks_revocation() {
        let (worker,scope)=fixture_worker();
        let (_tx,rx)=mpsc::sync_channel(1);
        let mut stream=GameFrames{binding:worker.binding(&scope).unwrap(),frames:fixture_inbox(rx),
            delivered:None,audio_consumed:false};
        let inbox=stream.frames.clone();
        let guard=inbox.receiver.lock().unwrap();
        // Models a bounded receiver wait: retirement cannot wait for it,
        // but the revocation bit is irreversible and the next check closes it.
        retire_stream(&worker.live,&inbox,StreamStatus::Closed);
        assert!(!worker.live.active());
        drop(guard);
        assert!(stream.next_frame(Duration::ZERO).is_err());
        assert!(inbox.receiver.lock().unwrap().is_none());
    }

    #[test]
    fn ui_w12_game_capture_cancel_and_timeout_are_irreversible() {
        let (worker, scope) = fixture_worker();
        let live = worker.live.clone();
        let heartbeat = worker.heartbeat.clone();
        let (_tx, rx) = mpsc::sync_channel(1);
        let mut frames = GameFrames { binding: worker.binding(&scope).unwrap(), frames: fixture_inbox(rx),
            delivered:None, audio_consumed:false };
        assert!(frames.next_frame(Duration::ZERO).unwrap().is_none());
        *heartbeat.lock().unwrap() = Instant::now() - LEASE - TICK;
        assert!(!frames.is_live());
        *heartbeat.lock().unwrap() = Instant::now();
        assert!(!frames.is_live());
        assert!(frames.next_frame(Duration::ZERO).is_err());
        assert!(!live.active());
    }
}
