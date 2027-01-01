//! Client endpoint for the managed native Sway supervisor. No system action
//! or process spawn: only the authenticated, inherited private datagram channel.
use std::io;
use std::time::{Duration, Instant};

const FD_ENV: &str = "AURORA_CLIENT_LIFECYCLE_FD";
const NEXT_ENV: &str = "AURORA_CLIENT_LIFECYCLE_NEXT_ID";
const RESTART_ENV: &str = "AURORA_CLIENT_LIFECYCLE_RESTART_ID";
const UNAVAILABLE_ENV: &str = "AURORA_CLIENT_LIFECYCLE_UNAVAILABLE";
const ACK_TIMEOUT: Duration = Duration::from_secs(2);
const REPLACEMENT_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(40);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Scope {
    pub account: u64,
    pub session: u64,
    pub playing_revision: u64,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Request { id: u64, restart: bool, scope: Scope }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Stage {
    WaitingFrame,
    ReadyAck(Instant),
    Replacement(Instant),
    Idle,
    Queued(Request),
    Acceptance(Request, Instant),
    Closing,
    Failed,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Outcome {
    #[default]
    None,
    GracefulExit,
    Restarted,
    Failed,
    ScopeLost,
    Timeout,
}
#[derive(Debug, Eq, PartialEq)]
enum Reply<'a> {
    Ready,
    Accepted(u64),
    Rejected(u64, &'a str),
    Result(u64, &'a str),
    Failed(u64, &'a str),
}
fn numeric_id(s: &str) -> Option<u64> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) { return None; }
    s.parse::<u64>().ok().filter(|n| *n != 0)
}
fn decode(bytes: &[u8]) -> Option<Reply<'_>> {
    if bytes.len() > 128 { return None; }
    let text = std::str::from_utf8(bytes).ok()?;
    if text == "READY 1" { return Some(Reply::Ready); }
    let mut fields = text.split(' ');
    let kind = fields.next()?;
    if fields.next()? != "1" { return None; }
    let id = numeric_id(fields.next()?)?;
    if kind == "ACCEPTED" {
        return fields.next().is_none().then_some(Reply::Accepted(id));
    }
    let reason = fields.next()?;
    if reason.is_empty() || !reason.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
        || fields.next().is_some() { return None; }
    match kind {
        "REJECTED" => Some(Reply::Rejected(id, reason)),
        "RESULT" => Some(Reply::Result(id, reason)),
        "FAILED" => Some(Reply::Failed(id, reason)),
        _ => None,
    }
}
trait Wire {
    fn alive(&self) -> bool;
    fn send(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn receive(&mut self, bytes: &mut [u8]) -> io::Result<Option<usize>>;
}
struct Machine {
    stage: Stage,
    next_id: u64,
    replacement: Option<u64>,
}
impl Machine {
    fn new(next_id: u64, replacement: Option<u64>) -> Self {
        Self { stage: Stage::WaitingFrame, next_id, replacement }
    }
    fn ready(&self, scope: Option<Scope>) -> bool {
        self.stage == Stage::Idle && scope.is_some() && self.next_id != u64::MAX
    }
    fn queue(&mut self, restart: bool, scope: Option<Scope>) -> Result<u64, String> {
        if !self.ready(scope) { return Err("Client lifecycle temporarily unavailable".into()); }
        let scope = scope.ok_or("No authorized idle session")?;
        let id = self.next_id;
        self.stage = Stage::Queued(Request { id, restart, scope });
        Ok(id)
    }
    fn busy_request(&self) -> bool {
        matches!(self.stage, Stage::Queued(_) | Stage::Acceptance(..))
    }
    fn poll_needed(&self) -> bool {
        matches!(self.stage, Stage::ReadyAck(_) | Stage::Replacement(_) | Stage::Queued(_) | Stage::Acceptance(..))
    }
    fn failure(&mut self, outcome: Outcome) -> Outcome {
        self.stage = Stage::Failed;
        outcome
    }
    fn tick(&mut self, wire: &mut impl Wire, scope: Option<Scope>, painted: bool, now: Instant) -> Outcome {
        if matches!(self.stage, Stage::Failed | Stage::Closing) { return Outcome::None; }
        if !wire.alive() { return self.failure(Outcome::Failed); }
        match self.stage {
            Stage::WaitingFrame if !painted => return Outcome::None,
            Stage::WaitingFrame => {
                if wire.send(b"READY 1").is_err() { return self.failure(Outcome::Failed); }
                self.stage = Stage::ReadyAck(now + ACK_TIMEOUT);
            }
            Stage::Queued(req) => {
                if scope != Some(req.scope) {
                    self.stage = Stage::Idle; // Nothing sent, id is still unused.
                    return Outcome::ScopeLost;
                }
                let command = if req.restart { "RESTART" } else { "QUIT" };
                if wire.send(format!("{command} 1 {}", req.id).as_bytes()).is_err() {
                    return self.failure(Outcome::Failed);
                }
                self.next_id += 1;
                self.stage = Stage::Acceptance(req, now + ACK_TIMEOUT);
            }
            Stage::Acceptance(req, _) if scope != Some(req.scope) => {
                // The server may have accepted; the protocol cannot retract a
                // packet. Invalidate this channel and never close or retry.
                return self.failure(Outcome::ScopeLost);
            }
            Stage::ReadyAck(at) | Stage::Replacement(at) | Stage::Acceptance(_, at) if now >= at => {
                return self.failure(Outcome::Timeout);
            }
            _ => {}
        }
        let mut bytes = [0; 129]; // one extra byte detects overlength datagrams
        let n = match wire.receive(&mut bytes) {
            Ok(Some(n)) if n <= 128 => n,
            Ok(None) => return Outcome::None,
            _ => return self.failure(Outcome::Failed),
        };
        match (self.stage, decode(&bytes[..n])) {
            (Stage::ReadyAck(_), Some(Reply::Ready)) => {
                self.stage = if self.replacement.is_some() {
                    Stage::Replacement(now + REPLACEMENT_TIMEOUT)
                } else { Stage::Idle };
                Outcome::None
            }
            (Stage::Replacement(_), Some(Reply::Result(id, "RESTARTED")))
                if Some(id) == self.replacement => {
                self.replacement = None;
                self.stage = Stage::Idle;
                Outcome::Restarted
            }
            (Stage::Replacement(_) | Stage::ReadyAck(_), Some(Reply::Failed(id, _)))
                if Some(id) == self.replacement => self.failure(Outcome::Failed),
            (Stage::Acceptance(req, _), Some(Reply::Accepted(id))) if req.id == id && scope == Some(req.scope) => {
                self.stage = Stage::Closing;
                Outcome::GracefulExit
            }
            (Stage::Acceptance(req, _), Some(Reply::Rejected(id, _) | Reply::Failed(id, _)))
                if req.id == id => self.failure(Outcome::Failed),
            // Unexpected, replayed, malformed or wrong-id packets cannot
            // authorize any action, even when another request is pending.
            _ => self.failure(Outcome::Failed),
        }
    }
}
#[derive(Default)]
pub(crate) struct Controller {
    #[cfg(target_os = "linux")]
    native: Option<(Machine, Native)>,
    painted: bool,
    // The supervisor may have armed an accepted request while its ACK was
    // in transit. After closing a failed channel, suppress any ordinary
    // viewport quit until the supervisor's 15-second exit deadline elapsed.
    quarantine_until: Option<Instant>,
}
impl Controller {
    pub(crate) fn from_startup() -> Self {
        #[cfg(target_os = "linux")]
        {
            native_from_startup().unwrap_or_default()
        }
        #[cfg(not(target_os = "linux"))]
        { Self::default() }
    }
    pub(crate) fn managed(&self) -> bool {
        #[cfg(target_os = "linux")]
        { self.native.is_some() }
        #[cfg(not(target_os = "linux"))]
        { false }
    }
    pub(super) fn closing(&self) -> bool {
        #[cfg(target_os = "linux")]
        { self.native.as_ref().is_some_and(|(m, _)| m.stage == Stage::Closing) }
        #[cfg(not(target_os = "linux"))]
        { false }
    }
    pub(super) fn mark_first_paint(&mut self) -> bool {
        !std::mem::replace(&mut self.painted, true)
    }
    pub(super) fn ready(&self, scope: Option<Scope>) -> bool {
        #[cfg(target_os = "linux")]
        { self.native.as_ref().is_some_and(|(state, wire)| wire.alive() && state.ready(scope)) }
        #[cfg(not(target_os = "linux"))]
        { let _ = scope; false }
    }
    pub(super) fn queue(&mut self, restart: bool, scope: Option<Scope>) -> Result<u64, String> {
        #[cfg(target_os = "linux")]
        if let Some((state, wire)) = self.native.as_mut() {
            if wire.alive() { return state.queue(restart, scope); }
        }
        let _ = (restart, scope);
        Err("Client lifecycle supervisor unavailable".into())
    }
    pub(super) fn busy_request(&self) -> bool {
        if self.quarantine_until.is_some_and(|until| Instant::now() < until) { return true; }
        #[cfg(target_os = "linux")]
        { self.native.as_ref().is_some_and(|(state, _)| state.busy_request()) }
        #[cfg(not(target_os = "linux"))]
        { false }
    }
    pub(super) fn poll_needed(&self) -> bool {
        #[cfg(target_os = "linux")]
        { self.native.as_ref().is_some_and(|(state, _)| state.poll_needed()) }
        #[cfg(not(target_os = "linux"))]
        { false }
    }
    pub(super) fn tick(&mut self, scope: Option<Scope>, now: Instant) -> Outcome {
        #[cfg(target_os = "linux")]
        if let Some((state, wire)) = self.native.as_mut() {
            let awaiting = matches!(state.stage, Stage::Acceptance(..));
            let next_before = state.next_id;
            let result = state.tick(wire, scope, self.painted, now);
            if state.stage == Stage::Failed {
                if awaiting || state.next_id != next_before {
                    self.quarantine_until = Some(now + Duration::from_secs(16));
                }
                self.native = None;
            }
            return result;
        }
        let _ = (scope, now);
        Outcome::None
    }
}

#[cfg(target_os = "linux")]
struct Native {
    socket: std::os::unix::net::UnixDatagram,
    parent: libc::pid_t,
}
#[cfg(target_os = "linux")]
impl Wire for Native {
    fn alive(&self) -> bool {
        // SAFETY: getppid has no pointer arguments.
        unsafe { libc::getppid() == self.parent }
    }
    fn send(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.socket.send(bytes)? == bytes.len() { Ok(()) }
        else { Err(io::ErrorKind::WriteZero.into()) }
    }
    fn receive(&mut self, bytes: &mut [u8]) -> io::Result<Option<usize>> {
        match self.socket.recv(bytes) {
            Ok(n) => Ok(Some(n)),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(err) => Err(err),
        }
    }
}
#[cfg(target_os = "linux")]
fn native_from_startup() -> Option<Controller> {
    use std::os::fd::{FromRawFd, RawFd};
    use std::os::unix::net::UnixDatagram;
    // Read and consume the inherited contract before any helper, worker or
    // argument entrypoint. Never propagate raw descriptor or request IDs.
    let fd = std::env::var(FD_ENV).ok();
    let next = std::env::var(NEXT_ENV).ok();
    let restart = std::env::var(RESTART_ENV).ok();
    let disabled = std::env::var_os(UNAVAILABLE_ENV).is_some();
    // SAFETY: this runs as the first action in main, before other threads.
    unsafe {
        for key in [FD_ENV, NEXT_ENV, RESTART_ENV, UNAVAILABLE_ENV] {
            std::env::remove_var(key);
        }
    }
    let fd: RawFd = fd?.parse().ok().filter(|n: &RawFd| *n >= 3)?;
    // SAFETY: fcntl/getsockopt operate only on the advertised descriptor.
    // Only adopt a Unix datagram socket; do not close unrelated file handles.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 { return None; }
        let mut domain = 0i32;
        let mut typ = 0i32;
        let mut len = std::mem::size_of_val(&domain) as libc::socklen_t;
        if libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_DOMAIN, (&mut domain as *mut i32).cast(), &mut len) != 0
            || domain != libc::AF_UNIX { return None; }
        len = std::mem::size_of_val(&typ) as libc::socklen_t;
        if libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_TYPE, (&mut typ as *mut i32).cast(), &mut len) != 0
            || typ != libc::SOCK_DGRAM { return None; }
        // Own exactly once, including error paths, so a failed CLOEXEC or
        // leaked wrapper-to-helper endpoint cannot retain this descriptor.
        let socket = UnixDatagram::from_raw_fd(fd);
        if libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) < 0 { return None; }
        let mut cred: libc::ucred = std::mem::zeroed();
        len = std::mem::size_of_val(&cred) as libc::socklen_t;
        if libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) != 0
            || len as usize != std::mem::size_of_val(&cred)
            || cred.pid <= 1 || cred.pid != libc::getppid() || cred.uid != libc::geteuid() { return None; }
        if disabled || !cfg!(target_arch = "aarch64")
            || std::env::var("AURORA_ODIN_SESSION").ok().as_deref() != Some("1")
            || std::env::var("XDG_SESSION_TYPE").ok().as_deref() != Some("wayland")
            || std::env::var_os("SWAYSOCK").is_none_or(|s| s.is_empty())
            || std::env::var_os("WAYLAND_DISPLAY").is_none_or(|s| s.is_empty())
            || std::env::var_os("AURORA_WAYLAND_PROBE").is_some()
        { return None; }
        let next = numeric_id(next.as_deref()?)?;
        let replacement = match restart {
            None => None,
            Some(value) => {
                let id = numeric_id(&value)?;
                if id.checked_add(1) != Some(next) { return None; }
                Some(id)
            }
        };
        socket.peer_addr().ok()?;
        socket.set_nonblocking(true).ok()?;
        Some(Controller {
            native: Some((Machine::new(next, replacement), Native { socket, parent: cred.pid })),
            painted: false,
            quarantine_until: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    struct Fake { alive: bool, tx: Vec<Vec<u8>>, rx: VecDeque<Vec<u8>> }
    impl Default for Fake {
        fn default() -> Self { Self { alive: true, tx: vec![], rx: VecDeque::new() } }
    }
    impl Wire for Fake {
        fn alive(&self) -> bool { self.alive }
        fn send(&mut self, bytes: &[u8]) -> io::Result<()> { self.tx.push(bytes.to_vec()); Ok(()) }
        fn receive(&mut self, bytes: &mut [u8]) -> io::Result<Option<usize>> {
            let Some(packet) = self.rx.pop_front() else { return Ok(None) };
            let n = packet.len().min(bytes.len());
            bytes[..n].copy_from_slice(&packet[..n]);
            Ok(Some(n))
        }
    }
    const S: Scope = Scope { account: 1, session: 2, playing_revision: 3 };
    fn ready(machine: &mut Machine, fake: &mut Fake, now: Instant) {
        fake.rx.push_back(b"READY 1".to_vec());
        assert_eq!(machine.tick(fake, Some(S), true, now), Outcome::None);
        assert!(machine.ready(Some(S)) || machine.replacement.is_some());
    }
    #[test]
    fn lifecycle_waits_real_frame_and_exact_ack_once() {
        let mut m = Machine::new(8, None);
        let mut f = Fake::default();
        let now = Instant::now();
        assert!(m.queue(true, Some(S)).is_err());
        assert_eq!(m.tick(&mut f, Some(S), false, now), Outcome::None);
        assert!(f.tx.is_empty());
        ready(&mut m, &mut f, now);
        assert!(m.queue(false, None).is_err());
        assert_eq!(m.queue(true, Some(S)), Ok(8));
        assert!(m.queue(false, Some(S)).is_err());
        assert_eq!(m.tick(&mut f, Some(S), true, now), Outcome::None);
        assert_eq!(f.tx, vec![b"READY 1".to_vec(), b"RESTART 1 8".to_vec()]);
        f.rx.push_back(b"ACCEPTED 1 8".to_vec());
        assert_eq!(m.tick(&mut f, Some(S), true, now), Outcome::GracefulExit);
        assert_eq!(m.tick(&mut f, Some(S), true, now), Outcome::None);
        assert!(!m.ready(Some(S)));
    }
    #[test]
    fn lifecycle_scope_change_before_and_after_dispatch_never_exits() {
        let now = Instant::now();
        let mut m = Machine::new(1, None);
        let mut f = Fake::default();
        ready(&mut m, &mut f, now);
        assert_eq!(m.queue(false, Some(S)), Ok(1));
        assert_eq!(m.tick(&mut f, None, true, now), Outcome::ScopeLost);
        assert_eq!(f.tx.len(), 1);
        assert_eq!(m.queue(false, Some(S)), Ok(1));
        m.tick(&mut f, Some(S), true, now);
        f.rx.push_back(b"ACCEPTED 1 1".to_vec());
        assert_eq!(m.tick(&mut f, Some(Scope { session: 4, ..S }), true, now), Outcome::ScopeLost);
        assert!(!m.ready(Some(S)));
        assert_eq!(m.tick(&mut f, Some(S), true, now), Outcome::None);
    }
    #[test]
    fn lifecycle_rejection_wrong_id_timeout_and_parent_loss_fail_closed() {
        for packet in [Some("ACCEPTED 1 2"), Some("REJECTED 1 1 BUSY"), Some("ACCEPTED 1 1\n"), None] {
            let now = Instant::now();
            let mut m = Machine::new(1, None);
            let mut f = Fake::default();
            ready(&mut m, &mut f, now);
            m.queue(false, Some(S)).unwrap();
            m.tick(&mut f, Some(S), true, now);
            let outcome = match packet {
                Some(packet) => { f.rx.push_back(packet.as_bytes().to_vec()); m.tick(&mut f, Some(S), true, now) }
                None => m.tick(&mut f, Some(S), true, now + ACK_TIMEOUT),
            };
            assert!(matches!(outcome, Outcome::Failed | Outcome::Timeout));
            assert!(!m.ready(Some(S)));
            assert_eq!(f.tx.len(), 2);
        }
        let mut m = Machine::new(1, None);
        let mut f = Fake::default();
        ready(&mut m, &mut f, Instant::now());
        f.alive = false;
        assert_eq!(m.tick(&mut f, Some(S), true, Instant::now()), Outcome::Failed);
    }
    #[test]
    fn lifecycle_only_replacement_result_proves_restart() {
        let now = Instant::now();
        let mut m = Machine::new(2, Some(1));
        let mut f = Fake::default();
        ready(&mut m, &mut f, now);
        assert!(!m.ready(Some(S)));
        f.rx.push_back(b"RESULT 1 1 RESTARTED".to_vec());
        assert_eq!(m.tick(&mut f, Some(S), true, now), Outcome::Restarted);
        assert!(m.ready(Some(S)));
        let mut m = Machine::new(2, Some(1));
        let mut f = Fake::default();
        ready(&mut m, &mut f, now);
        f.rx.push_back(b"FAILED 1 1 READY_TIMEOUT".to_vec());
        assert_eq!(m.tick(&mut f, Some(S), true, now), Outcome::Failed);
        assert!(!m.ready(Some(S)));
    }
}

mod recording_ui {
//! Process-lifetime UI state for recording; independent of a page or layer.
use crate::bigpicture::system::recording::{RecordingMode, RecordingScope, SAVE_JOB_CANCELLED,
    MANUAL_PCM_OUTPUT_CHANGED, MANUAL_PCM_MUTED, MANUAL_PCM_FAILED,
    MANUAL_SOURCE_SHORT, MANUAL_TRACK_MISMATCH, REPLAY_PRESENTATION_MISMATCH};
use std::{
    collections::{BTreeSet, VecDeque},
    time::{Duration, Instant},
};

pub(crate) type RecordingIdentity = (u64, u32, u64);
const REVIEW_WINDOW: Duration = Duration::from_secs(30);
const RETURN_WINDOW: Duration = Duration::from_secs(20);
const RECENT_FEEDBACK_WINDOW: Duration = Duration::from_secs(30);
// Under normal operation the engine holds only a handful of concurrent jobs.
// Allow bounded out-of-order delivery; do not replay arbitrarily old IDs.
const RECEIPT_WINDOW: u64 = 512;

pub(crate) fn identity(scope: &RecordingScope) -> RecordingIdentity {
    (scope.account, scope.app_id, scope.session)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RecordingSurface {
    Settings,
    QuickAccess,
    Media,
    RunningMenu,
    Hotkey,
}

struct RecordingReview {
    scope: RecordingScope,
    mode: RecordingMode,
    surface: RecordingSurface,
    expires: Instant,
    confirmed_at: Option<Instant>,
    manual_key: bool,
}

#[derive(Debug, Default)]
struct TerminalCursor {
    owner: Option<u64>,
    high: u64,
    jobs: BTreeSet<u64>,
}

impl TerminalCursor {
    fn accept(&mut self, owner: u64, job: u64) -> bool {
        if owner == 0 || job == 0 {
            return false;
        }
        if self.owner != Some(owner) {
            *self = Self {
                owner: Some(owner),
                ..Self::default()
            };
        }
        self.high = self.high.max(job);
        let floor = self.high.saturating_sub(RECEIPT_WINDOW - 1);
        if job < floor {
            return false;
        }
        self.jobs.retain(|id| *id >= floor);
        self.jobs.insert(job)
    }
}

/// Finite user-facing categories from known recording worker receipts.
/// The original failure/recovery metadata never enters the UI.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecordingSaveFailure {
    StorageLimit,
    DestinationFull,
    FilesystemQuota,
    DestinationReadOnly,
    DestinationMissing,
    DestinationPermissionDenied,
    DestinationIoError,
    Writeback,
    Authorization,
    UnverifiedOutput,
    ManualSourceTruncated,
    ManualTrackMismatch,
    ReplayPresentationMismatch,
    PublicationUnconfirmed,
    EncoderUnavailable,
    GameOutputChanged,
    GameMuted,
    GameAudio,
    Export,
    Cancelled,
    Unknown,
}

impl RecordingSaveFailure {
    pub(crate) fn from_receipt_error(error: &str) -> Self {
        match error {
            SAVE_JOB_CANCELLED => Self::Cancelled,
            MANUAL_PCM_OUTPUT_CHANGED => Self::GameOutputChanged,
            MANUAL_PCM_MUTED => Self::GameMuted,
            MANUAL_PCM_FAILED => Self::GameAudio,
            MANUAL_SOURCE_SHORT => Self::ManualSourceTruncated,
            MANUAL_TRACK_MISMATCH => Self::ManualTrackMismatch,
            REPLAY_PRESENTATION_MISMATCH => Self::ReplayPresentationMismatch,
            "Recording storage limit reached" | "No recording within the current quota" => Self::StorageLimit,
            "Recording destination volume is full" => Self::DestinationFull,
            "Recording destination filesystem quota exceeded" => Self::FilesystemQuota,
            "Recording destination is read-only" => Self::DestinationReadOnly,
            "Recording destination is missing or unmounted" => Self::DestinationMissing,
            "Recording destination permission denied" => Self::DestinationPermissionDenied,
            "Recording destination I/O error" => Self::DestinationIoError,
            "Replay writeback failed" | "Recording quota unavailable"
            | "Recording publication budget unavailable" | "Cannot create a private export directory"
            | "Failed to prepare replay" | "Could not publish clip without overwriting media" => Self::Writeback,
            "Recording publication authorization revoked" | "Recording scope changed or expired"
            | "Manual recording authorization expired" => Self::Authorization,
            "Replay output could not be decoded" | "Replay mux duration differs from requested captured interval"
            | "Replay video does not cover the requested captured interval" | "Replay audio did not survive export"
            | "Replay staging file changed during verification" | "Replay audio layout could not be verified"
            | "Replay changed audio layout" | "Replay segment duration unavailable"
            | "Replay segment duration disagrees with encoder close receipt" | "Replay video start or AAC preroll unavailable"
            | "Replay closed fragment changed" | "Recording produced no video data" => Self::UnverifiedOutput,
            "Recording asset index could not be committed; decoded file retained"
            | "Recording publication authorization or staged file changed" => Self::PublicationUnconfirmed,
            "No independent software encoder for replay" | "Recording encoder unavailable on this device" => Self::EncoderUnavailable,
            "Failed to export actual replay interval" | "Recording encoder could not finalize the stream"
            | "Failed to spawn recording save worker" => Self::Export,
            _ => Self::Unknown,
        }
    }

    pub(crate) fn message(self) -> &'static str {
        use i18n::t;
        match self {
            Self::StorageLimit => t!("Recording storage limit reached; review saved recordings in Media."),
            Self::DestinationFull => t!("Recording destination volume is full"),
            Self::FilesystemQuota => t!("Recording destination filesystem quota exceeded"),
            Self::DestinationReadOnly => t!("Recording destination is read-only"),
            Self::DestinationMissing => t!("Recording destination is missing or unmounted"),
            Self::DestinationPermissionDenied => t!("Recording destination permission denied"),
            Self::DestinationIoError => t!("Recording destination I/O error"),
            Self::Writeback => t!("Recording writeback failed"),
            Self::Authorization => t!("Recording authorization cancelled or expired"),
            Self::UnverifiedOutput => t!("Recorded clip could not be verified"),
            Self::ManualSourceTruncated => t!("Recording was not saved: captured video frames are missing."),
            Self::ManualTrackMismatch => t!("Recording was not saved: the audio tracks do not match the approved recording."),
            Self::ReplayPresentationMismatch => t!("Replay was not saved: the MP4 duration does not match the decoded video."),
            Self::PublicationUnconfirmed => t!("Clip save not confirmed"),
            Self::EncoderUnavailable => t!("Recording encoder unavailable"),
            Self::GameOutputChanged => t!("Game audio output changed. Restore it and review recording again, or choose video only."),
            Self::GameMuted => t!("Game audio is muted. Unmute it and review recording again, or choose video only."),
            Self::GameAudio => t!("Game audio recording failed"),
            Self::Export => t!("Recording export failed"),
            Self::Cancelled => t!("Recording save cancelled"),
            Self::Unknown => t!("Unable to save clip"),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RecentRecordingState {
    Saving,
    Saved { duration_ms: u64 },
    Failed { reason: RecordingSaveFailure },
}

// One process-local presentation receipt. Unlike the capture capability it
// may survive a focus/suspend fence, but never an actor or different game.
struct SettingsSaveReentry {
    scope: RecordingScope,
    job: u64,
    terminal: Option<(RecentRecordingState, Instant)>,
}

struct SealedTail {
    scope: RecordingScope,
    expires: Instant,
    spent: bool,
    manual_ticket: Option<u64>,
}

#[derive(Default)]
pub(crate) struct RecordingUiLifecycle {
    pub(crate) manual_key: crate::bigpicture::manual_clip_key::ManualClipKey,
    owner: Option<u64>,
    login_generation: u64,
    launch: Option<RecordingIdentity>,
    /// Last attested scope, only for pinning a consent target. It is not a grant.
    target: Option<RecordingScope>,
    review: Option<RecordingReview>,
    sealed: Option<SealedTail>,
    pending_recent: Option<(RecordingScope, u64)>,
    // Keep the real busy fence until its terminal receipt, even if the
    // presentation scope is retired. A new output must not inherit it.
    pending_visible: bool,
    // The exact current worker accepted the user-cancel CAS. This is not a
    // terminal receipt and does not retire the real busy/publication fence.
    pending_cancel_admitted: bool,
    last_recent: Option<(RecordingScope, RecentRecordingState, Instant)>,
    settings_save_reentry: Option<SettingsSaveReentry>,
    terminal: TerminalCursor,
    published: VecDeque<(u32, u64)>,
    publish_revision: u64,
}

impl RecordingUiLifecycle {
    /// ROOT observes the authenticated actor login epoch, independently of its
    /// current view. A same-number account relogin must retire every review,
    /// sealed tail and pending receipt from the former actor.
    pub(crate) fn bind_session(&mut self, owner: Option<u64>, generation: u64,
        launch: Option<RecordingIdentity>) -> bool {
        let generation_changed = self.login_generation != generation;
        if generation_changed {
            self.login_generation = generation;
            self.terminal = TerminalCursor::default();
            self.published.clear();
            self.pending_recent = None;
            self.last_recent = None;
            self.settings_save_reentry = None;
            self.revoke();
        }
        self.bind(owner, launch) || generation_changed
    }

    pub(crate) fn matches_session(&self, owner: u64, generation: u64,
        launch: Option<RecordingIdentity>) -> bool {
        generation != 0 && self.owner == Some(owner) && self.login_generation == generation
            && launch.is_some() && self.launch == launch
    }

    /// Reset history only on an account boundary. A previous game's real
    /// terminal receipt can still be delivered to the same signed-in owner.
    pub(crate) fn bind(&mut self, owner: Option<u64>, launch: Option<RecordingIdentity>) -> bool {
        let owner_changed = self.owner != owner;
        let changed = owner_changed || self.launch != launch;
        if owner_changed || self.settings_save_reentry.as_ref().is_some_and(|job|
            launch.is_some_and(|launch| identity(&job.scope) != launch))
        {
            self.settings_save_reentry = None;
        }
        if owner_changed {
            self.owner = owner;
            self.terminal = TerminalCursor::default();
            self.published.clear();
        }
        if changed {
            self.launch = launch;
            self.pending_recent = None;
            self.last_recent = None;
            self.revoke();
        }
        changed
    }

    pub(crate) fn target(&self, launch: Option<RecordingIdentity>) -> Option<&RecordingScope> {
        self.target.as_ref().filter(|scope| Some(identity(scope)) == launch)
    }

    pub(crate) fn observe(&mut self, scope: &RecordingScope) {
        if Some(identity(scope)) == self.launch {
            if self.target.as_ref() != Some(scope) {
                if self.settings_save_reentry.as_ref().is_some_and(|job| &job.scope != scope) {
                    self.settings_save_reentry = None;
                }
                self.manual_key.retire_wrong_scope(scope);
                self.last_recent = None;
                if self.sealed.as_ref().is_some_and(|tail| &tail.scope != scope) {
                    self.clear_seal();
                }
                if self.pending_recent.as_ref().is_some_and(|(admitted, _)| admitted != scope) {
                    self.pending_visible = false;
                }
            }
            self.target = Some(scope.clone());
        }
    }

    pub(crate) fn review(
        &mut self,
        launch: Option<RecordingIdentity>,
        mode: RecordingMode,
        surface: RecordingSurface,
        now: Instant,
    ) -> bool {
        if mode == RecordingMode::Off || self.review.is_some() || self.manual_key.waiting() {
            return false;
        }
        let Some(scope) = self.target(launch).cloned() else {
            return false;
        };
        self.review = Some(RecordingReview {
            scope,
            mode,
            surface,
            expires: now + REVIEW_WINDOW,
            confirmed_at: None,
            manual_key: false,
        });
        true
    }

    pub(crate) fn confirm(
        &mut self,
        launch: Option<RecordingIdentity>,
        mode: RecordingMode,
        surface: RecordingSurface,
        now: Instant,
    ) -> bool {
        // Only the surface that presented the original target can approve.
        let Some(review) = self.review.as_mut().filter(|r| {
            r.surface == surface
                && r.confirmed_at.is_none()
                && Some(identity(&r.scope)) == launch
                && r.mode == mode
                && r.expires > now
                && now > r.expires - REVIEW_WINDOW
        }) else {
            return false;
        };
        review.confirmed_at = Some(now);
        review.expires = now + RETURN_WINDOW;
        true
    }

    pub(crate) fn confirm_manual_key(&mut self,launch:Option<RecordingIdentity>,now:Instant)->bool{
        if !self.confirm(launch,RecordingMode::Manual,RecordingSurface::QuickAccess,now){return false;}
        if let Some(review)=self.review.as_mut(){review.manual_key=true;true}else{false}
    }

    pub(crate) fn awaiting_manual_key(&self)->bool{
        self.review.as_ref().is_some_and(|r|r.manual_key && r.confirmed_at.is_some()) || self.manual_key.waiting()
    }
    /// A new ordinary cover (not the confirming QAM's intentional return)
    /// invalidates its predecessor's shortcut, including any active Stop ticket.
    pub(crate) fn retire_manual_key_cover(&mut self){
        if self.review.as_ref().is_some_and(|r|r.manual_key){self.review=None;}
        self.manual_key.retire();
    }
    /// The original same-output return consumes the review but merely arms
    /// the explicit shortcut for the remainder of the original 20s lease.
    pub(crate) fn consume_manual_key_return(&mut self,observed:Option<&RecordingScope>,now:Instant)->Option<bool>{
        let observed=observed?;
        let review=self.review.as_ref().filter(|r|r.manual_key)?;
        let approved=review.confirmed_at?;
        if now<=approved{return None;}
        let review=self.review.take()?;
        Some(now<review.expires && &review.scope==observed && self.manual_key.arm(review.scope,now,review.expires))
    }

    pub(crate) fn is_reviewing(&self, surface: RecordingSurface) -> bool {
        self.review.as_ref().is_some_and(|r| r.confirmed_at.is_none() && r.surface == surface)
    }

    pub(crate) fn awaiting_return(&self) -> bool {
        self.review.as_ref().is_some_and(|r| r.confirmed_at.is_some()) || self.manual_key.waiting()
    }

    pub(crate) fn has_review(&self) -> bool {
        self.review.is_some() || self.manual_key.waiting()
    }

    pub(crate) fn cancel_unconfirmed(&mut self) {
        if !self.awaiting_return() {
            self.review = None;
        }
    }

    pub(crate) fn cancel(&mut self) {
        self.review = None;
        self.manual_key.retire();
    }

    pub(crate) fn revoke(&mut self) {
        self.cancel();
        self.target = None;
        self.sealed = None;
        self.pending_visible = false;
        self.pending_cancel_admitted = false;
        self.last_recent = None;
    }

    pub(crate) fn expire(&mut self, now: Instant, mode: RecordingMode) -> bool {
        if self.last_recent.as_ref().is_some_and(|(_, _, at)|
            now.checked_duration_since(*at).is_some_and(|age| age >= RECENT_FEEDBACK_WINDOW)) {
            self.last_recent = None;
        }
        if mode != RecordingMode::Background {
            self.retire_replay_offer();
        }
        if self.sealed.as_ref().is_some_and(|tail| tail.expires <= now) {
            self.sealed = None;
        }
        let expired = self.review.as_ref().is_some_and(|r| r.expires <= now || r.mode != mode);
        let shortcut_expired=self.manual_key.expire(now);
        if expired {self.cancel();}
        if mode!=RecordingMode::Manual{self.manual_key.retire();}
        expired || shortcut_expired
    }

    /// Only the root can consume approval. Zero dispatch while a surface is
    /// still covering the game, or on the very same observation as approval.
    pub(crate) fn consume_return(
        &mut self,
        observed: Option<&RecordingScope>,
        now: Instant,
    ) -> Option<(RecordingScope, RecordingMode)> {
        let observed = observed?;
        let review = self.review.as_ref().filter(|r|!r.manual_key)?;
        let approved = review.confirmed_at?;
        if now <= approved {
            return None;
        }
        let review = self.review.take()?;
        (now < review.expires && &review.scope == observed).then_some((review.scope, review.mode))
    }

    pub(crate) fn remember_seal(&mut self, scope: RecordingScope, now: Instant) {
        // The manager owns the authoritative expiry; this short UI lease
        // only prevents offering a stale button and never extends eligibility.
        // A same-scope live export already in progress owns this tail at the
        // cover edge; opening another drawer never creates a second ticket.
        let launch = Some(identity(&scope));
        if self.target(launch) != Some(&scope) || self.launch != launch || self.has_review()
            || self.sealed(launch, now).is_some() || self.pending_recent.is_some()
        {
            return;
        }
        self.sealed = Some(SealedTail { scope, expires: now + RETURN_WINDOW, spent: false, manual_ticket: None });
    }

    pub(crate) fn remember_manual_seal(&mut self, scope: RecordingScope, ticket: u64, now: Instant) {
        if ticket == 0 || Some(identity(&scope)) != self.launch
            || self.sealed(Some(identity(&scope)), now).is_some() {
            return;
        }
        self.sealed = Some(SealedTail { scope, expires: now + RETURN_WINDOW,
            spent: false, manual_ticket: Some(ticket) });
    }

    pub(crate) fn sealed_manual(&self, launch: Option<RecordingIdentity>, now: Instant)
        -> Option<(&RecordingScope, u64)> {
        let scope = self.sealed(launch, now)?;
        let tail = self.sealed.as_ref().filter(|tail| !tail.spent)?;
        Some((scope, tail.manual_ticket?))
    }

    pub(crate) fn spend_manual(&mut self, scope: &RecordingScope, ticket: u64) {
        if let Some(tail) = self.sealed.as_mut().filter(|tail|
            &tail.scope == scope && tail.manual_ticket == Some(ticket)) {
            tail.spent = true;
        }
    }

    pub(crate) fn sealed(&self, launch: Option<RecordingIdentity>, now: Instant) -> Option<&RecordingScope> {
        self.sealed.as_ref()
            .filter(|tail| now < tail.expires && Some(identity(&tail.scope)) == launch)
            .map(|tail| &tail.scope)
    }

    pub(crate) fn sealed_for_save(&self, launch: Option<RecordingIdentity>, now: Instant) -> Option<&RecordingScope> {
        self.sealed(launch, now).filter(|scope| self.target(launch) == Some(*scope)
            && !self.has_review() && self.pending_recent.is_none()
            && self.sealed.as_ref().is_some_and(|tail| !tail.spent && tail.manual_ticket.is_none()))
    }

    pub(crate) fn sealed_ticket(&self, launch: Option<RecordingIdentity>, now: Instant) -> Option<Instant> {
        self.sealed_for_save(launch, now).and_then(|_| self.sealed.as_ref().map(|tail| tail.expires))
    }

    /// Revalidate the exact presented expiry, not only the same game identity.
    pub(crate) fn replay_scope_for_ticket(&self, launch: Option<RecordingIdentity>, ticket: Instant,
        now: Instant) -> Option<&RecordingScope>
    {
        (self.sealed_ticket(launch, now) == Some(ticket))
            .then(|| self.sealed_for_save(launch, now)).flatten()
    }

    /// Cancel only an unspent replay offer. Never revoke an already admitted
    /// worker or the independently owned manual recording ticket.
    pub(crate) fn retire_replay_offer(&mut self) -> bool {
        if self.sealed.as_ref().is_some_and(|tail| !tail.spent && tail.manual_ticket.is_none()) {
            self.clear_seal();
            true
        } else { false }
    }

    pub(crate) fn recent_busy(&self, launch: Option<RecordingIdentity>) -> bool {
        self.pending_recent.as_ref().is_some_and(|(scope, _)| Some(identity(scope)) == launch)
    }

    pub(crate) fn record_recent_admission(&mut self, scope: RecordingScope, job_id: u64, from_seal: bool) {
        if from_seal && let Some(tail) = self.sealed.as_mut().filter(|tail| tail.scope == scope) {
            tail.spent = true;
        }
        self.last_recent = None;
        self.pending_visible = self.target.as_ref() == Some(&scope) && Some(identity(&scope)) == self.launch;
        self.settings_save_reentry = (job_id != 0 && scope.valid() && self.login_generation != 0
            && self.owner == Some(scope.account) && self.pending_visible)
            .then(|| SettingsSaveReentry { scope: scope.clone(), job: job_id, terminal: None });
        self.pending_recent = Some((scope, job_id));
        self.pending_cancel_admitted = false;
    }

    /// Current visible admission, not a generic manager Saving indication.
    /// Do not resurrect a transferable/retired notice after an output returns.
    pub(crate) fn pending_qam_save(&self, launch: RecordingIdentity, login: u64)
        -> Option<(&RecordingScope, u64, bool)>
    {
        if !self.pending_visible || launch.0 == 0 || launch.1 == 0 || launch.2 == 0
            || !self.matches_session(launch.0, login, Some(launch)) {
            return None;
        }
        let (scope, job) = self.pending_recent.as_ref()?;
        (*job != 0 && !scope.output.is_empty() && identity(scope) == launch
            && self.target.as_ref() == Some(scope))
            .then_some((scope, *job, self.pending_cancel_admitted))
    }

    /// Recheck the exact UI admission at the commit edge before invoking the
    /// backend's nonblocking same-job/current-output cancellation CAS. A false
    /// backend receipt leaves the worker and its original terminal untouched.
    pub(crate) fn request_qam_save_cancel(
        &mut self, launch: RecordingIdentity, login: u64, shown: &RecordingScope,
        shown_job: u64, request: impl FnOnce() -> bool,
    ) -> bool {
        if !self.pending_qam_save(launch, login).is_some_and(|(scope, job, requested)|
            scope == shown && job == shown_job && !requested) {
            return false;
        }
        if !request() { return false; }
        self.pending_cancel_admitted = true;
        true
    }

    // Transfer presentation eligibility only. Never move a worker fence,
    // capture grant, review, or sealed tail across a game boundary.
    pub(crate) fn take_stop_notice(&mut self, launch: RecordingIdentity, generation: u64)
        -> Option<(RecordingScope, u64)>
    {
        if launch.0 == 0 || launch.1 == 0 || launch.2 == 0
            || !self.matches_session(launch.0, generation, Some(launch)) || !self.pending_visible {
            return None;
        }
        let (scope, job) = self.pending_recent.as_ref()?;
        if *job == 0 || scope.output.is_empty() || identity(scope) != launch
            || self.target.as_ref() != Some(scope) { return None; }
        self.pending_visible = false;
        Some((scope.clone(), *job))
    }

    pub(crate) fn retire_pending_notice(&mut self) {
        self.pending_visible = false;
    }

    /// Only the exact admitted current job may publish a UI terminal notice.
    /// Clear the genuine worker busy fence even if its presentation retired.
    pub(crate) fn record_recent_terminal(&mut self, scope: &RecordingScope, job_id: u64,
        result: Result<u64, RecordingSaveFailure>, now: Instant) -> bool {
        let terminal = match result {
            Ok(duration_ms) if duration_ms != 0 => RecentRecordingState::Saved { duration_ms },
            Ok(_) => RecentRecordingState::Failed { reason: RecordingSaveFailure::PublicationUnconfirmed },
            Err(reason) => RecentRecordingState::Failed { reason },
        };
        if let Some(reentry) = self.settings_save_reentry.as_mut().filter(|entry|
            entry.job == job_id && &entry.scope == scope && entry.terminal.is_none())
        {
            // The existing ROOT receipt boundary already validated success.
            // Retaining it here does not resurrect QAM notices or grants.
            reentry.terminal = Some((terminal, now));
        }
        if !self.pending_recent.as_ref().is_some_and(|(expected, id)| expected == scope && *id == job_id) {
            return false;
        }
        self.pending_recent = None;
        self.pending_cancel_admitted = false;
        let visible = std::mem::take(&mut self.pending_visible)
            && self.target.as_ref() == Some(scope) && Some(identity(scope)) == self.launch;
        if !visible { return false; }
        self.last_recent = Some((scope.clone(), terminal, now));
        true
    }

    #[cfg(test)]
    pub(crate) fn record_recent_result(&mut self, scope: &RecordingScope, job_id: u64, duration_ms: Option<u64>) {
        self.record_recent_terminal(scope, job_id, duration_ms.ok_or(RecordingSaveFailure::Unknown), Instant::now());
    }

    /// Settings-only readback. The caller must supply a currently authenticated
    /// launch, even after a reversible absent launch during suspend.
    pub(crate) fn settings_save_reentry(
        &self, launch: RecordingIdentity, login: u64, now: Instant,
    ) -> Option<(&RecordingScope, u64, RecentRecordingState)> {
        if !self.matches_session(launch.0, login, Some(launch)) { return None; }
        let entry = self.settings_save_reentry.as_ref().filter(|entry|
            identity(&entry.scope) == launch
                && self.target.as_ref().is_none_or(|target| target == &entry.scope))?;
        let state = match entry.terminal {
            Some((state, at)) if now.checked_duration_since(at)? < RECENT_FEEDBACK_WINDOW => state,
            Some(_) => return None,
            None => RecentRecordingState::Saving,
        };
        Some((&entry.scope, entry.job, state))
    }

    pub(crate) fn recent_state_at(&self, launch: Option<RecordingIdentity>, now: Instant) -> Option<RecentRecordingState> {
        if self.pending_visible && self.pending_recent.as_ref().is_some_and(|(scope, _)|
            Some(identity(scope)) == launch && self.target.as_ref() == Some(scope)) {
            return Some(RecentRecordingState::Saving);
        }
        self.last_recent.as_ref()
            .filter(|(scope, _, at)| Some(identity(scope)) == launch && self.target.as_ref() == Some(scope)
                && now.checked_duration_since(*at).is_some_and(|age| age < RECENT_FEEDBACK_WINDOW))
            .map(|(_, state, _)| *state)
    }

    pub(crate) fn recent_state(&self, launch: Option<RecordingIdentity>) -> Option<RecentRecordingState> {
        self.recent_state_at(launch, Instant::now())
    }

    pub(crate) fn clear_seal(&mut self) {
        self.sealed = None;
    }

    pub(crate) fn terminal_once(&mut self, owner: u64, job: u64) -> bool {
        self.owner == Some(owner) && self.terminal.accept(owner, job)
    }

    pub(crate) fn mark_published(&mut self, owner: u64, app_id: u32) {
        if self.owner != Some(owner) {
            return;
        }
        self.publish_revision = self.publish_revision.saturating_add(1);
        self.published.retain(|(id, _)| *id != app_id);
        self.published.push_back((app_id, self.publish_revision));
        if self.published.len() > 96 {
            self.published.pop_front();
        }
    }

    pub(crate) fn media_revision(&self, owner: u64, app_id: u32) -> u64 {
        if self.owner != Some(owner) {
            return 0;
        }
        if app_id == 0 { return self.published.back().map_or(0, |(_, rev)| *rev); }
        self.published.iter().find(|(id, _)| *id == app_id).map_or(0, |(_, rev)| *rev)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_settings_save_reentry_is_same_job_and_never_restores_cancel_after_suspend() {
        use RecentRecordingState::{Failed, Saved, Saving};
        let actor = scope(4, 9, "fictional-output");
        let launch = identity(&actor);
        let now = Instant::now();
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(4), 7, Some(launch));
        ui.observe(&actor);
        assert!(ui.settings_save_reentry(launch, 7, now).is_none()); // cold
        ui.record_recent_admission(actor.clone(), 8, false);
        assert_eq!(ui.settings_save_reentry(launch, 7, now), Some((&actor, 8, Saving)));
        ui.bind_session(Some(4), 7, None);
        assert!(ui.settings_save_reentry(launch, 7, now).is_none());
        assert!(!ui.record_recent_terminal(&actor, 8, Err(RecordingSaveFailure::Authorization), now));
        ui.bind_session(Some(4), 7, Some(launch));
        assert_eq!(ui.settings_save_reentry(launch, 7, now),
            Some((&actor, 8, Failed { reason: RecordingSaveFailure::Authorization })));
        assert!(ui.pending_qam_save(launch, 7).is_none());
        ui.observe(&actor);
        ui.record_recent_admission(actor.clone(), 9, false);
        assert!(!ui.record_recent_terminal(&actor, 8, Ok(30_000), now));
        assert!(!ui.request_qam_save_cancel(launch, 7, &actor, 8, || panic!("old job")));
        assert_eq!(ui.settings_save_reentry(launch, 7, now), Some((&actor, 9, Saving)));
        assert!(ui.record_recent_terminal(&actor, 9, Ok(30_000), now));
        assert_eq!(ui.settings_save_reentry(launch, 7, now), Some((&actor, 9, Saved { duration_ms: 30_000 })));
        assert!(ui.settings_save_reentry(launch, 7, now + RECENT_FEEDBACK_WINDOW).is_none());
        ui.bind_session(Some(4), 8, Some(launch));
        assert!(ui.settings_save_reentry(launch, 8, now).is_none());
    }

    #[test]
    fn w52_settings_save_reentry_retires_old_output_owner_or_game() {
        let original = scope(4, 9, "fictional-output");
        let launch = identity(&original);
        let now = Instant::now();
        for change in 0..3 {
            let mut ui = RecordingUiLifecycle::default();
            ui.bind_session(Some(4), 7, Some(launch));
            ui.observe(&original);
            ui.record_recent_admission(original.clone(), 8, false);
            match change {
                0 => ui.observe(&scope(4, 9, "different-output")),
                1 => { ui.bind_session(Some(5), 7, Some((5, launch.1, launch.2))); }
                _ => { ui.bind_session(Some(4), 7, Some((4, launch.1 + 1, launch.2))); }
            }
            ui.bind_session(Some(4), 7, Some(launch));
            ui.observe(&original);
            assert!(ui.settings_save_reentry(launch, 7, now).is_none());
            assert!(!ui.record_recent_terminal(&original, 8, Ok(30_000), now));
            assert!(ui.settings_save_reentry(launch, 7, now).is_none());
        }
    }

    fn scope(owner: u64, session: u64, output: &str) -> RecordingScope {
        RecordingScope { account: owner, app_id: 77, session, output: output.into() }
    }

    #[test]
    fn w52_manual_clip_key_alternate_review_return_holds_original_expiry_and_default_unchanged(){
        let now=Instant::now();let later=now+Duration::from_millis(1);
        let current=scope(1,9,"synthetic");let launch=Some(identity(&current));
        let mut ui=RecordingUiLifecycle::default();
        ui.bind_session(Some(1),4,launch);ui.observe(&current);
        assert!(ui.review(launch,RecordingMode::Manual,RecordingSurface::QuickAccess,now));
        assert!(ui.confirm(launch,RecordingMode::Manual,RecordingSurface::QuickAccess,later));
        assert!(!ui.awaiting_manual_key());
        assert_eq!(ui.consume_return(Some(&current),later+Duration::from_millis(1)),Some((current.clone(),RecordingMode::Manual)));
        assert!(ui.review(launch,RecordingMode::Manual,RecordingSurface::QuickAccess,now));
        assert!(ui.confirm_manual_key(launch,later));
        assert!(ui.awaiting_manual_key());
        assert!(ui.consume_return(Some(&current),later+Duration::from_millis(1)).is_none());
        assert!(ui.consume_manual_key_return(None,later+Duration::from_millis(1)).is_none());
        let returned=later+Duration::from_secs(10);
        assert_eq!(ui.consume_manual_key_return(Some(&current),returned),Some(true));
        assert!(ui.manual_key.waiting());
        assert!(!ui.review(launch,RecordingMode::Manual,RecordingSurface::QuickAccess,returned));
        assert!(ui.manual_key.phase(&current,returned,true,None).is_some());
        assert!(ui.expire(later+RETURN_WINDOW,RecordingMode::Manual)); // not 20s after return
        assert!(!ui.awaiting_manual_key());
        assert!(ui.manual_key.phase(&current,later+RETURN_WINDOW,true,None).is_none());
        assert!(ui.review(launch,RecordingMode::Manual,RecordingSurface::QuickAccess,now));
        assert!(ui.confirm_manual_key(launch,later));
        ui.retire_manual_key_cover();
        assert!(ui.consume_manual_key_return(Some(&current),returned).is_none());
        assert!(ui.review(launch,RecordingMode::Manual,RecordingSurface::QuickAccess,now));
        assert!(ui.confirm_manual_key(launch,later));
        assert_eq!(ui.consume_manual_key_return(Some(&current),returned),Some(true));
        assert!(ui.bind_session(Some(1),5,launch));
        assert!(ui.manual_key.phase(&current,returned,true,None).is_none());
    }

    #[test]
    fn w16_manual_tail_is_not_save_recent_and_is_one_shot() {
        let mut ui = RecordingUiLifecycle::default();
        let now = Instant::now();
        let game = scope(1, 2, "game");
        let key = Some(identity(&game));
        assert!(ui.bind_session(Some(1), 7, key));
        ui.observe(&game);
        ui.remember_manual_seal(game.clone(), 42, now);
        assert_eq!(ui.sealed_manual(key, now), Some((&game, 42)));
        assert!(ui.sealed_for_save(key, now).is_none());
        ui.spend_manual(&game, 41);
        assert_eq!(ui.sealed_manual(key, now), Some((&game, 42)));
        ui.record_recent_admission(game.clone(), 42, true);
        ui.remember_manual_seal(game.clone(), 42, now + Duration::from_secs(1));
        assert!(ui.sealed_manual(key, now).is_none());
        // The covered route may remain alive for the admitted worker, but no
        // save or discard may be issued a second time.
        assert_eq!(ui.sealed(key, now), Some(&game));
        assert!(ui.bind_session(Some(1), 8, key));
        assert!(ui.sealed(key, now).is_none());
        assert!(!ui.matches_session(1, 7, key));
        assert!(ui.matches_session(1, 8, key));
    }

    #[test]
    fn w16_manual_discard_expiry_and_cross_game_revoke() {
        let mut ui = RecordingUiLifecycle::default();
        let now = Instant::now();
        let game = scope(7, 9, "game");
        let key = Some(identity(&game));
        ui.bind_session(Some(7), 11, key);
        ui.remember_manual_seal(game.clone(), 51, now);
        assert!(ui.sealed_manual(key, now + RETURN_WINDOW).is_none());
        ui.spend_manual(&game, 51);
        assert!(ui.sealed_manual(key, now).is_none());
        ui.revoke();
        assert!(ui.sealed(key, now).is_none());
        ui.remember_manual_seal(game.clone(), 52, now);
        ui.bind_session(Some(7), 11, Some(identity(&scope(7, 10, "next"))));
        assert!(ui.sealed_manual(key, now).is_none());
    }

    #[test]
    fn w15_replay_one_cover_ticket_and_exact_terminal() {
        let mut ui = RecordingUiLifecycle::default();
        let now = Instant::now();
        let game = scope(1, 2, "first-output");
        let key = Some(identity(&game));
        ui.bind(Some(1), key);
        ui.observe(&game);
        ui.remember_seal(game.clone(), now);
        assert_eq!(ui.sealed_for_save(key, now), Some(&game));
        ui.record_recent_admission(game.clone(), 42, true);
        // Other surfaces and another cover frame still see a spent ticket.
        ui.remember_seal(game.clone(), now + Duration::from_secs(1));
        assert_eq!(ui.sealed_for_save(key, now), None);
        ui.record_recent_result(&scope(1, 2, "different-output"), 42, Some(30000));
        ui.record_recent_result(&game, 41, Some(30000));
        assert_eq!(ui.recent_state(key), Some(RecentRecordingState::Saving));
        ui.record_recent_result(&game, 42, Some(12789));
        assert_eq!(ui.recent_state(key), Some(RecentRecordingState::Saved { duration_ms: 12789 }));
        ui.record_recent_result(&game, 42, None);
        assert_eq!(ui.sealed_for_save(key, now), None);
        let new_launch = Some(identity(&scope(1, 3, "first-output")));
        ui.bind(Some(1), new_launch);
        assert_eq!(ui.recent_state(new_launch), None);
        assert_eq!(ui.sealed_for_save(new_launch, now), None);
    }

    #[test]
    fn w52_qam_save_cancel_admission_is_not_terminal_and_checks_every_identity() {
        let mut ui = RecordingUiLifecycle::default();
        let now = Instant::now();
        let game = scope(1, 2, "output-one");
        let launch = identity(&game);
        let calls = std::cell::Cell::new(0);
        let request = || { calls.set(calls.get()+1); true };
        ui.bind_session(Some(1), 7, Some(launch));
        ui.observe(&game);
        ui.record_recent_admission(game.clone(), 41, false);
        assert_eq!(ui.pending_qam_save(launch, 7), Some((&game, 41, false)));
        for (wrong_launch, wrong_login, wrong_scope, wrong_job) in [
            ((99, launch.1, launch.2),7,game.clone(),41),
            ((launch.0,99,launch.2),7,game.clone(),41),
            ((launch.0,launch.1,99),7,game.clone(),41),
            (launch,0,game.clone(),41),
            (launch,8,game.clone(),41),
            (launch,7,scope(1,2,"output-two"),41),
            (launch,7,game.clone(),0),
            (launch,7,game.clone(),42),
        ] {
            assert!(!ui.request_qam_save_cancel(wrong_launch, wrong_login, &wrong_scope, wrong_job, request));
        }
        assert_eq!(calls.get(), 0);
        assert!(!ui.request_qam_save_cancel(launch, 7, &game, 41, || false));
        assert_eq!(ui.pending_qam_save(launch,7), Some((&game,41,false)));
        assert!(ui.request_qam_save_cancel(launch, 7, &game, 41, request));
        assert_eq!(ui.pending_qam_save(launch,7), Some((&game,41,true)));
        assert!(!ui.request_qam_save_cancel(launch, 7, &game, 41, request));
        assert_eq!(calls.get(), 1);
        assert_eq!(ui.recent_state_at(Some(launch),now), Some(RecentRecordingState::Saving));
        let cancelled = RecordingSaveFailure::from_receipt_error(SAVE_JOB_CANCELLED);
        assert_eq!(cancelled, RecordingSaveFailure::Cancelled);
        assert!(!ui.record_recent_terminal(&game, 42, Err(cancelled), now));
        assert!(ui.record_recent_terminal(&game, 41, Err(cancelled), now));
        assert_eq!(ui.pending_qam_save(launch,7), None);
        assert_eq!(ui.recent_state_at(Some(launch),now), Some(RecentRecordingState::Failed { reason: cancelled }));
        assert!(!ui.record_recent_terminal(&game, 41, Ok(30000), now));
        // A genuine disk error after a cancel CAS is still its own terminal.
        ui.record_recent_admission(game.clone(), 43, false);
        assert!(ui.request_qam_save_cancel(launch, 7, &game, 43, request));
        let full = RecordingSaveFailure::from_receipt_error("Recording destination volume is full");
        assert!(ui.record_recent_terminal(&game, 43, Err(full), now));
        assert_eq!(ui.recent_state_at(Some(launch),now), Some(RecentRecordingState::Failed { reason: full }));
        assert_eq!(full, RecordingSaveFailure::DestinationFull);
    }

    #[test]
    fn w52_qam_save_cancel_retires_output_relogin_and_replacement_job() {
        let mut ui = RecordingUiLifecycle::default();
        let game = scope(1, 2, "old-output");
        let other = scope(1, 2, "replacement-output");
        let launch = identity(&game);
        ui.bind_session(Some(1), 7, Some(launch));
        ui.observe(&game);
        ui.record_recent_admission(game.clone(), 51, false);
        ui.observe(&other);
        ui.observe(&game);
        assert!(ui.pending_qam_save(launch,7).is_none()); // no resurrection
        assert!(!ui.request_qam_save_cancel(launch,7,&game,51,|| panic!("retired")));
        ui.record_recent_admission(game.clone(), 52, false);
        assert!(ui.request_qam_save_cancel(launch,7,&game,52,|| true));
        ui.record_recent_admission(game.clone(), 53, false);
        assert_eq!(ui.pending_qam_save(launch,7),Some((&game,53,false)));
        assert!(!ui.request_qam_save_cancel(launch,7,&game,52,|| panic!("replaced")));
        ui.bind_session(Some(1), 8, Some(launch));
        ui.observe(&game);
        assert!(ui.pending_qam_save(launch,7).is_none());
        assert!(ui.pending_qam_save(launch,8).is_none());
        ui.record_recent_admission(game.clone(),54,false);
        ui.retire_pending_notice();
        assert!(!ui.request_qam_save_cancel(launch,8,&game,54,|| panic!("transferred")));
        assert!(ui.recent_busy(Some(launch))); // worker did not disappear
    }

    #[test]
    fn w50_covered_replay_ui_is_one_exact_ticket_and_receipt() {
        let now = Instant::now();
        let game = scope(1, 2, "fixture-output");
        let launch = Some(identity(&game));
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(1), 17, launch);
        ui.remember_seal(game.clone(), now); // no attested target
        assert!(ui.sealed_for_save(launch, now).is_none());
        ui.observe(&game);
        ui.remember_seal(game.clone(), now);
        let ticket = ui.sealed_ticket(launch, now).expect("fresh exact UI ticket");
        assert_eq!(ui.replay_scope_for_ticket(launch, ticket, now), Some(&game));
        assert!(ui.replay_scope_for_ticket(launch, ticket + Duration::from_millis(1), now).is_none());
        assert!(ui.replay_scope_for_ticket(launch, ticket, ticket).is_none());
        ui.remember_seal(game.clone(), now + Duration::from_millis(1));
        assert_eq!(ui.sealed_ticket(launch, now), Some(ticket)); // no renewal
        ui.record_recent_admission(game.clone(), 7, true);
        assert!(!ui.retire_replay_offer()); // cancel cannot revoke the old admitted worker
        assert!(ui.replay_scope_for_ticket(launch, ticket, now).is_none());
        assert_eq!(ui.recent_state_at(launch, now), Some(RecentRecordingState::Saving));
        assert!(!ui.record_recent_terminal(&game, 8, Ok(30000), now));
        assert_eq!(ui.recent_state_at(launch, now), Some(RecentRecordingState::Saving));
        assert!(ui.record_recent_terminal(&game, 7, Ok(12345), now));
        assert_eq!(ui.recent_state_at(launch, now), Some(RecentRecordingState::Saved { duration_ms: 12345 }));
        assert!(ui.sealed_for_save(launch, now).is_none());
    }

    #[test]
    fn w50_covered_replay_ui_retires_on_output_login_launch_private_mode_or_cancel() {
        let now = Instant::now();
        let game = scope(1, 2, "fixture-output");
        let launch = Some(identity(&game));
        let current = || {
            let mut ui = RecordingUiLifecycle::default();
            ui.bind_session(Some(1), 17, launch);
            ui.observe(&game);
            ui.remember_seal(game.clone(), now);
            ui
        };
        for reason in 0..7 {
            let mut ui = current();
            let ticket = ui.sealed_ticket(launch, now).unwrap();
            match reason {
                0 => { ui.observe(&scope(1, 2, "other-output")); }
                1 => { ui.bind_session(Some(1), 18, launch); }
                2 => { ui.bind_session(Some(1), 17, Some(identity(&scope(1, 3, "fixture-output")))); }
                3 => { ui.revoke(); } // ROOT private/focus loss
                4 => { ui.expire(now, RecordingMode::Manual); }
                5 => { assert!(ui.retire_replay_offer()); }
                _ => { ui.expire(ticket, RecordingMode::Background); }
            }
            assert!(ui.replay_scope_for_ticket(launch, ticket, now).is_none(), "reason {reason}");
        }
        let mut busy = current();
        assert!(busy.retire_replay_offer());
        busy.record_recent_admission(game.clone(), 10, false); // existing hotkey job
        busy.remember_seal(game.clone(), now);
        assert!(busy.sealed_for_save(launch, now).is_none());
        assert_eq!(busy.recent_state_at(launch, now), Some(RecentRecordingState::Saving));
    }

    #[test]
    fn w53_clip_destination_failure_receipts_are_exact_and_localized() {
        use RecordingSaveFailure as Failure;
        use i18n::t;
        for (tag, expected, message) in [
            ("Recording destination is read-only", Failure::DestinationReadOnly,
                t!("Recording destination is read-only")),
            ("Recording destination is missing or unmounted", Failure::DestinationMissing,
                t!("Recording destination is missing or unmounted")),
            ("Recording destination permission denied", Failure::DestinationPermissionDenied,
                t!("Recording destination permission denied")),
            ("Recording destination I/O error", Failure::DestinationIoError,
                t!("Recording destination I/O error")),
            ("Recording destination volume is full", Failure::DestinationFull,
                t!("Recording destination volume is full")),
            ("Recording destination filesystem quota exceeded", Failure::FilesystemQuota,
                t!("Recording destination filesystem quota exceeded")),
        ] {
            let failure = Failure::from_receipt_error(tag);
            assert_eq!(failure, expected);
            assert_eq!(failure.message(), message);
            assert_eq!(Failure::from_receipt_error(&format!("{tag}: /fixture/private")),
                Failure::Unknown);
            assert_eq!(Failure::from_receipt_error(&format!(" {tag}")), Failure::Unknown);
        }
        for raw in ["Read-only file system (os error 30)", "Permission denied (os error 13)",
            "I/O error /fixture/private", "No such file or directory (os error 2)",
            "Recording destination I/O error\n/fixture/private"] {
            let failure = Failure::from_receipt_error(raw);
            assert_eq!(failure, Failure::Unknown);
            assert_eq!(failure.message(), t!("Unable to save clip"));
        }
        assert_eq!(Failure::from_receipt_error(SAVE_JOB_CANCELLED), Failure::Cancelled);
    }

    #[test]
    fn w53_clip_destination_failures_survive_cancel_and_reject_old_job() {
        use RecordingSaveFailure as Failure;
        use RecentRecordingState::{Failed, Saved, Saving};
        let now = Instant::now();
        let game = scope(1, 2, "fixture-output");
        let different = scope(1, 2, "replacement-output");
        let launch = identity(&game);
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(1), 7, Some(launch));
        ui.observe(&game);
        for (i, (tag, want)) in [
            ("Recording destination is read-only", Failure::DestinationReadOnly),
            ("Recording destination is missing or unmounted", Failure::DestinationMissing),
            ("Recording destination permission denied", Failure::DestinationPermissionDenied),
            ("Recording destination I/O error", Failure::DestinationIoError),
        ].into_iter().enumerate() {
            let job = 100 + i as u64 * 2;
            let failure = Failure::from_receipt_error(tag);
            assert_eq!(failure, want);
            ui.record_recent_admission(game.clone(), job, false);
            assert!(ui.request_qam_save_cancel(launch, 7, &game, job, || true));
            assert_eq!(ui.recent_state_at(Some(launch), now), Some(Saving));
            assert_eq!(ui.pending_qam_save(launch, 7), Some((&game, job, true)));
            assert!(!ui.record_recent_terminal(&different, job, Err(failure), now));
            assert!(!ui.record_recent_terminal(&game, job - 1, Err(failure), now));
            assert_eq!(ui.settings_save_reentry(launch, 7, now), Some((&game, job, Saving)));
            assert!(ui.record_recent_terminal(&game, job, Err(failure), now));
            assert_eq!(ui.recent_state_at(Some(launch), now), Some(Failed { reason: want }));
            assert_eq!(ui.settings_save_reentry(launch, 7, now),
                Some((&game, job, Failed { reason: want })));
            assert_eq!(ui.pending_qam_save(launch, 7), None);
            // Real terminal is not replaced by a late cancellation or apparent success.
            assert!(!ui.record_recent_terminal(&game, job, Err(Failure::Cancelled), now));
            assert!(!ui.record_recent_terminal(&game, job, Ok(30_000), now));
            assert_eq!(ui.recent_state_at(Some(launch), now), Some(Failed { reason: want }));
            assert_eq!(ui.settings_save_reentry(launch, 7, now),
                Some((&game, job, Failed { reason: want })));

            ui.record_recent_admission(game.clone(), job + 1, false);
            assert!(!ui.record_recent_terminal(&game, job, Err(failure), now));
            assert_eq!(ui.recent_state_at(Some(launch), now), Some(Saving));
            assert_eq!(ui.settings_save_reentry(launch, 7, now), Some((&game, job + 1, Saving)));
            assert_eq!(ui.pending_qam_save(launch, 7), Some((&game, job + 1, false)));
            assert!(ui.record_recent_terminal(&game, job + 1, Ok(12_789), now));
            assert_eq!(ui.recent_state_at(Some(launch), now), Some(Saved { duration_ms: 12_789 }));
        }
        ui.bind_session(Some(1), 8, Some(launch));
        ui.observe(&game);
        assert!(!ui.record_recent_terminal(&game, 106, Err(Failure::DestinationReadOnly), now));
        assert_eq!(ui.recent_state_at(Some(launch), now), None);
        assert_eq!(ui.settings_save_reentry(launch, 8, now), None);
    }

    #[test]
    fn w53_manual_pcm_ui_only_accepts_fixed_worker_receipts() {
        use RecordingSaveFailure as Failure;
        for (tag, want) in [
            (MANUAL_PCM_OUTPUT_CHANGED, Failure::GameOutputChanged),
            (MANUAL_PCM_MUTED, Failure::GameMuted),
            (MANUAL_PCM_FAILED, Failure::GameAudio),
        ] {
            assert_eq!(Failure::from_receipt_error(tag), want);
        }
        for other in ["game playback changed audio output", "game playback is muted", "Game audio recording failed", "encoder diagnostic"] {
            assert_eq!(Failure::from_receipt_error(other), Failure::Unknown); // raw/replay is not a manual tag
        }
        assert_eq!(Failure::from_receipt_error(SAVE_JOB_CANCELLED), Failure::Cancelled);
    }

    #[test]
    fn w42_recording_failure_is_scoped_expiring_and_retry_requires_a_new_admission() {
        use RecordingSaveFailure as Failure;
        let now = Instant::now();
        let a = scope(1, 2, "output-a");
        let b = scope(1, 2, "output-b");
        let launch = Some(identity(&a));
        let mut ui = RecordingUiLifecycle::default();
        ui.bind_session(Some(1), 7, launch);
        ui.observe(&a);
        ui.record_recent_admission(a.clone(), 42, false);
        assert!(!ui.record_recent_terminal(&b, 42, Err(Failure::Writeback), now));
        assert!(!ui.record_recent_terminal(&a, 41, Err(Failure::Writeback), now));
        assert_eq!(ui.recent_state_at(launch, now), Some(RecentRecordingState::Saving));
        assert!(ui.record_recent_terminal(&a, 42, Err(Failure::Writeback), now));
        assert_eq!(ui.recent_state_at(launch, now), Some(RecentRecordingState::Failed { reason: Failure::Writeback }));
        assert!(!ui.record_recent_terminal(&a, 42, Ok(30_000), now));
        assert_eq!(ui.recent_state_at(launch, now + RECENT_FEEDBACK_WINDOW), None);
        ui.record_recent_admission(a.clone(), 43, false);
        assert_eq!(ui.recent_state_at(launch, now), Some(RecentRecordingState::Saving));
        ui.observe(&b);
        assert!(ui.recent_busy(launch)); // keep the actual busy fence; no invented retry
        assert_eq!(ui.recent_state_at(launch, now), None);
        ui.observe(&a);
        assert!(!ui.record_recent_terminal(&a, 43, Err(Failure::Authorization), now));
        assert_eq!(ui.recent_state_at(launch, now), None);
        ui.record_recent_admission(a.clone(), 44, false);
        ui.revoke();
        ui.observe(&a);
        assert!(!ui.record_recent_terminal(&a, 44, Ok(12_789), now));
        assert_eq!(ui.recent_state_at(launch, now), None);
        ui.record_recent_admission(a.clone(), 45, false);
        assert!(ui.record_recent_terminal(&a, 45, Err(Failure::UnverifiedOutput), now));
        assert_eq!(ui.recent_state_at(launch, now), Some(RecentRecordingState::Failed { reason: Failure::UnverifiedOutput }));
        ui.record_recent_admission(a.clone(), 46, false);
        assert!(ui.record_recent_terminal(&a, 46, Ok(12_789), now));
        assert_eq!(ui.recent_state_at(launch, now), Some(RecentRecordingState::Saved { duration_ms: 12_789 }));
        ui.bind_session(Some(1), 8, launch);
        ui.observe(&a);
        assert!(!ui.record_recent_terminal(&a, 46, Err(Failure::Authorization), now));
        assert_eq!(ui.recent_state_at(launch, now), None);
    }

    #[test]
    fn w12_recording_review_does_not_open_or_cross_scope() {
        let mut ui = RecordingUiLifecycle::default();
        let now = Instant::now();
        let first = scope(1, 9, "internal");
        ui.bind(Some(1), Some(identity(&first)));
        assert!(!ui.review(Some(identity(&first)), RecordingMode::Manual, RecordingSurface::Settings, now));
        ui.observe(&first);
        assert!(ui.review(Some(identity(&first)), RecordingMode::Manual, RecordingSurface::Settings, now));
        assert!(ui.consume_return(Some(&first), now + Duration::from_millis(1)).is_none());
        let later = now + Duration::from_millis(2);
        assert!(!ui.confirm(Some(identity(&first)), RecordingMode::Manual, RecordingSurface::QuickAccess, later));
        assert!(ui.confirm(Some(identity(&first)), RecordingMode::Manual, RecordingSurface::Settings, later));
        assert!(ui.consume_return(None, later).is_none());
        assert!(ui.consume_return(Some(&first), later).is_none());
        assert!(ui.consume_return(Some(&scope(1, 9, "other")), later + Duration::from_millis(1)).is_none());
        assert!(!ui.has_review());
    }

    #[test]
    fn w12_recording_return_is_exact_and_one_shot() {
        let mut ui = RecordingUiLifecycle::default();
        let now = Instant::now();
        let current = scope(1, 1, "internal");
        let key = Some(identity(&current));
        ui.bind(Some(1), key);
        ui.observe(&current);
        assert!(ui.review(key, RecordingMode::Background, RecordingSurface::QuickAccess, now));
        ui.cancel_unconfirmed();
        assert!(!ui.confirm(key, RecordingMode::Background, RecordingSurface::QuickAccess, now + Duration::from_millis(1)));
        assert!(ui.review(key, RecordingMode::Background, RecordingSurface::QuickAccess, now));
        assert!(ui.confirm(key, RecordingMode::Background, RecordingSurface::QuickAccess, now + Duration::from_millis(1)));
        assert_eq!(ui.consume_return(Some(&current), now + Duration::from_millis(3)), Some((current.clone(), RecordingMode::Background)));
        assert!(ui.consume_return(Some(&current), now + Duration::from_millis(4)).is_none());
        ui.remember_seal(current.clone(), now);
        assert_eq!(ui.sealed(key, now), Some(&current));
        assert!(ui.sealed(key, now + RETURN_WINDOW).is_none());
        assert!(ui.bind(Some(1), Some(identity(&scope(1, 2, "internal")))));
        assert!(ui.sealed(key, now).is_none());
    }

    #[test]
    fn w12_recording_cursor_bounds_replay_and_scopes_media() {
        let mut ui = RecordingUiLifecycle::default();
        ui.bind(Some(1), None);
        assert!(!ui.terminal_once(2, 10));
        assert!(ui.terminal_once(1, 10));
        assert!(ui.terminal_once(1, 9));
        assert!(!ui.terminal_once(1, 10));
        assert!(ui.terminal_once(1, 1000));
        assert!(!ui.terminal_once(1, 10));
        ui.mark_published(1, 77);
        assert_ne!(ui.media_revision(1, 77), 0);
        assert_eq!(ui.media_revision(1, 88), 0);
        assert_eq!(ui.media_revision(2, 77), 0);
        ui.bind(Some(2), None);
        assert_eq!(ui.media_revision(1, 77), 0);
        assert!(!ui.terminal_once(1, 1001));
    }
}
}

pub(crate) use recording_ui::{RecentRecordingState, RecordingSaveFailure, RecordingIdentity, RecordingSurface, RecordingUiLifecycle, identity};

#[cfg(test)]
#[test]
fn w15_recording_recent_state_is_exported_with_scoped_receipts() {
    // Use the same crate-visible contract as menu/QAM, not the child module.
    use crate::app::client_lifecycle::{RecentRecordingState, RecordingSaveFailure, RecordingUiLifecycle, identity};
    use crate::bigpicture::system::recording::RecordingScope;

    let scope = RecordingScope { account: 1, app_id: 77, session: 2, output: "fixture".into() };
    let launch = Some(identity(&scope));
    let mut ui = RecordingUiLifecycle::default();
    ui.bind(Some(1), launch);
    ui.observe(&scope);
    assert_eq!(ui.recent_state(launch), None);
    ui.record_recent_admission(scope.clone(), 42, false);
    let current: Option<RecentRecordingState> = ui.recent_state(launch);
    assert_eq!(current, Some(RecentRecordingState::Saving));
    assert_eq!(ui.recent_state(Some((2, 77, 2))), None);
    ui.record_recent_result(&scope, 41, Some(30000));
    assert_eq!(ui.recent_state(launch), Some(RecentRecordingState::Saving));
    ui.record_recent_result(&scope, 42, None);
    assert_eq!(ui.recent_state(launch), Some(RecentRecordingState::Failed { reason: RecordingSaveFailure::Unknown }));
    ui.record_recent_admission(scope.clone(), 43, false);
    ui.record_recent_result(&scope, 43, Some(1234));
    assert_eq!(ui.recent_state(launch), Some(RecentRecordingState::Saved { duration_ms: 1234 }));
    ui.bind(Some(2), Some((2, 77, 2)));
    assert_eq!(ui.recent_state(launch), None);
}
