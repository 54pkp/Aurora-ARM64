//! Only for the launcher's private Sway session. Run in the existing
//! blocking game waiter, never on the session loop. No process-list scan.
use super::{
    AppId, LaunchTx, LaunchUpdate, NativeLauncherTerminal, odin_stop,
    odin_start_proof::inspect_owned_snapshot,
    odin_tracking::{Change, ExitEvidence, FullscreenHints, Leader, Scope, State, Views, Windows, eligible_window_comm, owned_path, populated},
};
use serde_json::Value;
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    env, fs,
    io::{self, ErrorKind},
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    path::{Path, PathBuf},
    process::Child,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixStream,
};

pub(super) mod hdr;

const UNAVAILABLE: &str = "Cannot verify this game's private display or launch scope.";
const BUSY: &str = "The previous launch is still closing. Try again in a moment.";

// External waiters can outlive their login. Never give those callbacks
// the desktop sink. The FIFO belongs to one login, and a weak reference
// identifies the exact run even if the same title has already restarted.
pub(super) struct Receipt {
    run: std::sync::Weak<AtomicBool>,
    event: Box<crate::Event>,
}

impl Receipt {
    pub(super) fn route(app_id: AppId, run: &std::sync::Arc<AtomicBool>, tx: LaunchTx) -> crate::Sink {
        let run = std::sync::Arc::downgrade(run);
        std::sync::Arc::new(move |event| {
            let receipt = Self { run: run.clone(), event: Box::new(event) };
            let _ = tx.send((app_id, LaunchUpdate::Observed(receipt)));
        })
    }

    pub(super) fn take_for(self, current: Option<&std::sync::Arc<AtomicBool>>) -> Option<crate::Event> {
        self.run.ptr_eq(&std::sync::Arc::downgrade(current?)).then_some(*self.event)
    }
}

// Only the admitted official route creates this record. Generic reconnect,
// family/permission refusals, and other external workers never address it.
pub(super) struct HandoffObservation {
    reply: crate::SteamHandoffReply,
    elapsed: Option<Duration>,
    error: Option<String>,
}

impl HandoffObservation {
    pub(super) fn run<T>(reply: Option<crate::SteamHandoffReply>, started: impl FnOnce(),
        route: impl FnOnce(&mut dyn FnMut()) -> Result<Option<T>, String>,
    ) -> (Result<Option<T>, String>, Option<Self>) {
        let mut began = None;
        let mut started = Some(started);
        let result = route(&mut || {
            if let Some(started) = started.take() {
                began = Some(Instant::now());
                started();
            }
        });
        let Some(reply) = reply else { return (result, None) };
        let elapsed = began.map(|at| at.elapsed());
        match result {
            Ok(owner) => (Ok(owner), Some(Self { reply, elapsed, error: None })),
            // Preserve the no-review terminal, without posting this private
            // failure to the global Error sink as well.
            Err(error) => (Ok(None), Some(Self { reply, elapsed, error: Some(error) })),
        }
    }

    // Called only after WorkerLaunchReceipt validated the original stop flag
    // and the actor sampled all requested-stop evidence for that worker.
    pub(super) fn finish(self, owner: model::SteamId, epoch: u64, app_id: AppId, requested_exit: bool) {
        if requested_exit || !self.reply.current(owner, epoch, app_id) { return; }
        let elapsed = self.elapsed.map(|d| d.as_secs_f64());
        let kind = crate::classify_handoff_failure(elapsed.map(|_| 0.0), elapsed.unwrap_or(0.0), self.error.as_deref());
        self.reply.finish(kind.map(|kind| (kind, self.error)));
    }
}

// Unlike external observer notifications, a scoped game may still have a
// live stop handle when cancel overtakes a queued start. Keep the waiter and
// handle until the session accepts; a rejected proposal must sample again.
pub(super) struct RunUpdate {
    run: std::sync::Weak<AtomicBool>,
    edge: Edge,
}

enum Edge {
    LeaderExited(u32),
    Start {
        after_cancel: bool,
        fresh_direct: Option<Instant>,
        force_direct: bool,
        target: Option<odin_stop::Scope>,
        peer: Option<LivePeer>,
        hdr: Option<Box<hdr::Candidate>>,
        reply: std::sync::mpsc::Sender<Decision<odin_stop::Scope>>,
    },
    Stopped(Option<NativeLauncherTerminal>),
    Clean,
    Failed(ExitEvidence),
}

enum Decision<T> {
    Accepted,
    Retry(Option<T>),
}

struct LivePeer {
    pid: u32,
    birth: u64,
    handle: std::os::fd::OwnedFd,
}

impl LivePeer {
    fn pin(scope: &odin_stop::Scope, pid: u32, birth: u64) -> Option<Self> {
        use odin_stop::Owned;
        let peer = Self { pid, birth, handle: scope.pin(pid).ok()? };
        peer.current(scope).then_some(peer)
    }

    fn current(&self, scope: &odin_stop::Scope) -> bool {
        use odin_stop::{ExitProof, Owned};
        !self.handle.exited() && scope.birth(self.pid) == Ok(self.birth)
            && scope.members().is_ok_and(|pids| pids.contains(&self.pid))
    }
}

fn take_start<T>(after_cancel: bool, ticket: &AtomicBool, target: Option<T>,
    current_peer: impl FnOnce(&T) -> bool, reply: std::sync::mpsc::Sender<Decision<T>>) -> Option<Option<T>> {
    if after_cancel != ticket.load(Ordering::Acquire) || (after_cancel && !target.as_ref().is_some_and(current_peer)) {
        let _ = reply.send(Decision::Retry(target));
        return None;
    }
    // Cancellation retired preparation, not the subsequently verified game.
    // The session owns this bit until acceptance; later Stop remains separate.
    if after_cancel { ticket.store(false, Ordering::Release); }
    if reply.send(Decision::Accepted).is_err() {
        if after_cancel { ticket.store(true, Ordering::Release); }
        return None;
    }
    Some(target)
}

impl RunUpdate {
    // Extract a proposal only. The recipient must still accept this exact
    // ticket via take_for and confirm_play before activating it.
    pub(super) fn take_hdr(&mut self) -> Option<Box<hdr::Candidate>> {
        match &mut self.edge {
            Edge::Start { after_cancel: false, hdr, .. } => hdr.take(),
            _ => None,
        }
    }

    // A cancellation recovery, even with a real window, carries no authority.
    // take_for still checks the exact worker and FIFO on this session turn.
    pub(super) fn abort_window(&self, app: AppId) -> Option<Instant> {
        use odin_stop::Owned;
        match &self.edge {
            Edge::Start { after_cancel: false, target: Some(scope), peer: Some(peer), fresh_direct, .. }
                if scope.app() == app && fresh_direct.is_some() && peer.current(scope) => *fresh_direct,
            _ => None,
        }
    }
    // Snapshot facts only; Session must still accept this same exact worker
    // and consume its original Spawn binding before publishing the number.
    pub(super) fn before_window_exit(&self) -> Option<crate::NativeLauncherReason> {
        let Edge::Failed(evidence) = &self.edge else { return None };
        before_window_exit_reason(*evidence)
    }

    pub(super) fn take_for(self, app: AppId, current: Option<&Arc<AtomicBool>>, pending: bool, playing: Option<AppId>) -> Option<LaunchUpdate> {
        let current = current?;
        if !self.run.ptr_eq(&Arc::downgrade(current)) { return None; }
        Some(match self.edge {
            Edge::LeaderExited(pid) => LaunchUpdate::LeaderExited(pid),
            Edge::Start { after_cancel, target, peer, force_direct, reply, .. } if pending => {
                use odin_stop::Owned;
                // Never replace another foreground game's stop route on a late recovery.
                let mut target = take_start(after_cancel, current, target, |scope| {
                    playing.is_none_or(|id| id == app) && scope.app() == app
                        && peer.as_ref().is_some_and(|p| p.current(scope))
                }, reply)?;
                if let Some(scope) = target.as_mut() {
                    scope.clear_force_peer();
                    // fresh_direct is emitted only for one directly owned
                    // game window peer of the first fresh observation.
                    // Normal Stop retains its original eligibility, even
                    // without this additional proof; cancel recovery cannot use it.
                    if !after_cancel && force_direct && playing.is_none()
                        && scope.app() == app && !current.load(Ordering::Acquire)
                        && let Some(peer) = peer.filter(|p| p.current(scope))
                    {
                        scope.bind_force_peer(peer.pid, peer.birth, peer.handle);
                    }
                }
                LaunchUpdate::Started(target)
            }
            Edge::Start { .. } => return None,
            Edge::Stopped(Some(terminal)) if !pending && playing == Some(app)
                && !current.load(Ordering::Acquire) => LaunchUpdate::NativeExited(terminal),
            Edge::Stopped(_) => LaunchUpdate::Exited(None),
            Edge::Clean => LaunchUpdate::CleanExit,
            Edge::Failed(evidence) => LaunchUpdate::Failed(format_unverified_exit_reason(evidence)),
        })
    }
}

// Only a launcher proved alive *after* this window's Accepted response may
// supply a subsequent real nonzero/signal exit. Early wrappers, unknown poll
// and user stop never become a diagnosis of the game's own process.
fn accepted_exit_reason(accepted_alive: bool, evidence: ExitEvidence) -> Option<crate::NativeLauncherReason> {
    if !accepted_alive { return None; }
    match evidence {
        ExitEvidence::Code(code) if code != 0 => Some(crate::NativeLauncherReason::Code(code)),
        ExitEvidence::Signal(signal) if signal > 0 => Some(crate::NativeLauncherReason::Signal(signal)),
        _ => None,
    }
}

fn before_window_exit_reason(evidence: ExitEvidence) -> Option<crate::NativeLauncherReason> {
    use crate::NativeLauncherReason::{Code, Signal};
    let reason = match evidence {
        ExitEvidence::Code(code) => Code(code),
        ExitEvidence::Signal(signal) => Signal(signal),
        _ => return None,
    };
    super::valid_native_preparation_exit(reason).then_some(reason)
}

// Report observed facts only. Numeric shell conventions are recovery hints,
// not proof of a particular compatibility, permission or memory fault.
fn format_unverified_exit_reason(evidence: ExitEvidence) -> Cow<'static, str> {
    match evidence {
        ExitEvidence::UserStopped => Cow::Borrowed("Game launch cancelled."),
        ExitEvidence::Code(_) | ExitEvidence::Signal(_) =>
            super::native_preparation_failure_copy(before_window_exit_reason(evidence)),
        ExitEvidence::NoVerifiedWindow => Cow::Borrowed("The launcher exited with code 0, but no game window was verified."),
        ExitEvidence::Unknown => Cow::Borrowed("No game window or reliable launcher exit reason could be verified."),
    }
}

// A failed observation ends preparation only. GameStopped would also
// trigger post-play actions. A global Error alone can leave the spinner
// up while another title is playing, or dismiss a newer preparation.
pub(super) fn report_unverified(
    app_id: AppId,
    relaunch: bool,
    superseded: bool,
    failure: Option<Cow<'static, str>>,
    mut emit: impl FnMut(crate::Event),
) {
    emit(crate::Event::LaunchCancelled { app_id });
    if superseded {
        return;
    }
    if relaunch {
        emit(crate::Event::RelaunchForSteamDrm { app_id });
    } else {
        emit(crate::Event::Error(failure.unwrap_or(Cow::Borrowed("Game launch could not be verified.")).into_owned()));
    }
}

/// Clean exit (status 0) after real active runtime without a verified game
/// window: clear preparation state without emitting a false-positive error toast.
pub(super) fn report_clean_unverified(
    app_id: AppId,
    relaunch: bool,
    superseded: bool,
    mut emit: impl FnMut(crate::Event),
) {
    emit(crate::Event::LaunchCancelled { app_id });
    if !superseded && relaunch {
        emit(crate::Event::RelaunchForSteamDrm { app_id });
    }
}

#[derive(Default)]
struct SurfaceTracking {
    needs_active_sample: bool,
}

impl SurfaceTracking {
    fn windows(
        &mut self, scope: Scope, started: bool, just_exited: bool, known: bool,
        sample: impl FnOnce() -> (Scope, Windows),
    ) -> (Scope, Windows) {
        let (observed, windows) = match scope {
            Scope::Unknown => (scope, Windows::Unknown),
            Scope::Active if started && !just_exited && known && !self.needs_active_sample =>
                (scope, Windows::Other),
            _ => sample(),
        };
        if started {
            // Scope liveness can resume before an in-flight empty tree is
            // validated. Keep the old key for delayed unmap, but do not use
            // it to suppress active queries after the population gap.
            if scope != Scope::Active || observed != Scope::Active {
                self.needs_active_sample = true;
            } else if windows == Windows::Game {
                self.needs_active_sample = false;
            }
        }
        (observed, windows)
    }
}

#[cfg(test)]
type SampleHook = Box<dyn Fn(Scope, Windows) + Send + Sync>;

pub(super) struct Probe {
    app_id: AppId,
    unit: String,
    dir: PathBuf,
    identity: Option<(u64, u64)>,
    socket: PathBuf,
    sway: i32,
    uid: u32,
    views: Views,
    #[cfg(test)]
    after_sample: Option<SampleHook>,
}

// Views::inspect replaces its remembered surface keys. A hand-off while
// GET_TREE was in flight must not forget them, even for an empty reply.
fn verified_reply<T>(before: Scope, after: Scope, reply: T) -> Option<T> {
    (before != Scope::Unknown && before == after).then_some(reply)
}

/// Pre-start polling remains a fallback even if Sway cannot subscribe.
fn poll_delay_ms(unknown: bool, started: bool, scope: Scope) -> u64 {
    if !started {
        if unknown { 150 } else { 100 }
    } else if unknown || scope == Scope::Active {
        1000
    } else if scope == Scope::Empty {
        100
    } else {
        400
    }
}

// Independent, read-only Sway connection: event frames must never be
// consumed as GET_TREE replies. A notification is only a hint; the next
// observation still rechecks the scope identity, the tree and the peer PID.
const WINDOW_EVENT: u32 = (1 << 31) | 3;

async fn sway_socket(path: &Path, sway: i32, uid: u32) -> io::Result<UnixStream> {
    let socket = UnixStream::connect(path).await?;
    let peer = socket.peer_cred()?;
    if peer.pid() != Some(sway) || peer.uid() != uid {
        return Err(ErrorKind::PermissionDenied.into());
    }
    Ok(socket)
}

async fn send_frame(socket: &mut UnixStream, kind: u32, body: &[u8]) -> io::Result<()> {
    let mut header = [0u8; 14];
    header[..6].copy_from_slice(b"i3-ipc");
    header[6..10].copy_from_slice(&(body.len() as u32).to_ne_bytes());
    header[10..].copy_from_slice(&kind.to_ne_bytes());
    socket.write_all(&header).await?;
    socket.write_all(body).await
}

async fn read_frame(socket: &mut UnixStream, kind: u32, limit: usize) -> io::Result<Value> {
    let bytes = read_payload(socket, kind, limit).await?;
    serde_json::from_slice(&bytes).map_err(|_| ErrorKind::InvalidData.into())
}

async fn read_payload(socket: &mut UnixStream, kind: u32, limit: usize) -> io::Result<Vec<u8>> {
    let mut header = [0u8; 14];
    socket.read_exact(&mut header).await?;
    let len = u32::from_ne_bytes(header[6..10].try_into().unwrap()) as usize;
    if &header[..6] != b"i3-ipc" || header[10..] != kind.to_ne_bytes() || len > limit {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut bytes = vec![0; len];
    socket.read_exact(&mut bytes).await?;
    Ok(bytes)
}

async fn subscribe_windows(path: &Path, sway: i32, uid: u32) -> io::Result<UnixStream> {
    let mut sock = sway_socket(path, sway, uid).await?;
    send_frame(&mut sock, 2, br#"["window"]"#).await?;
    if read_frame(&mut sock, 2, 4096).await?["success"] != true {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok(sock)
}

struct WindowWake {
    ready: Arc<tokio::sync::Notify>,
    reader: tokio::task::JoinHandle<()>,
    flashes: Arc<Mutex<FullscreenHints>>,
}

impl WindowWake {
    fn new(path: PathBuf, sway: i32, uid: u32) -> Self {
        let ready = Arc::new(tokio::sync::Notify::new());
        let signal = Arc::clone(&ready);
        let flashes = Arc::new(Mutex::new(FullscreenHints::default()));
        let hints = Arc::clone(&flashes);
        let reader = tokio::spawn(async move {
            loop {
                if let Ok(Ok(mut sock)) = tokio::time::timeout(
                    Duration::from_millis(500), subscribe_windows(&path, sway, uid),
                ).await {
                    while let Ok(ev) = read_frame(&mut sock, WINDOW_EVENT, 2 * 1024 * 1024).await {
                        let change = ev["change"].as_str();
                        if let Some(change @ ("new" | "fullscreen_mode" | "close")) = change
                            && let Ok(mut hints) = hints.lock()
                        {
                            // Keep only a bounded set of identities and timestamps.
                            hints.record(change, &ev["container"], Instant::now());
                        }
                        if matches!(change, Some("new" | "fullscreen_mode" | "floating" | "move" | "focus" | "close")) {
                            // At most one queued wake, including while GET_TREE is in flight.
                            signal.notify_one();
                        }
                    }
                }
                // Unseen close/new events across a broken stream invalidate its hints.
                if let Ok(mut hints) = hints.lock() { *hints = FullscreenHints::default(); }
                // A broken/unsupported subscription never stalls normal polling.
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        Self { ready, reader, flashes }
    }

    fn recent_flashes(&self) -> Vec<(u64, u32)> {
        self.flashes.lock().map(|mut hints| hints.recent(Instant::now())).unwrap_or_default()
    }

    // The IPC integration fixture inspects one event in isolation. Real probes
    // use recent_flashes so a placeholder snapshot cannot consume the hint.
    #[cfg(test)]
    fn take_flashes(&self) -> Vec<(u64, u32)> {
        self.flashes.lock().map(|mut hints| std::mem::take(&mut *hints).recent(Instant::now())).unwrap_or_default()
    }

    async fn wait(&self, delay: Duration) {
        let _ = tokio::time::timeout(delay, self.ready.notified()).await;
    }
}

impl Drop for WindowWake {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

// Discover the exact launch root even when a native Wayland peer lives
// inside pressure-vessel / bwrap descendants. Never accept a prefix lookalike
// or a nested different Aurora launch scope.
fn observed_scope_root<'a>(raw: &'a str, unit: &str) -> Option<&'a str> {
    if let Some(path) = owned_path(raw, unit) { return Some(path); }
    let mut rows = raw.lines().filter_map(|line| line.strip_prefix("0::/"));
    let path = rows.next()?;
    if rows.next().is_some() || path.len() > 4096 { return None; }
    let mut root = None;
    let mut end = 0;
    for part in path.split('/') {
        if matches!(part, "" | "." | "..") { return None; }
        end += part.len();
        if part.starts_with("app-aurora-game") {
            if part != unit || root.is_some() { return None; }
            root = Some(&path[..end]);
        } else if root.is_none() && part.ends_with(".scope") {
            return None;
        }
        end += 1;
    }
    root
}

impl Probe {
    /// Called before spawn. Do not adopt a previous launch of the same title.
    pub(super) fn prepare(app_id: AppId) -> Result<Option<Self>, &'static str> {
        if env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
            || env::var_os("AURORA_SWAY_PID").is_none()
            || env::var_os("AURORA_ISOLATED_PROBE").is_some()
            || env::var_os("AURORA_WAYLAND_PROBE").is_some()
        {
            return Ok(None);
        }
        let socket = PathBuf::from(env::var_os("SWAYSOCK").ok_or(UNAVAILABLE)?);
        let sway = env::var("AURORA_SWAY_PID")
            .ok()
            .and_then(|s| s.parse().ok())
            .filter(|&p| p > 1)
            .ok_or(UNAVAILABLE)?;
        if app_id == 0
            || !socket.is_absolute()
            || !Path::new("/usr/bin/systemd-run").is_file()
            || !env::var_os("WAYLAND_DISPLAY").is_some_and(|s| !s.is_empty())
        {
            return Err(UNAVAILABLE);
        }
        // SAFETY: geteuid takes no arguments.
        let uid = unsafe { libc::geteuid() };
        let unit = format!("app-aurora-game{app_id}-{}.scope", std::process::id());
        // systemd-run --user --scope uses app.slice. The child's actual
        // unified hierarchy, when observed, takes precedence over this hint.
        let dir = PathBuf::from(format!("/sys/fs/cgroup/user.slice/user-{uid}.slice/user@{uid}.service/app.slice")).join(&unit);
        match fs::symlink_metadata(&dir) {
            Ok(_) => return Err(BUSY),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(_) => return Err(UNAVAILABLE),
        }
        Ok(Some(Self {
            app_id,
            unit,
            dir,
            identity: None,
            socket,
            sway,
            uid,
            views: Views::default(),
            #[cfg(test)]
            after_sample: None,
        }))
    }

    /// Before a signed private game can start, independently confirm the
    /// existing Sway socket's UID/PID using the same peer verifier the
    /// observer already uses. No window query, command, proof ticket or
    /// process is created. This bounded check is not game-window readiness.
    pub(super) async fn verify_private_peer(self, app_id: AppId) -> Result<Self, &'static str> {
        if self.app_id != app_id || !crate::launch::odin_sway_direct_resolution() {
            return Err(UNAVAILABLE);
        }
        let peer = tokio::time::timeout(Duration::from_millis(500),
            sway_socket(&self.socket, self.sway, self.uid)).await
            .map_err(|_| UNAVAILABLE)?.map_err(|_| UNAVAILABLE)?;
        drop(peer);
        // A previous scope could have appeared while the local connection
        // was awaiting. Keep only a fresh, identical prepared plan.
        let current = Self::prepare(app_id)?.ok_or(UNAVAILABLE)?;
        if !crate::launch::odin_sway_direct_resolution()
            || current.socket != self.socket || current.sway != self.sway || current.uid != self.uid
            || current.unit != self.unit || current.dir != self.dir {
            return Err(UNAVAILABLE);
        }
        Ok(self)
    }

    fn scope(&mut self, live_child: Option<u32>) -> Scope {
        if self.identity.is_none()
            && let Some(pid) = live_child
            && let Ok(raw) = fs::read_to_string(format!("/proc/{pid}/cgroup"))
            && let Some(path) = observed_scope_root(&raw, &self.unit)
        {
            self.dir = Path::new("/sys/fs/cgroup").join(path);
        }
        match fs::symlink_metadata(&self.dir) {
            Ok(meta) if meta.is_dir() => {
                let id = (meta.dev(), meta.ino());
                if *self.identity.get_or_insert(id) != id {
                    return Scope::Unknown;
                }
                fs::read_to_string(self.dir.join("cgroup.events")).map_or(Scope::Unknown, |text| populated(&text))
            }
            // --collect removes empty scopes. Loss of access to the
            // hierarchy is not evidence that a specific unit disappeared.
            Err(e)
                if e.kind() == ErrorKind::NotFound
                    && self.dir.parent().is_some_and(|p| {
                        let alive =
                            |dir: &Path| fs::read_to_string(dir.join("cgroup.events")).is_ok_and(|s| populated(&s) != Scope::Unknown);
                        alive(p)
                            || (p.ends_with("app.slice")
                                && fs::symlink_metadata(p).is_err_and(|e| e.kind() == ErrorKind::NotFound)
                                && p.parent().is_some_and(alive))
                    }) =>
            {
                Scope::Empty
            }
            _ => Scope::Unknown,
        }
    }

    async fn tree(&self) -> io::Result<Value> {
        let mut socket = sway_socket(&self.socket, self.sway, self.uid).await?;
        send_frame(&mut socket, 4, &[]).await?;
        read_frame(&mut socket, 4, 2 * 1024 * 1024).await
    }

    fn windows(&mut self, scope: Scope, leader: Leader, events: Option<&WindowWake>, group: &impl Fn(u32, &str, &str) -> Option<PathBuf>,
        births: Option<&std::cell::RefCell<BTreeMap<u32, u64>>>) -> Option<Windows> {
        if scope == Scope::Empty && !self.views.known() {
            // No IPC is needed here. After reaping, the very first empty
            // read can end a cancelled launch. Reject a racing hand-off.
            return if matches!(leader, Leader::Exited(_)) {
                verified_reply(scope, self.scope(None), Windows::Empty)
            } else {
                Some(Windows::Empty)
            };
        }
        let members = if scope == Scope::Active {
            let text = fs::read_to_string(self.dir.join("cgroup.procs")).ok()?;
            text.lines().map(str::parse::<u32>).collect::<Result<BTreeSet<_>, _>>().ok()?
        } else {
            BTreeSet::new()
        };
        let tree = tokio::runtime::Handle::current()
            .block_on(async { tokio::time::timeout(Duration::from_millis(500), self.tree()).await })
            .ok()?
            .ok()?;
        let tree = verified_reply(scope, self.scope(None), tree)?;
        // A short fullscreen event can precede this GET_TREE. It only helps
        // the very same still-mapped native surface with verified ownership.
        let flashes = events.map(WindowWake::recent_flashes).unwrap_or_default();
        Some(inspect_owned_snapshot(&mut self.views, self.app_id, &tree, &members, &flashes, |pid| {
            let path = PathBuf::from(format!("/proc/{pid}"));
            // Check generation on both sides of the procfs ownership read.
            let stamp = || {
                let stat = fs::read_to_string(path.join("stat")).ok()?;
                let fields = stat.rsplit_once(") ")?.1;
                if fields.starts_with("Z ") || fields.starts_with("X ") { return None; }
                fields.split_ascii_whitespace().nth(19)?.parse::<u64>().ok()
            };
            let Some(started) = stamp() else { return false };
            let Ok(raw) = fs::read_to_string(path.join("cgroup")) else { return false };
            if !path.metadata().is_ok_and(|m| m.uid() == self.uid)
                || group(pid, &raw, &self.unit).as_deref() != Some(self.dir.as_path())
            { return false; }
            let Ok(name) = fs::read_to_string(path.join("comm")) else { return false };
            if !eligible_window_comm(&name) || stamp() != Some(started) { return false; }
            if let Some(births) = births { births.borrow_mut().insert(pid, started); }
            true
        }))
    }

    pub(super) fn wait(self, child: Child, stop: &Arc<AtomicBool>, tx: &LaunchTx, owner: model::SteamId, epoch: u64,
        tearing: Option<crate::launch::TearingLaunch>) {
        self.wait_with_login(child, stop, tx, Some((owner, epoch)), tearing, |_, raw, unit| {
            observed_scope_root(raw, unit).map(|p| Path::new("/sys/fs/cgroup").join(p))
        });
    }

    // Only the procfs-to-cgroup mapping for a window is substituted in
    // tests. The process, IPC credentials, pinned identity and FIFO are real.
    #[cfg(test)]
    fn wait_with(self, child: Child, stop: &Arc<AtomicBool>, tx: &LaunchTx, group: impl Fn(u32, &str, &str) -> Option<PathBuf>) {
        self.wait_with_login(child, stop, tx, None, None, group);
    }

    fn wait_with_login(mut self, mut child: Child, stop: &Arc<AtomicBool>, tx: &LaunchTx,
        login: Option<(model::SteamId, u64)>, tearing: Option<crate::launch::TearingLaunch>,
        group: impl Fn(u32, &str, &str) -> Option<PathBuf>) {
        let start = Instant::now();
        let mut state = State::default();
        let mut surface_tracking = SurfaceTracking::default();
        let mut warned = false;
        let mut leader = Leader::Live;
        let mut leader_signal = None;
        let mut accepted_alive = false;
        let mut exit_reason = None;
        let app_id = self.app_id;
        let _emulation = crate::device_emulation::EmulationExit::for_child(app_id, &child);
        let send = |edge| tx.send((app_id, LaunchUpdate::Scoped(RunUpdate { run: Arc::downgrade(stop), edge })));
        let mut owned = None;
        let mut last_clear = None;
        let mut saw_game = false;
        let mut events = Some(WindowWake::new(self.socket.clone(), self.sway, self.uid));
        while !tx.is_closed() {
            let mut just_exited = false;
            if !matches!(leader, Leader::Exited(_)) {
                let status = if state.started() {
                    child.wait().map(Some)
                } else {
                    child.try_wait()
                };
                leader = match status {
                    Ok(Some(status)) => {
                        just_exited = true;
                        leader_signal = status.signal();
                        exit_reason = accepted_exit_reason(accepted_alive, ExitEvidence::observed(
                            Leader::Exited(status.code()), leader_signal, stop.load(Ordering::Acquire), true));
                        tracing::info!(app_id, code = ?status.code(), signal = ?leader_signal, success = status.success(), "private launcher exited");
                        if send(Edge::LeaderExited(child.id())).is_err() {
                            return;
                        }
                        Leader::Exited(status.code())
                    }
                    Ok(None) => Leader::Live,
                    Err(_) => Leader::Unknown,
                };
            }
            let scope = self.scope((leader == Leader::Live).then_some(child.id()));
            // Piggyback on the existing launch observation. A live and
            // unreaped Child cannot have its PID recycled. Never mint a
            // stop capability from the fallback unit path alone.
            if !state.started() && owned.is_none() && leader == Leader::Live && scope == Scope::Active {
                owned = odin_stop::Scope::capture(&child, app_id, self.sway);
            }
            // Sample the bit BEFORE querying the tree. A normal result already
            // in flight when B is pressed is never promoted to a recovery proof.
            let cancelled = stop.load(Ordering::Acquire);
            let births = std::cell::RefCell::new(BTreeMap::new());
            let collect = (!state.started() && owned.is_some()).then_some(&births);
            let sample = Instant::now();
            let (scope, windows) = surface_tracking.windows(
                scope, state.started(), just_exited, self.views.known(), || {
                    let windows = self.windows(scope, leader, events.as_ref(), &group, collect)
                        .unwrap_or(Windows::Unknown);
                    // Keep the final check after individual ownership reads.
                    let observed = if windows == Windows::Game && self.scope(None) != Scope::Active {
                        Scope::Unknown
                    } else {
                        scope
                    };
                    (observed, windows)
                },
            );
            let peer = if collect.is_some() && scope == Scope::Active && windows == Windows::Game {
                owned.as_ref().filter(|s| s.matches(&self.dir, self.identity)).and_then(|s| {
                    let births = births.borrow();
                    self.views.direct_games.iter().find_map(|pid| LivePeer::pin(s, *pid, *births.get(pid)?))
                })
            } else { None };
            // Never abort after a polling gap, a previously seen window, a
            // transient hint alone, or multiple possible game owners.
            let fresh_direct = (!saw_game && self.views.direct_games.len() == 1
                && last_clear.is_some_and(|last| sample.saturating_duration_since(last) < Duration::from_secs(1)))
                .then_some(sample);
            saw_game |= windows == Windows::Game;
            last_clear = (scope == Scope::Active && matches!(windows, Windows::Empty | Windows::Other)).then_some(sample);
            let unknown = leader == Leader::Unknown || scope == Scope::Unknown || windows == Windows::Unknown;
            if unknown && !warned {
                tracing::warn!(app_id, "game ownership unavailable; deferring launch or exit");
            }
            warned = unknown;
            let change = state.observe_scoped(start.elapsed(), leader, scope, windows, cancelled, peer.is_some());
            #[cfg(test)]
            if let Some(after_sample) = &self.after_sample {
                after_sample(scope, windows);
            }
            match change {
                Some(Change::Started) => {
                    let target = owned.take().filter(|scope| scope.matches(&self.dir, self.identity));
                    let (reply, decision) = std::sync::mpsc::channel();
                    let hdr = match (&target, &peer) {
                        (Some(scope), Some(peer)) if !cancelled =>
                            hdr::Candidate::capture(&self, scope, peer, Arc::downgrade(stop), tearing).map(Box::new),
                        _ => None,
                    };
                    // The ordinary fresh-window/abort evidence is unchanged.
                    // Only a distinct direct game child can be force-reviewed;
                    // never use the original launcher's own process, even if
                    // it has a matching window or is the last live member.
                    let force_direct = fresh_direct.is_some()
                        && login.is_some_and(|(owner, epoch)| owner != 0 && epoch != 0)
                        && peer.as_ref().is_some_and(|p| p.pid != child.id());
                    if send(Edge::Start { after_cancel: cancelled, fresh_direct, force_direct, target, peer, hdr, reply }).is_err() { break; }
                    match decision.recv() {
                        Ok(Decision::Accepted) => {
                            drop(events.take());
                            // The preceding live poll can race the decision. Prove that
                            // the same Child is still alive after Accepted. If this poll
                            // reaps it, the next normal wait still reports its cached exit
                            // for cleanup, but it cannot supply an abnormal-exit marker.
                            accepted_alive = !cancelled && !stop.load(Ordering::Acquire)
                                && leader == Leader::Live && matches!(child.try_wait(), Ok(None));
                            if leader == Leader::Live { continue; }
                        }
                        Ok(Decision::Retry(target)) => {
                            owned = target;
                            state.retry_start(); // normal polling cadence below
                        }
                        Err(_) => break, // abandoned login or replaced run
                    }
                }
                Some(Change::Stopped) => {
                    let evidence = ExitEvidence::observed(leader, leader_signal, cancelled, true);
                    tracing::info!(app_id, ?evidence, "verified game scope ended");
                    let terminal = exit_reason.filter(|_| !cancelled && !stop.load(Ordering::Acquire))
                        .and_then(|reason| login.map(|(owner, epoch)| NativeLauncherTerminal { owner, epoch, app_id, reason }));
                    let _ = send(Edge::Stopped(terminal));
                    return;
                }
                Some(Change::CleanExit) => {
                    tracing::info!(
                        app_id,
                        elapsed_secs = start.elapsed().as_secs(),
                        evidence = ?ExitEvidence::observed(leader, leader_signal, cancelled, false),
                        "launcher exited after active runtime without a verified game window"
                    );
                    let _ = send(Edge::Clean);
                    return;
                }
                Some(Change::Failed(_)) => {
                    let evidence = ExitEvidence::observed(leader, leader_signal, cancelled, false);
                    tracing::warn!(app_id, ?evidence, "launcher closed before a game window was verified");
                    let _ = send(Edge::Failed(evidence));
                    return;
                }
                None => {}
            }
            let delay = poll_delay_ms(unknown, state.started(), scope);
            let delay = Duration::from_millis(delay);
            if let Some(events) = &events {
                tokio::runtime::Handle::current().block_on(events.wait(delay));
            } else {
                std::thread::sleep(delay);
            }
        }
        drop(events); // Stop the display reader before potentially blocking in reap.
        // If the account session went away first, retain normal child
        // reaping without reporting anything to a new login.
        if !matches!(leader, Leader::Exited(_)) {
            let _ = child.wait();
        }
    }
}

#[cfg(test)]
mod receipts {
    use super::{ExitEvidence, format_unverified_exit_reason, report_clean_unverified, report_unverified};
    use crate::{Event, State};

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn m33c_owned_native_waiter_retires_emulation_on_exit_and_cancellation() {
        use crate::device_emulation::{active_state_snapshot, apply_for_scoped_launch,
            DeviceEmulationPolicy, EMULATION_TEST_LOCK};
        use std::process::{Command, Stdio};
        use std::sync::{Arc, atomic::AtomicBool};
        let _serial = EMULATION_TEST_LOCK.lock().unwrap();
        const APP: u32 = 4_000_000_125;

        for cancelled in [false, true] {
            let fixture = tempfile::tempdir().unwrap();
            let dir = fixture.path().to_path_buf();
            std::fs::write(dir.join("cgroup.events"), "populated 0\n").unwrap();
            let meta = std::fs::symlink_metadata(&dir).unwrap();
            use std::os::unix::fs::MetadataExt;
            let probe = super::Probe {
                app_id: APP, unit: "m33c-synthetic.scope".into(), dir,
                identity: Some((meta.dev(), meta.ino())), socket: fixture.path().join("no-sway"),
                sway: 0, uid: 0, views: super::Views::default(), after_sample: None,
            };
            let mut cmd = Command::new("/bin/sh");
            cmd.env_clear().args(["-c", "exit 0"])
                .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            let guard = apply_for_scoped_launch(APP, &DeviceEmulationPolicy::native_odin3(), "", &mut cmd);
            let child = cmd.spawn().unwrap();
            guard.spawned(&child);
            assert_eq!(active_state_snapshot().active_game(), Some("app:4000000125"));

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let stop = Arc::new(AtomicBool::new(cancelled));
            let worker = tokio::task::spawn_blocking(move || probe.wait_with(child, &stop, &tx, |_, _, _| None));
            tokio::time::timeout(std::time::Duration::from_secs(8), worker).await.unwrap().unwrap();
            let mut terminal = false;
            while let Ok((app, update)) = rx.try_recv() {
                assert_eq!(app, APP);
                if let super::LaunchUpdate::Scoped(receipt) = update {
                    terminal |= matches!(receipt.edge, super::Edge::Stopped(_) | super::Edge::Clean | super::Edge::Failed(_));
                }
            }
            assert!(terminal, "the real synthetic native waiter must emit an exit receipt");
            assert!(!active_state_snapshot().is_active());
        }
    }

    #[test]
    fn cancellation_wins_over_exit_code_or_signal() {
        for (code, signal) in [(Some(255), None), (Some(0), None), (None, Some(15))] {
            let observed = ExitEvidence::observed(super::Leader::Exited(code), signal, true, false);
            assert_eq!(format_unverified_exit_reason(observed), "Game launch cancelled.");
        }
    }

    #[test]
    fn w52_before_window_exit_snapshot_stays_with_exact_waiter() {
        use super::{Edge, Leader, RunUpdate};
        use crate::NativeLauncherReason::{Code, Signal};
        use std::sync::{Arc, atomic::AtomicBool};

        let owner = Arc::new(AtomicBool::new(false));
        let replacement = Arc::new(AtomicBool::new(false));
        for (leader, signal, cancelled, expected) in [
            (Leader::Exited(Some(137)), None, false, Some(Code(137))),
            (Leader::Exited(None), Some(9), false, Some(Signal(9))),
            (Leader::Exited(Some(0)), None, false, None),
            (Leader::Exited(None), Some(15), true, None),
            (Leader::Unknown, Some(15), false, None),
        ] {
            let edge = || RunUpdate {
                run: Arc::downgrade(&owner),
                edge: Edge::Failed(ExitEvidence::observed(leader, signal, cancelled, false)),
            };
            assert_eq!(edge().before_window_exit(), expected);
            assert!(edge().take_for(7, Some(&replacement), true, None).is_none());
            assert!(matches!(edge().take_for(7, Some(&owner), true, None), Some(super::LaunchUpdate::Failed(_))));
        }
        for edge in [Edge::Clean, Edge::Stopped(None)] {
            assert_eq!(RunUpdate { run: Arc::downgrade(&owner), edge }.before_window_exit(), None);
        }
    }

    #[test]
    fn status_diagnostics_reach_the_public_error_without_paths_or_retries() {
        for (evidence, hint, other_hint) in [
            (ExitEvidence::Code(255), "selected compatibility tool", "drive containing the game"),
            (ExitEvidence::Code(126), "execute permission", "runtime"),
            (ExitEvidence::Code(127), "launcher", "required runtime files"),
            (ExitEvidence::Code(42), "exit code 42", "window"),
            (ExitEvidence::Signal(15), "system signal (15)", "before the game window"),
            (ExitEvidence::NoVerifiedWindow, "exit", "no game window"),
            (ExitEvidence::Unknown, "reliable", "could be verified"),
        ] {
            let mut events = Vec::new();
            report_unverified(7, false, false, Some(format_unverified_exit_reason(evidence)), |e| events.push(e));
            let [Event::LaunchCancelled { app_id: 7 }, Event::Error(msg)] = events.as_slice() else {
                panic!("expected cancellation followed only by a diagnostic");
            };
            assert!(msg.contains(hint) && msg.contains(other_hint), "{msg}");
            if let ExitEvidence::Code(code) = evidence {
                assert!(msg.contains(&format!("exit code {code}")));
            } else if evidence == ExitEvidence::NoVerifiedWindow {
                assert!(msg.contains("code 0"));
            }
        }
    }

    #[test]
    fn formatted_failure_respects_supersession_drm_and_clean_exit() {
        for (superseded, relaunch) in [(true, false), (true, true), (false, true)] {
            let mut events = Vec::new();
            report_unverified(7, relaunch, superseded, Some(format_unverified_exit_reason(ExitEvidence::Code(255))), |e| events.push(e));
            if superseded {
                assert!(matches!(events.as_slice(), [Event::LaunchCancelled { app_id: 7 }]));
            } else {
                assert!(matches!(events.as_slice(), [Event::LaunchCancelled { app_id: 7 }, Event::RelaunchForSteamDrm { app_id: 7 }]));
            }
        }
        let mut events = Vec::new();
        report_clean_unverified(7, false, false, |e| events.push(e));
        assert!(matches!(events.as_slice(), [Event::LaunchCancelled { app_id: 7 }]));
    }

    #[test]
    fn unverified_exit_ends_only_its_preparation() {
        let mut state = State::default();
        state.apply(&Event::GameStarted { app_id: 1 });
        state.apply(&Event::GameLaunching { app_id: 2 });
        report_unverified(2, false, false, Some("failed".into()), |event| state.apply(&event));
        assert_eq!(state.launching, None);
        assert_eq!(state.playing, Some(1));
        assert_eq!(state.last_error.as_deref(), Some("failed"));
    }

    #[test]
    fn late_failure_does_not_cancel_the_next_title() {
        let mut state = State::default();
        state.apply(&Event::GameLaunching { app_id: 2 });
        state.apply(&Event::GameLaunching { app_id: 3 });
        report_unverified(2, false, true, Some("late".into()), |event| state.apply(&event));
        assert_eq!(state.launching, Some(3));
        assert!(state.last_error.is_none());
    }

    #[test]
    fn superseded_exit_cannot_prompt_a_stale_relaunch() {
        let mut events = Vec::new();
        report_unverified(2, true, true, None, |event| events.push(event));
        assert!(matches!(events.as_slice(), [Event::LaunchCancelled { app_id: 2 }]));
    }

    #[test]
    fn unverified_exit_clears_preparation_before_the_relaunch_prompt() {
        let mut state = State::default();
        state.apply(&Event::GameLaunching { app_id: 2 });
        let mut prompts = 0;
        report_unverified(2, true, false, None, |event| {
            if matches!(event, Event::RelaunchForSteamDrm { app_id: 2 }) {
                assert_eq!(state.launching, None);
                prompts += 1;
            }
            state.apply(&event);
        });
        assert_eq!(prompts, 1);
        assert!(state.last_error.is_none());
    }

    #[test]
    fn clean_unverified_exit_clears_preparation_without_emitting_error_toast() {
        let mut state = State::default();
        state.apply(&Event::GameLaunching { app_id: 553420 });
        report_clean_unverified(553420, false, false, |event| state.apply(&event));
        assert_eq!(state.launching, None);
        assert!(state.last_error.is_none());

        let mut events = Vec::new();
        report_clean_unverified(553420, true, false, |event| events.push(event));
        assert!(matches!(
            events.as_slice(),
            [Event::LaunchCancelled { app_id: 553420 }, Event::RelaunchForSteamDrm { app_id: 553420 }]
        ));

        let mut superseded_events = Vec::new();
        report_clean_unverified(553420, true, true, |event| superseded_events.push(event));
        assert!(matches!(superseded_events.as_slice(), [Event::LaunchCancelled { app_id: 553420 }]));
    }
}

#[cfg(test)]
mod scope_edges {
    use super::*;

    #[test]
    fn observer_accepts_only_descendants_of_exact_aurora_launch_scope() {
        let unit = "app-aurora-game42-99.scope";
        let raw = "0::/user.slice/user-1000.slice/app.slice/app-aurora-game42-99.scope/runtime/nested
";
        assert_eq!(observed_scope_root(raw, unit),
            Some("user.slice/user-1000.slice/app.slice/app-aurora-game42-99.scope"));
        for bad in [
            "0::/app.slice/app-aurora-game420-99.scope/runtime
",
            "0::/app.slice/app-aurora-game42-999.scope/runtime
",
            "0::/app.slice/app-aurora-game42-99.scope/../outside
",
            "0::/app.slice/app-aurora-game42-99.scope/app-aurora-game43-99.scope
",
            "0::/foreign.scope/app-aurora-game42-99.scope/runtime
",
        ] { assert_eq!(observed_scope_root(bad, unit), None, "{bad}"); }
    }

    #[test]
    fn stale_empty_tree_cannot_finish_a_handoff_or_cancel_a_replacement() {
        let exited = Leader::Exited(Some(17));
        for after in [Scope::Unknown, Scope::Active] {
            let mut state = State::default();
            let stale = verified_reply(Scope::Empty, after, Windows::Empty).unwrap_or(Windows::Unknown);
            assert_eq!(state.observe(Duration::ZERO, exited, Scope::Empty, stale, true), None);
            assert_eq!(state.observe(Duration::ZERO, exited, Scope::Empty, Windows::Empty, true), Some(Change::Failed(Some(17))));
        }
    }

    #[test]
    fn stale_empty_tree_preserves_a_detached_games_last_surface() {
        let mut state = State::default();
        let mut views = Views::default();
        let tree = serde_json::json!({"type":"root","nodes":[{
            "type":"con","id":39,"pid":242,"shell":"xdg_shell","fullscreen_mode":1
        }]});
        let empty = serde_json::json!({"type":"root","nodes":[]});
        let leader = Leader::Exited(Some(0));
        let live = views.inspect(&tree, &BTreeSet::from([242]), |_| true);
        assert_eq!(state.observe(Duration::ZERO, leader, Scope::Active, live, false), Some(Change::Started));

        // The launcher has already exited. Discard a stale reply without
        // consuming the only key that can keep the final surface alive.
        for after in [Scope::Active, Scope::Unknown] {
            let result = verified_reply(Scope::Empty, after, &empty)
                .map(|reply| views.inspect(reply, &BTreeSet::new(), |_| false))
                .unwrap_or(Windows::Unknown);
            assert_eq!(state.observe(Duration::from_secs(1), leader, Scope::Empty, result, false), None);
            assert!(views.known());
        }
        let retained = views.inspect(&tree, &BTreeSet::new(), |_| false);
        assert_eq!(retained, Windows::Other);
        assert_eq!(state.observe(Duration::from_secs(2), leader, Scope::Empty, retained, false), None);
        let gone = views.inspect(&empty, &BTreeSet::new(), |_| false);
        assert_eq!(state.observe(Duration::from_secs(3), leader, Scope::Empty, gone, false), None);
        assert_eq!(state.observe(Duration::from_secs(4), leader, Scope::Empty, gone, false), Some(Change::Stopped));
        assert_eq!(state.observe(Duration::from_secs(5), leader, Scope::Empty, gone, false), None);
    }

    #[test]
    fn exit_quiet_time_restarts_after_a_scope_change() {
        let mut state = State::default();
        let exited = Leader::Exited(None);
        let game = verified_reply(Scope::Active, Scope::Unknown, Windows::Game).unwrap_or(Windows::Unknown);
        assert_eq!(state.observe(Duration::ZERO, Leader::Live, Scope::Active, game, false), None);
        assert_eq!(state.observe(Duration::ZERO, Leader::Live, Scope::Active, Windows::Game, false), Some(Change::Started));
        for (ms, after, expected) in [
            (0, Scope::Empty, None),
            (300, Scope::Active, None),
            (400, Scope::Empty, None),
            (650, Scope::Empty, Some(Change::Stopped)),
        ] {
            let checked = verified_reply(Scope::Empty, after, Windows::Empty).unwrap_or(Windows::Unknown);
            assert_eq!(state.observe(Duration::from_millis(ms), exited, Scope::Empty, checked, false), expected);
        }
    }

    #[test]
    fn initial_observation_cadence_stays_tight_until_game_is_verified() {
        assert_eq!(poll_delay_ms(false, false, Scope::Active), 100);
        assert_eq!(poll_delay_ms(false, false, Scope::Empty), 100);
        assert_eq!(poll_delay_ms(false, true, Scope::Active), 1000);
        assert_eq!(poll_delay_ms(true, false, Scope::Unknown), 150);
    }
}

#[cfg(test)]
mod waiter_receipts {
    use super::{LaunchUpdate, Receipt};
    use crate::Event;
    use std::sync::{Arc, atomic::AtomicBool};
    use tokio::sync::mpsc;

    #[test]
    fn start_crossed_by_cancel_returns_ownership_for_fresh_proof() {
        use super::{take_start, Decision};
        let (tx, rx) = std::sync::mpsc::channel();
        let ticket = AtomicBool::new(true);
        assert!(take_start(false, &ticket, Some(17u8), |_| true, tx).is_none());
        let Ok(Decision::Retry(scope)) = rx.recv() else { panic!("lost stop scope") };
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(take_start(true, &ticket, scope, |_| false, tx).is_none()); // peer already exited
        let Ok(Decision::Retry(scope)) = rx.recv() else { panic!("lost stop scope") };
        let (tx, rx) = std::sync::mpsc::channel();
        assert_eq!(take_start(true, &ticket, scope, |s| *s == 17, tx), Some(Some(17)));
        assert!(!ticket.load(std::sync::atomic::Ordering::Acquire));
        assert!(matches!(rx.recv(), Ok(Decision::Accepted)));
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(take_start(true, &AtomicBool::new(true), None::<u8>, |_| true, tx).is_none());
        assert!(matches!(rx.recv(), Ok(Decision::Retry(None))));
    }

    #[test]
    fn scoped_start_and_terminal_reject_retired_or_replaced_run_even_for_same_app() {
        use super::{Edge, RunUpdate};
        let old = Arc::new(AtomicBool::new(false));
        let next = Arc::new(AtomicBool::new(false));
        let stop = || RunUpdate { run: Arc::downgrade(&old), edge: Edge::Stopped(None) };
        assert!(stop().take_for(7, None, false, None).is_none());
        assert!(stop().take_for(7, Some(&next), true, None).is_none());
        let offer = || {
            let (reply, rx) = std::sync::mpsc::channel();
            (RunUpdate { run: Arc::downgrade(&old), edge: Edge::Start { after_cancel: false, fresh_direct: None, force_direct: false, target: None, peer: None, hdr: None, reply } }, rx)
        };
        let (o, rx) = offer();
        assert!(o.take_for(7, Some(&next), true, None).is_none());
        assert!(rx.recv().is_err());
        let (o, rx) = offer();
        assert!(o.take_for(7, Some(&old), false, None).is_none()); // no longer pending
        assert!(rx.recv().is_err());
        assert!(matches!(stop().take_for(7, Some(&old), false, None), Some(LaunchUpdate::Exited(None))));
    }

    #[test]
    fn w24_native_exit_reason_requires_accepted_live_and_exact_current_run() {
        use super::{Edge, RunUpdate, NativeLauncherTerminal, accepted_exit_reason, ExitEvidence};
        use crate::NativeLauncherReason::{Code, Signal};
        use std::sync::atomic::Ordering;
        assert_eq!(accepted_exit_reason(false, ExitEvidence::Code(137)), None);
        assert_eq!(accepted_exit_reason(false, ExitEvidence::Signal(15)), None);
        assert_eq!(accepted_exit_reason(true, ExitEvidence::Code(137)), Some(Code(137)));
        assert_eq!(accepted_exit_reason(true, ExitEvidence::Signal(15)), Some(Signal(15)));
        for evidence in [ExitEvidence::Code(0), ExitEvidence::Signal(0), ExitEvidence::Unknown,
            ExitEvidence::UserStopped, ExitEvidence::NoVerifiedWindow] {
            assert_eq!(accepted_exit_reason(true, evidence), None);
        }
        let old = Arc::new(AtomicBool::new(false));
        let replacement = Arc::new(AtomicBool::new(false));
        let terminal = NativeLauncherTerminal { owner: 7, epoch: 19, app_id: 41, reason: Code(137) };
        let stop = || RunUpdate { run: Arc::downgrade(&old), edge: Edge::Stopped(Some(terminal)) };
        assert!(stop().take_for(41, Some(&replacement), false, Some(41)).is_none());
        assert!(stop().take_for(41, None, false, Some(41)).is_none());
        assert!(matches!(stop().take_for(41, Some(&old), true, Some(41)), Some(LaunchUpdate::Exited(None))));
        assert!(matches!(stop().take_for(41, Some(&old), false, Some(42)), Some(LaunchUpdate::Exited(None))));
        assert!(matches!(stop().take_for(41, Some(&old), false, Some(41)), Some(LaunchUpdate::NativeExited(t)) if t == terminal));
        old.store(true, Ordering::Release);
        assert!(matches!(stop().take_for(41, Some(&old), false, Some(41)), Some(LaunchUpdate::Exited(None))));
    }

    #[test]
    fn w53_explicit_handoff_keeps_original_worker_and_error_identity() {
        use super::HandoffObservation;
        use crate::{HandoffFailureKind, SteamHandoffReply};
        use super::super::{WorkerLaunchReceipt, WorkerLaunchUpdate};
        let make = |request| SteamHandoffReply::channel(41, 9, 477160, request, || {});
        let err = "Steam is running but not signed in. Sign in to the Steam window, then press Play again.";
        let (reply, rx) = make(23);
        assert!(reply.matches_answer(41, 9, 477160, 23));
        assert!(!reply.matches_answer(41, 9, 477160, 22));
        let (out, observed) = HandoffObservation::run::<()>(Some(reply), || panic!("not started"), |_| Err(err.into()));
        assert_eq!(out, Ok(None)); // not a generic Error, and no Steam exit review
        let flag = Arc::new(AtomicBool::new(false));
        let terminal = |run: &Arc<AtomicBool>, observed| WorkerLaunchReceipt {
            app: 477160, run: Arc::downgrade(run), update: WorkerLaunchUpdate::OfficialExited(None, observed),
        };
        let Some(LaunchUpdate::OfficialExited(None, Some(result))) =
            terminal(&flag, observed).take_for(477160, Some(&flag)) else { panic!("current worker") };
        result.finish(41, 9, 477160, false);
        assert_eq!(rx.try_recv().unwrap(), Some((HandoffFailureKind::NotSignedIn, Some(err.into()))));
        assert!(rx.try_recv().is_err());

        for (owner, epoch, cancel) in [(42, 9, false), (41, 10, false), (41, 9, true)] {
            let (reply, rx) = make(25);
            let (_, result) = HandoffObservation::run::<()>(Some(reply), || {}, |_| Err(err.into()));
            result.unwrap().finish(owner, epoch, 477160, cancel);
            assert!(rx.try_recv().is_err());
        }
        let (reply, rx) = make(26);
        let (_, stale) = HandoffObservation::run::<()>(Some(reply), || {}, |_| Err(err.into()));
        let replacement = Arc::new(AtomicBool::new(false));
        assert!(terminal(&flag, stale).take_for(477160, Some(&replacement)).is_none());
        assert!(rx.try_recv().is_err());
        // A non-admitted/non-explicit route retains its original error path.
        let (out, observation) = HandoffObservation::run::<()>(None, || {}, |_| Err(err.into()));
        assert_eq!(out, Err(err.into()));
        assert!(observation.is_none());
    }

    #[test]
    fn w53_handoff_requested_exit_suppresses_short_play_and_preserves_review() {
        use super::HandoffObservation;
        for (elapsed, requested, expected) in [
            (1, true, None), (1, false, Some(crate::HandoffFailureKind::ImmediateCrash)), (60, false, None),
        ] {
            let (reply, rx) = crate::SteamHandoffReply::channel(41, 9, 477160, 1, || {});
            let mut starts = 0;
            let (out, result) = HandoffObservation::run(Some(reply), || starts += 1, |started| {
                started(); Ok(Some((77u32, 123u64)))
            });
            assert_eq!(starts, 1);
            assert_eq!(out, Ok(Some((77, 123))));
            let mut result = result.unwrap();
            result.elapsed = Some(std::time::Duration::from_secs(elapsed));
            result.finish(41, 9, 477160, requested);
            if requested {
                assert!(matches!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected)));
            } else {
                assert_eq!(rx.try_recv().expect("owned terminal").map(|(kind, _)| kind), expected);
            }
        }
    }

    #[test]
    fn old_waiter_cannot_reopen_a_retired_game_or_overwrite_a_retry() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let old = Arc::new(AtomicBool::new(false));
        let retry = Arc::new(AtomicBool::new(false));
        let post = Receipt::route(7, &old, tx);
        post(Event::GameStarted { app_id: 7 });
        post(Event::Error("late".into()));
        post(Event::GameStarted { app_id: 7 });
        let mut next = || match rx.try_recv().unwrap() {
            (7, LaunchUpdate::Observed(receipt)) => receipt,
            _ => panic!("unexpected waiter message"),
        };
        assert!(matches!(next().take_for(Some(&old)), Some(Event::GameStarted { app_id: 7 })));
        assert!(next().take_for(Some(&retry)).is_none());
        assert!(next().take_for(None).is_none());
    }

    #[test]
    fn closing_the_login_discards_even_a_queued_start() {
        let (tx, rx) = mpsc::unbounded_channel();
        let run = Arc::new(AtomicBool::new(false));
        let post = Receipt::route(7, &run, tx);
        post(Event::GameStarted { app_id: 7 });
        drop(rx);
        post(Event::Error("closed".into()));
        drop(run);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let new_run = Arc::new(AtomicBool::new(false));
        let current = Receipt::route(7, &new_run, tx);
        post(Event::GameStarted { app_id: 7 });
        assert!(rx.try_recv().is_err());
        current(Event::GameStarted { app_id: 7 });
        assert!(matches!(rx.try_recv(), Ok((7, LaunchUpdate::Observed(_)))));
    }

    // Offline: only opaque run tickets enter this replay. Route the accepted
    // terminal through the same publishers as exit_rx, then reduce the public
    // event in State. Never cook a GameStopped event directly for a stale run.
    fn w53_m48o_observe_terminal(
        stage: &mut crate::State,
        ledger: &mut super::super::NativePendingLaunches,
        app: super::AppId,
        pending: Option<crate::LaunchScope>,
        current: Option<&Arc<AtomicBool>>,
        receipt: super::RunUpdate,
    ) -> Vec<Event> {
        use super::super::{native_unverified_terminal, publish_game_stopped};
        use std::sync::atomic::Ordering;
        let observed = receipt.before_window_exit();
        let Some(update) = receipt.take_for(app, current, pending.is_some(), stage.playing) else {
            return Vec::new();
        };
        let mut events = Vec::new();
        let requested = current.is_some_and(|flag| flag.load(Ordering::Acquire));
        if let Some(scope) = pending {
            let admitted = ledger.take_terminal(app, current, scope, Some(scope.turn), true, true);
            if let Some(scope) = admitted {
                native_unverified_terminal(scope, requested, matches!(update, LaunchUpdate::CleanExit),
                    false, observed, |event| events.push(event));
            }
        } else {
            let terminal = match update {
                LaunchUpdate::NativeExited(terminal) => Some(terminal),
                LaunchUpdate::Exited(None) => None,
                _ => panic!("unexpected post-start observer receipt"),
            };
            publish_game_stopped(app, terminal, 7, 9, stage.playing, requested, |event| events.push(event));
        }
        for event in &events { stage.apply(event); }
        events
    }

    #[test]
    fn w53_m48o_late_odin_terminal_cannot_replace_retry_stage() {
        use crate::{LaunchOutcome as O, LaunchPhase as P, LaunchScope, NativeLauncherReason as R};
        use super::{Edge, ExitEvidence, NativeLauncherTerminal, RunUpdate};
        use super::super::NativePendingLaunches;

        const A: u32 = 4_000_000_123;
        const B: u32 = 4_000_000_124;
        let scope = |app_id, turn| LaunchScope { owner: 7, login_epoch: 9, app_id, turn, phase: P::Spawn };
        let begin = |s: &mut crate::State, scope: LaunchScope| {
            s.apply(&Event::LaunchScoped { scope: LaunchScope { phase: P::Prepare, ..scope }, outcome: O::Begun });
            s.apply(&Event::LaunchScoped { scope, outcome: O::Advanced });
            s.apply(&Event::GameLaunching { app_id: scope.app_id });
        };
        let exact = |s: &crate::State, expected: LaunchScope| {
            assert_eq!(s.launch_scope, Some(expected));
            assert_eq!(s.launching, Some(expected.app_id));
            assert_eq!(s.launch_outcome, Some(O::Advanced));
            assert!(s.last_error.is_none());
        };
        let receipt = |run: &Arc<AtomicBool>, edge| RunUpdate { run: Arc::downgrade(run), edge };
        let crash = |app_id| Edge::Stopped(Some(NativeLauncherTerminal { owner: 7, epoch: 9, app_id, reason: R::Signal(9) }));
        let mut stage = crate::State::default();
        stage.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        stage.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        let mut ledger = NativePendingLaunches::default();

        let first = Arc::new(AtomicBool::new(false));
        let first_scope = scope(A, 11);
        begin(&mut stage, first_scope);
        stage.apply(&Event::LaunchScoped { scope: first_scope, outcome: O::Started });
        stage.apply(&Event::GameStarted { app_id: A });
        let second = Arc::new(AtomicBool::new(false));
        let second_scope = scope(B, 12);
        begin(&mut stage, second_scope);
        ledger.bind(second_scope, &second);

        // A genuine terminal may end foreground A; it cannot take B's stage.
        let events = w53_m48o_observe_terminal(&mut stage, &mut ledger, A, None, Some(&first), receipt(&first, crash(A)));
        assert!(matches!(events.as_slice(), [
            Event::NativeLauncherExit { owner: 7, epoch: 9, app_id: A, reason: R::Signal(9) },
            Event::GameStopped { app_id: A },
        ]));
        assert_eq!(stage.playing, None);
        exact(&stage, second_scope);

        // A retired callback while B is pending does not publish a second stop.
        assert!(w53_m48o_observe_terminal(&mut stage, &mut ledger, A, None, None,
            receipt(&first, crash(A))).is_empty());
        exact(&stage, second_scope);

        let events = w53_m48o_observe_terminal(&mut stage, &mut ledger, B, Some(second_scope),
            Some(&second), receipt(&second, Edge::Failed(ExitEvidence::Code(127))));
        assert!(matches!(events.as_slice(), [Event::LaunchScoped { scope, outcome: O::Failed(reason) }]
            if *scope == second_scope && reason.contains("exit code 127")));

        // Return to A. An old launcher failure, clean close, or confirmed game
        // crash from the SAME app is still not from this ticket.
        let third = Arc::new(AtomicBool::new(false));
        let third_scope = scope(A, 13);
        begin(&mut stage, third_scope);
        ledger.bind(third_scope, &third);
        for edge in [Edge::Failed(ExitEvidence::Code(137)), Edge::Clean, crash(A)] {
            assert!(w53_m48o_observe_terminal(&mut stage, &mut ledger, A, Some(third_scope),
                Some(&third), receipt(&first, edge)).is_empty());
            exact(&stage, third_scope);
        }
        // The real CancelLaunch command retires the ledger and publishes the
        // scoped cancellation before the stopped worker's tail arrives.
        third.store(true, std::sync::atomic::Ordering::Release);
        ledger.retire(A);
        stage.apply(&Event::LaunchScoped { scope: third_scope, outcome: O::Cancelled });
        assert!(w53_m48o_observe_terminal(&mut stage, &mut ledger, A, Some(third_scope),
            Some(&third), receipt(&third, Edge::Failed(ExitEvidence::UserStopped))).is_empty());
        assert_eq!(stage.launch_scope, Some(third_scope));
        assert_eq!(stage.launch_outcome, Some(O::Cancelled));
        assert_eq!(stage.launching, None);

        // Cancel A and immediately reopen A with no intervening app change.
        let retry = Arc::new(AtomicBool::new(false));
        let retry_scope = scope(A, 14);
        begin(&mut stage, retry_scope);
        ledger.bind(retry_scope, &retry);
        for (old, edge) in [(&first, crash(A)), (&third, Edge::Failed(ExitEvidence::Code(126))),
            (&third, Edge::Failed(ExitEvidence::UserStopped)), (&third, Edge::Clean)] {
            assert!(w53_m48o_observe_terminal(&mut stage, &mut ledger, A, Some(retry_scope),
                Some(&retry), receipt(old, edge)).is_empty());
            exact(&stage, retry_scope);
        }
        // The valid successor still owns its binding and its diagnostic.
        let events = w53_m48o_observe_terminal(&mut stage, &mut ledger, A, Some(retry_scope),
            Some(&retry), receipt(&retry, Edge::Failed(ExitEvidence::Code(42))));
        assert!(matches!(events.as_slice(), [Event::LaunchScoped { scope, outcome: O::Failed(reason) }]
            if *scope == retry_scope && reason.contains("exit code 42")));
        assert_eq!(stage.launching, None);
        assert!(stage.last_error.is_none());
        assert!(w53_m48o_observe_terminal(&mut stage, &mut ledger, A, Some(retry_scope),
            Some(&retry), receipt(&retry, Edge::Failed(ExitEvidence::Code(42)))).is_empty());
    }

}

#[cfg(test)]
mod integration;
