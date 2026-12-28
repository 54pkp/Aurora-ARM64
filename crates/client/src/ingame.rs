//! The app's end of the in-game overlay pipe (see
//! `crates/steamclient/src/overlay`).
//!
//! A game whose frames go through our steamclient DLL's graphics hook
//! (D3D11, D3D12, D3D9, OpenGL, or Vulkan) connects to `<ipc pipe>-overlay`
//! with its launch token (on Linux, where Proton games can't reach a Linux
//! named pipe, to a loopback TCP port instead). Each accepted connection
//! becomes a [`Conn`] the UI picks up with [`take_new`]: it runs the overlay
//! UI for that game and sends frames back with [`Conn::send`].

#[path = "../../steamclient/src/overlay/wire.rs"]
pub mod wire;

#[cfg(all(test, not(windows)))]
#[path = "../../steamclient/src/overlay/util.rs"]
mod util;

#[cfg(all(test, not(windows)))]
#[path = "../../steamclient/src/overlay/vulkan.rs"]
mod overlay_vulkan;

use crate::ipc::LaunchLease;
use model::AppId;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use wire::{FromGame, ToGame};

const MAX_RELIABLE_QUEUE: usize = 64;
const MAX_OUTBOUND_BYTES: usize = 64 * 1024 * 1024;

struct OutboundState {
    reliable: VecDeque<Vec<u8>>,
    reliable_bytes: usize,
    latest_frame: Option<Vec<u8>>,
    closed: bool,
}

struct Outbound {
    // Nonzero only after a versioned native HELLO, its launch token and the
    // kernel's exact loopback client socket owner have all been checked.
    render_generation: std::sync::atomic::AtomicU64,
    render_peer_birth: std::sync::atomic::AtomicU64,
    render_inbox: Mutex<VecDeque<(std::time::Instant, FromGame)>>,
    state: Mutex<OutboundState>,
    notify: tokio::sync::Notify,
    closed_notify: tokio::sync::Notify,
}

impl Outbound {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            render_generation: 0.into(),
            render_peer_birth: 0.into(),
            render_inbox: Default::default(),
            state: Mutex::new(OutboundState {
                reliable: VecDeque::new(),
                reliable_bytes: 0,
                latest_frame: None,
                closed: false,
            }),
            notify: tokio::sync::Notify::new(),
            closed_notify: tokio::sync::Notify::new(),
        })
    }

    fn push_frame_only(&self, body: Vec<u8>) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.closed {
            return false;
        }
        s.latest_frame = Some(body);
        drop(s);
        self.notify.notify_one();
        true
    }

    fn push_reliable(&self, body: Vec<u8>, supersedes_frame: bool) -> bool {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.closed {
            return false;
        }
        let next_bytes = s.reliable_bytes.saturating_add(body.len());
        // Allow a single wire-valid message on an empty queue even if large;
        // enforce queue depth and cumulative byte cap when backlog builds up.
        if s.reliable.len() >= MAX_RELIABLE_QUEUE || (!s.reliable.is_empty() && next_bytes > MAX_OUTBOUND_BYTES) {
            // Game stalled and stopped draining the overlay pipe: close both
            // directions cleanly so the game sees EOF and can reconnect instead
            // of growing memory unboundedly or dropping texture deltas.
            s.closed = true;
            s.reliable.clear();
            s.reliable_bytes = 0;
            s.latest_frame = None;
            drop(s);
            self.notify.notify_waiters();
            self.closed_notify.notify_waiters();
            return false;
        }
        if supersedes_frame {
            s.latest_frame = None;
        }
        s.reliable_bytes = next_bytes;
        s.reliable.push_back(body);
        drop(s);
        self.notify.notify_one();
        true
    }

    fn close(&self) {
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        s.closed = true;
        s.reliable.clear();
        s.reliable_bytes = 0;
        s.latest_frame = None;
        drop(s);
        self.notify.notify_waiters();
        self.closed_notify.notify_waiters();
    }

    fn is_closed(&self) -> bool {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed
    }

    async fn wait_closed(&self) {
        loop {
            let notified = self.closed_notify.notified();
            if self.is_closed() {
                return;
            }
            notified.await;
        }
    }

    async fn recv(&self) -> Option<Vec<u8>> {
        loop {
            let notified = self.notify.notified();
            {
                let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(body) = s.reliable.pop_front() {
                    s.reliable_bytes = s.reliable_bytes.saturating_sub(body.len());
                    return Some(body);
                }
                if let Some(body) = s.latest_frame.take() {
                    return Some(body);
                }
                if s.closed {
                    return None;
                }
            }
            notified.await;
        }
    }
}

/// One game process drawing the overlay itself.
pub struct Conn {
    pub app_id: AppId,
    pub pid: u32,
    /// Back buffer size from the game's hello.
    pub size: (u32, u32),
    pub from_game: std::sync::mpsc::Receiver<FromGame>,
    to_game: Arc<Outbound>,
    // Remains attached to exactly the launching token, not just a reusable pid/app.
    lifetime: tokio::sync::watch::Receiver<()>,
}

impl Conn {
    pub fn take_render_packets(&self) -> Vec<(std::time::Instant, FromGame)> {
        let mut q = self
            .to_game
            .render_inbox
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if self.is_closed() {
            q.clear();
        }
        q.drain(..).collect()
    }
    /// Compare the compositor-authenticated root's process identity with the
    /// kernel-verified IPC peer. A PID alone is never sufficient to issue.
    pub fn managed_game_peer(&self, pid: u32, start_ticks: u64) -> Option<u64> {
        let recorded = self
            .to_game
            .render_peer_birth
            .load(std::sync::atomic::Ordering::Acquire);
        if start_ticks == 0 || recorded != start_ticks {
            return None;
        }
        self.managed_layer_generation(pid)
    }
    pub fn managed_layer_generation(&self, expected_pid: u32) -> Option<u64> {
        let g = self
            .to_game
            .render_generation
            .load(std::sync::atomic::Ordering::Acquire);
        (expected_pid != 0 && self.pid == expected_pid && g != 0 && !self.is_closed()).then_some(g)
    }

    /// Queue a message; false once the game is gone.
    /// Mesh-only frames coalesce into a single latest-frame slot so a stalled
    /// game never causes unbounded memory growth.
    pub fn send(&self, m: &ToGame) -> bool {
        if self.is_closed() { return false }
        if let ToGame::RenderRequest{ticket,..} = m {
            if self.managed_layer_generation(self.pid) != Some(ticket.connection_generation){return false;}
        }
        if matches!(m,ToGame::RenderChallenge{..}|ToGame::RenderWelcome(_)){return false;} // transport handshake only
        let Some(body)=encode_parent_overlay_message(parent_screenshot_allowed(),m) else {return false;};
        match m {
            ToGame::Frame { set, free, .. } if set.is_empty() && free.is_empty() => {
                self.to_game.push_frame_only(body)
            }
            // Texture-bearing frames and closing the overlay supersede any older
            // queued mesh-only frame so a stale frame never renders after close.
            ToGame::Frame { .. } | ToGame::SetOpen(false) => self.to_game.push_reliable(body, true),
            _ => self.to_game.push_reliable(body, false),
        }
    }

    /// Queue an already encoded message.
    pub fn send_encoded(&self, body: Vec<u8>) -> bool {
        if body.first().is_some_and(|v| wire::is_managed_to_game(*v)) {
            return ToGame::decode(&body).is_ok_and(|m| self.send(&m));
        }
        if !parent_screenshot_allowed() {
            // Encoded callers cannot bypass the same typed QA gate.
            return ToGame::decode(&body).is_ok_and(|m|self.send(&m));
        }
        !self.is_closed() && self.to_game.push_reliable(body, false)
    }

    pub fn is_closed(&self) -> bool {
        self.lifetime.has_changed().is_err() || self.to_game.is_closed()
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if self
            .to_game
            .render_generation
            .load(std::sync::atomic::Ordering::Acquire)
            != 0
        {
            self.to_game.close();
        }
    }
}
static NEW: Mutex<Vec<Conn>> = Mutex::new(Vec::new());
type Waker = Arc<dyn Fn() + Send + Sync>;
static WAKER: OnceLock<Waker> = OnceLock::new();

/// Called whenever a game connects or sends input (the UI repaints).
pub fn set_waker(f: impl Fn() + Send + Sync + 'static) {
    let _ = WAKER.set(Arc::new(f));
}

fn wake() {
    if let Some(w) = WAKER.get() {
        w();
    }
}

/// Connections made since the last call.
pub fn take_new() -> Vec<Conn> {
    std::mem::take(&mut *NEW.lock().unwrap()).into_iter().filter(|c| !c.is_closed()).collect()
}

/// Take pending connections for one retiring game, preserving other handshakes.
pub fn take_for(app_id: AppId) -> Vec<Conn> {
    take_matching(&mut NEW.lock().unwrap(), app_id)
}

fn take_matching(queue: &mut Vec<Conn>, app_id: AppId) -> Vec<Conn> {
    if !queue.iter().any(|c| c.app_id == app_id) {
        return Vec::new();
    }
    let (retired, remaining) = std::mem::take(queue).into_iter().partition(|c| c.app_id == app_id);
    *queue = remaining;
    retired
}

/// A game connected and nobody picked it up yet.
pub fn has_new() -> bool {
    let mut queue = NEW.lock().unwrap();
    queue.retain(|c| !c.is_closed());
    !queue.is_empty()
}

/// Accept overlay connections on `<pipe>-overlay`. `app_for` checks a
/// launch token (the same tokens as the steamclient pipe).
#[cfg(windows)]
pub(crate) async fn accept(pipe: String, app_for: impl Fn(&str) -> Option<LaunchLease> + Send + Sync + 'static) {
    use tokio::net::windows::named_pipe::ServerOptions;
    let name = wire::pipe_name(&pipe);
    let app_for: Arc<dyn Fn(&str) -> Option<LaunchLease> + Send + Sync> = Arc::new(app_for);
    let mut first = true;
    loop {
        let server = match ServerOptions::new().first_pipe_instance(first).reject_remote_clients(true).create(&name) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("overlay pipe {name}: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
                continue;
            }
        };
        first = false;
        if server.connect().await.is_err() {
            continue;
        }
        tokio::spawn(serve(server, app_for.clone()));
    }
}

/// Accept overlay connections from Proton games on a loopback socket.
#[cfg(not(windows))]
pub(crate) async fn accept_tcp(listener: tokio::net::TcpListener, app_for: impl Fn(&str) -> Option<LaunchLease> + Send + Sync + 'static) {
    let app_for: Arc<dyn Fn(&str) -> Option<LaunchLease> + Send + Sync> = Arc::new(app_for);
    loop {
        match listener.accept().await {
            Ok((stream, peer)) if peer.ip().is_loopback() => {
                let _ = stream.set_nodelay(true);
                let endpoints = stream.local_addr().ok().map(|server| (server, peer));
                tokio::spawn(serve_bound(stream, app_for.clone(), endpoints));
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("overlay socket: {e}");
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
        }
    }
}

const MAX_HELLO_BYTES: usize = 512;
const MAX_FROM_GAME_BYTES: usize = 64 * 1024;

async fn read_message(r: &mut (impl tokio::io::AsyncRead + Unpin), max_bytes: usize) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let n = r.read_u32_le().await? as usize;
    if n == 0 || n > max_bytes {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bad overlay message"));
    }
    let mut body = vec![0u8; n];
    r.read_exact(&mut body).await?;
    Ok(body)
}

#[cfg(any(windows, test))]
async fn serve<S>(pipe: S, app_for: Arc<dyn Fn(&str) -> Option<LaunchLease> + Send + Sync>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    serve_bound(pipe, app_for, None).await;
}

#[cfg(any(target_os = "linux", test))]
fn birth_from_stat(stat: &str, pid: u32) -> Option<u64> {
    // Field 2 may contain spaces or ')'; count after the last close paren.
    let (head, fields) = stat.rsplit_once(')')?;
    if head.split_once('(')?.0.trim().parse::<u32>().ok()? != pid {
        return None;
    }
    fields
        .split_ascii_whitespace()
        .nth(19)?
        .parse::<u64>()
        .ok()
        .filter(|n| *n != 0)
}
#[cfg(target_os = "linux")]
fn birth_ticks(pid: u32) -> Option<u64> {
    birth_from_stat(
        &std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?,
        pid,
    )
}
/// Credentials come from a kernel AF_UNIX connection, not from TCP. The
/// abstract name is bound BEFORE the prompt, contains no credential/token,
/// and disappears on close (including timeout/cancel). The stream carries no
/// app data. Port owner, process birth and actual Unix PID/UID must all agree.
#[cfg(target_os = "linux")]
async fn credential_handshake(
    w: &mut (impl tokio::io::AsyncWrite + Unpin),
    pid: u32,
    g: u64,
    endpoints: (std::net::SocketAddr, std::net::SocketAddr),
) -> Option<u64> {
    use std::os::{
        linux::net::SocketAddrExt,
        unix::{
            fs::MetadataExt,
            net::{SocketAddr, UnixListener},
        },
    };
    use tokio::io::AsyncWriteExt;
    let (server, client) = endpoints;
    if pid == 0 || g == 0 {
        return None;
    }
    let birth = tokio::task::spawn_blocking(move || {
        let before = birth_ticks(pid)?;
        (verified_socket_owner(pid, server, client) && birth_ticks(pid) == Some(before))
            .then_some(before)
    })
    .await
    .ok()??;
    let host_pid = std::process::id();
    let addr = SocketAddr::from_abstract_name(wire::credential_socket(host_pid, g)).ok()?;
    let listener = UnixListener::bind_addr(&addr).ok()?;
    listener.set_nonblocking(true).ok()?;
    let listener = tokio::net::UnixListener::from_std(listener).ok()?;
    let m = ToGame::RenderChallenge {
        host_pid,
        connection: g,
    }
    .encode();
    let mut frame = Vec::with_capacity(m.len() + 4);
    frame.extend_from_slice(&(m.len() as u32).to_le_bytes());
    frame.extend_from_slice(&m);
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        w.write_all(&frame).await.ok()?;
        w.flush().await.ok()?;
        let (stream, _) = listener.accept().await.ok()?;
        let cred = stream.peer_cred().ok()?; // SO_PEERCRED on Linux
        let pid_ok = cred.pid().and_then(|n| u32::try_from(n).ok()) == Some(pid);
        let uid = std::fs::metadata("/proc/self").ok()?.uid();
        (pid_ok && cred.uid() == uid && birth_ticks(pid) == Some(birth)).then_some(birth)
    })
    .await
    .ok()?
}

/// A self-reported PID or a loopback token alone isn't a layer identity.
/// Check the already established *client-side* socket inode against the
/// claimed process. No command lines, FD targets or network contents are used.
/// If procfs, IPv4 tuples or identity are unavailable retain legacy overlay only.
#[cfg(target_os = "linux")]
fn verified_socket_owner(
    pid: u32,
    server: std::net::SocketAddr,
    client: std::net::SocketAddr,
) -> bool {
    use std::{
        fs,
        io::{BufRead, BufReader},
        os::unix::fs::{FileTypeExt, MetadataExt},
    };
    let (std::net::SocketAddr::V4(server), std::net::SocketAddr::V4(client)) = (server, client)
    else {
        return false;
    };
    if pid == 0 || !server.ip().is_loopback() || !client.ip().is_loopback() {
        return false;
    }
    let root = std::path::PathBuf::from(format!("/proc/{pid}"));
    let Ok(process) = fs::metadata(&root) else {
        return false;
    };
    let address = |a: std::net::SocketAddrV4| {
        format!(
            "{:08X}:{:04X}",
            u32::from_ne_bytes(a.ip().octets()),
            a.port()
        )
    };
    let (local, remote) = (address(client), address(server));
    let Ok(tcp) = fs::File::open(root.join("net/tcp")) else {
        return false;
    };
    let mut inode = None;
    for row in BufReader::new(tcp).lines().skip(1).take(65536) {
        let Ok(row) = row else { return false };
        let mut f = row.split_ascii_whitespace();
        f.next();
        if f.next() != Some(local.as_str())
            || f.next() != Some(remote.as_str())
            || f.next() != Some("01")
        {
            continue;
        }
        let Some(n) = f
            .nth(5)
            .and_then(|n| n.parse::<u64>().ok())
            .filter(|n| *n != 0)
        else {
            return false;
        };
        if inode.replace(n).is_some() {
            return false;
        }
    }
    let Some(inode) = inode else { return false };
    let Ok(fds) = fs::read_dir(root.join("fd")) else {
        return false;
    };
    // stat follows the procfs link, without inspecting paths or opening user FDs.
    let owns = fds.take(65536).filter_map(Result::ok).any(|f| {
        fs::metadata(f.path()).is_ok_and(|m| m.file_type().is_socket() && m.ino() == inode)
    });
    owns && fs::metadata(&root)
        .is_ok_and(|now| now.dev() == process.dev() && now.ino() == process.ino())
}
static NEXT_RENDER_CONNECTION: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

async fn serve_bound<S>(pipe: S, app_for: Arc<dyn Fn(&str) -> Option<LaunchLease> + Send + Sync>,
    endpoints: Option<(std::net::SocketAddr,std::net::SocketAddr)>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static,
{
    use tokio::io::AsyncWriteExt;
    let (mut r, mut w) = tokio::io::split(pipe);
    let hello = tokio::time::timeout(std::time::Duration::from_secs(10), read_message(&mut r, MAX_HELLO_BYTES)).await;
    let Ok(Ok(Ok(handshake))) = hello.map(|m| m.map(|b| FromGame::decode(&b))) else {return;};
    let (token,pid,width,height,versioned)=match handshake {
        FromGame::Hello{token,pid,width,height}=>(token,pid,width,height,false),
        FromGame::LayerHello{token,pid,width,height}=>(token,pid,width,height,true),
        _=>return,
    };
    let Some((app_id, mut lifetime)) = app_for(&token) else {
        tracing::warn!("overlay: connection with an unknown launch token");
        return;
    };
    tracing::info!("in-game overlay: app {app_id} (pid {pid}) draws it, {width}x{height}");
    let (in_tx, in_rx) = std::sync::mpsc::channel();
    let outbound = Outbound::new();
    let generation = if versioned && endpoints.is_some() && lifetime.has_changed().is_ok() {
        NEXT_RENDER_CONNECTION
            .fetch_update(
                std::sync::atomic::Ordering::AcqRel,
                std::sync::atomic::Ordering::Acquire,
                |v| v.checked_add(1),
            )
            .unwrap_or(0)
    } else {
        0
    };
    #[cfg(target_os = "linux")]
    let birth = if let (Some(ep), true) = (endpoints, generation != 0) {
        tokio::select! {biased; _=lifetime.changed()=>return, result=credential_handshake(&mut w,pid,generation,ep)=>result}
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let birth = None::<u64>;
    let generation = if let Some(birth) = birth.filter(|_| lifetime.has_changed().is_ok()) {
        outbound
            .render_peer_birth
            .store(birth, std::sync::atomic::Ordering::Release);
        outbound
            .render_generation
            .store(generation, std::sync::atomic::Ordering::Release);
        if !outbound.push_reliable(ToGame::RenderWelcome(generation).encode(), false) {
            return;
        }
        generation
    } else {
        0
    };
    NEW.lock().unwrap().push(Conn {
        app_id, pid, size: (width, height), from_game: in_rx, to_game: outbound.clone(), lifetime: lifetime.clone(),
    });
    wake();
    let writer_out = outbound.clone();
    let mut writer_lifetime = lifetime.clone();
    let writer = tokio::spawn(async move {
        tokio::select! {
            biased;
            _ = writer_lifetime.changed() => {},
            _ = async {
                while let Some(body) = writer_out.recv().await {
                    let mut buf = Vec::with_capacity(body.len() + 4);
                    buf.extend_from_slice(&(body.len() as u32).to_le_bytes());
                    buf.extend_from_slice(&body);
                    if w.write_all(&buf).await.is_err() || w.flush().await.is_err() {
                        break;
                    }
                }
            } => {},
        }
        writer_out.close();
    });
    loop {
        let body = tokio::select! {
            biased;
            _ = lifetime.changed() => break,
            _ = outbound.wait_closed() => break,
            res = read_message(&mut r, MAX_FROM_GAME_BYTES) => match res {
                Ok(b) => b,
                Err(_) => break,
            },
        };
        match FromGame::decode(&body) {
            // The handshake belongs to this connection only.
            Ok(FromGame::Hello { .. } | FromGame::LayerHello { .. }) => break,
            Ok(FromGame::RenderOffer { connection, .. })
                if generation == 0 || connection != generation =>
            {
                continue;
            }
            Ok(FromGame::RenderReply(t, _))
                if generation == 0 || t.connection_generation != generation =>
            {
                continue;
            }
            Ok(m @ (FromGame::RenderOffer { .. } | FromGame::RenderReply(..))) => {
                // Timestamp on ingress, never when a stalled UI eventually polls.
                // Overflow invalidates the connection (and its permits) rather
                // than silently dropping an ordered revoke/chain transition.
                {
                    let mut q = outbound
                        .render_inbox
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    if q.len() >= 64 {
                        break;
                    }
                    q.push_back((std::time::Instant::now(), m));
                }
                wake();
            }
            Ok(m) => {
                // Drop the entire capture family at the transport boundary,
                // including unsolicited/late ACKs and partial RGB streams.
                // Continue normal overlay input, rendering and EOF handling.
                if !parent_overlay_receipt_allowed(parent_screenshot_allowed(),&m) {continue;}
                if in_tx.send(m).is_err() {
                    break;
                }
                wake();
            }
            Err(_) => break,
        }
    }
    outbound.close();
    // If the UI never picked up the connection, do not keep an EOF handle in
    // the queue. Match the actual connection, not a pid reused by the next game.
    NEW.lock().unwrap().retain(|c| !Arc::ptr_eq(&c.to_game, &outbound));
    writer.abort();
    let _ = writer.await;
    // Dropping `r`, `w`, and `in_tx` closes both transport halves and tells the UI the game is gone.
    drop(in_tx);
    wake();
}

/// Screenshots captured or viewed in Aurora stay local unless the user
/// explicitly confirms an upload action for that specific screenshot.
pub const AUTO_UPLOAD_SCREENSHOTS: bool = false;

/// The parent process must never capture into or mutate the ordinary gallery
/// of an explicitly isolated QA session. Unlike arbitrary environment values,
/// this flag represents the validated, process-lifetime QA scope.
pub fn parent_screenshot_allowed() -> bool {
    !crate::store::qa_transfers_active()
}

// VK=0 is ignored by both renderer config parsers. This nonzero code has
// no existing VK-to-X11 mapping, while the transport/persistence fences
// are authoritative even for a guest that ignores the hotkey setting.
pub const QA_DISABLED_SCREENSHOT_VK: u32 = u32::MAX;

fn encode_parent_overlay_message(allowed: bool, m:&ToGame) -> Option<Vec<u8>> {
    if !allowed {
        match m {
            ToGame::TakeScreenshot=>return None,
            ToGame::Config{overlay_mods,overlay_vk,..}=>return Some(ToGame::Config {
                overlay_mods:*overlay_mods,overlay_vk:*overlay_vk,shot_mods:0,shot_vk:QA_DISABLED_SCREENSHOT_VK,
            }.encode()),
            _=>{}
        }
    }
    Some(m.encode())
}

fn parent_overlay_receipt_allowed(allowed: bool, m:&FromGame)->bool {
    allowed || !matches!(m,FromGame::Screenshot(_) | FromGame::ScreenshotStart{..}
        | FromGame::ScreenshotChunk(_) | FromGame::ScreenshotEnd)
}

const QA_SCREENSHOT_DENIED: &str = "Screenshots are unavailable in private QA mode.";

fn with_parent_screenshot_permission<T>(allowed: bool, action: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    if !allowed { return Err(QA_SCREENSHOT_DENIED.into()); }
    action()
}

/// Explicit consent gate for any screenshot upload flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScreenshotUploadPolicy {
    /// Local storage only: never auto-upload on capture, exit, or gallery view.
    LocalOnly,
    /// Explicitly confirmed by the user for a single screenshot.
    ExplicitUserConfirmed,
}

/// Returns `true` only when the user has explicitly confirmed an upload.
pub const fn may_upload_screenshot(policy: ScreenshotUploadPolicy) -> bool {
    matches!(policy, ScreenshotUploadPolicy::ExplicitUserConfirmed)
}

/// A saved local screenshot (main JPEG/PNG and optional 200px thumbnail).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalScreenshot {
    pub path: std::path::PathBuf,
    pub thumb: Option<std::path::PathBuf>,
    pub name: String,
    pub modified: u64,
}

/// Folder where screenshots for `app_id` live (Steam's `userdata` folder when
/// available, otherwise Aurora's own config data folder).
pub fn screenshots_dir(steam_root: &std::path::Path, account_id: u32, app_id: AppId) -> std::path::PathBuf {
    if !steam_root.as_os_str().is_empty() && account_id != 0 {
        steam_root
            .join("userdata")
            .join(account_id.to_string())
            .join("760")
            .join("remote")
            .join(app_id.to_string())
            .join("screenshots")
    } else {
        crate::store::config_dir().join("screenshots").join(app_id.to_string())
    }
}

// Automatic picks must never include the ownerless legacy folder. That
// folder is a separate, explicit choice in the two gallery views.
fn account_remote(root: &std::path::Path, account_id: u32) -> Option<std::path::PathBuf> {
    (root.is_absolute() && account_id != 0)
        .then(|| root.join("userdata").join(account_id.to_string()).join("760/remote"))
}

fn real_dirs(root: &std::path::Path, dir: &std::path::Path) -> bool {
    let Ok(relative) = dir.strip_prefix(root) else { return false };
    let mut cursor = root.to_path_buf();
    for component in relative.components() {
        let std::path::Component::Normal(name) = component else { return false };
        cursor.push(name);
        if !std::fs::symlink_metadata(&cursor).is_ok_and(|m| m.is_dir()) {
            return false;
        }
    }
    true
}

pub fn current_screenshot_folder(root: &std::path::Path, account_id: u32, app_id: AppId) -> Option<std::path::PathBuf> {
    if !parent_screenshot_allowed() { return None; }
    let dir = account_remote(root, account_id)?.join(app_id.to_string()).join("screenshots");
    real_dirs(root, &dir).then_some(dir)
}

#[test]
fn w114_qa_parent_wire_blocks_requests_and_all_stream_receipts_without_disabling_overlay() {
    let take=ToGame::TakeScreenshot;
    assert!(encode_parent_overlay_message(false,&take).is_none());
    assert_eq!(encode_parent_overlay_message(true,&take),Some(take.encode()));
    let config=ToGame::Config{overlay_mods:wire::MOD_SHIFT,overlay_vk:9,shot_mods:0,shot_vk:0x7B};
    let guarded=encode_parent_overlay_message(false,&config).unwrap();
    assert_eq!(ToGame::decode(&guarded).unwrap(),ToGame::Config{
        overlay_mods:wire::MOD_SHIFT,overlay_vk:9,shot_mods:0,shot_vk:QA_DISABLED_SCREENSHOT_VK,
    });
    assert_eq!(encode_parent_overlay_message(true,&config),Some(config.encode()));
    let close=ToGame::SetOpen(false);
    assert_eq!(encode_parent_overlay_message(false,&close),Some(close.encode()));
    for msg in [FromGame::Screenshot(true),FromGame::Screenshot(false),
        FromGame::ScreenshotStart{width:1,height:1},FromGame::ScreenshotChunk(vec![0,0,0]),FromGame::ScreenshotEnd] {
        assert!(!parent_overlay_receipt_allowed(false,&msg));
        assert!(parent_overlay_receipt_allowed(true,&msg));
    }
    assert!(parent_overlay_receipt_allowed(false,&FromGame::Fps(60)));
    assert!(parent_overlay_receipt_allowed(false,&FromGame::Opened(true)));
}

#[test]
fn w114_qa_parent_screenshot_permission_rejects_before_any_destination_or_writer() {
    // No filesystem, capture, environment, or global QA-state setup: a
    // denied operation must not evaluate the supplied destination closure.
    let denied = with_parent_screenshot_permission(false, || -> Result<(), String> {
        panic!("QA must not resolve, create, delete, or write a gallery path")
    });
    assert_eq!(denied, Err(QA_SCREENSHOT_DENIED.to_owned()));
    let mut called=false;
    assert_eq!(with_parent_screenshot_permission(true, || {called=true;Ok(17)}),Ok(17));
    assert!(called);
}

#[test]
fn automatic_screenshot_sources_need_an_account_root() {
    let root = if cfg!(windows) { std::path::Path::new("D:/fixture") } else { std::path::Path::new("/fixture") };
    assert!(account_remote(root, 0).is_none());
    assert!(account_remote(std::path::Path::new("relative"), 7).is_none());
    assert_eq!(account_remote(root, 7).unwrap(), root.join("userdata/7/760/remote"));
    assert_ne!(account_remote(root, 7), account_remote(root, 8));
}

fn reserve_screenshot_file(dir: &std::path::Path, ext: &str) -> Result<(std::path::PathBuf, std::fs::File), String> {
    let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as i64;
    let stamp = format!("{y:04}{m:02}{d:02}{:02}{:02}{:02}", rem / 3600, rem / 60 % 60, rem % 60);
    for n in 1..=10_000u32 {
        let path = dir.join(format!("{stamp}_{n}.{ext}"));
        match std::fs::OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("could not allocate unique screenshot filename".into())
}

/// Encode an RGB frame as JPEG + 200px wide thumbnail into Steam's screenshot library.
pub fn save_screenshot_rgb(steam_root: &std::path::Path, account_id: u32, app_id: AppId, width: u32, height: u32, rgb: Vec<u8>) -> Result<std::path::PathBuf, String> {
    // The destination helper can fall back to config_dir(); gate even that
    // lookup, before any IO, decoding, temp file, or gallery write.
    with_parent_screenshot_permission(parent_screenshot_allowed(), ||
        save_screenshot_rgb_in(&screenshots_dir(steam_root, account_id, app_id), width, height, rgb))
}

fn save_screenshot_rgb_in(dir: &std::path::Path, width: u32, height: u32, rgb: Vec<u8>) -> Result<std::path::PathBuf, String> {
    with_parent_screenshot_permission(parent_screenshot_allowed(), || Ok(()))?;
    use std::io::Write;
    const THUMB_WIDTH: u32 = 200;
    if width == 0 || height == 0 {
        return Err("empty screenshot dimensions".into());
    }
    let expected = (width as usize).checked_mul(height as usize).and_then(|px| px.checked_mul(3)).ok_or("screenshot dimensions overflow")?;
    if rgb.len() != expected {
        return Err(format!("bad screenshot buffer size: {} != {expected}", rgb.len()));
    }
    std::fs::create_dir_all(dir.join("thumbnails")).map_err(|e| e.to_string())?;
    let img = image::RgbImage::from_raw(width, height, rgb).ok_or("bad image size")?;
    let (path, file) = reserve_screenshot_file(dir, "jpg")?;
    let write_res = (|| -> Result<(), String> {
        let mut writer = std::io::BufWriter::new(file);
        img.write_to(&mut writer, image::ImageFormat::Jpeg).map_err(|e| e.to_string())?;
        writer.flush().map_err(|e| e.to_string())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    let th = THUMB_WIDTH.min(width).max(1);
    let thumb = image::imageops::thumbnail(&img, th, (height as u64 * th as u64 / width.max(1) as u64).max(1) as u32);
    let _ = thumb.save_with_format(dir.join("thumbnails").join(path.file_name().unwrap_or_default()), image::ImageFormat::Jpeg);
    Ok(path)
}

/// Persist a validated PNG screenshot + 200px wide thumbnail into Aurora's screenshot directory.
pub fn save_screenshot_png(steam_root: &std::path::Path, account_id: u32, app_id: AppId, png: &[u8]) -> Result<std::path::PathBuf, String> {
    with_parent_screenshot_permission(parent_screenshot_allowed(), ||
        save_screenshot_png_in(&screenshots_dir(steam_root, account_id, app_id), png))
}

fn save_screenshot_png_in(dir: &std::path::Path, png: &[u8]) -> Result<std::path::PathBuf, String> {
    with_parent_screenshot_permission(parent_screenshot_allowed(), || Ok(()))?;
    use std::io::Write;
    const THUMB_WIDTH: u32 = 200;
    if png.is_empty() {
        return Err("empty PNG screenshot".into());
    }
    let decoded = image::load_from_memory_with_format(png, image::ImageFormat::Png)
        .map_err(|e| format!("invalid PNG screenshot: {e}"))?;
    let width = decoded.width();
    let height = decoded.height();
    if width == 0 || height == 0 {
        return Err("empty screenshot dimensions".into());
    }
    std::fs::create_dir_all(dir.join("thumbnails")).map_err(|e| e.to_string())?;
    let (path, mut file) = reserve_screenshot_file(dir, "png")?;
    let write_res = (|| -> Result<(), String> {
        file.write_all(png).map_err(|e| e.to_string())?;
        file.flush().map_err(|e| e.to_string())
    })();
    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&path);
        return Err(e);
    }
    let th = THUMB_WIDTH.min(width).max(1);
    let thumb = decoded.thumbnail(th, (height as u64 * th as u64 / width.max(1) as u64).max(1) as u32);
    let _ = thumb.save_with_format(dir.join("thumbnails").join(path.file_name().unwrap_or_default()), image::ImageFormat::Png);
    Ok(path)
}

/// List local screenshots for `app_id` (newest first).
pub fn list_screenshots(steam_root: &std::path::Path, account_id: u32, app_id: AppId) -> Vec<LocalScreenshot> {
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    if let Some(dir) = current_screenshot_folder(steam_root, account_id, app_id) {
        collect_screenshots_in(&dir, &mut seen, &mut out);
    }
    out.sort_by(|a, b| b.modified.cmp(&a.modified).then_with(|| b.name.cmp(&a.name)));
    out
}

fn collect_screenshots_in(dir: &std::path::Path, seen: &mut std::collections::BTreeSet<std::path::PathBuf>, out: &mut Vec<LocalScreenshot>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|ty| ty.is_file()) {
            continue;
        }
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        if !matches!(ext.as_str(), "jpg" | "jpeg" | "png") {
            continue;
        }
        if !seen.insert(path.clone()) {
            continue;
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        let thumb_path = dir.join("thumbnails").join(&name);
        let thumb = thumb_path.is_file().then_some(thumb_path);
        let modified = entry.metadata().ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
        out.push(LocalScreenshot { path, thumb, name, modified });
    }
}

/// List all local screenshots recorded across every game on this machine (newest first).
pub fn list_all_screenshots() -> Vec<(AppId, LocalScreenshot)> {
    if !parent_screenshot_allowed() { return Vec::new(); }
    let mut out = Vec::new();
    collect_screenshot_library(&crate::store::config_dir().join("screenshots"), false, &mut out);
    out.sort_by(|a, b| b.1.modified.cmp(&a.1.modified).then_with(|| b.1.name.cmp(&a.1.name)));
    out
}

pub(crate) fn last_screenshot(steam_root: Option<&std::path::Path>, account_id: u32) -> Option<LocalScreenshot> {
    if !parent_screenshot_allowed() { return None; }
    let root = steam_root?;
    let remote = account_remote(root, account_id)?;
    if !real_dirs(root, &remote) { return None; }
    let mut shots = Vec::new();
    collect_screenshot_library(&remote, true, &mut shots);
    shots.into_iter().map(|(_, s)| s).max_by(|a, b| {
        a.modified.cmp(&b.modified).then_with(|| a.name.cmp(&b.name))
    })
}

fn collect_screenshot_library(base: &std::path::Path, steam_layout: bool, out: &mut Vec<(AppId, LocalScreenshot)>) {
    let Ok(rd) = std::fs::read_dir(base) else { return };
    let mut seen = std::collections::BTreeSet::new();
    for entry in rd.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_symlink() || !ft.is_dir() {
            continue;
        }
        let Some(app_id) = entry.file_name().to_str().and_then(|s| s.parse::<AppId>().ok()) else {
            continue;
        };
        let mut per_app = Vec::new();
        let dir = if steam_layout { entry.path().join("screenshots") } else { entry.path() };
        if steam_layout && !real_dirs(base, &dir) { continue; }
        collect_screenshots_in(&dir, &mut seen, &mut per_app);
        for s in per_app {
            out.push((app_id, s));
        }
    }
}

/// Delete a screenshot and its companion thumbnail from disk without following symlinks.
pub fn delete_screenshot(path: &std::path::Path) -> Result<(), String> {
    with_parent_screenshot_permission(parent_screenshot_allowed(), || Ok(()))?;
    let meta = std::fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("refusing to delete non-regular screenshot path".into());
    }
    std::fs::remove_file(path).map_err(|e| e.to_string())?;
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name()) {
        let thumbs_dir = parent.join("thumbnails");
        if std::fs::symlink_metadata(&thumbs_dir)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.is_dir())
        {
            let thumb = thumbs_dir.join(name);
            if std::fs::symlink_metadata(&thumb)
                .is_ok_and(|m| !m.file_type().is_symlink() && m.is_file())
            {
                let _ = std::fs::remove_file(thumb);
            }
        }
    }
    Ok(())
}

/// Request from a running game to open the in-game modal or floating keyboard.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputRequest {
    pub app_id: AppId,
    pub floating: bool,
    pub password: bool,
    pub multiline: bool,
    pub description: String,
    /// Optional Unicode character limit (`None` = unlimited).
    pub max_chars: Option<usize>,
    /// Text already in the game's field before opening the OSK.
    pub original_text: String,
}

/// Completion event emitted back to the requesting game when the OSK closes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputResult {
    pub app_id: AppId,
    pub floating: bool,
    pub submitted: bool,
    /// Committed UTF-8 text when `submitted` is true; original text preserved when false.
    pub text: String,
}

impl TextInputResult {
    /// UTF-8 byte length including NUL terminator when submitted, or `0` when cancelled.
    pub fn utf8_len_with_nul(&self) -> usize {
        if self.submitted {
            self.text.len().saturating_add(1)
        } else {
            0
        }
    }

    /// Encode this completion into the loopback [`crate::ipc::protocol::GameEvent`]
    /// pushed back to the requesting game token, bounding modal UTF-8 text cleanly
    /// at a valid character boundary via [`copy_utf8_cstr`].
    pub fn into_ipc_event(self, request_id: u64) -> crate::ipc::protocol::GameEvent {
        if self.floating {
            crate::ipc::protocol::GameEvent::FloatingGamepadTextInputDismissed { request_id }
        } else {
            let text = if self.submitted {
                let mut bounded = vec![0u8; 4096];
                let n = copy_utf8_cstr(&self.text, &mut bounded);
                if n > 0 {
                    String::from_utf8_lossy(&bounded[..n - 1]).into_owned()
                } else {
                    String::new()
                }
            } else {
                String::new()
            };
            crate::ipc::protocol::GameEvent::GamepadTextInputDismissed {
                request_id,
                app_id: self.app_id,
                submitted: self.submitted,
                text,
            }
        }
    }
}

/// Active in-game OSK editing session that keeps the original text separate from
/// the mutable draft so cancelling (`Esc` / `B` / dismiss) never overwrites it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextInputSession {
    app_id: AppId,
    floating: bool,
    password: bool,
    multiline: bool,
    description: String,
    max_chars: Option<usize>,
    original_text: String,
    draft: String,
}

impl TextInputSession {
    pub fn begin(req: TextInputRequest) -> Self {
        let draft = req.original_text.clone();
        Self {
            app_id: req.app_id,
            floating: req.floating,
            password: req.password,
            multiline: req.multiline,
            description: req.description,
            max_chars: req.max_chars,
            original_text: req.original_text,
            draft,
        }
    }

    pub fn app_id(&self) -> AppId {
        self.app_id
    }

    pub fn is_floating(&self) -> bool {
        self.floating
    }

    pub fn is_password(&self) -> bool {
        self.password
    }

    pub fn is_multiline(&self) -> bool {
        self.multiline
    }

    pub fn description(&self) -> &str {
        &self.description
    }

    pub fn max_chars(&self) -> Option<usize> {
        self.max_chars
    }

    pub fn original_text(&self) -> &str {
        &self.original_text
    }

    pub fn draft(&self) -> &str {
        &self.draft
    }

    pub fn draft_mut(&mut self) -> &mut String {
        &mut self.draft
    }

    /// Confirm the draft, stripping interior NULs and clamping safely to `max_chars`
    /// Unicode scalar values without splitting multi-byte UTF-8 sequences.
    pub fn submit(self) -> TextInputResult {
        let limit = self.max_chars.unwrap_or(usize::MAX);
        let mut clean = String::with_capacity(self.draft.len());
        for ch in self.draft.chars().filter(|&c| c != '\0').take(limit) {
            clean.push(ch);
        }
        TextInputResult {
            app_id: self.app_id,
            floating: self.floating,
            submitted: true,
            text: clean,
        }
    }

    /// Cancel the session (`Esc` / `B` / dismiss), discarding all draft edits and
    /// preserving the game's original text without overwriting.
    pub fn cancel(self) -> TextInputResult {
        TextInputResult {
            app_id: self.app_id,
            floating: self.floating,
            submitted: false,
            text: self.original_text,
        }
    }
}

/// Copy `text` into a NUL-terminated UTF-8 byte buffer without splitting multi-byte
/// characters or panicking on small/empty buffers. Returns bytes written (including NUL).
pub fn copy_utf8_cstr(text: &str, buf: &mut [u8]) -> usize {
    if buf.is_empty() {
        return 0;
    }
    let mut n = text.len().min(buf.len() - 1);
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    buf[..n].copy_from_slice(&text.as_bytes()[..n]);
    buf[n] = 0;
    n + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retiring_game_preserves_other_handshakes_in_order() {
        let (live, _) = tokio::sync::watch::channel(());
        let conn = |app_id, pid| Conn {
            app_id, pid, size: (1, 1),
            from_game: std::sync::mpsc::channel().1,
            to_game: Outbound::new(), lifetime: live.subscribe(),
        };
        let mut queue = vec![conn(2, 10), conn(1, 11), conn(3, 12), conn(1, 13)];
        let ids = |items: &[Conn]| items.iter().map(|c| c.pid).collect::<Vec<_>>();
        assert_eq!(ids(&take_matching(&mut queue, 1)), [11, 13]);
        assert!(take_matching(&mut queue, 1).is_empty());
        assert_eq!(ids(&queue), [10, 12]);
    }

    #[tokio::test]
    async fn w33_overlay_forgets_live_pipe_on_retirement_even_when_peer_stays_open() {
        use tokio::io::AsyncWriteExt;
        use std::time::Duration;
        let app = 4_000_033;
        let (owner, lease) = tokio::sync::watch::channel(());
        let (mut client, server) = tokio::io::duplex(1024);
        let task = tokio::spawn(serve(server, Arc::new(move |token| {
            (token == "fixture-a").then(|| (app, lease.clone()))
        })));
        let hello = FromGame::Hello { token: "fixture-a".into(), pid: 73, width: 16, height: 16 }.encode();
        client.write_u32_le(hello.len() as u32).await.unwrap();
        client.write_all(&hello).await.unwrap();
        let old = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                if let Some(c) = take_for(app).pop() { break c }
                tokio::task::yield_now().await;
            }
        }).await.unwrap();
        assert!(!old.is_closed());
        drop(owner);
        // The old UI handle is invalid even before the background task is scheduled.
        assert!(old.is_closed());
        assert!(!old.send_encoded(vec![1]));
        tokio::time::timeout(Duration::from_secs(2), task).await.unwrap().unwrap();
        assert!(matches!(old.from_game.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
        // A distinct token with a reused app id/pid is not closed with the old one.
        let (next_owner, next) = tokio::sync::watch::channel(());
        let next = Conn { app_id: app, pid: 73, size: (16, 16), from_game: std::sync::mpsc::channel().1,
            to_game: Outbound::new(), lifetime: next };
        assert!(!next.is_closed());
        assert!(next.send_encoded(vec![2]));
        drop(next_owner);
        assert!(next.is_closed());
    }

    #[test]
    fn caps_pre_hello_to_512_and_post_hello_to_64k() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            use tokio::io::AsyncWriteExt;

            // 1. Pre-Hello > 512 bytes must be rejected before decoding/auth.
            let (mut client, server) = tokio::io::duplex(4096);
            let seen = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let seen2 = seen.clone();
            let task = tokio::spawn(serve(server, Arc::new(move |_| {
                seen2.store(true, std::sync::atomic::Ordering::SeqCst);
                None
            })));
            let big_hello = FromGame::Hello { token: "t".repeat(600), pid: 1, width: 800, height: 600 }.encode();
            assert!(big_hello.len() > 512);
            let mut framed = Vec::new();
            framed.extend_from_slice(&(big_hello.len() as u32).to_le_bytes());
            framed.extend_from_slice(&big_hello);
            let _ = client.write_all(&framed).await;
            drop(client);
            task.await.unwrap();
            assert!(!seen.load(std::sync::atomic::Ordering::SeqCst), "oversized pre-Hello must be rejected before token lookup");

            // 2. Valid Hello (<= 512 bytes) followed by > 64 KiB FromGame frame must fail closed.
            let (mut client2, server2) = tokio::io::duplex(128 * 1024);
            let (live, _) = tokio::sync::watch::channel(());
            let task2 = tokio::spawn(serve(server2, Arc::new(move |tok| (tok == "ok-tok").then(|| (730, live.subscribe())))));
            let ok_hello = FromGame::Hello { token: "ok-tok".into(), pid: 42, width: 1280, height: 720 }.encode();
            assert!(ok_hello.len() <= 512);
            let mut framed2 = Vec::new();
            framed2.extend_from_slice(&(ok_hello.len() as u32).to_le_bytes());
            framed2.extend_from_slice(&ok_hello);
            // Post-hello frame claiming 65537 bytes (> 64 KiB) without sending body:
            // capped reader rejects length header immediately without waiting for 65537 bytes!
            let too_big = 64 * 1024 + 1usize;
            framed2.extend_from_slice(&(too_big as u32).to_le_bytes());
            let _ = client2.write_all(&framed2).await;
            let finished = tokio::time::timeout(std::time::Duration::from_millis(300), task2).await;
            assert!(finished.is_ok(), "serve must terminate immediately on >64KiB post-Hello frame");
        });
    }

    #[test]
    fn saves_lists_and_deletes_screenshots() {
        let root = std::env::temp_dir().join(format!("aurora-shots-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = screenshots_dir(&root, 12345, 553850);
        assert!(dir.ends_with("userdata/12345/760/remote/553850/screenshots"));

        let saved = save_screenshot_rgb(&root, 12345, 553850, 320, 180, vec![180; 320 * 180 * 3]).unwrap();
        assert!(saved.is_file());
        let list = list_screenshots(&root, 12345, 553850);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, saved);
        assert!(list[0].thumb.as_ref().is_some_and(|t| t.is_file()));

        delete_screenshot(&saved).unwrap();
        assert!(list_screenshots(&root, 12345, 553850).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn saves_and_lists_png_screenshots() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let img = image::RgbImage::from_pixel(16, 12, image::Rgb([30, 140, 210]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();

        let saved = save_screenshot_png(root, 42, 70300, &png).unwrap();
        assert!(saved.is_file());
        assert_eq!(saved.extension().and_then(|e| e.to_str()), Some("png"));
        let list = list_screenshots(root, 42, 70300);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].path, saved);
        assert!(list[0].thumb.as_ref().is_some_and(|t| t.is_file()));

        // Invalid PNG bytes are rejected cleanly without writing files.
        assert!(save_screenshot_png(root, 42, 70300, b"not-a-png").is_err());
        assert_eq!(list_screenshots(root, 42, 70300).len(), 1);
    }

    #[test]
    fn delete_screenshot_removes_png_and_thumbnail_and_guard_blocks_auto_upload() {
        assert!(!AUTO_UPLOAD_SCREENSHOTS);
        assert!(!may_upload_screenshot(ScreenshotUploadPolicy::LocalOnly));
        assert!(may_upload_screenshot(ScreenshotUploadPolicy::ExplicitUserConfirmed));

        let root = std::env::temp_dir().join(format!("aurora-shots-png-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = screenshots_dir(&root, 99, 440);
        let thumbs = dir.join("thumbnails");
        std::fs::create_dir_all(&thumbs).unwrap();
        let png = dir.join("sample.png");
        let thumb = thumbs.join("sample.png");
        std::fs::write(&png, b"png").unwrap();
        std::fs::write(&thumb, b"thumb").unwrap();

        let listed = list_screenshots(&root, 99, 440);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, png);
        assert_eq!(listed[0].thumb.as_deref(), Some(thumb.as_path()));

        delete_screenshot(&png).unwrap();
        assert!(!png.exists());
        assert!(!thumb.exists());
        assert!(list_screenshots(&root, 99, 440).is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn outbound_coalesces_mesh_frames_and_preserves_reliable_order() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async {
            let out = Outbound::new();
            assert!(out.push_reliable(b"ctrl-1".to_vec(), false));
            assert!(out.push_frame_only(b"frame-old".to_vec()));
            assert!(out.push_frame_only(b"frame-new".to_vec()));
            assert_eq!(out.recv().await.as_deref(), Some(b"ctrl-1".as_slice()));
            assert_eq!(out.recv().await.as_deref(), Some(b"frame-new".as_slice()));

            // A texture-bearing frame supersedes any older pending mesh-only frame.
            assert!(out.push_frame_only(b"frame-stale".to_vec()));
            assert!(out.push_reliable(b"tex-frame".to_vec(), true));
            assert_eq!(out.recv().await.as_deref(), Some(b"tex-frame".as_slice()));

            // Overflowing reliable queue closes cleanly instead of growing unboundedly.
            for _ in 0..MAX_RELIABLE_QUEUE {
                assert!(out.push_reliable(vec![1; 16], false));
            }
            assert!(!out.push_reliable(vec![1; 16], false));
            assert!(out.is_closed());
            assert!(out.recv().await.is_none());
        });
    }

    #[test]
    fn text_input_session_submits_chinese_utf8_and_cancel_preserves_original() {
        // Submit Pinyin-composed Chinese text with char limit clamping.
        let mut session = TextInputSession::begin(TextInputRequest {
            app_id: 570,
            floating: false,
            password: false,
            multiline: false,
            description: "输入角色名".into(),
            max_chars: Some(4),
            original_text: "旧名字".into(),
        });
        session.draft_mut().clear();
        session.draft_mut().push_str("你好\0世界啊");
        let submitted = session.submit();
        assert!(submitted.submitted);
        assert!(!submitted.floating);
        assert_eq!(submitted.app_id, 570);
        assert_eq!(submitted.text, "你好世界");
        assert_eq!(submitted.utf8_len_with_nul(), 13); // 12 UTF-8 bytes + NUL

        // Cancel discards edits and preserves original text without overwriting.
        let mut cancelled_session = TextInputSession::begin(TextInputRequest {
            app_id: 570,
            floating: true,
            password: false,
            multiline: false,
            description: "聊天".into(),
            max_chars: Some(16),
            original_text: "原始文本".into(),
        });
        cancelled_session.draft_mut().push_str("已修改但取消");
        let cancelled = cancelled_session.cancel();
        assert!(!cancelled.submitted);
        assert!(cancelled.floating);
        assert_eq!(cancelled.text, "原始文本");
        assert_eq!(cancelled.utf8_len_with_nul(), 0);
    }

    #[test]
    fn copy_utf8_cstr_handles_multibyte_boundaries_without_panics() {
        let text = "中文🎮测试"; // 3 + 3 + 4 + 3 + 3 = 16 bytes
        let mut empty = [];
        assert_eq!(copy_utf8_cstr(text, &mut empty), 0);

        for (cap, expected) in [
            (1usize, ""),
            (3, ""),
            (4, "中"),
            (6, "中"),
            (7, "中文"),
            (10, "中文"),
            (11, "中文🎮"),
            (17, "中文🎮测试"),
        ] {
            let mut buf = vec![0xAAu8; cap];
            let written = copy_utf8_cstr(text, &mut buf);
            assert_eq!(written, expected.len() + 1);
            assert_eq!(buf[written - 1], 0);
            assert_eq!(std::str::from_utf8(&buf[..written - 1]).unwrap(), expected);
        }
    }
}

#[cfg(test)]
#[test]
fn managed_peer_requires_real_birth_and_same_pid_not_hello_fields() {
    let mut fields = vec!["0"; 21];
    fields[0] = "R";
    fields[19] = "4317";
    let stat = format!("73 (process ) with space) {}", fields.join(" "));
    assert_eq!(birth_from_stat(&stat, 73), Some(4317));
    assert_eq!(birth_from_stat(&stat, 74), None);
    let live = tokio::sync::watch::channel(());
    let conn = Conn {
        app_id: 7,
        pid: 73,
        size: (8, 8),
        from_game: std::sync::mpsc::channel().1,
        to_game: Outbound::new(),
        lifetime: live.1,
    };
    assert_eq!(conn.managed_game_peer(73, 4317), None); // ordinary Steam/TCP hello
    conn.to_game
        .render_peer_birth
        .store(4317, std::sync::atomic::Ordering::Release);
    conn.to_game
        .render_generation
        .store(19, std::sync::atomic::Ordering::Release);
    assert_eq!(conn.managed_game_peer(73, 4317), Some(19));
    assert_eq!(conn.managed_game_peer(74, 4317), None);
    assert_eq!(conn.managed_game_peer(73, 4318), None);
    drop(live.0);
    assert_eq!(conn.managed_game_peer(73, 4317), None);
}
