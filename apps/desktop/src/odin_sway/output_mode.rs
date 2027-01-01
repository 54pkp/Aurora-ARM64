//! Supervisor-owned, reversible, native Wayland external-output mode trials.
//! This is not the dock profile writer, input/exit channel or a display command
//! runner. Only a continuously identified, already active physical head may
//! be changed; every other head is represented exactly as already configured.
pub(crate) mod internal;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    env, fs, io::{self, Read}, mem,
    os::fd::{AsFd, AsRawFd, FromRawFd, OwnedFd, RawFd},
    os::unix::{fs::MetadataExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, atomic::{AtomicBool, AtomicU64, Ordering}},
    thread,
    time::{Duration, Instant},
};
use tokio::process::Command;
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy, QueueHandle, WEnum, event_created_child,
    protocol::{wl_callback, wl_output, wl_registry},
};
use wayland_protocols_wlr::output_management::v1::client::{
    zwlr_output_manager_v1 as manager, zwlr_output_head_v1 as head,
    zwlr_output_mode_v1 as mode, zwlr_output_configuration_v1 as config,
    zwlr_output_configuration_head_v1 as config_head,
};

const FD_ENV: &str = "AURORA_OUTPUT_MODE_GUARD_FD";
const WINDOW: Duration = Duration::from_secs(15);
const IO_WAIT: Duration = Duration::from_millis(180);
const WIRE_WAIT: Duration = Duration::from_millis(800);
const GUARD_CHECK_INTERVAL: Duration = Duration::from_millis(250);
const GUARD_TRIAL_WAIT: Duration = Duration::from_millis(15);
const MAX_PACKET: usize = 16384;
const MAX_HEADS: usize = 16;
const MAX_MODES: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Mode {
    pub(crate) width: u32, pub(crate) height: u32, pub(crate) mhz: u32,
}
impl Mode {
    fn valid(self) -> bool {
        self.width > 0 && self.height > 0 && self.width <= 32768 &&
            self.height <= 32768 && self.mhz > 0 && self.mhz <= 1_000_000
    }
    fn json(v: &Value) -> Option<Self> {
        let m = Self { width: v["width"].as_u64()?.try_into().ok()?,
            height: v["height"].as_u64()?.try_into().ok()?,
            mhz: v["refresh"].as_u64()?.try_into().ok()? };
        m.valid().then_some(m)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum Phase { Unavailable, Idle, Applying, Preview, Confirmed, Reverted, Failed }

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub(crate) generation: u64, pub(crate) connector: String, pub(crate) current: Option<Mode>,
    pub(crate) modes: Vec<Mode>, pub(crate) automatic: bool, pub(crate) ticket: Option<u64>,
    pub(crate) phase: Phase, pub(crate) remaining_ms: u32, pub(crate) detail: String,
}
enum TrialEnd<'a> { Restore(&'a str), ApplyFailed }

impl Snapshot {
    fn begin_applying(&mut self, ticket: u64) {
        self.ticket = Some(ticket);
        self.phase = Phase::Applying;
        self.remaining_ms = WINDOW.as_millis() as u32;
        self.detail.clear();
    }

    fn verified_rollback(&mut self, end: TrialEnd<'_>, generation: u64, current: Option<Mode>) {
        self.generation = generation;
        self.current = current;
        // Proving the original output is back is not proof a preview ever ran.
        let (phase, detail) = match end {
            TrialEnd::Restore(reason) => (Phase::Reverted, reason),
            TrialEnd::ApplyFailed => (Phase::Failed, "Output apply failed or expired"),
        };
        self.phase = phase;
        self.detail = detail.into();
    }

    fn unavailable(detail: &str) -> Self {
        Self { generation: 0, connector: String::new(), current: None, modes: Vec::new(),
            automatic: false, ticket: None, phase: Phase::Unavailable,
            remaining_ms: 0, detail: detail.into() }
    }
    fn withdraw_observation(&mut self) {
        let detail = "Output identity or exact state unavailable";
        if self.phase == Phase::Unavailable && self.generation == 0 && self.ticket.is_some() {
            return; // Keep the previous terminal diagnostic across unavailable polls.
        }
        let previous = self.ticket.filter(|_| !self.armed()
            && matches!(self.phase, Phase::Confirmed | Phase::Reverted | Phase::Failed));
        let reason = if previous.is_some() && !self.detail.is_empty() {
            format!("{detail}; previous mode result: {}", self.detail)
        } else {
            detail.into()
        };
        *self = Self::unavailable(&reason);
        // Preserve correlation, not proof of a current mode or durable save.
        self.ticket = previous;
    }
    fn armed(&self) -> bool {
        matches!(self.phase, Phase::Applying | Phase::Preview) ||
            self.phase == Phase::Confirmed && self.remaining_ms != 0
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
enum Request { Poll, Begin { generation: u64, ticket: u64, target: Option<Mode> },
    BeginScale { generation: u64, ticket: u64, edit: ScaleSpec },
    Confirm(u64), Cancel(u64), Finalize(u64), Internal(internal::Request) }

#[derive(Deserialize)]
#[serde(untagged)]
enum GuardianReply { Internal(internal::Reply), External(ExternalReply) }

// Keep Snapshot's public Rust shape and the existing authenticated socket.
// Older replies have no owner and cannot authorize a saved profile.
#[derive(Serialize, Deserialize)]
struct ExternalReply {
    #[serde(flatten)]
    snapshot: Snapshot,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile_owner: Option<String>,
}

/// Filter is a read-only guard: zwlr_output_configuration_head_v1 has
/// set_scale but no setter for Sway's scale_filter.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct ScaleSpec { turn: Option<u64>, mode: Mode, previous: i32, wanted: i32, filter: String }
impl ScaleSpec {
    fn admits(&self, turn:Option<u64>, mode:Option<Mode>, previous:Option<i32>, filter:Option<&str>) -> bool {
        self.turn==turn && Some(self.mode)==mode && Some(self.previous)==previous &&
            (1..=65536).contains(&self.previous) && (1..=65536).contains(&self.wanted) &&
            self.previous!=self.wanted && matches!(self.filter.as_str(),"smart"|"linear"|"nearest") &&
            filter==Some(self.filter.as_str())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp { pid: u32, parent: u32, born: u64 }
fn stamp(pid: u32) -> Option<Stamp> {
    if pid < 2 { return None; }
    let base = format!("/proc/{pid}");
    if fs::metadata(&base).ok()?.uid() != unsafe { libc::geteuid() } { return None; }
    let raw = fs::read_to_string(format!("{base}/stat")).ok()?;
    let (prefix, tail) = raw.rsplit_once(") ")?;
    if prefix.split_once(" (")?.0.parse::<u32>().ok()? != pid { return None; }
    let fields: Vec<_> = tail.split_ascii_whitespace().collect();
    if matches!(*fields.first()?, "Z" | "X") { return None; }
    Some(Stamp { pid, parent: fields.get(1)?.parse().ok()?,
        born: fields.get(19)?.parse::<u64>().ok().filter(|&n| n != 0)? })
}
fn err(s: &str) -> io::Error { io::Error::other(s.to_owned()) }

fn passcred(fd: RawFd) -> io::Result<()> {
    let yes: libc::c_int = 1;
    if unsafe { libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_PASSCRED,
        (&yes as *const libc::c_int).cast(), mem::size_of_val(&yes) as libc::socklen_t) } == 0 {
        Ok(())
    } else { Err(io::Error::last_os_error()) }
}
fn peer(fd: RawFd, pid: u32) -> bool {
    let mut cred: libc::ucred = unsafe { mem::zeroed() };
    let mut len = mem::size_of_val(&cred) as libc::socklen_t;
    unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_PEERCRED,
        (&mut cred as *mut libc::ucred).cast(), &mut len) == 0 &&
        len as usize == mem::size_of_val(&cred) &&
        cred.pid == pid as i32 && cred.uid == libc::geteuid() }
}
fn send<T: Serialize>(fd: RawFd, data: &T) -> io::Result<()> {
    let buf = serde_json::to_vec(data).map_err(|_| err("output mode packet encoding"))?;
    if buf.len() > MAX_PACKET { return Err(err("output mode packet too large")); }
    let n = unsafe { libc::send(fd, buf.as_ptr().cast(), buf.len(), libc::MSG_DONTWAIT | libc::MSG_NOSIGNAL) };
    if n == buf.len() as isize { Ok(()) }
    else if n < 0 { Err(io::Error::last_os_error()) }
    else { Err(err("partial output mode packet")) }
}
// SCM_CREDENTIALS proves sender PID even though the socketpair predates fork.
// Reject truncated packets and ancillary descriptors; don't trust inherited FD.
fn receive<T: for<'a> Deserialize<'a>>(fd: RawFd, pid: u32) -> io::Result<Option<T>> {
    let mut bytes = [0u8; MAX_PACKET];
    let mut control = [0usize; 16];
    let mut iov = libc::iovec { iov_base: bytes.as_mut_ptr().cast(), iov_len: bytes.len() };
    let mut msg: libc::msghdr = unsafe { mem::zeroed() };
    msg.msg_iov = &mut iov; msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast(); msg.msg_controllen = mem::size_of_val(&control);
    let n = unsafe { libc::recvmsg(fd, &mut msg, libc::MSG_DONTWAIT | libc::MSG_CMSG_CLOEXEC) };
    if n < 0 {
        let e = io::Error::last_os_error();
        return if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) { Ok(None) } else { Err(e) };
    }
    if n == 0 { return Err(err("output mode peer disconnected")); }
    let mut sender = None;
    let mut invalid = msg.msg_flags & (libc::MSG_TRUNC | libc::MSG_CTRUNC) != 0;
    unsafe {
        let mut c = libc::CMSG_FIRSTHDR(&msg);
        while !c.is_null() {
            let h = &*c;
            let data = libc::CMSG_DATA(c);
            if h.cmsg_level == libc::SOL_SOCKET && h.cmsg_type == libc::SCM_CREDENTIALS &&
                h.cmsg_len == libc::CMSG_LEN(mem::size_of::<libc::ucred>() as u32) as usize {
                let cred = data.cast::<libc::ucred>().read_unaligned();
                if sender.replace((cred.pid, cred.uid)).is_some() { invalid = true; }
            } else {
                invalid = true;
                if h.cmsg_level == libc::SOL_SOCKET && h.cmsg_type == libc::SCM_RIGHTS {
                    let len = h.cmsg_len.saturating_sub(libc::CMSG_LEN(0) as usize);
                    for i in 0..len / mem::size_of::<RawFd>() {
                        libc::close(data.cast::<RawFd>().add(i).read_unaligned());
                    }
                }
            }
            c = libc::CMSG_NXTHDR(&msg, c);
        }
    }
    if invalid || sender != Some((pid as i32, unsafe { libc::geteuid() })) || n as usize > bytes.len() {
        return Ok(None);
    }
    Ok(serde_json::from_slice(&bytes[..n as usize]).ok())
}

pub(super) fn prepare(cmd: &mut Command, enabled: bool) -> io::Result<Option<(OwnedFd, OwnedFd)>> {
    cmd.env_remove(FD_ENV);
    if !enabled { return Ok(None); }
    let mut fds = [-1; 2];
    if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_SEQPACKET | libc::SOCK_CLOEXEC |
        libc::SOCK_NONBLOCK, 0, fds.as_mut_ptr()) } != 0 { return Err(io::Error::last_os_error()); }
    let (parent, child) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    passcred(parent.as_raw_fd())?; passcred(child.as_raw_fd())?;
    let fd = child.as_raw_fd();
    cmd.env(FD_ENV, fd.to_string());
    // Only the direct child inherits this unique channel; no exit request reuse.
    unsafe { cmd.pre_exec(move || {
        let flags = libc::fcntl(fd, libc::F_GETFD);
        if flags < 0 || libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) < 0 {
            Err(io::Error::last_os_error())
        } else { Ok(()) }
    }); }
    Ok(Some((parent, child)))
}

struct Client {
    fd: OwnedFd, parent: Stamp, state: Snapshot, sequence: u64,
    awaiting: Option<u64>, scale_turn: Option<u64>, poll_at: Instant,
    profile_owner: Option<String>,
    internal: internal::ClientState,
}
impl Client {
    fn init() -> Option<Self> {
        let fd: RawFd = env::var(FD_ENV).ok()?.parse().ok()?;
        if fd < 3 || env::var("XDG_SESSION_TYPE").as_deref() != Ok("wayland") ||
            env::var("XDG_CURRENT_DESKTOP").as_deref() != Ok("sway") ||
            env::var("AURORA_WAYLAND_SESSION").as_deref() != Ok("drm") { return None; }
        let own = stamp(std::process::id())?;
        let parent = stamp(own.parent)?;
        let mut typ = 0i32; let mut len = mem::size_of_val(&typ) as libc::socklen_t;
        if !peer(fd, parent.pid) || unsafe { libc::getsockopt(fd, libc::SOL_SOCKET, libc::SO_TYPE,
            (&mut typ as *mut i32).cast(), &mut len) } != 0 || typ != libc::SOCK_SEQPACKET {
            return None;
        }
        // Do not adopt unrelated/stale descriptor, nor let a later game inherit it.
        if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } != 0 { return None; }
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        Some(Self { fd, parent, state: Snapshot::unavailable("Checking managed output"),
            sequence: 0, awaiting: None, scale_turn: None, poll_at: Instant::now(), profile_owner: None,
            internal: internal::ClientState::new() })
    }
    fn update(&mut self) {
        if stamp(self.parent.pid) != Some(self.parent) {
            self.state = Snapshot::unavailable("Output guardian disconnected");
            self.profile_owner = None;
            self.internal.disconnect(); return;
        }
        for _ in 0..64 {
            match receive::<GuardianReply>(self.fd.as_raw_fd(), self.parent.pid) {
                Ok(Some(GuardianReply::Internal(reply))) => self.internal.accept(reply.internal),
                Ok(Some(GuardianReply::External(reply))) => {
                    let s = reply.snapshot;
                    // A stale idle poll receipt cannot clear a newly accepted ticket.
                    if self.awaiting.is_none() || s.ticket == self.awaiting ||
                        s.generation != self.state.generation {
                        if s.ticket == self.awaiting || s.generation != self.state.generation {
                            self.awaiting = None;
                        }
                        self.profile_owner = reply.profile_owner;
                        self.state = s;
                    }
                },
                Ok(None) => break,
                Err(_) => { self.state = Snapshot::unavailable("Output guardian disconnected"); self.awaiting = None; self.profile_owner = None;
                    self.internal.disconnect(); return; }
            }
        }
        let now = Instant::now();
        if now >= self.poll_at {
            let _ = send(self.fd.as_raw_fd(), &Request::Poll);
            self.poll_at = now + Duration::from_millis(200);
        }
    }
    fn submit(&self, r: Request) -> Result<(),String> {
        send(self.fd.as_raw_fd(), &r).map_err(|_| "Output guardian channel unavailable".into())
    }
}
static CLIENT: OnceLock<Mutex<Option<Client>>> = OnceLock::new();
fn client() -> &'static Mutex<Option<Client>> { CLIENT.get_or_init(|| Mutex::new(Client::init())) }

pub(crate) fn snapshot() -> Snapshot {
    let Ok(mut c) = client().try_lock() else { return Snapshot::unavailable("Output guardian busy"); };
    let Some(c) = c.as_mut() else { return Snapshot::unavailable("No managed output guardian"); };
    c.update();
    if c.scale_turn.is_some() && c.scale_turn==c.state.ticket && c.state.armed() {
        return Snapshot::unavailable("Verifying managed image scale");
    }
    c.state.clone()
}
// The stored digest is a profile identity only, never a new mode authority.
// A fresh read of the same physical connector rejects a late guardian sample
// after an unplug or replacement. Generation and all existing guards remain.
pub(crate) fn profile_owner(reviewed: &Snapshot) -> Option<String> {
    let mut lock = client().try_lock().ok()?;
    let c = lock.as_mut()?;
    c.update();
    if reviewed.generation == 0 || c.state.generation != reviewed.generation
        || c.state.connector != reviewed.connector || c.state.phase == Phase::Unavailable {
        return None;
    }
    let proof = c.profile_owner.as_ref()?;
    let live = physical(&reviewed.connector)?.profile_owner();
    (proof == &live).then_some(live)
}

pub(crate) fn begin(generation: u64, target: Option<Mode>) -> Result<u64,String> {
    let mut lock = client().try_lock().map_err(|_| "Output guardian busy")?;
    let c = lock.as_mut().ok_or("No managed output guardian")?;
    c.update();
    if generation == 0 || c.state.generation != generation || c.state.armed() ||
        c.internal.busy() || c.awaiting.is_some() || c.state.phase == Phase::Unavailable ||
        target.is_some_and(|m| !m.valid() || !c.state.modes.contains(&m)) {
        return Err("Output changed or is not available for trial".into());
    }
    let ticket = c.sequence.checked_add(1).ok_or("Output ticket exhausted")?;
    c.submit(Request::Begin { generation, ticket, target })?;
    c.sequence = ticket; c.awaiting = Some(ticket);
    c.state.begin_applying(ticket);
    Ok(ticket)
}
fn command(ticket: u64, req: Request, accept: impl FnOnce(&Snapshot)->bool) -> Result<(),String> {
    let mut lock = client().try_lock().map_err(|_| "Output guardian busy")?;
    let c = lock.as_mut().ok_or("No managed output guardian")?;
    c.update();
    if ticket == 0 || c.state.ticket != Some(ticket) || !accept(&c.state) {
        return Err("Output trial ticket no longer current".into());
    }
    c.submit(req)
}
pub(crate) fn confirm(ticket: u64) -> Result<(),String> {
    command(ticket, Request::Confirm(ticket), |s| s.phase == Phase::Preview && s.remaining_ms > 0)
}
pub(crate) fn cancel(ticket: u64) -> Result<(),String> {
    command(ticket, Request::Cancel(ticket), Snapshot::armed)
}
// Same-guardian exchange on the existing private socket, called only by the
// dock worker. A cached public mode snapshot or matching numeric scale is not
// an acknowledgement. The UI never receives a scale trial as a mode preview.
fn scale_stage(source:&Snapshot, reply:&Snapshot, ticket:u64, post:Option<u64>, phase:Phase) -> bool {
    source.generation!=0 && ticket!=0 && reply.ticket==Some(ticket) && source.ticket!=Some(ticket) &&
        reply.generation!=0 && reply.generation!=source.generation &&
        post.is_none_or(|g|g==reply.generation) && reply.connector==source.connector &&
        reply.current.is_some() && reply.current==source.current && reply.modes==source.modes &&
        reply.automatic==source.automatic && reply.phase==phase &&
        ((phase==Phase::Idle && reply.remaining_ms==0) ||
         (matches!(phase,Phase::Preview|Phase::Confirmed) && reply.remaining_ms>0))
}

pub(crate) fn apply_scale(
    source:&Snapshot, previous:i32, wanted:i32, filter:&str,
    stage:impl FnOnce(u64,u64)->Result<(),String>,
) -> Result<Snapshot,String> {
    let mut lock=client().try_lock().map_err(|_|"Output guardian busy")?;
    let c=lock.as_mut().ok_or("No managed output guardian")?;
    c.update();
    if c.state!=*source || source.generation==0 || source.armed() || source.phase==Phase::Unavailable ||
        c.internal.busy() || c.awaiting.is_some() {return Err("Scale review no longer current".into());}
    let edit=ScaleSpec{turn:source.ticket,mode:source.current.ok_or("No exact scale mode")?,
        previous,wanted,filter:filter.into()};
    let ticket=c.sequence.checked_add(1).ok_or("Output ticket exhausted")?;
    c.submit(Request::BeginScale{generation:source.generation,ticket,edit})?;
    c.sequence=ticket;c.awaiting=Some(ticket);c.scale_turn=Some(ticket);
    let deadline=Instant::now()+WINDOW;
    let wait=|c:&mut Client,post:Option<u64>,phase:Phase| -> Result<Snapshot,String> {
        loop {
            c.update();
            let s=&c.state;
            if scale_stage(source,s,ticket,post,phase) {return Ok(s.clone());}
            if s.phase==Phase::Unavailable || s.ticket==Some(ticket) && matches!(s.phase,Phase::Reverted|Phase::Failed) {
                return Err(format!("Scale guardian: {}",s.detail));
            }
            if Instant::now()>=deadline {return Err("Scale receipt unavailable or expired".into());}
            thread::sleep(Duration::from_millis(15));
        }
    };
    let result=(|| {
        let preview=wait(c,None,Phase::Preview)?;
        let post=Some(preview.generation);
        c.submit(Request::Confirm(ticket))?;
        let prepared=wait(c,post,Phase::Confirmed)?;
        stage(ticket,prepared.generation)?;
        c.submit(Request::Finalize(ticket))?;
        wait(c,post,Phase::Idle)
    })();
    // No connector-command fallback. The guardian alone may restore this
    // original ticket if its physical head and native apply are still owned.
    if result.is_err() {let _=c.submit(Request::Cancel(ticket));}
    result
}

/// Private final durability receipt, separate from the user-facing confirm.
pub(crate) fn finalize(ticket: u64) -> Result<(),String> {
    command(ticket, Request::Finalize(ticket), |s| s.phase == Phase::Confirmed && s.remaining_ms > 0)
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Physical { sysfs: PathBuf, connector_id: u32, edid: Vec<u8> }
impl Physical {
    fn profile_owner(&self) -> String {
        use std::os::unix::ffi::OsStrExt;
        opaque_profile_owner(self.sysfs.as_os_str().as_bytes(), self.connector_id, &self.edid)
    }
}

// This is a one-way local profile key, not a serialization of EDID.
fn opaque_profile_owner(path: &[u8], connector_id: u32, edid: &[u8]) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"aurora-dock-profile-v1\0");
        digest.update((path.len() as u64).to_be_bytes());
        digest.update(path);
        digest.update(connector_id.to_be_bytes());
        digest.update((edid.len() as u64).to_be_bytes());
        digest.update(edid);
        format!("{:x}", digest.finalize())
}
fn external(name: &str) -> bool {
    name.len() <= 32 && (name.starts_with("DP-") || name.starts_with("HDMI-")) &&
        name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}
fn physical(name: &str) -> Option<Physical> {
    if !external(name) { return None; }
    let mut matches = Vec::new();
    for entry in fs::read_dir("/sys/class/drm").ok()?.flatten() {
        let file = entry.file_name();
        let Some(raw) = file.to_str() else { continue; };
        let Some((card, connector)) = raw.split_once('-') else { continue; };
        if connector != name || !card.strip_prefix("card").is_some_and(|n|
            !n.is_empty() && n.bytes().all(|c|c.is_ascii_digit())) { continue; }
        let path = entry.path();
        if fs::read_to_string(path.join("status")).ok()?.trim() != "connected" { continue; }
        let connector_id = fs::read_to_string(path.join("connector_id")).ok()?.trim().parse::<u32>().ok()?;
        // Local-only identity; never log, serialize, or persist EDID bytes.
        let edid = fs::File::open(path.join("edid")).ok()?;
        let mut bytes = Vec::new();
        edid.take(32769).read_to_end(&mut bytes).ok()?;
        if connector_id == 0 || bytes.len() < 128 || bytes.len() > 32768 ||
            bytes.len() % 128 != 0 || bytes[..8] != [0,255,255,255,255,255,255,0] ||
            bytes.chunks_exact(128).any(|b| b.iter().fold(0u8, |s,&v|s.wrapping_add(v)) != 0) { return None; }
        matches.push(Physical { sysfs: path.canonicalize().ok()?, connector_id, edid: bytes });
    }
    if matches.len() == 1 { matches.pop() } else { None }
}

type Manager = manager::ZwlrOutputManagerV1;
type Head = head::ZwlrOutputHeadV1;
type WireMode = mode::ZwlrOutputModeV1;
type Config = config::ZwlrOutputConfigurationV1;
type Transform = wl_output::Transform;
type Vrr = head::AdaptiveSyncState;
#[derive(Clone, Debug, PartialEq, Eq)]
struct Advertised { proxy: WireMode, size: Option<(u32,u32)>, mhz: Option<u32>, preferred: bool }
impl Advertised {
    fn value(&self) -> Option<Mode> {
        let (width,height) = self.size?;
        let m = Mode { width,height,mhz:self.mhz? }; m.valid().then_some(m)
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct HeadState {
    proxy: Head, incarnation: u64, binding_revision: u64, revision:u64, name: String, make: Option<String>,
    model: Option<String>, serial: Option<String>, enabled: Option<bool>,
    cur: Option<WireMode>, modes: Vec<Advertised>, position: Option<(i32,i32)>,
    transform: Option<Transform>, scale256: Option<i32>, vrr: Option<Vrr>,
}
impl HeadState {
    fn new(proxy: Head, incarnation: u64) -> Self {
        Self { proxy, incarnation, binding_revision:0, revision:0, name:String::new(), make:None, model:None, serial:None,
            enabled:None, cur:None, modes:Vec::new(), position:None,
            transform:None, scale256:None, vrr:None }
    }
    fn mode(&self, proxy: &WireMode) -> Option<Mode> {
        self.modes.iter().find(|a| &a.proxy==proxy)?.value()
    }
    fn current(&self) -> Option<Mode> { self.mode(self.cur.as_ref()?) }
    fn select(&self, target: Option<Mode>) -> Option<WireMode> {
        let mut found = self.modes.iter().filter(|a| target.map_or(
            a.preferred, |t| a.value()==Some(t)));
        let m = found.next()?;
        if m.value().is_none() || found.next().is_some() { return None; }
        Some(m.proxy.clone())
    }
    fn complete(&self) -> bool {
        if self.name.is_empty() || self.enabled.is_none() || self.modes.len()>MAX_MODES ||
            self.modes.iter().any(|m|m.value().is_none()) { return false; }
        self.enabled==Some(false) || self.current().is_some() && self.position.is_some() &&
            self.transform.is_some() && self.scale256.is_some() && self.vrr.is_some()
    }
}
// The first fresh Done must be captured when dispatched, even when the
// matching config reply and several Done events are drained by one pump.
#[derive(Debug)]
struct ApplyOrder { source: u32, first: Option<u32>, ambiguous: bool, needs_ack:bool, acked:bool }
impl ApplyOrder {
    fn new(source: u32) -> Self { Self { source, first: None, ambiguous: false, needs_ack:false, acked:false } }
    fn scale(source:u32) -> Self {Self{needs_ack:true,..Self::new(source)}}
    fn changed(&mut self) {
        // The native request's Succeeded must precede our scale observation.
        // An earlier unsolicited event cannot be adopted after a later ACK.
        if self.needs_ack && !self.acked {self.ambiguous=true;}
    }
    fn done(&mut self, seq: u32) {
        self.changed();
        match self.first {
            None if seq != self.source => self.first = Some(seq),
            Some(_) => self.ambiguous = true,
            _ => {}
        }
    }
    fn exact(&self, seq: u32) -> bool { self.first == Some(seq) && !self.ambiguous && (!self.needs_ack || self.acked) }
}
#[derive(Default)]
struct Wire {
    global: Option<u32>, manager: Option<Manager>, seq: Option<u32>, heads: Vec<HeadState>,
    next_head: u64, dirty: bool, invalid: bool, pending: Option<Config>, reply: Option<bool>,
    retired: Option<Config>, barrier_cookie: u64, barrier_done: bool,
    apply_order: Option<ApplyOrder>,
}
impl Dispatch<wl_registry::WlRegistry,()> for Wire {
    fn event(s:&mut Self,r:&wl_registry::WlRegistry,e:wl_registry::Event,_:&(),_:&Connection,q:&QueueHandle<Self>) {
        match e {
            wl_registry::Event::Global { name,interface,version } if interface=="zwlr_output_manager_v1" => {
                // Version 4 is required to preserve existing adaptive sync.
                if version<4 || s.manager.is_some() { s.invalid=true; return; }
                s.global=Some(name); s.manager=Some(r.bind(name,4,q,()));
            },
            wl_registry::Event::GlobalRemove { name } if s.global==Some(name) => s.invalid=true,
            _=>{}
        }
    }
}
impl Dispatch<Manager,()> for Wire {
    fn event(s:&mut Self,_:&Manager,e:manager::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {
        match e {
            manager::Event::Head { head } => {
                if let Some(order)=s.apply_order.as_mut() {order.changed();}
                if s.heads.len()>=MAX_HEADS { s.invalid=true; return; }
                let Some(next)=s.next_head.checked_add(1) else { s.invalid=true;return; };
                s.next_head=next; s.heads.push(HeadState::new(head,next)); s.dirty=true;
            },
            manager::Event::Done { serial } => {
                if let Some(order)=s.apply_order.as_mut() { order.done(serial); }
                s.seq=Some(serial); s.dirty=false;
            },
            manager::Event::Finished => s.invalid=true,
            _=>{}
        }
    }
    event_created_child!(Wire, Manager, [manager::EVT_HEAD_OPCODE => (Head, ())]);
}
impl Dispatch<Head,()> for Wire {
    fn event(s:&mut Self,p:&Head,e:head::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {
        if let Some(order)=s.apply_order.as_mut() {order.changed();}
        s.dirty=true;
        let Some(i)=s.heads.iter().position(|h|&h.proxy==p) else { s.invalid=true;return; };
        if matches!(e, head::Event::Finished) {
            let h=s.heads.remove(i);
            for m in h.modes { if m.proxy.is_alive() { m.proxy.release(); } }
            p.release(); return;
        }
        let h=&mut s.heads[i];
        let before=h.clone();
        match e {
            head::Event::Name { name }=>h.name=name,
            head::Event::Make { make }=>h.make=Some(make),
            head::Event::Model { model }=>h.model=Some(model),
            head::Event::SerialNumber { serial_number }=>h.serial=Some(serial_number),
            head::Event::Enabled { enabled }=>h.enabled=Some(enabled!=0),
            head::Event::Mode { mode }=>{
                if h.modes.len()>=MAX_MODES { s.invalid=true;return; }
                h.modes.push(Advertised{proxy:mode,size:None,mhz:None,preferred:false});
            },
            head::Event::CurrentMode { mode }=>h.cur=Some(mode),
            head::Event::Position {x,y}=>h.position=Some((x,y)),
            head::Event::Transform {transform}=>h.transform=match transform { WEnum::Value(v)=>Some(v),_=>None },
            head::Event::Scale {scale}=>{
                let fixed=scale*256.0;
                h.scale256=(fixed.is_finite() && fixed.fract()==0.0 && fixed>=1.0 &&
                    fixed<=65536.0).then_some(fixed as i32);
            },
            head::Event::AdaptiveSync {state}=>h.vrr=match state { WEnum::Value(v)=>Some(v),_=>None },
            _=>{}
        }
        if *h!=before {
            // A compositor can keep the same head object while disabling
            // and re-enabling it. Retire continuity even if polls miss the
            // disabled state or the old name/metadata is later repeated.
            if before.enabled!=h.enabled || before.name!=h.name || before.make!=h.make ||
                before.model!=h.model || before.serial!=h.serial {
                if let Some(next)=h.binding_revision.checked_add(1) {h.binding_revision=next;}
                else {s.invalid=true;}
            }
            if let Some(next)=h.revision.checked_add(1){h.revision=next;} else {s.invalid=true;}
        }
    }
    event_created_child!(Wire, Head, [head::EVT_MODE_OPCODE => (WireMode, ())]);
}
impl Dispatch<WireMode,()> for Wire {
    fn event(s:&mut Self,p:&WireMode,e:mode::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {
        if let Some(order)=s.apply_order.as_mut() {order.changed();}
        s.dirty=true;
        for h in &mut s.heads {
            let Some(i)=h.modes.iter().position(|m|&m.proxy==p) else { continue; };
            if matches!(e,mode::Event::Finished) {
                h.modes.remove(i); if h.cur.as_ref()==Some(p) { h.cur=None; }
                if let Some(next)=h.revision.checked_add(1){h.revision=next;}else{s.invalid=true;}
                p.release(); return;
            }
            let m=&mut h.modes[i];
            let before=m.clone();
            match e {
                mode::Event::Size {width,height}=>m.size=width.try_into().ok().zip(height.try_into().ok()),
                mode::Event::Refresh {refresh}=>m.mhz=refresh.try_into().ok(),
                mode::Event::Preferred=>m.preferred=true,
                _=>{}
            }
            if *m!=before {
                if let Some(next)=h.revision.checked_add(1){h.revision=next;}else{s.invalid=true;}
            }
            return;
        }
        // Mode.finished can legally trail the parent head's removal.
        if !matches!(e,mode::Event::Finished) { s.invalid=true; }
    }
}
impl Dispatch<wl_callback::WlCallback,u64> for Wire {
    fn event(s:&mut Self,_:&wl_callback::WlCallback,_:wl_callback::Event,
        cookie:&u64,_:&Connection,_:&QueueHandle<Self>) {
        if *cookie==s.barrier_cookie {s.barrier_done=true;}
    }
}
impl Dispatch<Config,()> for Wire {
    fn event(s:&mut Self,p:&Config,e:config::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {
        if s.pending.as_ref()!=Some(p) {
            if s.retired.as_ref()!=Some(p) {s.invalid=true;}
            return;
        }
        match e {
            config::Event::Succeeded=>{
                if let Some(order)=s.apply_order.as_mut() {order.acked=true;}
                s.reply=Some(true);
            },
            config::Event::Failed|config::Event::Cancelled=>s.reply=Some(false),
            _=>return,
        }
        p.destroy(); s.pending=None;
    }
}
impl Dispatch<config_head::ZwlrOutputConfigurationHeadV1,()> for Wire {
    fn event(_: &mut Self,_:&config_head::ZwlrOutputConfigurationHeadV1,
        _:config_head::Event,_:&(),_:&Connection,_:&QueueHandle<Self>) {}
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RequestScope { lifetime: u64, generation: u64, ticket: u64, restore: bool }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnedApply {
    scope: RequestScope, head: u64, revision: u64, serial: u32,
}
impl OwnedApply {
    fn matches(self, scope: RequestScope, head: u64, revision: u64, serial: u32) -> bool {
        self.scope == scope && (self.head, self.revision, self.serial) == (head, revision, serial)
    }
    fn permits_restore(self, epoch:Epoch, native:Option<Self>, order:Option<&ApplyOrder>, scope:RequestScope,
        head:u64, revision:u64, serial:u32) -> bool {
        !scope.restore && epoch.owns(scope) && self.current(native,order,scope,head,revision,serial)
    }
    fn current(self, native: Option<Self>, order: Option<&ApplyOrder>, scope: RequestScope,
        head: u64, revision: u64, serial: u32) -> bool {
        native == Some(self) && self.matches(scope,head,revision,serial) &&
            order.is_some_and(|order|order.exact(serial))
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GuardWake {
    wayland: bool,
    request: bool,
    request_closed: bool,
}

// Keep the actual poll set and its interpretation in one place. A closed
// request channel never authorizes a final queued action, even if POLLIN
// arrives together with HUP. A negative Wayland fd is ignored by poll when
// prepare_read reports already-buffered events.
fn poll_ready_with(
    wayland_fd: RawFd,
    request_fd: Option<RawFd>,
    timeout_ms: i32,
    poller: impl FnOnce(&mut [libc::pollfd], i32) -> io::Result<libc::c_int>,
) -> io::Result<GuardWake> {
    let mut fds = [
        libc::pollfd { fd: wayland_fd, events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: request_fd.unwrap_or(-1), events: libc::POLLIN, revents: 0 },
    ];
    let count = if request_fd.is_some() { 2 } else { 1 };
    match poller(&mut fds[..count], timeout_ms) {
        Ok(0) => return Ok(GuardWake::default()),
        Ok(_) => (),
        Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(GuardWake::default()),
        Err(e) => return Err(e),
    }
    let disconnected = libc::POLLERR | libc::POLLHUP | libc::POLLNVAL;
    if fds[0].revents & disconnected != 0 {
        return Err(err("Wayland disconnected"));
    }
    let request_closed = request_fd.is_some() && fds[1].revents & disconnected != 0;
    Ok(GuardWake {
        wayland: fds[0].revents & libc::POLLIN != 0,
        request: request_fd.is_some() && !request_closed && fds[1].revents & libc::POLLIN != 0,
        request_closed,
    })
}

fn poll_ready(wayland_fd: RawFd, request_fd: Option<RawFd>, timeout_ms: i32) -> io::Result<GuardWake> {
    poll_ready_with(wayland_fd, request_fd, timeout_ms, |fds, timeout| {
        let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout) };
        if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n) }
    })
}

// Idle checks and the stop flag have at most the original 250 ms observation
// interval. Armed trials keep their existing short cadence, additionally
// clipping the wait to the actual deadline (including the sub-ms boundary).
fn guard_wait_ms(now: Instant, next_check: Instant, trial_deadline: Option<Instant>) -> i32 {
    let end = trial_deadline.map_or(next_check, |deadline| next_check.min(deadline));
    let cap = if trial_deadline.is_some() { GUARD_TRIAL_WAIT } else { GUARD_CHECK_INTERVAL };
    end.saturating_duration_since(now).min(cap).as_millis() as i32
}

struct Native { conn: Connection, queue: EventQueue<Wire>, wire: Wire,
    runtime: tokio::runtime::Runtime, sway: Stamp, supervisor: Stamp, ipc: String,
    applied_witness:Option<OwnedApply> }
fn connect(runtime:&tokio::runtime::Runtime,path:&Path,sway:Stamp,supervisor:Stamp) -> io::Result<UnixStream> {
    if stamp(sway.pid)!=Some(sway) || stamp(supervisor.pid)!=Some(supervisor) { return Err(err("Sway identity changed")); }
    let socket=runtime.block_on(async { tokio::time::timeout(IO_WAIT,tokio::net::UnixStream::connect(path)).await })
        .map_err(|_|err("Sway socket timeout"))??;
    if !peer(socket.as_raw_fd(),sway.pid) || stamp(sway.pid)!=Some(sway) { return Err(err("Sway peer changed")); }
    socket.into_std()
}
impl Native {
    fn open(display:&Path,ipc:String,sway:Stamp,supervisor:Stamp)->io::Result<Self> {
        let runtime=tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        let socket=connect(&runtime,display,sway,supervisor)?;
        let conn=Connection::from_socket(socket).map_err(|_|err("Wayland peer unavailable"))?;
        let queue=conn.new_event_queue(); let _registry=conn.display().get_registry(&queue.handle(),());
        Ok(Self { conn,queue,wire:Wire::default(),runtime,sway,supervisor,ipc,applied_witness:None })
    }
    fn pump(&mut self,ms:i32)->io::Result<()> {
        // Transactions and ordering barriers still wait only on the original
        // Wayland connection; never dispatch another launcher request there.
        self.pump_wait(ms, None).map(|_| ())
    }
    fn pump_wait(&mut self, ms: i32, request_fd: Option<RawFd>) -> io::Result<GuardWake> {
        if stamp(self.sway.pid)!=Some(self.sway) || self.wire.invalid { return Err(err("Output manager identity lost")); }
        self.queue.dispatch_pending(&mut self.wire).map_err(|_|err("Wayland events failed"))?;
        if self.wire.invalid { return Err(err("Output manager state invalid")); }
        self.queue.flush().map_err(|_|err("Wayland flush failed"))?;
        let wake = if let Some(g)=self.queue.prepare_read() {
            let wake = poll_ready(self.conn.as_fd().as_raw_fd(), request_fd, ms)?;
            // Recheck after the longer guardian wait, before consuming native
            // events or handing an authenticated launch request to the guard.
            if request_fd.is_some() && (wake.wayland || wake.request)
                && stamp(self.sway.pid) != Some(self.sway) {
                return Err(err("Output manager identity lost"));
            }
            if wake.wayland {
                g.read().map_err(|_|err("Wayland read failed"))?;
                self.queue.dispatch_pending(&mut self.wire).map_err(|_|err("Wayland events failed"))?;
            } else {
                drop(g);
            }
            wake
        } else if request_fd.is_some() {
            // Wayland has internally queued work. Do not sleep on it or skip
            // an already-ready launcher request while that work is drained.
            poll_ready(-1, request_fd, 0)?
        } else {
            GuardWake::default()
        };
        if self.wire.invalid {Err(err("Output manager state invalid"))} else {Ok(wake)}
    }
    fn barrier(&mut self)->io::Result<()> {
        self.wire.barrier_done=false;
        self.wire.barrier_cookie=self.wire.barrier_cookie.checked_add(1).ok_or_else(||err("Barrier exhausted"))?;
        let _sync=self.conn.display().sync(&self.queue.handle(),self.wire.barrier_cookie);
        let end=Instant::now()+WIRE_WAIT;
        while Instant::now()<end {
            self.pump(10)?;
            if self.wire.barrier_done && !self.wire.dirty {return Ok(());}
        }
        Err(err("Output manager ordering barrier unavailable"))
    }
    fn stable_observe(&mut self)->io::Result<Observation> {
        let end=Instant::now()+WIRE_WAIT;
        loop {
            if let Ok(obs)=self.observe(){return Ok(obs);}
            if self.wire.invalid || Instant::now()>=end{return Err(err("Output state not settled"));}
            self.pump(10)?;
        }
    }
    fn ipc_outputs(&self)->io::Result<Value> {
        let socket=connect(&self.runtime,Path::new(&self.ipc),self.sway,self.supervisor)?;
        // GET_OUTPUTS only, bounded *whole* request, no command/config write.
        let result=self.runtime.block_on(async {
            use tokio::io::{AsyncReadExt,AsyncWriteExt};
            tokio::time::timeout(IO_WAIT,async {
                let mut socket=tokio::net::UnixStream::from_std(socket)?;
                let mut header=[0u8;14];header[..6].copy_from_slice(b"i3-ipc");
                header[10..].copy_from_slice(&3u32.to_ne_bytes());socket.write_all(&header).await?;
                socket.read_exact(&mut header).await?;
                let size=u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize;
                if &header[..6]!=b"i3-ipc" || u32::from_ne_bytes(header[10..].try_into().unwrap())!=3 ||
                    size==0 || size>1024*1024 {return Err(err("Invalid output IPC receipt"));}
                let mut data=vec![0u8;size];socket.read_exact(&mut data).await?;
                serde_json::from_slice(&data).map_err(|_|err("Invalid output IPC JSON"))
            }).await.map_err(|_|err("Output IPC timed out"))?
        })?;
        if stamp(self.sway.pid)!=Some(self.sway) {return Err(err("Sway changed"));}
        Ok(result)
    }
    fn observe(&mut self)->io::Result<Observation> {
        self.pump(0)?;
        let seq=self.wire.seq.ok_or("Output manager has no atomic snapshot").map_err(err)?;
        if self.wire.dirty || self.wire.heads.is_empty() || self.wire.heads.iter().any(|h|!h.complete()) {
            return Err(err("Output manager incomplete"));
        }
        let heads=self.wire.heads.clone();
        let ipc=self.ipc_outputs()?;
        self.pump(0)?;
        if self.wire.dirty || self.wire.seq!=Some(seq) || self.wire.heads!=heads {return Err(err("Output changed during readback"));}
        Observation::new(seq,heads,&ipc)
    }
    fn submit(&mut self,obs:&Observation,target:&WireMode,scale:i32,apply:bool,until:Instant)->io::Result<()> {
        if Instant::now()>=until || self.wire.dirty || self.wire.seq!=Some(obs.seq) ||
            self.wire.heads!=obs.heads || self.wire.pending.is_some() {return Err(err("Stale output serial"));}
        let manager=self.wire.manager.as_ref().ok_or_else(||err("Output manager unavailable"))?;
        let q=self.queue.handle();
        let request=manager.create_configuration(obs.seq,&q,());
        for h in &obs.heads {
            if h.enabled==Some(false) {
                // Required complete config representation. Already disabled;
                // never change any head's enablement or power.
                request.disable_head(&h.proxy); continue;
            }
            let item=request.enable_head(&h.proxy,&q,());
            let m=if h.incarnation==obs.target {target} else {h.cur.as_ref().ok_or_else(||err("Missing exact original mode"))?};
            item.set_mode(m);
            let (x,y)=h.position.ok_or_else(||err("Missing output position"))?;
            item.set_position(x,y);
            item.set_transform(h.transform.ok_or_else(||err("Missing output transform"))?);
            let factor=if h.incarnation==obs.target {scale} else {
                h.scale256.ok_or_else(||err("Missing output scale"))?
            };
            item.set_scale(f64::from(factor)/256.0);
            item.set_adaptive_sync(h.vrr.ok_or_else(||err("Missing output adaptive sync"))?);
        }
        self.wire.reply=None;self.wire.pending=Some(request.clone());
        if apply {
            self.wire.apply_order=Some(if obs.head().scale256!=Some(scale) {
                ApplyOrder::scale(obs.seq)
            } else {ApplyOrder::new(obs.seq)});
            request.apply();
        } else {request.test();}
        let deadline=(Instant::now()+WIRE_WAIT).min(until);
        while Instant::now()<deadline {
            self.pump(10)?;
            if let Some(result)=self.wire.reply.take() {
                return if result {Ok(())} else {Err(err("Output manager rejected transaction"))};
            }
        }
        // Cancel only the pending configuration object, not the output.
        if let Some(p)=self.wire.pending.take() {p.destroy();self.wire.retired=Some(p);}
        // A late apply could otherwise land after a false "restored".
        self.barrier()?;
        Err(err("Output manager receipt timeout"))
    }
    fn owns_readback(&self, owned:Option<OwnedApply>, scope:RequestScope, obs:&Observation)->bool {
        owned.is_some_and(|witness| witness.current(self.applied_witness,self.wire.apply_order.as_ref(),
            scope,obs.target,obs.head().revision,obs.seq))
    }
    fn change(&mut self,original:&Observation,requested:&WireMode,scale:i32,scope:RequestScope,until:Instant)->io::Result<Observation> {
        self.applied_witness=None;
        self.wire.apply_order=None;
        let revision=original.head().revision.checked_add(1).ok_or_else(||err("Head revision exhausted"))?;
        self.submit(original,requested,scale,false,until)?;
        let fresh=self.observe()?;
        if fresh!=*original {return Err(err("Output changed after test"));}
        // submit returns success only for this configuration proxy's reply.
        self.submit(&fresh,requested,scale,true,until)?;
        let deadline=(Instant::now()+WIRE_WAIT).min(until);
        while Instant::now()<deadline {
            self.pump(10)?;
            if self.wire.seq==Some(original.seq) || self.wire.dirty {continue;}
            if let Ok(actual)=self.observe() {
                if self.wire.apply_order.as_ref().is_some_and(|order|order.exact(actual.seq)) &&
                    actual.head().revision==revision && original.matches_config(&actual,requested,scale) {
                    self.applied_witness=Some(OwnedApply{scope,head:actual.target,revision,serial:actual.seq});
                    return Ok(actual);
                }
                return Err(err("Applied output did not match one exact owned transition"));
            }
        }
        Err(err("New output serial/readback not received"))
    }
}

fn transform_name(t: Transform)->Option<&'static str> {
    match t {
        Transform::Normal=>Some("normal"),Transform::_90=>Some("90"),Transform::_180=>Some("180"),
        Transform::_270=>Some("270"),Transform::Flipped=>Some("flipped"),
        Transform::Flipped90=>Some("flipped-90"),Transform::Flipped180=>Some("flipped-180"),
        Transform::Flipped270=>Some("flipped-270"),_=>None,
    }
}
fn unchanged_power(row:&Value,enabled:bool)->bool {
    row["active"].as_bool()==Some(enabled) && row["power"].as_bool()==Some(enabled) &&
        row["dpms"].as_bool()==Some(enabled)
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct GuardFields { name:String, active:bool, filter:Option<String>, hdr:Option<bool> }
#[derive(Clone, Debug, PartialEq, Eq)]
struct Observation {
    seq:u32, heads:Vec<HeadState>, target:u64, physical:Physical, guards:Vec<GuardFields>,
}
impl Observation {
    fn new(seq:u32,heads:Vec<HeadState>,ipc:&Value)->io::Result<Self> {
        let rows=ipc.as_array().ok_or_else(||err("Missing output IPC rows"))?;
        let relevant:Vec<_>=rows.iter().filter(|r|r["non_desktop"].as_bool()==Some(false)).collect();
        if relevant.len()!=heads.len() {return Err(err("Output IPC/head count mismatch"));}
        let mut target=None; let mut guards=Vec::new();
        for h in &heads {
            let mut same=relevant.iter().filter(|r|r["name"].as_str()==Some(h.name.as_str()));
            let r=*same.next().ok_or_else(||err("Unknown output head"))?;
            if same.next().is_some() {return Err(err("Duplicate output head"));}
            let active=h.enabled.ok_or_else(||err("Output state unknown"))?;
            if !unchanged_power(r,active) {return Err(err("Output power/enablement mismatch"));}
            if active {
                let scale=f64::from(h.scale256.ok_or_else(||err("Unrepresentable output scale"))?)/256.0;
                if Mode::json(&r["current_mode"])!=h.current() || r["scale"].as_f64()!=Some(scale) ||
                    h.transform.and_then(transform_name)!=r["transform"].as_str() ||
                    h.position.map(|(x,y)|(i64::from(x),i64::from(y)))!=
                        r["rect"]["x"].as_i64().zip(r["rect"]["y"].as_i64()) ||
                    h.vrr.map(|v|if v==Vrr::Enabled{"enabled"}else{"disabled"})!=r["adaptive_sync_status"].as_str() ||
                    r["hdr"].as_bool()!=Some(false) || r["scale_filter"].as_str().is_none() {
                    return Err(err("Cannot preserve exact output/colour state"));
                }
                if external(&h.name) {
                    // Only one already-enabled physical external candidate.
                    if target.replace(h.incarnation).is_some() {return Err(err("Multiple external output heads"));}
                    for (wayland,field) in [(&h.make,"make"),(&h.model,"model"),(&h.serial,"serial")] {
                        if let Some(w)=wayland { if r[field].as_str()!=Some(w.as_str()) {return Err(err("Output identity mismatch"));} }
                    }
                }
            }
            guards.push(GuardFields{name:h.name.clone(),active,filter:r["scale_filter"].as_str().map(str::to_owned),hdr:r["hdr"].as_bool()});
        }
        let target=target.ok_or_else(||err("No active external physical output"))?;
        let h=heads.iter().find(|h|h.incarnation==target).unwrap();
        let physical=physical(&h.name).ok_or_else(||err("External connector identity unavailable"))?;
        Ok(Self{seq,heads,target,physical,guards})
    }
    fn head(&self)->&HeadState {self.heads.iter().find(|h|h.incarnation==self.target).unwrap()}
    fn same_target(&self,other:&Self)->bool {
        self.target==other.target && self.physical==other.physical &&
            self.head().proxy==other.head().proxy &&
            self.head().binding_revision==other.head().binding_revision &&
            self.head().name==other.head().name &&
            self.head().make==other.head().make && self.head().model==other.head().model &&
            self.head().serial==other.head().serial
    }
    fn target_matches(&self,other:&Self,mode:&WireMode,scale:i32)->bool {
        if !self.same_target(other) {return false;}
        let mut target=self.head().clone(); target.cur=Some(mode.clone());target.scale256=Some(scale);
        target.revision=other.head().revision;
        // The mode objects must remain the exact ones originally observed.
        target==*other.head()
    }
    fn matches_config(&self,other:&Self,mode:&WireMode,scale:i32)->bool {
        if !self.target_matches(other,mode,scale) || self.guards!=other.guards {return false;}
        let mut heads=self.heads.clone();
        let target=heads.iter_mut().find(|h|h.incarnation==self.target).unwrap();
        target.cur=Some(mode.clone());target.scale256=Some(scale);target.revision=other.head().revision;
        heads==other.heads
    }
}
static NEXT_GENERATION: AtomicU64=AtomicU64::new(0);
fn generation()->Option<u64> {
    let mut now:libc::timespec=unsafe{mem::zeroed()};
    if unsafe{libc::clock_gettime(libc::CLOCK_BOOTTIME,&mut now)}!=0{return None;}
    let tick=(now.tv_sec as u64).checked_mul(1_000_000_000)?.checked_add(now.tv_nsec as u64)?;
    let previous=NEXT_GENERATION.fetch_update(Ordering::AcqRel,Ordering::Acquire,
        |old|Some(old.checked_add(1)?.max(tick))).ok()?;
    Some(previous.checked_add(1)?.max(tick))
}
// A live Wayland head (including its incarnation and the verified physical
// connector) can outlast many reviews. The review generation still retires
// ANY change not attributable to our native configuration request, including
// scale/scale_filter changes from the independent Sway IPC writer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Epoch { lifetime: u64, generation: u64 }
impl Epoch {
    fn refresh(&mut self, same_head: bool, same_review: bool,
        mut next: impl FnMut()->Option<u64>) -> Option<bool> {
        if same_head && same_review && self.lifetime!=0 && self.generation!=0 {
            return Some(false);
        }
        let lifetime=if same_head && self.lifetime!=0 { self.lifetime } else { next()? };
        *self=Self{lifetime,generation:next()?};
        Some(true)
    }
    fn owns(self, scope:RequestScope) -> bool {
        self.lifetime!=0 && self.generation!=0 && self.lifetime==scope.lifetime && self.generation==scope.generation
    }
}
#[derive(Clone, Debug)]
struct Trial {
    ticket:u64, scope:RequestScope, original:Observation, requested:WireMode, automatic:bool,
    original_automatic:bool, deadline:Instant, prepared:bool,
    scale:i32, post_scale_generation:Option<u64>,
    apply_may_have_landed:bool, owned:Option<OwnedApply>,
}
impl Trial {
    fn expired(&self,now:Instant)->bool {now>=self.deadline}
    fn remaining(&self,now:Instant)->u32 { remaining_ms(self.deadline,now) }
    fn may_finalize(&self,ticket:u64,now:Instant)->bool {
        finalizable(self.ticket,ticket,self.prepared,self.deadline,now)
    }
}
fn remaining_ms(deadline:Instant, now:Instant)->u32 {
    if now>=deadline {0} else {
        // Confirmed+0 is reserved for actual finalization, not truncation.
        deadline.saturating_duration_since(now).as_millis().clamp(1,u128::from(u32::MAX)) as u32
    }
}
fn finalizable(expected:u64,ticket:u64,prepared:bool,deadline:Instant,now:Instant)->bool {
    expected==ticket && prepared && now<deadline
}
struct Guard {
    native:Native, fd:OwnedFd, launcher:Stamp, stop:Arc<AtomicBool>,
    state:Snapshot, observation:Option<Observation>, trial:Option<Trial>,
    last_ticket:u64, next_check:Instant, epoch:Epoch,
    internal: internal::InternalGuard,
}
impl Guard {
    fn publish(&self) {
        // Backpressure is not success or disconnection. The next Poll reads the
        // same current snapshot; the guardian deadline is never extended.
        let owner = self.observation.as_ref()
            .filter(|o| self.state.generation != 0 && self.state.connector == o.head().name)
            .map(|o| o.physical.profile_owner());
        let _=send(self.fd.as_raw_fd(),&ExternalReply { snapshot: self.state.clone(), profile_owner: owner });
    }
    fn refresh(&mut self) {
        let Ok(obs)=self.native.observe() else {
            if self.trial.is_none() {
                self.observation=None;
                self.epoch=Epoch::default();
                self.state.withdraw_observation();
            }
            return;
        };
        if self.trial.is_none() {
            let same_head=self.observation.as_ref().is_some_and(|old|old.same_target(&obs));
            let same_review=self.observation.as_ref().is_some_and(|old|
                old.seq==obs.seq && old.heads==obs.heads && old.guards==obs.guards);
            let Some(changed)=self.epoch.refresh(same_head,same_review,generation) else {
                self.observation=None;
                self.epoch=Epoch::default();
                self.state=Snapshot::unavailable("Output generation unavailable");return;
            };
            if changed {
                self.state=Snapshot{generation:self.epoch.generation,connector:obs.head().name.clone(),current:obs.head().current(),
                    modes:obs.head().modes.iter().filter_map(Advertised::value).collect(),automatic:false,
                    ticket:None,phase:Phase::Idle,remaining_ms:0,detail:String::new()};
            }
            self.observation=Some(obs);
        }
    }
    fn reject(&mut self,ticket:u64,detail:&str) {
        self.state.ticket=Some(ticket);self.state.phase=Phase::Failed;self.state.remaining_ms=0;
        self.state.detail=detail.into();self.publish();
    }
    fn begin(&mut self,g:u64,ticket:u64,target:Option<Mode>,scale_edit:Option<ScaleSpec>) {
        if self.trial.is_some() || ticket==0 || ticket<=self.last_ticket { return; }
        self.last_ticket=ticket;
        if self.internal.active() { self.reject(ticket,"Internal resolution preview in progress"); return; }
        self.refresh();
        if g==0 || g!=self.state.generation {self.reject(ticket,"Output generation changed");return;}
        let Some(original)=self.observation.clone() else {self.reject(ticket,"Output unavailable");return;};
        let Some(prior_scale)=original.head().scale256 else {self.reject(ticket,"Exact original scale unavailable");return;};
        let (requested,scale,post_scale_generation,automatic)=if let Some(edit)=scale_edit {
            let h=original.head();
            let filter=original.guards.iter().find(|row|row.name==h.name).and_then(|row|row.filter.as_deref());
            if !edit.admits(self.state.ticket,h.current(),h.scale256,filter) {
                self.reject(ticket,"Scale review changed or filter is not owned by this protocol");return;
            }
            let Some(mode)=h.cur.clone() else {self.reject(ticket,"Original scale mode unavailable");return;};
            let Some(next)=generation() else {self.reject(ticket,"Scale generation unavailable");return;};
            (mode,edit.wanted,Some(next),self.state.automatic)
        } else {
            let Some(mode)=original.head().select(target) else {self.reject(ticket,"Mode unavailable or ambiguous");return;};
            if original.head().cur.as_ref()==Some(&mode) {
                self.reject(ticket,"Mode is already active; no physical change");return;
            }
            (mode,prior_scale,None,target.is_none())
        };
        let deadline=Instant::now()+WINDOW;
        let scope=RequestScope{lifetime:self.epoch.lifetime,generation:g,ticket,restore:false};
        self.trial=Some(Trial{ticket,scope,original:original.clone(),requested:requested.clone(),
            automatic,original_automatic:self.state.automatic,deadline,prepared:false,scale,post_scale_generation,
            apply_may_have_landed:false,owned:None});
        self.state.begin_applying(ticket);self.publish();
        // Test exact original before target apply; prove rollback representability.
        let Some(original_mode)=original.head().cur.as_ref() else {
            self.trial=None;self.reject(ticket,"Original mode unavailable");return;
        };
        if self.native.submit(&original,original_mode,prior_scale,false,deadline).is_err() ||
            self.native.observe().ok().as_ref()!=Some(&original) {
            self.trial=None;self.reject(ticket,"Exact rollback preflight failed");return;
        }
        self.trial.as_mut().unwrap().apply_may_have_landed=true;
        match self.native.change(&original,&requested,scale,scope,deadline) {
            Ok(actual) => {
                self.trial.as_mut().unwrap().owned=self.native.applied_witness;
                if Instant::now()>=deadline {self.rollback("Preview timed out");return;}
                if let Some(next)=post_scale_generation {self.state.generation=next;}
                self.state.current=actual.head().current();self.state.phase=Phase::Preview;
                self.state.remaining_ms=self.trial.as_ref().unwrap().remaining(Instant::now());
                self.state.automatic=self.trial.as_ref().unwrap().automatic;
                self.observation=Some(actual);self.publish();
            },
            Err(_)=>self.finish_rollback(TrialEnd::ApplyFailed),
        }
    }
    fn current_trial(&mut self)->bool {
        let Some(t)=self.trial.as_ref() else {return false;};
        let current=self.native.stable_observe();
        let exact=current.is_ok_and(|obs|self.epoch.owns(t.scope) &&
            self.native.owns_readback(t.owned,t.scope,&obs) && t.original.matches_config(&obs,&t.requested,t.scale));
        if !exact { self.epoch=Epoch::default(); }
        exact
    }
    fn rollback(&mut self,reason:&str) {
        self.finish_rollback(TrialEnd::Restore(reason));
    }
    fn finish_rollback(&mut self,end:TrialEnd<'_>) {
        let Some(t)=self.trial.take() else {return;};
        let original_mode=t.original.head().cur.as_ref().cloned().zip(t.original.head().scale256);
        let mut restored=false;
        // Order all prior requests before a fresh exact rollback observation.
        // An unavailable/replaced Wayland connection cannot prove restoration.
        let observed=if t.apply_may_have_landed { self.native.barrier().and_then(|_|self.native.stable_observe()) }
            else {self.native.stable_observe()};
        if let (Some((orig,prior_scale)),Ok(current))=(original_mode,observed) {
            if self.epoch.owns(t.scope) && current==t.original {
                restored=true; self.observation=Some(current);
            } else if t.owned.is_some_and(|w|w.permits_restore(self.epoch,self.native.applied_witness,
                self.native.wire.apply_order.as_ref(),t.scope,current.target,current.head().revision,current.seq)) &&
                t.original.matches_config(&current,&t.requested,t.scale) && current.head().mode(&orig).is_some() {
                // Rollback is a separate native request, never an adoption of
                // another head's output, a matching mode or a later serial.
                let restore=RequestScope{restore:true,..t.scope};
                if let Ok(after)=self.native.change(&current,&orig,prior_scale,restore,Instant::now()+Duration::from_secs(3)) {
                    restored=t.original.matches_config(&after,&orig,prior_scale);
                    if restored {self.observation=Some(after);}
                }
            }
        }
        self.state.ticket=Some(t.ticket);self.state.remaining_ms=0;self.state.automatic=t.original_automatic;
        if restored {
            self.state.verified_rollback(end, self.epoch.generation,
                self.observation.as_ref().and_then(|o|o.head().current()));
        } else {
            self.state.current=None;self.state.phase=Phase::Failed;
            self.state.detail="Original output could not be proven/restored; no substitute head written".into();
            self.observation=None;
            self.epoch=Epoch::default();
            self.state.withdraw_observation();
        }
        self.publish();
    }
    fn handle(&mut self,r:Request) {
        let now=Instant::now();
        if self.trial.as_ref().is_some_and(|t|t.expired(now)) {self.rollback("Preview timed out");}
        if let Some(t)=&self.trial {self.state.remaining_ms=t.remaining(now);}
        match r {
            Request::Poll=>self.publish(),
            Request::Internal(request)=>self.internal.handle(&mut self.native,self.fd.as_raw_fd(),request,self.trial.is_some()),
            Request::Begin{generation,ticket,target}=>self.begin(generation,ticket,target,None),
            Request::BeginScale{generation,ticket,edit}=>self.begin(generation,ticket,None,Some(edit)),
            Request::Cancel(ticket) if self.trial.as_ref().is_some_and(|t|t.ticket==ticket)=>
                self.rollback("Cancelled"),
            Request::Confirm(ticket) if self.state.phase==Phase::Preview &&
                self.trial.as_ref().is_some_and(|t|t.ticket==ticket && !t.expired(Instant::now()))=>{
                if !self.current_trial(){self.rollback("Output changed before confirmation");return;}
                let t=self.trial.as_mut().unwrap();t.prepared=true;
                self.state.remaining_ms=t.remaining(Instant::now());
                if self.state.remaining_ms==0 {self.rollback("Preview timed out");return;}
                self.state.phase=Phase::Confirmed; self.state.detail="Awaiting durable receipt".into();self.publish();
            },
            Request::Finalize(ticket) if self.trial.as_ref().is_some_and(|t|t.may_finalize(ticket,Instant::now()))=>{
                if !self.current_trial(){self.rollback("Output changed before finalization");return;}
                if self.trial.as_ref().is_some_and(|t|t.expired(Instant::now())) {self.rollback("Preview timed out");return;}
                // A scale turn is distinct from a saved resolution choice.
                // Publish the new review generation only for this real native
                // ticket. The original lifetime/review authorized the apply.
                if let Some(next)=self.trial.as_ref().and_then(|t|t.post_scale_generation) {
                    self.epoch.generation=next;self.state.generation=next;self.state.phase=Phase::Idle;
                } else {self.state.phase=Phase::Confirmed;}
                self.trial=None;self.state.remaining_ms=0;
                self.state.detail.clear();self.publish();
            },
            _=>self.publish(),
        }
    }
    fn run(mut self) {
        loop {
            if self.stop.load(Ordering::Acquire) || stamp(self.launcher.pid)!=Some(self.launcher) {
                self.rollback("Client disconnected");
                self.internal.rollback(&mut self.native,self.fd.as_raw_fd(),"Client disconnected");break;
            }
            if self.trial.as_ref().is_some_and(|t|t.expired(Instant::now())) {self.rollback("Preview timed out");}
            self.internal.tick(&mut self.native,self.fd.as_raw_fd(),false);
            let wait = guard_wait_ms(Instant::now(), self.next_check,
                self.trial.as_ref().map(|t| t.deadline).or_else(||self.internal.deadline()));
            let wake = match self.native.pump_wait(wait, Some(self.fd.as_raw_fd())) {
                Ok(wake) => wake,
                Err(_) => { self.rollback("Output manager disconnected");
                    self.internal.rollback(&mut self.native,self.fd.as_raw_fd(),"Output manager disconnected"); break; },
            };
            // The idle wait may span the full observation interval. A peer
            // or supervisor stop that occurred while asleep cannot authorize
            // an action after waking, including a final queued confirmation.
            if self.stop.load(Ordering::Acquire) || stamp(self.launcher.pid)!=Some(self.launcher) {
                self.rollback("Client disconnected");
                self.internal.rollback(&mut self.native,self.fd.as_raw_fd(),"Client disconnected");break;
            }
            if self.trial.as_ref().is_some_and(|t|t.expired(Instant::now())) {self.rollback("Preview timed out");}
            if wake.request_closed {
                self.rollback("Client channel disconnected");
                self.internal.rollback(&mut self.native,self.fd.as_raw_fd(),"Client channel disconnected");break;
            }
            if wake.request {
                match receive::<Request>(self.fd.as_raw_fd(),self.launcher.pid) {
                    Ok(Some(req))=>self.handle(req),Ok(None)=>{},
                    Err(_)=>{self.rollback("Client channel disconnected");
                        self.internal.rollback(&mut self.native,self.fd.as_raw_fd(),"Client channel disconnected");break;},
                }
            }
            let now=Instant::now();
            if self.trial.as_ref().is_some_and(|t|t.expired(now)) {self.rollback("Preview timed out");}
            if let Some(t)=&self.trial {
                self.state.remaining_ms=t.remaining(now);
                if now>=self.next_check && !self.current_trial() {self.rollback("Output scope changed");}
            } else if now>=self.next_check && !self.internal.active() {self.refresh();}
            self.internal.tick(&mut self.native,self.fd.as_raw_fd(),now>=self.next_check);
            if now>=self.next_check {self.next_check=now+GUARD_CHECK_INTERVAL;}
        }
    }
}

pub(super) struct Guardian { stop:Arc<AtomicBool>, worker:Option<thread::JoinHandle<()>> }
impl Guardian {
    pub(super) fn start(fd:OwnedFd,app_pid:u32,sway_pid:u32,display:PathBuf,ipc:String)->Option<Self> {
        let supervisor=stamp(std::process::id())?;
        let launcher=stamp(app_pid)?;let sway=stamp(sway_pid)?;
        if launcher.parent!=supervisor.pid || sway.parent!=supervisor.pid ||
            !display.is_absolute() || !Path::new(&ipc).is_absolute() {return None;}
        let stop=Arc::new(AtomicBool::new(false));let alive=stop.clone();
        let worker=thread::Builder::new().name("odin-output-guardian".into()).spawn(move||{
            let Ok(native)=Native::open(&display,ipc,sway,supervisor) else {
                let _=send(fd.as_raw_fd(),&Snapshot::unavailable("Verified output manager unavailable"));
                return;
            };
            Guard {native,fd,launcher,stop:alive,state:Snapshot::unavailable("Checking output manager"),
                observation:None,trial:None,last_ticket:0,next_check:Instant::now(),epoch:Epoch::default(),
                internal:internal::InternalGuard::new()}.run();
        }).ok()?;
        Some(Self{stop,worker:Some(worker)})
    }
    pub(super) async fn finish(mut self) {
        self.stop.store(true,Ordering::Release);
        if let Some(w)=self.worker.take(){let _=tokio::task::spawn_blocking(move||w.join()).await;}
    }
}
impl Drop for Guardian {
    fn drop(&mut self){self.stop.store(true,Ordering::Release);}
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn m48b_owner_uses_entire_physical_edid_and_port_not_the_display_label() {
        // Identical synthetic display labels may still describe different EDIDs;
        // all raw bytes, including extension blocks, contribute to the key.
        let mut a = [0u8; 256];
        a[0..8].copy_from_slice(&[0,255,255,255,255,255,255,0]);
        let mut b = a;
        b[140] = 1;
        b[255] = 255;
        let first = opaque_profile_owner(b"synthetic-card0/DP-1", 7, &a);
        assert_eq!(first, opaque_profile_owner(b"synthetic-card0/DP-1", 7, &a));
        assert_ne!(first, opaque_profile_owner(b"synthetic-card0/DP-1", 7, &b));
        assert_ne!(first, opaque_profile_owner(b"synthetic-card1/DP-1", 7, &a));
        assert_ne!(first, opaque_profile_owner(b"synthetic-card0/DP-1", 8, &a));
        assert_eq!(first.len(), 64);
    }

    #[test]
    fn m48b_wire_profile_owner_roundtrip_and_absent_legacy_owner() {
        let snapshot=Snapshot { generation:7,connector:"DP-1".into(),current:Some(Mode{width:1920,height:1080,mhz:60000}),modes:vec![],automatic:false,ticket:None,phase:Phase::Idle,remaining_ms:0,detail:String::new()};
        let old=serde_json::to_value(&snapshot).unwrap();
        let upgraded:ExternalReply=serde_json::from_value(old).unwrap();
        assert!(upgraded.profile_owner.is_none());
        let owner=opaque_profile_owner(b"fixture",1,&[1,2,3]);
        let reply=ExternalReply{snapshot:snapshot.clone(),profile_owner:Some(owner.clone())};
        let wire=serde_json::to_value(&reply).unwrap();
        assert_eq!(wire["profile_owner"].as_str(),Some(owner.as_str()));
        assert!(wire.get("edid").is_none());
        let legacy:Snapshot=serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(legacy,snapshot);
        let current:ExternalReply=serde_json::from_value(wire).unwrap();
        assert_eq!(current.snapshot,snapshot);
        assert_eq!(current.profile_owner,Some(owner));
    }

    #[test]
    fn mode_is_physical_millihertz_not_integer_hz() {
        let a=Mode::json(&serde_json::json!({"width":1920,"height":1080,"refresh":59940})).unwrap();
        let b=Mode{mhz:60000,..a};assert_ne!(a,b);assert!(a.valid()&&b.valid());
        assert!(!Mode{mhz:0,..a}.valid());
        assert!(!external("DSI-1"));assert!(!external("eDP-1"));assert!(external("HDMI-A-1"));
    }
    #[test]
    fn fake_ipc_rejects_power_mismatch_and_unknown() {
        let active=serde_json::json!({"active":true,"power":true,"dpms":true});
        assert!(unchanged_power(&active,true));
        assert!(!unchanged_power(&active,false));
        for wrong in [serde_json::json!({"active":true,"power":false,"dpms":true}),
                      serde_json::json!({"active":true,"power":true}),
                      serde_json::json!({"active":false,"power":true,"dpms":false})] {
            assert!(!unchanged_power(&wrong,true));assert!(!unchanged_power(&wrong,false));
        }
        assert!(unchanged_power(&serde_json::json!({"active":false,"power":false,"dpms":false}),false));
    }
    #[test]
    fn prepared_confirmation_remains_armed_until_exact_final_receipt() {
        let mut s=Snapshot::unavailable("fake");s.phase=Phase::Preview;s.remaining_ms=15000;
        assert!(s.armed());s.phase=Phase::Confirmed;assert!(s.armed());
        s.remaining_ms=0;assert!(!s.armed());s.phase=Phase::Applying;assert!(s.armed());
    }
    #[test]
    fn m44r_failed_apply_retains_retry_readback_without_restore_success() {
        let mode = Mode { width: 1920, height: 1080, mhz: 59_940 };
        let mut s = Snapshot { generation: 4, connector: "DP-1".into(), current: None,
            modes: vec![mode], automatic: false, ticket: Some(7), phase: Phase::Applying,
            remaining_ms: 0, detail: String::new() };
        s.verified_rollback(TrialEnd::ApplyFailed, 4, Some(mode));
        assert_eq!((s.phase, s.current, s.ticket), (Phase::Failed, Some(mode), Some(7)));
        assert!(!s.armed() && s.detail.contains("failed"));
        s.begin_applying(8);
        assert_eq!((s.ticket, s.phase, s.remaining_ms), (Some(8), Phase::Applying, 15_000));
        assert!(s.detail.is_empty() && s.armed());
        s.remaining_ms = 0;
        s.verified_rollback(TrialEnd::Restore("Cancelled"), 4, Some(mode));
        assert_eq!((s.phase, s.ticket, s.generation, s.detail.as_str()),
            (Phase::Reverted, Some(8), 4, "Cancelled"));
        assert!(!s.armed());
    }

    #[test]
    fn w47_old_terminal_ticket_does_not_keep_a_live_output_observation() {
        let mode = Mode { width: 1920, height: 1080, mhz: 59_940 };
        for (phase, ticket) in [
            (Phase::Idle, None), (Phase::Confirmed, Some(7)),
            (Phase::Reverted, Some(7)), (Phase::Failed, Some(7)),
        ] {
            let mut s = Snapshot {
                generation: 3, connector: "HDMI-A-1".into(), current: Some(mode),
                modes: vec![mode], automatic: true, ticket, phase, remaining_ms: 0,
                detail: "prior receipt".into(),
            };
            s.withdraw_observation();
            assert_eq!(s.phase, Phase::Unavailable);
            assert_eq!((s.generation, s.ticket, s.remaining_ms), (0, ticket, 0));
            assert!(s.connector.is_empty() && s.modes.is_empty());
            assert_eq!(s.current, None);
            assert!(!s.automatic && !s.armed());
            assert_eq!(s.detail.contains("prior receipt"), ticket.is_some());
            let first = s.clone();
            s.withdraw_observation();
            assert_eq!(s, first);
        }
    }

    #[test]
    fn w52_guardian_epoch_retires_unowned_scale_without_claiming_reconnect() {
        let mut counter=40;
        let mut next=|| { counter+=1;Some(counter) };
        let mut epoch=Epoch::default();
        assert_eq!(epoch.refresh(false,false,&mut next),Some(true));
        let first=epoch;
        let reviewed=RequestScope{lifetime:first.lifetime,generation:first.generation,ticket:7,restore:false};
        assert!(epoch.owns(reviewed));
        assert_eq!(epoch.refresh(true,true,&mut next),Some(false));

        // An independently observed scale or filter change leaves the physical
        // head in place but makes the old review unsafe for a write/readback.
        assert_eq!(epoch.refresh(true,false,&mut next),Some(true));
        assert_eq!(epoch.lifetime,first.lifetime);
        assert_ne!(epoch.generation,first.generation);
        assert!(!epoch.owns(reviewed));

        // An unknown poll retires continuity; same connector details on return
        // do not restore it. So does a different Wayland head/binding revision.
        epoch=Epoch::default();
        assert_eq!(epoch.refresh(true,true,&mut next),Some(true));
        assert_ne!(epoch.lifetime,first.lifetime);
        let recovered=epoch;
        assert_eq!(epoch.refresh(false,true,&mut next),Some(true));
        assert_ne!(epoch.lifetime,recovered.lifetime);
        assert_ne!(epoch.generation,recovered.generation);
        assert!(!epoch.owns(reviewed));
    }

    #[test]
    fn w52_guardian_apply_order_rejects_coalesced_or_repeated_done() {
        let mut order=ApplyOrder::new(17);
        order.done(17);
        assert!(!order.exact(17));
        order.done(18);
        assert!(order.exact(18));
        // These could arrive together before the caller can poll the fixture.
        order.done(19);
        assert!(!order.exact(18));
        assert!(!order.exact(19));

        let mut same=ApplyOrder::new(17);
        same.done(18);
        same.done(18);
        assert!(!same.exact(18));
        let mut wrap=ApplyOrder::new(u32::MAX);
        wrap.done(0);
        assert!(wrap.exact(0));
    }

    #[test]
    fn w52_guardian_owned_readback_requires_exact_ticket_head_and_revision() {
        let scope=RequestScope{lifetime:11,generation:17,ticket:23,restore:false};
        let witness=OwnedApply{scope,head:42,revision:9,serial:100};
        assert!(witness.matches(scope,42,9,100));
        let mut order=ApplyOrder::new(99);
        order.done(100);
        assert!(witness.current(Some(witness),Some(&order),scope,42,9,100));
        // A separately observed scale/filter value does not carry a native
        // configuration receipt. Matching state is not ownership.
        assert!(!witness.current(None,Some(&order),scope,42,9,100));
        assert!(!witness.current(Some(witness),None,scope,42,9,100));
        order.done(101);
        assert!(!witness.current(Some(witness),Some(&order),scope,42,9,100));
        for wrong in [RequestScope{lifetime:12,..scope},RequestScope{generation:18,..scope},
            RequestScope{ticket:24,..scope},RequestScope{restore:true,..scope}] {
            assert!(!witness.matches(wrong,42,9,100));
        }
        // Same label/EDID/timing and even identical content cannot prove a
        // substitute head, changed-away-and-back revision or another serial.
        assert!(!witness.matches(scope,43,9,100));
        assert!(!witness.matches(scope,42,11,100));
        assert!(!witness.matches(scope,42,9,101));
    }

    #[test]
    fn w52_scale_ticket_bridges_only_its_owned_review_and_exact_filter() {
        let m=Mode{width:3840,height:2160,mhz:59_940};
        let mut old=Snapshot::unavailable("");old.generation=23;old.connector="DP-1".into();
        old.current=Some(m);old.modes=vec![m];old.phase=Phase::Idle;old.ticket=Some(7);
        let spec=ScaleSpec{turn:old.ticket,mode:m,previous:256,wanted:512,filter:"nearest".into()};
        assert!(spec.admits(Some(7),Some(m),Some(256),Some("nearest")));
        assert!(!spec.admits(Some(8),Some(m),Some(256),Some("nearest")));
        assert!(!spec.admits(Some(7),Some(m),Some(258),Some("nearest")));
        assert!(!spec.admits(Some(7),Some(m),Some(256),Some("linear")));
        assert!(!spec.admits(Some(7),Some(m),Some(256),None));

        let mut early=ApplyOrder::scale(41);early.changed();early.acked=true;early.done(42);
        assert!(!early.exact(42));
        let mut foreign=ApplyOrder::scale(41);foreign.done(42);foreign.acked=true;
        assert!(!foreign.exact(42)); // a later success cannot adopt a prior writer's Done
        let mut owned=ApplyOrder::scale(41);owned.acked=true;owned.changed();owned.done(42);
        assert!(owned.exact(42));owned.done(43);assert!(!owned.exact(42));

        let mut got=Snapshot{generation:25,ticket:Some(8),phase:Phase::Preview,remaining_ms:900,..old.clone()};
        assert!(scale_stage(&old,&got,8,None,Phase::Preview));
        got.phase=Phase::Confirmed;
        assert!(scale_stage(&old,&got,8,Some(25),Phase::Confirmed));
        assert!(!scale_stage(&old,&got,8,Some(25),Phase::Idle)); // not yet durable
        got.phase=Phase::Idle;got.remaining_ms=0;
        assert!(scale_stage(&old,&got,8,Some(25),Phase::Idle));
        for stale in [Snapshot{generation:23,..got.clone()},Snapshot{generation:26,..got.clone()},
            Snapshot{ticket:Some(9),..got.clone()}, Snapshot{ticket:None,..got.clone()},
            Snapshot{phase:Phase::Failed,..got.clone()},Snapshot{connector:"DP-2".into(),..got.clone()}] {
            assert!(!scale_stage(&old,&stale,8,Some(25),Phase::Idle));
        }
    }

    #[test]
    fn w52_scale_failure_can_restore_only_the_live_original_native_apply() {
        let scope=RequestScope{lifetime:3,generation:4,ticket:5,restore:false};
        let epoch=Epoch{lifetime:3,generation:4};
        let w=OwnedApply{scope,head:7,revision:11,serial:14};
        let mut done=ApplyOrder::new(13);done.done(14);
        assert!(w.permits_restore(epoch,Some(w),Some(&done),scope,7,11,14));
        // The rollback sender uses this gate before it can create a config.
        for (live_epoch,head,rev) in [(Epoch{lifetime:8,generation:9},7,11),
            (Epoch{generation:9,..epoch},7,11),(epoch,8,11),(epoch,7,13)] {
            assert!(!w.permits_restore(live_epoch,Some(w),Some(&done),scope,head,rev,14));
        }
        assert!(!w.permits_restore(epoch,None,Some(&done),scope,7,11,14));
        assert!(!w.permits_restore(epoch,Some(w),Some(&done),RequestScope{ticket:6,..scope},7,11,14));
        done.done(15); // even a second change back to the same numeric value
        assert!(!w.permits_restore(epoch,Some(w),Some(&done),scope,7,11,14));
    }

    #[test]
    fn w52_output_guard_idle_poll_waits_on_both_fds_only_four_times_per_second() {
        let start = Instant::now();
        let mut now = start;
        let mut calls = 0;
        // Pure synthetic fd numbers and a synthetic clock: no actual socket,
        // compositor, procfs, output transaction, or device is exercised.
        for _ in 0..4 {
            let next = now + GUARD_CHECK_INTERVAL;
            let ms = guard_wait_ms(now, next, None);
            let wake = poll_ready_with(41, Some(42), ms, |fds, timeout| {
                calls += 1;
                assert_eq!(timeout, 250);
                assert_eq!(fds.len(), 2);
                assert_eq!((fds[0].fd, fds[1].fd), (41, 42));
                assert!(fds.iter().all(|fd| fd.events == libc::POLLIN && fd.revents == 0));
                Ok(0)
            }).unwrap();
            assert_eq!(wake, GuardWake::default());
            now += Duration::from_millis(ms as u64);
            assert_eq!(now, next);
        }
        assert_eq!(calls, 4);
        assert_eq!(now.duration_since(start), Duration::from_secs(1));
        // A due check (including initial observation) never sleeps; a
        // future check cannot defer the stop-flag observation past 250 ms.
        assert_eq!(guard_wait_ms(now, now, None), 0);
        assert_eq!(guard_wait_ms(now, now + Duration::from_secs(2), None), 250);
    }

    #[test]
    fn w52_output_guard_request_wakes_before_idle_timeout_without_wayland_event() {
        let now = Instant::now();
        let next = now + GUARD_CHECK_INTERVAL;
        let wake = poll_ready_with(41, Some(42), guard_wait_ms(now, next, None), |fds, timeout| {
            assert_eq!(timeout, 250);
            fds[1].revents = libc::POLLIN;
            Ok(1)
        }).unwrap();
        assert_eq!(wake, GuardWake { request: true, ..Default::default() });
        // The read guard must be dropped without a Wayland read on a
        // request-only wake; a simultaneous native event is not discarded.
        let both = poll_ready_with(41, Some(42), 250, |fds, _| {
            fds[0].revents = libc::POLLIN;
            fds[1].revents = libc::POLLIN;
            Ok(2)
        }).unwrap();
        assert_eq!(both, GuardWake { wayland: true, request: true, request_closed: false });
        // prepare_read(None) must still check the request fd without sleeping.
        let buffered = poll_ready_with(-1, Some(42), 0, |fds, timeout| {
            assert_eq!((fds[0].fd, timeout), (-1, 0));
            fds[1].revents = libc::POLLIN;
            Ok(1)
        }).unwrap();
        assert_eq!(buffered, wake);
        // The transaction pump keeps the original one-fd wait.
        assert_eq!(poll_ready_with(41, None, 10, |fds, timeout| {
            assert_eq!((fds.len(), timeout), (1, 10));
            Ok(0)
        }).unwrap(), GuardWake::default());
    }

    #[test]
    fn w52_output_guard_poll_disconnect_wins_over_readable_and_interrupt_reschedules() {
        for mask in [libc::POLLERR, libc::POLLHUP, libc::POLLNVAL] {
            let closed = poll_ready_with(41, Some(42), 250, |fds, _| {
                fds[1].revents = mask | libc::POLLIN;
                Ok(1)
            }).unwrap();
            assert_eq!(closed, GuardWake { request_closed: true, ..Default::default() });
            assert!(poll_ready_with(41, Some(42), 250, |fds, _| {
                fds[0].revents = mask | libc::POLLIN;
                fds[1].revents = libc::POLLIN;
                Ok(2)
            }).is_err());
        }
        let interrupted = poll_ready_with(41, Some(42), 250, |_, _| {
            Err(io::Error::from(io::ErrorKind::Interrupted))
        }).unwrap();
        assert_eq!(interrupted, GuardWake::default());
    }

    #[test]
    fn w52_output_guard_armed_wait_is_bounded_by_check_and_exact_expiry() {
        let now = Instant::now();
        let next = now + GUARD_CHECK_INTERVAL;
        assert_eq!(guard_wait_ms(now, next, Some(now + WINDOW)), 15);
        assert_eq!(guard_wait_ms(now, now + Duration::from_millis(3), Some(now + WINDOW)), 3);
        let deadline = now + Duration::from_millis(7);
        assert_eq!(guard_wait_ms(now, next, Some(deadline)), 7);
        assert_eq!(guard_wait_ms(deadline - Duration::from_nanos(1), next, Some(deadline)), 0);
        assert_eq!(guard_wait_ms(deadline, next, Some(deadline)), 0);
        let readable = poll_ready_with(41, Some(42), 0, |fds, timeout| {
            assert_eq!(timeout, 0);
            fds[1].revents = libc::POLLIN;
            Ok(1)
        }).unwrap();
        assert!(readable.request);
        // An immediate readable Confirm/Finalize is never a deadline extension.
        assert!(!finalizable(7, 7, true, deadline, deadline));
        assert_eq!(remaining_ms(deadline, deadline), 0);
    }

    #[test]
    fn clock_expiry_wins_over_same_instant_confirmation() {
        // Pure clock/receipt gate: no device, compositor or real channel.
        let at=Instant::now();
        let deadline=at+WINDOW;
        assert!(finalizable(7,7,true,deadline,at+Duration::from_secs(14)));
        assert!(!finalizable(7,7,true,deadline,deadline));
        assert!(!finalizable(7,8,true,deadline,at));
        assert!(!finalizable(7,7,false,deadline,at));
        assert_eq!(remaining_ms(deadline,deadline-Duration::from_nanos(1)),1);
        assert_eq!(remaining_ms(deadline,deadline),0);
    }
}
