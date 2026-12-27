//! Metadata-only authorization from the authenticated native game producer.
//!
//! GET_TREE/GET_OUTPUTS/GET_SEATS only reject mismatched candidates. They never
//! produce eligibility: the exact app/client PID and current compositor epoch
//! must also be attested by the private game capture protocol.
use super::{focus, game_capture, ipc};
use crate::bigpicture::system::recording::RecordingScope;
use std::{env, fs, io, os::unix::{fs::MetadataExt, net::UnixStream}, path::{Path, PathBuf},
    sync::{Mutex, OnceLock}, time::{Duration, Instant}};
use tokio::{runtime::Runtime, time::timeout};

const OBSERVE_MS: u64 = 180;
const SAMPLE_MS: u64 = 250;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Availability {
    NoOwnedSession,
    Checking,
    MissingLiveCandidate,
    MissingExclusiveSceneEvidence,
    Eligible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Key { pub(super) owner: u64, pub(super) app: u32, pub(super) launch: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessStamp { pid: u32, parent: u32, born: u64 }

fn process_stamp(pid: u32) -> Option<ProcessStamp> {
    if pid < 2 { return None; }
    let base = format!("/proc/{pid}");
    // SAFETY: geteuid has no arguments.
    if fs::metadata(&base).ok()?.uid() != unsafe { libc::geteuid() } { return None; }
    let raw = fs::read_to_string(format!("{base}/stat")).ok()?;
    let (prefix, tail) = raw.rsplit_once(") ")?;
    if prefix.split_once(" (")?.0.parse::<u32>().ok()? != pid { return None; }
    let fields: Vec<_> = tail.split_ascii_whitespace().collect();
    if matches!(*fields.first()?, "Z" | "X") { return None; }
    Some(ProcessStamp { pid, parent: fields.get(1)?.parse().ok()?,
        born: fields.get(19)?.parse::<u64>().ok().filter(|&n| n != 0)? })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ManagedPeer {
    launcher: ProcessStamp,
    supervisor: ProcessStamp,
    compositor: ProcessStamp,
    socket: String,
    display: PathBuf,
}

impl ManagedPeer {
    pub(super) fn current() -> Option<Self> {
        // No probe/isolated/desktop/foreign compositor is a recording owner.
        if env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
            || env::var("XDG_SESSION_TYPE").as_deref() != Ok("wayland")
            || env::var("XDG_CURRENT_DESKTOP").as_deref() != Ok("sway")
            || env::var_os("AURORA_WAYLAND_PROBE").is_some()
            || env::var_os("AURORA_ISOLATED_PROBE").is_some()
            || env::var_os("WAYLAND_SOCKET").is_some()
            || env::var_os("WAYLAND_DISPLAY").is_none_or(|v| v.is_empty())
        { return None; }
        let socket = env::var("SWAYSOCK").ok()?;
        if !Path::new(&socket).is_absolute() { return None; }
        let launcher = process_stamp(std::process::id())?;
        let compositor = process_stamp(env::var("AURORA_SWAY_PID").ok()?.parse().ok()?)?;
        let supervisor = process_stamp(launcher.parent)?;
        // Supervisor spawns both the Sway child and the direct client.
        if compositor.pid == launcher.pid || compositor.pid == supervisor.pid
            || compositor.parent != supervisor.pid || supervisor.born > compositor.born
            || supervisor.born > launcher.born
        { return None; }
        let name = env::var("WAYLAND_DISPLAY").ok()?;
        if !name.starts_with("wayland-") || name.contains('/') { return None; }
        let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?);
        if !runtime.is_absolute() || fs::metadata(&runtime).ok()?.uid() != unsafe { libc::geteuid() } {
            return None;
        }
        let display = runtime.join(name);
        Some(Self { launcher, supervisor, compositor, socket, display })
    }
    pub(super) async fn connect_display(&self) -> Option<UnixStream> {
        let stream = timeout(Duration::from_millis(OBSERVE_MS),
            tokio::net::UnixStream::connect(&self.display)).await.ok()?.ok()?;
        let cred = stream.peer_cred().ok()?;
        if cred.pid() != Some(self.compositor.pid as i32)
            || cred.uid() != unsafe { libc::geteuid() }
            || Self::current().as_ref() != Some(self) { return None; }
        let socket = stream.into_std().ok()?;
        socket.set_nonblocking(false).ok()?;
        Some(socket)
    }
}

pub(super) async fn inspect(key: Key, peer: &ManagedPeer) -> Option<focus::RecordingCandidate> {
    if ManagedPeer::current().as_ref() != Some(peer) { return None; }
    timeout(Duration::from_millis(OBSERVE_MS), async {
        let mut socket = ipc::recording_candidate_connection(&peer.socket, peer.compositor.pid).await.ok()?;
        let candidate = |(tree, outputs, seats): (serde_json::Value, serde_json::Value, serde_json::Value)| {
            focus::recording_candidate(&tree, &outputs, &seats, peer.launcher.pid, key.app,
                |pid| focus::process(pid, peer.launcher.pid))
        };
        let first = candidate(ipc::recording_candidate_snapshot(&mut socket).await.ok()?)?;
        let second = candidate(ipc::recording_candidate_snapshot(&mut socket).await.ok()?)?;
        (first == second && ManagedPeer::current().as_ref()==Some(peer)).then_some(first)
    }).await.ok().flatten()
}

struct Observer {
    key: Option<Key>,
    worker: Option<game_capture::Worker>,
    next: Instant,
    status: Availability,
}
impl Observer {
    fn new() -> Self {
        Self { key: None, worker: None, next: Instant::now(), status: Availability::NoOwnedSession }
    }
    fn revoke(&mut self) {
        // Drop immediately cancels the worker's shared one-way lease, including
        // any consumer on another thread. Never hold a UI lock across I/O.
        self.worker = None;
        self.key = None;
        self.next = Instant::now();
        self.status = Availability::NoOwnedSession;
    }
}
fn observer() -> &'static Mutex<Observer> {
    static STATE: OnceLock<Mutex<Observer>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(Observer::new()))
}

/// Called before any root draw/input which can change ownership. The returned
/// scope is metadata, not permission to request pixels. A retired worker
/// forces at least one None sample before any new observation can be returned,
/// even when the UI account/app/launch tuple has not changed.
pub(crate) fn poll(owner: u64, app_id: u32, playing_revision: u64,
    uncovered: bool, _: &Runtime) -> Option<RecordingScope> {
    let Ok(mut state) = observer().lock() else { return None };
    if !uncovered || owner == 0 || app_id == 0 || playing_revision == 0 {
        state.revoke(); return None;
    }
    let key = Key { owner, app: app_id, launch: playing_revision };
    if state.key != Some(key) {
        state.revoke();
        state.key = Some(key);
    }
    if let Some(worker) = &state.worker {
        if !worker.live() {
            state.worker = None;
            state.next = Instant::now() + Duration::from_millis(SAMPLE_MS);
            state.status = Availability::MissingExclusiveSceneEvidence;
            return None;
        }
        worker.touch();
        let observed = worker.scope();
        state.status = if observed.is_some() { Availability::Eligible } else { Availability::Checking };
        return observed;
    }
    if Instant::now() >= state.next {
        state.next = Instant::now() + Duration::from_millis(SAMPLE_MS);
        match game_capture::Worker::spawn(key) {
            Ok(worker) => { state.worker = Some(worker); state.status = Availability::Checking; }
            Err(_) => state.status = Availability::MissingLiveCandidate,
        }
    }
    None
}

pub(super) fn open(scope: &RecordingScope) -> io::Result<game_capture::GameFrames> {
    let state = observer().lock().map_err(|_| io::Error::other("recording unavailable"))?;
    state.worker.as_ref().ok_or_else(|| io::Error::other("recording unavailable"))?.open(scope)
}

pub(crate) fn unavailable_reason() -> &'static str {
    match availability() {
        Availability::NoOwnedSession => i18n::t!("Recording requires the active game and exclusive output"),
        Availability::Checking => i18n::t!("Checking recording availability…"),
        Availability::MissingLiveCandidate => i18n::t!("Game output unavailable"),
        Availability::MissingExclusiveSceneEvidence => i18n::t!("Game-only output could not be verified"),
        Availability::Eligible => i18n::t!("Recording requires confirmation of the currently running game and exclusive output"),
    }
}

/// Exposes a short capability reason; never exposes process or content data.
pub(crate) fn availability() -> Availability {
    observer().lock().map_or(Availability::NoOwnedSession, |state| state.status)
}

// No process/device I/O in these tests. Fixture candidate is synthetic and
// intentionally cannot become an exclusive capture grant.
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn fixture() -> (serde_json::Value, serde_json::Value, serde_json::Value) {
        let rect = json!({"x":0,"y":0,"width":1920,"height":1080});
        let node = json!({"id":42,"pid":20,"type":"con","shell":"xdg_shell","app_id":"steam_app_7",
            "fullscreen_mode":1,"visible":true,"focused":true,"rect":rect.clone(),
            "geometry":rect.clone(),"nodes":[],"floating_nodes":[]});
        let tree = json!({"nodes":[{"type":"output","name":"DSI-1","nodes":[
            {"id":5,"type":"workspace","nodes":[node]}]}]});
        let outputs = json!([{"name":"DSI-1","active":true,"power":true,"rect":rect,
            "current_mode":{"width":1920,"height":1080}}]);
        (tree,outputs,json!([{"name":"seat0","focus":42}]))
    }
    #[test]
    fn candidate_requires_same_owned_native_window_and_unique_powered_output() {
        let (tree,outputs,seats) = fixture();
        let process = |pid| (pid==20).then(|| focus::Process::test_game("user.slice/app-aurora-game7-10.scope",55));
        let candidate = focus::recording_candidate(&tree,&outputs,&seats,10,7,process).unwrap();
        assert_eq!(candidate.started,55);
        assert_eq!(candidate.output,"DSI-1");
        assert!(focus::recording_candidate(&tree,&outputs,&seats,11,7,process).is_none());
        assert!(focus::recording_candidate(&tree,&outputs,&seats,10,8,process).is_none());
        let mut other = outputs.clone();
        other.as_array_mut().unwrap().push(outputs[0].clone());
        assert!(focus::recording_candidate(&tree,&other,&seats,10,7,process).is_none());
        let mut historic = outputs.clone(); historic[0]["aurora_before_menu"]=json!({"version":1,"frames":120,"direct":120});
        assert!(focus::recording_candidate(&tree,&historic,&seats,10,7,process).is_none());
        let mut competing = tree.clone();
        competing["nodes"][0]["nodes"][0]["nodes"].as_array_mut().unwrap()
            .push(json!({"id":44,"pid":99,"visible":true,"shell":"xdg_shell"}));
        assert!(focus::recording_candidate(&competing,&outputs,&seats,10,7,process).is_none());
        let mut no_power = outputs.clone(); no_power[0]["power"]=json!(null);
        assert!(focus::recording_candidate(&tree,&no_power,&seats,10,7,process).is_none());
        assert!(focus::recording_candidate(&tree,&outputs,&json!([{"focus":43}]),10,7,process).is_none());
    }
    #[test]
    fn revocation_retires_key_and_old_async_receiver() {
        let mut state = Observer::new();
        state.key=Some(Key{owner:17,app:7,launch:9});
        state.status=Availability::MissingExclusiveSceneEvidence;
        state.revoke();
        assert!(state.key.is_none()); assert!(state.worker.is_none());
        assert_eq!(state.status,Availability::NoOwnedSession);
    }
}
