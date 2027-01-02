//! Metadata-only authorization from the authenticated native game producer.
//!
//! GET_TREE/GET_OUTPUTS/GET_SEATS only reject mismatched candidates. They never
//! produce eligibility: the exact app/client PID and current compositor epoch
//! must also be attested by the private game capture protocol.
use super::{focus, game_capture, ipc};
use crate::bigpicture::system::{
    recording::RecordingScope,
    recording_audio::{GamePlaybackOwner, PlaybackProcess, RecordingAudioIntent},
};
use std::{env, fs, io, os::unix::{fs::MetadataExt, net::UnixStream}, path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock}, time::{Duration, Instant}};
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
    parse_process_stamp(pid, &fs::read_to_string(format!("{base}/stat")).ok()?)
}

fn parse_process_stamp(pid: u32, raw: &str) -> Option<ProcessStamp> {
    let (prefix, tail) = raw.rsplit_once(") ")?;
    if prefix.split_once(" (")?.0.parse::<u32>().ok()? != pid { return None; }
    let fields: Vec<_> = tail.split_ascii_whitespace().collect();
    if matches!(*fields.first()?, "Z" | "X" | "x") { return None; }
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

// These are Sway logical coordinates, not buffer pixels. Never use them to
// index or crop the private captured texture. Bind the actual coordinate space
// to the capture observation so equal physical modes cannot conceal a moved,
// rescaled, rotated or reconfigured source.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ObservedRect {
    x: i32, y: i32, width: u32, height: u32,
}
impl ObservedRect {
    fn parse(value: &serde_json::Value) -> Option<Self> {
        let r = Self {
            x:i32::try_from(value["x"].as_i64()?).ok()?,
            y:i32::try_from(value["y"].as_i64()?).ok()?,
            width:u32::try_from(value["width"].as_u64()?).ok()?,
            height:u32::try_from(value["height"].as_u64()?).ok()?,
        };
        // Signed layout origins may be negative; independently bound extent.
        (r.width > 0 && r.height > 0
            && i32::try_from(i64::from(r.x)+i64::from(r.width)).is_ok()
            && i32::try_from(i64::from(r.y)+i64::from(r.height)).is_ok()).then_some(r)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GeometryWitness {
    output_id:u64,
    output_ipc_id:Option<u64>,
    output_rect:ObservedRect,
    output_mode_px:(u32,u32),
    output_scale_bits:u64,
    output_transform:String,
    container_rect:ObservedRect,
    window_rect:ObservedRect,
    natural_geometry:ObservedRect,
}
impl GeometryWitness {
    fn from_scene(tree:&serde_json::Value, outputs:&serde_json::Value,
        scene:&focus::RecordingCandidate) -> Option<Self> {
        use serde_json::Value;
        let mut matches = outputs.as_array()?.iter()
            .filter(|out| out["name"].as_str()==Some(scene.output.as_str()));
        let output = matches.next()?;
        if matches.next().is_some() || output["active"] != true || output["power"] != true {
            return None;
        }
        let output_rect = ObservedRect::parse(&output["rect"])?;
        // Fractional scaling can give different physical modes the same
        // rounded logical rectangle. Geometry tracks the physical raster.
        // RecordingCandidate separately invalidates the lease on refresh changes.
        let (mode_width,mode_height,_) = super::feedback::current_mode_fields(output)?;
        let scale = output["scale"].as_f64()?;
        if !scale.is_finite() || scale <= 0.0 { return None; }
        let transform = output["transform"].as_str()?;
        if !matches!(transform, "normal" | "90" | "180" | "270" | "flipped" | "flipped-90" | "flipped-180" | "flipped-270") {
            return None;
        }
        fn walk<'a>(node:&'a Value, scene:&focus::RecordingCandidate,
            output:Option<&'a Value>, located:&mut Vec<(&'a Value,&'a Value)>) {
            let output = if node["type"]=="output" { Some(node) } else { output };
            if node["id"].as_u64()==Some(scene.view.id)
                && node["pid"].as_u64()==Some(u64::from(scene.view.pid))
                && let Some(output)=output { located.push((output,node)); }
            for name in ["nodes","floating_nodes"] {
                for child in node[name].as_array().into_iter().flatten() { walk(child,scene,output,located); }
            }
        }
        let mut located=Vec::new();
        walk(tree,scene,None,&mut located);
        let [(tree_output,node)] = located.as_slice() else { return None; };
        if tree_output["name"].as_str()!=Some(scene.output.as_str())
            || ObservedRect::parse(&tree_output["rect"])? != output_rect
            || node["focused"] != true || node["visible"] != true { return None; }
        let container_rect=ObservedRect::parse(&node["rect"])?;
        if container_rect!=output_rect { return None; }
        let output_id=tree_output["id"].as_u64().filter(|&id| id>0)?;
        // GET_TREE and GET_OUTPUTS are separate IPC replies. A hotplug can
        // recreate the same connector name and geometry between them. When
        // GET_OUTPUTS exposes the output node ID, insist on the same identity.
        // Preserve the older schema that omits it, never treat invalid IDs as absent.
        let output_ipc_id=match output.get("id") {
            Some(value)=>Some(value.as_u64().filter(|&id| id>0 && id==output_id)?),
            None=>None,
        };
        Some(Self {
            output_id,output_ipc_id,
            output_rect,output_mode_px:(mode_width,mode_height),output_scale_bits:scale.to_bits(),output_transform:transform.to_owned(),
            container_rect,window_rect:ObservedRect::parse(&node["window_rect"])?,
            natural_geometry:ObservedRect::parse(&node["geometry"])?,
        })
    }

    #[cfg(test)]
    pub(super) fn synthetic() -> Self {
        let rect=ObservedRect { x:0,y:0,width:640,height:480 };
        Self { output_id:1,output_ipc_id:None,output_rect:rect.clone(),output_mode_px:(640,480),output_scale_bits:1.0f64.to_bits(),output_transform:"normal".into(),
            container_rect:rect.clone(),window_rect:rect.clone(),natural_geometry:rect }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct VerifiedCandidate {
    pub(super) scene: focus::RecordingCandidate,
    pub(super) playback_owner: GamePlaybackOwner,
    // Other native controllers use this observer for process/cgroup admission,
    // not capture-coordinate authorization. Do not change their lease contract.
    pub(super) geometry: Option<GeometryWitness>,
}

fn playback_owner(scene: &focus::RecordingCandidate, launcher: ProcessStamp, app: u32) -> Option<GamePlaybackOwner> {
    let pid = scene.view.pid;
    if pid == launcher.pid || process_stamp(launcher.pid)? != launcher { return None; }
    let process = PlaybackProcess::observe(pid).ok()?;
    let stamp = || parse_process_stamp(pid, &process.stat().ok()?);
    let initial = stamp()?;
    if initial.born != scene.started || initial.born < launcher.born { return None; }
    let file = process.cgroup().ok()?;
    let group = focus::recording_cgroup(&file, app, launcher.pid)?;
    if stamp()? != initial || process_stamp(launcher.pid)? != launcher { return None; }
    GamePlaybackOwner::from_observed(process, scene.started, group.to_owned()).ok()
}

pub(super) async fn inspect(key: Key, peer: &ManagedPeer) -> Option<VerifiedCandidate> {
    inspect_with_geometry(key,peer,false).await
}

pub(super) async fn inspect_capture(key: Key, peer: &ManagedPeer) -> Option<VerifiedCandidate> {
    inspect_with_geometry(key,peer,true).await
}

async fn inspect_with_geometry(key: Key, peer: &ManagedPeer, capture:bool) -> Option<VerifiedCandidate> {
    if ManagedPeer::current().as_ref() != Some(peer) { return None; }
    timeout(Duration::from_millis(OBSERVE_MS), async {
        let mut socket = ipc::recording_candidate_connection(&peer.socket, peer.compositor.pid).await.ok()?;
        let candidate = |(tree, outputs, seats): (serde_json::Value, serde_json::Value, serde_json::Value)| {
            let scene = focus::recording_candidate(&tree, &outputs, &seats, peer.launcher.pid, key.app,
                |pid| focus::process(pid, peer.launcher.pid))?;
            let playback_owner = playback_owner(&scene, peer.launcher, key.app)?;
            let geometry=if capture { Some(GeometryWitness::from_scene(&tree,&outputs,&scene)?) } else { None };
            Some(VerifiedCandidate { scene, playback_owner, geometry })
        };
        let first = candidate(ipc::recording_candidate_snapshot(&mut socket).await.ok()?)?;
        let second = candidate(ipc::recording_candidate_snapshot(&mut socket).await.ok()?)?;
        (first == second && ManagedPeer::current().as_ref()==Some(peer)).then_some(first)
    }).await.ok().flatten()
}

/// The UI launch revision is not a native process incarnation: a title may
/// restart or replace its foreground client before a lifecycle event arrives.
/// Keep metadata across ordinary cover, but never let an old consent follow
/// another process with the same public recording scope.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct NativeOwner { pub(super) pid: u32, pub(super) born: u64 }

#[derive(Clone, Debug, PartialEq, Eq)]
struct OwnerWitness { key: Key, scope: RecordingScope, owner: NativeOwner }

#[derive(Default)]
struct OwnerContinuity {
    current: Option<OwnerWitness>,
    boundary_pending: bool,
}

impl OwnerContinuity {
    fn observe(&mut self, witness: OwnerWitness) -> bool {
        if self.current.as_ref().is_some_and(|old|
            old.key == witness.key && old.owner != witness.owner)
        {
            self.boundary_pending = true;
        }
        self.current = Some(witness);
        !self.boundary_pending
    }

    fn allows(&self, scope: &RecordingScope) -> bool {
        !self.boundary_pending && self.current.as_ref().is_some_and(|w| &w.scope == scope)
    }

    // Do not apply a late process observation to a new witness.
    fn validate_snapshot(&mut self, witness: &OwnerWitness, stamp: Option<ProcessStamp>) -> bool {
        if self.current.as_ref() != Some(witness) || !self.allows(&witness.scope) {
            return false;
        }
        let alive = stamp.is_some_and(|s| s.pid == witness.owner.pid && s.born == witness.owner.born);
        if !alive { self.boundary_pending = true; }
        alive
    }

    fn acknowledge(&mut self) -> bool {
        std::mem::take(&mut self.boundary_pending)
    }
}

struct Observer {
    key: Option<Key>,
    worker: Option<game_capture::Worker>,
    next: Instant,
    status: Availability,
    owners: OwnerContinuity,
}
impl Observer {
    fn new() -> Self {
        Self { key: None, worker: None, next: Instant::now(), status: Availability::NoOwnedSession, owners: OwnerContinuity::default() }
    }
    fn switch_key(&mut self, key: Key) {
        if self.key != Some(key) {
            if let Some(worker) = &self.worker { worker.lose_source(); }
            self.revoke();
            // A cover can keep its own native owner witness, but an explicit
            // different game/launch/account cannot borrow it while the new
            // worker is still checking. Keep any previous ROOT boundary latched.
            if self.owners.current.as_ref().is_some_and(|w| w.key != key) {
                self.owners.current = None;
            }
            self.key = Some(key);
        }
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
    state.switch_key(key);
    if let Some(worker) = &state.worker {
        if !worker.live() {
            state.worker = None;
            state.next = Instant::now() + Duration::from_millis(SAMPLE_MS);
            state.status = Availability::MissingExclusiveSceneEvidence;
            return None;
        }
        worker.touch();
        let observed = worker.scope_and_owner();
        if let Some((scope, owner)) = observed {
            if state.owners.observe(OwnerWitness { key, scope: scope.clone(), owner }) {
                state.status = Availability::Eligible;
                return Some(scope);
            }
        }
        state.status = Availability::Checking;
        return None;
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

/// A cover may retain a sealed tail only while its original PID and birth
/// are still alive. Copy the witness before /proc I/O, then validate it again
/// under the observer lock. Missing proof never becomes capture authority.
pub(crate) fn native_owner_current(scope: &RecordingScope) -> bool {
    let witness = {
        let Ok(state) = observer().lock() else { return false; };
        if !state.owners.allows(scope) { return false; }
        state.owners.current.clone()
    };
    let Some(witness) = witness else { return false; };
    let stamp = process_stamp(witness.owner.pid);
    let Ok(mut state) = observer().lock() else { return false; };
    let valid = state.owners.validate_snapshot(&witness, stamp);
    if !valid && state.owners.boundary_pending {
        state.revoke();
    }
    valid
}

/// Only ROOT may clear this fence, after revoking the old UI and ring grants.
/// The observer itself cannot authorize a new recording.
pub(crate) fn native_owner_boundary_pending() -> bool {
    observer().lock().map_or(true, |state| state.owners.boundary_pending)
}

pub(crate) fn acknowledge_native_owner_boundary() {
    if let Ok(mut state) = observer().lock() { state.owners.acknowledge(); }
}

// A real managed resolution configure may change the private source dimensions
// before the next periodic IPC observation. Retire the same authenticated
// capture lease before submitting it; never transfer approval to a new size.
pub(super) fn fence_resolution_change(key:Key,pid:u32,birth:u64) {
    let Ok(mut state)=observer().lock() else { return; };
    if state.key!=Some(key) { return; }
    if state.worker.as_ref().is_some_and(|worker|worker.cancel_for_resolution_change(pid,birth)) {
        // Keep the canceled worker until poll observes a None; approval cannot
        // skip this fence even if the owner/app/launch tuple is unchanged.
        state.status=Availability::MissingExclusiveSceneEvidence;
    }
}

pub(super) fn open(scope: &RecordingScope) -> io::Result<game_capture::GameFrames> {
    let state = observer().lock().map_err(|_| io::Error::other("recording unavailable"))?;
    if !state.owners.allows(scope) { return Err(io::Error::other("recording owner changed")); }
    state.worker.as_ref().ok_or_else(|| io::Error::other("recording unavailable"))?.open(scope)
}

/// Shares the exact observer lock with recording claims and audio reservations.
/// The caller still needs a separately confirmed, revocable screenshot grant.
pub(super) fn open_snapshot(scope: &RecordingScope) -> io::Result<game_capture::GameSnapshot> {
    let state = observer().lock().map_err(|_| io::Error::other("game screenshot unavailable"))?;
    if !state.owners.allows(scope) { return Err(io::Error::other("game screenshot owner changed")); }
    state.worker.as_ref().ok_or_else(|| io::Error::other("game screenshot unavailable"))?.open_snapshot(scope)
}

/// Call at the user's explicit game-audio confirmation, while this exact
/// observed recording scope is current. The host's gate is revocation-only,
/// cheap and nonblocking; no PipeWire probe or capture is run here.
pub(crate) fn begin_game_audio_intent(
    scope: &RecordingScope,
    explicitly_allowed: bool,
    still_allowed: Arc<dyn Fn() -> bool + Send + Sync>,
    manual_pcm:Arc<crate::bigpicture::system::recording_audio::ManualPcmFence>,
) -> io::Result<RecordingAudioIntent> {
    if !explicitly_allowed || !still_allowed() {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "game audio requires current confirmation"));
    }
    let state = observer().lock().map_err(|_| io::Error::other("recording unavailable"))?;
    if !state.owners.allows(scope) { return Err(io::Error::other("recording owner changed")); }
    state.worker.as_ref().ok_or_else(|| io::Error::other("recording unavailable"))?
        .begin_audio_intent_with_fence(scope,still_allowed,Some(manual_pcm))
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
        let tree = json!({"nodes":[{"type":"output","name":"DSI-1","rect":rect.clone(),"nodes":[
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
    fn w53_recording_candidate_rejects_pidless_and_sticky_auxiliary_windows() {
        let (base, outputs, seats) = fixture();
        let candidate = |tree: &serde_json::Value| {
            focus::recording_candidate(tree, &outputs, &seats, 10, 7, |pid| {
                (pid == 20).then(|| focus::Process::test_game("user.slice/app-aurora-game7-10.scope", 55))
            })
        };
        let expected = candidate(&base).expect("exclusive native game");
        for (here, node, accept) in [
            (true, json!({"id":91,"type":"floating_con","pid":null,"shell":"xwayland","visible":true}), false),
            (true, json!({"id":92,"type":"con","window":51}), false),
            (true, json!({"id":42,"type":"con","shell":{}}), false), // not the target, even if IPC ID aliases it
            (false, json!({"id":93,"pid":99,"sticky":true,"visible":true}), false),
            (false, json!({"id":94,"shell":"xdg_shell","fullscreen_mode":2,"visible":true}), false),
            (false, json!({"id":95,"window":52,"sticky":false,"visible":false}), true),
            (false, json!({"id":96,"shell":"xwayland","sticky":false,"visible":true}), true),
            (true, json!({"id":97,"type":"con","pid":null,"window":null,"shell":null}), true),
        ] {
            let mut tree = base.clone();
            let workspaces = tree["nodes"][0]["nodes"].as_array_mut().unwrap();
            if here {
                workspaces[0]["floating_nodes"] = json!([node]);
            } else {
                workspaces.push(json!({"id":6,"type":"workspace","floating_nodes":[node]}));
            }
            assert_eq!(candidate(&tree).as_ref(), accept.then_some(&expected), "auxiliary {node}");
        }
    }

    #[test]
    fn w41_capture_geometry_tracks_absolute_output_and_relative_source_without_using_pixels() {
        let (mut tree,mut outputs,seats)=fixture();
        tree["nodes"][0]["id"]=json!(1);
        let node=&mut tree["nodes"][0]["nodes"][0]["nodes"][0];
        node["window_rect"]=json!({"x":0,"y":0,"width":1920,"height":1080});
        outputs[0]["scale"]=json!(1.0); outputs[0]["transform"]=json!("normal");
        let observe=|tree:&serde_json::Value,outputs:&serde_json::Value| {
            let candidate=focus::recording_candidate(tree,outputs,&seats,10,7,
                |pid|(pid==20).then(||focus::Process::test_game("user.slice/app-aurora-game7-10.scope",55)))?;
            GeometryWitness::from_scene(tree,outputs,&candidate).map(|g|(candidate,g))
        };
        let (base,witness)=observe(&tree,&outputs).unwrap();
        assert_eq!(base.mode,(1920,1080,None));
        let mut scaled=outputs.clone(); scaled[0]["scale"]=json!(1.5);
        let (same,changed)=observe(&tree,&scaled).unwrap();
        assert_eq!(base,same); assert_ne!(witness,changed);
        let mut physical=scaled.clone();
        physical[0]["current_mode"]=json!({"width":2880,"height":1620,"refresh":60000});
        // Only the mode may change in the candidate. Keep the exact window,
        // process birth, connector and workspace checks in every comparison.
        let with_mode=|mode| focus::RecordingCandidate { mode, ..base.clone() };
        let (physical_scene,mode)=observe(&tree,&physical).unwrap();
        assert_eq!(physical_scene,with_mode((2880,1620,Some(60000))));
        assert_ne!(base,physical_scene);
        assert_eq!(changed.output_rect,mode.output_rect);
        assert_ne!(changed,mode);
        assert_eq!(mode.output_mode_px,(2880,1620));
        physical[0]["current_mode"]["width"]=json!(2881);
        let (resized_scene,resized_mode)=observe(&tree,&physical).unwrap();
        assert_eq!(resized_scene,with_mode((2881,1620,Some(60000))));
        assert_ne!(physical_scene,resized_scene);
        assert_eq!(resized_mode.output_mode_px,(2881,1620));
        assert_eq!(mode.output_rect,resized_mode.output_rect);
        assert_ne!(mode,resized_mode);
        physical[0]["current_mode"]["refresh"]=json!(120000);
        let (refreshed_scene,refreshed_mode)=observe(&tree,&physical).unwrap();
        assert_eq!(refreshed_scene,with_mode((2881,1620,Some(120000))));
        assert_ne!(resized_scene,refreshed_scene);
        assert_eq!(resized_mode,refreshed_mode);
        for bad in [json!(null),json!(0),json!(-1),json!(16385),json!("1620")] {
            physical[0]["current_mode"]["height"]=bad;
            assert!(observe(&tree,&physical).is_none());
        }
        physical[0]["current_mode"]=json!(null);
        assert!(observe(&tree,&physical).is_none());
        let mut rotated=outputs.clone();rotated[0]["transform"]=json!("90");
        assert_ne!(witness,observe(&tree,&rotated).unwrap().1);
        let mut moved_tree=tree.clone();let mut moved_output=outputs.clone();
        moved_output[0]["rect"]["x"]=json!(-1920);
        moved_tree["nodes"][0]["rect"]=moved_output[0]["rect"].clone();
        moved_tree["nodes"][0]["nodes"][0]["nodes"][0]["rect"]=moved_output[0]["rect"].clone();
        let (same,moved)=observe(&moved_tree,&moved_output).unwrap();
        assert_eq!(base,same); assert_ne!(witness,moved);assert_eq!(moved.output_rect.x,-1920);
        let mut resized=tree.clone();
        resized["nodes"][0]["nodes"][0]["nodes"][0]["window_rect"]["width"]=json!(1280);
        resized["nodes"][0]["nodes"][0]["nodes"][0]["geometry"]["width"]=json!(1280);
        assert_ne!(witness,observe(&resized,&outputs).unwrap().1);
        let mut foreign=tree.clone();foreign["nodes"][0]["id"]=json!(2);
        assert_ne!(witness,observe(&foreign,&outputs).unwrap().1);
        let mut incomplete=outputs.clone();incomplete[0]["scale"]=json!(null);
        assert!(observe(&tree,&incomplete).is_none());
        let mut inconsistent=tree.clone();inconsistent["nodes"][0]["rect"]["x"]=json!(2);
        assert!(observe(&inconsistent,&outputs).is_none());
    }

    #[test]
    fn w52_m27e_capture_geometry_rejects_same_name_cross_snapshot_output_incarnation() {
        let (mut tree, mut outputs, seats) = fixture();
        tree["nodes"][0]["id"] = json!(11);
        tree["nodes"][0]["nodes"][0]["nodes"][0]["window_rect"] =
            json!({"x":0,"y":0,"width":1920,"height":1080});
        outputs[0]["scale"] = json!(1.0);
        outputs[0]["transform"] = json!("normal");
        outputs[0]["id"] = json!(11);
        let observe = |tree:&serde_json::Value, outputs:&serde_json::Value| {
            let candidate = focus::recording_candidate(tree, outputs, &seats, 10, 7,
                |pid| (pid==20).then(||focus::Process::test_game("user.slice/app-aurora-game7-10.scope",55)))?;
            GeometryWitness::from_scene(tree, outputs, &candidate)
        };
        let first = observe(&tree, &outputs).unwrap();
        assert_eq!(first.output_ipc_id, Some(11));
        let mut resized = outputs.clone();
        resized[0]["id"] = json!(12);
        assert!(observe(&tree, &resized).is_none()); // same name/mode/rect, stale tree
        tree["nodes"][0]["id"] = json!(12);
        assert_ne!(first, observe(&tree, &resized).unwrap());
        for bad in [json!(null), json!(0), json!("12"), json!(13)] {
            resized[0]["id"] = bad;
            assert!(observe(&tree, &resized).is_none());
        }
        // A legacy reply genuinely missing the optional field can still
        // establish a witness, but cannot renew the prior complete one.
        resized[0].as_object_mut().unwrap().remove("id");
        assert_ne!(first, observe(&tree, &resized).unwrap());
    }

    #[test]
    fn w13_candidate_rejects_duplicate_id_and_retains_full_owned_cgroup() {
        let (mut tree, outputs, seats) = fixture();
        let moved = json!({"id":42,"pid":20,"visible":false,"shell":"xdg_shell"});
        tree["nodes"][0]["nodes"].as_array_mut().unwrap()
            .push(json!({"id":6,"type":"workspace","nodes":[moved]}));
        let process = |pid| (pid == 20)
            .then(|| focus::Process::test_game("user.slice/app-aurora-game7-10.scope", 55));
        assert!(focus::recording_candidate(&tree, &outputs, &seats, 10, 7, process).is_none());
        let path = "/user.slice/app-aurora-game7-10.scope/nested/game";
        assert_eq!(focus::recording_cgroup(&format!("0::{path}"), 7, 10), Some(path));
        for invalid in ["0::/", "0::/other/app-aurora-game7-11.scope", "0::/user.slice/app-aurora-game9-10.scope",
            "0::/app-aurora-game7-10.scope//nested", "0::/app-aurora-game7-10.scope\n0::/elsewhere"]
        { assert!(focus::recording_cgroup(invalid, 7, 10).is_none()); }
    }

    #[test]
    fn w37_recording_scope_process_stamp_distinguishes_same_pid_generations() {
        let raw = |state, born| format!("20 (synthetic ) game) {state} 10 {} {born}", vec!["1"; 17].join(" "));
        let first = parse_process_stamp(20, &raw("S", 55)).unwrap();
        assert_eq!(first, ProcessStamp { pid: 20, parent: 10, born: 55 });
        assert_ne!(parse_process_stamp(20, &raw("S", 56)), Some(first));
        assert!(parse_process_stamp(21, &raw("S", 55)).is_none());
        for state in ["Z", "X", "x"] {
            assert!(parse_process_stamp(20, &raw(state, 55)).is_none());
        }
    }

    #[test]
    fn m43j_same_app_replacement_fences_native_recording_owner_until_root_revokes() {
        let key = Key { owner: 17, app: 7, launch: 9 };
        let scope = RecordingScope { account: 17, app_id: 7, session: 9, output: "DSI-1".into() };
        let witness = |key, pid, born| OwnerWitness {
            key, scope: scope.clone(), owner: NativeOwner { pid, born },
        };
        for (pid, born) in [(21, 56), (20, 56), (21, 55)] {
            let mut continuity = OwnerContinuity::default();
            assert!(continuity.observe(witness(key, 20, 55)));
            // Normal short cover does not acquire authority or change process.
            assert!(continuity.allows(&scope));
            assert!(continuity.observe(witness(key, 20, 55)));
            // Same app, launch revision, output; only native process changes.
            assert!(!continuity.observe(witness(key, pid, born)));
            assert!(!continuity.allows(&scope));
            assert!(!continuity.observe(witness(key, pid, born)));
            assert!(continuity.acknowledge()); // old ROOT grant retired
            assert!(!continuity.acknowledge());
            assert!(continuity.observe(witness(key, pid, born)));
        }
        let mut continuity = OwnerContinuity::default();
        assert!(continuity.observe(witness(key, 20, 55)));
        let changed = Key { launch: 10, ..key };
        let next_scope = RecordingScope { session: 10, ..scope.clone() };
        assert!(continuity.observe(OwnerWitness {
            key: changed, scope: next_scope.clone(), owner: NativeOwner { pid: 20, born: 56 },
        }));
        assert!(!continuity.allows(&scope));
        assert!(continuity.allows(&next_scope));
    }

    #[test]
    fn m43j_cover_close_and_late_owner_observation_never_reauthorize_another_process() {
        let key = Key { owner: 17, app: 7, launch: 9 };
        let scope = RecordingScope { account: 17, app_id: 7, session: 9, output: "DSI-1".into() };
        let old = OwnerWitness { key, scope: scope.clone(), owner: NativeOwner { pid: 20, born: 55 } };
        let replacement = OwnerWitness { owner: NativeOwner { pid: 20, born: 56 }, ..old.clone() };
        let stamp = |pid, born| ProcessStamp { pid, parent: 10, born };

        for invalid in [None, Some(stamp(20, 56)), Some(stamp(21, 55))] {
            let mut continuity = OwnerContinuity::default();
            assert!(continuity.observe(old.clone()));
            assert!(continuity.validate_snapshot(&old, Some(stamp(20, 55))));
            assert!(!continuity.validate_snapshot(&old, invalid));
            assert!(!continuity.allows(&scope));
            assert!(!continuity.validate_snapshot(&old, Some(stamp(20, 55)))); // late old evidence
            assert!(!continuity.observe(replacement.clone()));
            assert!(continuity.acknowledge());
            assert!(!continuity.validate_snapshot(&old, Some(stamp(20, 55))));
            assert!(continuity.validate_snapshot(&replacement, Some(stamp(20, 56))));
        }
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

    #[test]
    fn m51a_game_switch_retires_old_owner_before_new_worker_observes() {
        let key = Key { owner: 17, app: 7, launch: 9 };
        let scope = RecordingScope { account: 17, app_id: 7, session: 9, output: "DSI-1".into() };
        let old = OwnerWitness { key, scope: scope.clone(), owner: NativeOwner { pid: 20, born: 55 } };
        let stamp = Some(ProcessStamp { pid: 20, parent: 10, born: 55 });
        for next in [Key{app:8,..key}, Key{launch:10,..key}, Key{owner:18,..key}] {
            let mut state = Observer::new();
            state.key = Some(key);
            assert!(state.owners.observe(old.clone()));
            state.revoke(); // same-game cover retains metadata for sealed tail
            assert!(state.owners.allows(&scope));
            state.switch_key(key); // reentry of the same key
            assert!(state.owners.validate_snapshot(&old, stamp));
            state.switch_key(next);
            assert_eq!(state.key, Some(next));
            assert!(state.worker.is_none());
            assert!(!state.owners.allows(&scope), "old game on new key {:?}", next);
            assert!(!state.owners.validate_snapshot(&old, stamp), "late process reply");
            let other = RecordingScope{account:next.owner, app_id:next.app, session:next.launch, output:"DSI-1".into()};
            assert!(!state.owners.allows(&other)); // no new proof yet
            let witness = OwnerWitness{key:next, scope:other.clone(), owner:NativeOwner{pid:21,born:56}};
            assert!(state.owners.observe(witness));
            assert!(state.owners.allows(&other));
            assert!(!state.owners.allows(&scope));
        }
    }
}
