//! Authenticated, metadata-only game capture observation and single-frame stream.
//! No output capture fallback. Only the explicit RecordingManager grant caller
//! may open the exact observed epoch.
use super::recording_scope::{self, Key, ManagedPeer};
use super::focus::RecordingCandidate;
use crate::bigpicture::system::recording::RecordingScope;
use std::{
    fs::File, io,
    os::fd::{AsFd, AsRawFd, OwnedFd},
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}, mpsc},
    thread,
    time::{Duration, Instant},
};
use tokio::runtime::Builder;
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle,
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
use protocol::aurora_game_capture_v1::{AuroraGameCaptureV1 as Capture, Event as Notice};

const TICK: Duration = Duration::from_millis(20);
const OBSERVE: Duration = Duration::from_millis(250);
const LEASE: Duration = Duration::from_millis(650);
const START_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_BYTES: u64 = 128 * 1024 * 1024;
pub(crate) const XR24: u32 = u32::from_le_bytes(*b"XR24");
pub(crate) const AR24: u32 = u32::from_le_bytes(*b"AR24");

fn invalid() -> io::Error { io::Error::other("game capture unavailable or revoked") }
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

#[derive(Default)]
struct Sequence {
    last: Option<Meta>,
    outstanding: Option<u64>,
}
impl Sequence {
    fn admit(&mut self, eligible: Eligible, m: Meta) -> Option<u64> {
        if m.epoch != eligible.epoch || m.seq == 0 || m.commit == 0
            || m.pts_ns == 0 || m.width != eligible.width || m.height != eligible.height
            || self.outstanding.is_some()
            || self.last.is_some_and(|old| m.seq <= old.seq || m.commit <= old.commit || m.pts_ns <= old.pts_ns)
        { return None; }
        let bytes = frame_size(m.width, m.height, m.stride, m.format)?;
        self.last = Some(m);
        self.outstanding = Some(m.seq);
        Some(bytes)
    }
    fn release(&mut self, seq: u64) -> bool {
        if self.outstanding != Some(seq) { return false; }
        self.outstanding = None;
        true
    }
}

struct Observation { scope: RecordingScope, eligible: Eligible, at: Instant }

pub(super) struct Worker {
    live: Arc<AtomicBool>,
    heartbeat: Arc<Mutex<Instant>>,
    observed: Arc<Mutex<Option<Observation>>>,
    claimed: AtomicBool,
    commands: mpsc::Sender<Command>,
}
impl Worker {
    pub(super) fn spawn(key: Key) -> io::Result<Self> {
        let (commands, incoming) = mpsc::channel();
        let live = Arc::new(AtomicBool::new(true));
        let heartbeat = Arc::new(Mutex::new(Instant::now()));
        let observed = Arc::new(Mutex::new(None));
        let owner = Work {
            key, live: live.clone(), heartbeat: heartbeat.clone(), observed: observed.clone(),
            commands: commands.clone(), incoming,
        };
        thread::Builder::new().name("aurora-game-capture".into()).spawn(move || {
            let _ = owner.run();
        })?;
        Ok(Self { live, heartbeat, observed, claimed: AtomicBool::new(false), commands })
    }
    pub(super) fn live(&self) -> bool { is_live(&self.live, &self.heartbeat) }
    pub(super) fn touch(&self) {
        if self.live() {
            if let Ok(mut at) = self.heartbeat.lock() { *at = Instant::now(); }
        }
    }
    pub(super) fn scope(&self) -> Option<RecordingScope> {
        if !self.live() { return None; }
        self.observed.lock().ok()?.as_ref().filter(|m| m.at.elapsed() <= LEASE).map(|m| m.scope.clone())
    }
    pub(super) fn cancel(&self) { self.live.store(false, Ordering::Release); }
    pub(super) fn open(&self, scope: &RecordingScope) -> io::Result<GameFrames> {
        if !self.live() { return Err(invalid()); }
        let observed = self.observed.lock().map_err(|_| invalid())?;
        let meta = observed.as_ref().filter(|o| o.at.elapsed() <= LEASE && &o.scope == scope)
            .ok_or_else(invalid)?;
        if self.claimed.swap(true, Ordering::AcqRel) { return Err(invalid()); }
        let (tx, rx) = mpsc::sync_channel(1);
        if self.commands.send(Command::Start { epoch: meta.eligible.epoch, frames: tx }).is_err() {
            self.cancel(); return Err(invalid());
        }
        Ok(GameFrames { live: self.live.clone(), heartbeat: self.heartbeat.clone(), frames: rx })
    }
}
impl Drop for Worker { fn drop(&mut self) { self.cancel(); } }

fn is_live(live: &AtomicBool, heartbeat: &Mutex<Instant>) -> bool {
    if !live.load(Ordering::Acquire) { return false; }
    if !heartbeat.lock().is_ok_and(|at| at.elapsed() <= LEASE) {
        live.store(false, Ordering::Release);
        return false;
    }
    live.load(Ordering::Acquire)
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

/// Single consumer. An expired UI heartbeat, local cancel, compositor revoke,
/// disconnect or invalid frame permanently retires this stream.
pub(crate) struct GameFrames {
    live: Arc<AtomicBool>,
    heartbeat: Arc<Mutex<Instant>>,
    frames: mpsc::Receiver<GameFrame>,
}
impl GameFrames {
    pub(crate) fn is_live(&self) -> bool { is_live(&self.live, &self.heartbeat) }
    pub(crate) fn cancel(&self) { self.live.store(false, Ordering::Release); }
    pub(crate) fn next_frame(&mut self, timeout: Duration) -> io::Result<Option<GameFrame>> {
        let end = Instant::now().checked_add(timeout).ok_or_else(invalid)?;
        loop {
            if !self.is_live() { return Err(invalid()); }
            let remaining = end.saturating_duration_since(Instant::now());
            match self.frames.recv_timeout(remaining.min(TICK)) {
                Ok(frame) if self.is_live() => return Ok(Some(frame)),
                Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.cancel(); return Err(invalid());
                }
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() >= end => return Ok(None),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }
}
impl Drop for GameFrames { fn drop(&mut self) { self.cancel(); } }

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
    file: File,
    commands: mpsc::Sender<Command>,
    live: Arc<AtomicBool>,
}
impl GameFrame {
    pub(crate) fn file(&self) -> &File { &self.file }
}
impl Drop for GameFrame {
    fn drop(&mut self) {
        if self.live.load(Ordering::Acquire) { let _ = self.commands.send(Command::Release(self.seq)); }
    }
}

struct Work {
    key: Key,
    live: Arc<AtomicBool>,
    heartbeat: Arc<Mutex<Instant>>,
    observed: Arc<Mutex<Option<Observation>>>,
    commands: mpsc::Sender<Command>,
    incoming: mpsc::Receiver<Command>,
}
impl Drop for Work {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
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
    active: bool,
    live: Arc<AtomicBool>,
    sequence: Sequence,
    pending: Option<(Meta, File)>,
}
impl State {
    fn revoke(&mut self) {
        self.live.store(false, Ordering::Release);
        self.pending = None;
        self.eligible = None;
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
        if !s.live.load(Ordering::Acquire) { return; }
        if s.proxy.as_ref() != Some(proxy) { s.revoke(); return; }
        match event {
            Notice::Eligible { epoch_hi, epoch_lo, app_id, game_pid, width, height }
                if s.probed && !s.active && s.eligible.is_none() && app_id == s.app && game_pid == s.pid => {
                s.eligible = Eligible::new(join(epoch_hi, epoch_lo), width, height);
                if s.eligible.is_none() { s.revoke(); }
            }
            Notice::Frame { epoch_hi, epoch_lo, seq_hi, seq_lo, commit_hi, commit_lo,
                pts_hi, pts_lo, width, height, stride, format, fd } if s.active => {
                let m = Meta { epoch: join(epoch_hi, epoch_lo), seq: join(seq_hi, seq_lo),
                    commit: join(commit_hi, commit_lo), pts_ns: join(pts_hi, pts_lo), width, height, stride, format };
                let Some(bytes) = s.eligible.and_then(|eligible| s.sequence.admit(eligible, m)) else {
                    s.revoke(); return;
                };
                match snapshot_file(fd, bytes) {
                    Ok(file) => s.pending = Some((m, file)),
                    Err(_) => s.revoke(),
                }
            }
            // Includes a mismatched epoch, duplicate eligibility, unknown event,
            // unavailable or revoke before/after start. No retry of this object.
            _ => s.revoke(),
        }
    }
}

// No unbounded roundtrip. Dispatch ALL received notices before a pending frame
// may be exported to the encoder (including revoke in the same socket batch).
fn pump(conn: &Connection, queue: &mut EventQueue<State>, state: &mut State) -> io::Result<()> {
    queue.dispatch_pending(state).map_err(|_| invalid())?;
    queue.flush().map_err(|_| invalid())?;
    if !state.live.load(Ordering::Acquire) { return Err(invalid()); }
    let Some(guard) = queue.prepare_read() else { return Ok(()); };
    let mut poll = libc::pollfd { fd: conn.as_fd().as_raw_fd(), events: libc::POLLIN, revents: 0 };
    // SAFETY: one valid live descriptor; bounded timeout.
    let ready = unsafe { libc::poll(&mut poll, 1, TICK.as_millis() as i32) };
    if ready < 0 {
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted { return Ok(()); }
        return Err(e);
    }
    if ready > 0 {
        if poll.revents != libc::POLLIN { return Err(invalid()); }
        guard.read().map_err(|_| invalid())?;
        queue.dispatch_pending(state).map_err(|_| invalid())?;
    }
    if !state.live.load(Ordering::Acquire) { return Err(invalid()); }
    Ok(())
}

impl Work {
    fn run(&self) -> io::Result<()> {
        let rt = Builder::new_current_thread().enable_io().enable_time().build()?;
        let peer = ManagedPeer::current().ok_or_else(invalid)?;
        let candidate = rt.block_on(recording_scope::inspect(self.key, &peer)).ok_or_else(invalid)?;
        let scope = RecordingScope { account: self.key.owner, app_id: self.key.app,
            session: self.key.launch, output: candidate.output.clone() };
        let socket = rt.block_on(peer.connect_display()).ok_or_else(invalid)?;
        let conn = Connection::from_socket(socket).map_err(|_| invalid())?;
        let mut queue = conn.new_event_queue::<State>();
        let handle = queue.handle();
        let _registry = conn.display().get_registry(&handle, ());
        conn.display().sync(&handle, ());
        let mut s = State { app: self.key.app, pid: candidate.view.pid,
            global: None, proxy: None, registry_done: false, probed: false,
            eligible: None, active: false, live: self.live.clone(),
            sequence: Sequence::default(), pending: None };
        let limit = Instant::now() + START_TIMEOUT;
        while !s.registry_done {
            if !is_live(&self.live, &self.heartbeat) || Instant::now() >= limit { return Err(invalid()); }
            pump(&conn, &mut queue, &mut s)?;
        }
        let proxy = s.proxy.clone().ok_or_else(invalid)?;
        s.probed = true;
        proxy.probe(self.key.app, candidate.view.pid);
        while s.eligible.is_none() {
            if !is_live(&self.live, &self.heartbeat) || Instant::now() >= limit { return Err(invalid()); }
            pump(&conn, &mut queue, &mut s)?;
        }
        let eligible = s.eligible.ok_or_else(invalid)?;
        let same = |next: Option<RecordingCandidate>| next.as_ref() == Some(&candidate);
        if !same(rt.block_on(recording_scope::inspect(self.key, &peer))) { return Err(invalid()); }
        pump(&conn, &mut queue, &mut s)?;
        let mut next = Instant::now();
        let mut frames = None;
        let mut start_deadline = None;
        while is_live(&self.live, &self.heartbeat) {
            pump(&conn, &mut queue, &mut s)?;
            if Instant::now() >= next {
                if !same(rt.block_on(recording_scope::inspect(self.key, &peer))) { return Err(invalid()); }
                pump(&conn, &mut queue, &mut s)?;
                if !is_live(&self.live, &self.heartbeat) { break; }
                let now = Instant::now();
                *self.observed.lock().map_err(|_| invalid())? = Some(Observation {
                    scope: scope.clone(), eligible, at: now,
                });
                next = now + OBSERVE;
            }
            if !is_live(&self.live, &self.heartbeat) { break; }
            while let Ok(command) = self.incoming.try_recv() {
                if !is_live(&self.live, &self.heartbeat) { break; }
                match command {
                    Command::Start { epoch, frames: tx } if !s.active && epoch == eligible.epoch => {
                        if !same(rt.block_on(recording_scope::inspect(self.key, &peer))) { return Err(invalid()); }
                        pump(&conn, &mut queue, &mut s)?;
                        if !is_live(&self.live, &self.heartbeat) { break; }
                        let (hi, lo) = pair(epoch);
                        proxy.start(hi, lo);
                        s.active = true;
                        frames = Some(tx);
                        start_deadline = Some(Instant::now() + START_TIMEOUT);
                    }
                    Command::Release(seq) if s.active && s.sequence.release(seq) => {
                        let (hi, lo) = pair(seq);
                        proxy.release(hi, lo);
                    }
                    _ => return Err(invalid()),
                }
            }
            if !is_live(&self.live, &self.heartbeat) { break; }
            if let Some((m, file)) = s.pending.take() {
                // The next pump receives any queued revocation before exporting.
                // Pending cannot be replaced: one exact unacknowledged sequence.
                pump(&conn, &mut queue, &mut s)?;
                if !is_live(&self.live, &self.heartbeat) { break; }
                let frame = GameFrame { epoch: m.epoch, seq: m.seq, commit: m.commit,
                    pts_ns: m.pts_ns, width: m.width, height: m.height, stride: m.stride,
                    format: m.format, file, commands: self.commands.clone(), live: self.live.clone() };
                frames.as_ref().ok_or_else(invalid)?.try_send(frame).map_err(|_| invalid())?;
                start_deadline = None;
            }
            if start_deadline.is_some_and(|end| Instant::now() >= end) { return Err(invalid()); }
        }
        // Disconnect also revokes; the explicit stop is best effort on local
        // cancellation, never reuses a revoked epoch.
        if s.active {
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
        assert_eq!(s.admit(e, a), Some(1228800));
        assert!(s.admit(e, Meta { seq: 2, commit: 3, pts_ns: 4, ..a }).is_none());
        assert!(!s.release(2)); assert!(s.release(1)); assert!(!s.release(1));
        for m in [a, Meta { epoch: 9, ..a }, Meta { seq: 2, commit: 2, pts_ns: 5, ..a },
            Meta { seq: 2, commit: 3, pts_ns: 3, ..a }, Meta { seq: 2, commit: 3, pts_ns: 5, width: 639, ..a },
            Meta { seq: 2, commit: 3, pts_ns: 5, format: 0, ..a },
            Meta { seq: 2, commit: 3, pts_ns: 5, stride: u32::MAX, ..a }] {
            assert!(s.admit(e, m).is_none());
        }
        assert!(s.admit(e, Meta { seq: 2, commit: 3, pts_ns: 4, format: AR24, ..a }).is_some());
        assert!(Eligible::new(0, 640, 480).is_none());
        assert!(frame_size(16384, 16384, 65536, XR24).is_none());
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
        let live = Arc::new(AtomicBool::new(true));
        let f = synthetic_file(64, true);
        let mut s = State { app: 7, pid: 100, global: None, proxy: None, registry_done: true,
            probed: true, eligible: Eligible::new(m.epoch, m.width, m.height), active: true,
            live: live.clone(), sequence: Sequence::default(),
            pending: Some((m, snapshot_file(readonly(&f), 64).unwrap())) };
        s.revoke();
        assert!(s.pending.is_none());
        assert!(s.eligible.is_none());
        assert!(!live.load(Ordering::Acquire));
    }
    #[test]
    fn ui_w12_game_capture_cancel_and_timeout_are_irreversible() {
        let live = Arc::new(AtomicBool::new(true));
        let heartbeat = Arc::new(Mutex::new(Instant::now()));
        let (_tx, rx) = mpsc::sync_channel(1);
        let mut frames = GameFrames { live: live.clone(), heartbeat: heartbeat.clone(), frames: rx };
        assert!(frames.next_frame(Duration::ZERO).unwrap().is_none());
        *heartbeat.lock().unwrap() = Instant::now() - LEASE - TICK;
        assert!(!frames.is_live());
        *heartbeat.lock().unwrap() = Instant::now();
        assert!(!frames.is_live());
        assert!(frames.next_frame(Duration::ZERO).is_err());
        assert!(!live.load(Ordering::Acquire));
    }
}
