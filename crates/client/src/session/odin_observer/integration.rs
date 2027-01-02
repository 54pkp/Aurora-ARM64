//! Synthetic user-scope handoff. No session, display, game, signals or
//! systemd operations. Both actors are children we own and reap ourselves.
use super::*;
use serde_json::json;
use std::{
    io::{BufRead, BufReader, Read},
    os::unix::process::CommandExt,
    process::{ChildStdin, Command, Stdio},
};
use tokio::{net::UnixListener, sync::mpsc, task::JoinHandle, time::timeout};

const APP: u32 = 4_000_000_123;
const UNIT: &str = "synthetic-actor.scope";

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    timeout(Duration::from_secs(6), future).await.expect("observer did not progress")
}

// Fixed shell builtins only. Each actor gets its own process group. Closing
// its private stdin lets it finish, including when a test assertion unwinds.
struct Actor {
    child: Option<Child>,
    hold: Option<ChildStdin>,
    group: String,
    pid: u32,
}

impl Actor {
    fn new(dir: &Path, status: u8) -> Self {
        let mut child = Command::new("/bin/sh")
            .args([
                "-c",
                r#"
                group=
                while IFS= read -r row; do
                    case "$row" in 0::/*) group=$row;; esac
                done </proc/self/cgroup
                printf '%s\n' "$group"
                IFS= read -r unused
                exit "$1"
            "#,
                "synthetic-actor",
                &status.to_string(),
            ])
            .env_clear()
            .current_dir(dir)
            .process_group(0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut actor = Self {
            pid: child.id(),
            hold: child.stdin.take(),
            child: Some(child),
            group: String::new(),
        };
        let output = actor.child.as_mut().unwrap().stdout.take().unwrap();
        BufReader::new(output.take(8193)).read_line(&mut actor.group).unwrap();
        assert!(actor.group.starts_with("0::/") && actor.group.lines().count() == 1 && actor.group.len() <= 8192);
        // Refuse a collision even if the test itself is launched under
        // a unit named like one of these synthetic actors.
        assert!(owned_path(&actor.group, UNIT).is_none());
        assert!(owned_path(&actor.group, &format!("app-aurora-game{APP}-{}.scope", std::process::id())).is_none());
        actor
    }

    fn release(&mut self) {
        self.hold.take();
    }
}

impl Drop for Actor {
    fn drop(&mut self) {
        self.release();
        if let Some(child) = self.child.as_mut() {
            let _ = child.wait();
        }
    }
}

struct Query(UnixStream, [u8; 14]);

impl Query {
    async fn reply(mut self, nodes: Value) {
        let bytes = serde_json::to_vec(&json!({"type":"root","nodes":nodes})).unwrap();
        self.1[6..10].copy_from_slice(&(bytes.len() as u32).to_ne_bytes());
        self.0.write_all(&self.1).await.unwrap();
        self.0.write_all(&bytes).await.unwrap();
    }

    async fn reply_and_drain(mut self, nodes: Value) {
        let bytes = serde_json::to_vec(&json!({"type":"root","nodes":nodes})).unwrap();
        self.1[6..10].copy_from_slice(&(bytes.len() as u32).to_ne_bytes());
        self.0.write_all(&self.1).await.unwrap();
        self.0.write_all(&bytes).await.unwrap();
        assert_eq!(bounded(self.0.read(&mut [0u8; 1])).await.unwrap(), 0);
    }
}

struct Case {
    rx: mpsc::UnboundedReceiver<(AppId, LaunchUpdate)>,
    listener: UnixListener,
    ticket: Arc<AtomicBool>,
    worker: JoinHandle<()>,
    leader: Actor,
    game: Actor,
    dir: PathBuf,
    repopulate_after_empty: Arc<std::sync::atomic::AtomicU32>,
    samples: mpsc::UnboundedReceiver<(Scope, Windows)>,
    _root: tempfile::TempDir,
}

impl Case {
    fn endpoints() -> (tempfile::TempDir, UnixListener, Probe) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(UNIT);
        fs::create_dir(&dir).unwrap();
        let socket = root.path().join("s");
        let listener = UnixListener::bind(&socket).unwrap();
        let probe = Probe {
            app_id: APP,
            unit: UNIT.into(),
            dir: dir.clone(),
            identity: None,
            socket,
            sway: std::process::id() as i32,
            // SAFETY: geteuid takes no arguments.
            uid: unsafe { libc::geteuid() },
            views: Views::default(),
            after_sample: None,
        };
        (root, listener, probe)
    }

    fn new(active: bool, status: u8) -> Self {
        Self::with_extra(active, status, false).0
    }

    fn with_replacement(active: bool, status: u8) -> (Self, Actor) {
        let (case, replacement) = Self::with_extra(active, status, true);
        (case, replacement.unwrap())
    }

    fn with_extra(active: bool, status: u8, with_replacement: bool) -> (Self, Option<Actor>) {
        let (root, listener, mut probe) = Self::endpoints();
        let dir = probe.dir.clone();
        let (observed, samples) = mpsc::unbounded_channel();
        let repopulate_after_empty = Arc::new(std::sync::atomic::AtomicU32::new(0));
        if with_replacement {
            let next = Arc::clone(&repopulate_after_empty);
            let scope_dir = dir.clone();
            probe.after_sample = Some(Box::new(move |scope, windows| {
                if (scope, windows) == (Scope::Empty, Windows::Empty) {
                    let pid = next.swap(0, Ordering::AcqRel);
                    if pid != 0 {
                        // Repopulate after the empty observation commits,
                        // before the worker can sample a second empty scope.
                        Self::publish(&scope_dir, Some(pid));
                    }
                }
                let _ = observed.send((scope, windows));
            }));
        }
        let mut leader = Actor::new(root.path(), status);
        let game = Actor::new(root.path(), 0);
        let replacement = with_replacement.then(|| Actor::new(root.path(), 0));
        let (tx, rx) = mpsc::unbounded_channel();
        let mut allowed = vec![(game.pid, game.group.clone())];
        if let Some(extra) = &replacement {
            allowed.push((extra.pid, extra.group.clone()));
        }
        let local = dir.clone();
        Self::publish(&dir, active.then_some(game.pid));
        let child = leader.child.take().unwrap();
        let ticket = Arc::new(AtomicBool::new(false));
        let stop = ticket.clone();
        let worker = tokio::task::spawn_blocking(move || {
            probe.wait_with(child, &stop, &tx, |candidate, raw, unit| {
                // Map only our live actors' exact self-reported cgroup. No
                // access to the real cgroup's process list or display.
                (unit == UNIT
                    && allowed.iter().any(|(pid, reported)| {
                        candidate == *pid && raw.lines().any(|s| Some(s) == reported.lines().next())
                    }))
                .then(|| local.clone())
            });
        });
        (
            Self {
                rx,
                listener,
                ticket,
                worker,
                leader,
                game,
                dir,
                repopulate_after_empty,
                samples,
                _root: root,
            },
            replacement,
        )
    }

    fn publish(dir: &Path, member: Option<u32>) {
        for (key, value) in [
            ("cgroup.procs", member.map(|pid| format!("{pid}\n")).unwrap_or_default()),
            ("cgroup.events", format!("populated {}\n", u8::from(member.is_some()))),
        ] {
            // Readers always see complete lines, including during handoff.
            let next = dir.join("next");
            fs::write(&next, value).unwrap();
            fs::rename(next, dir.join(key)).unwrap();
        }
    }

    fn close_game(&mut self) {
        self.game.release();
        assert!(self.game.child.as_mut().unwrap().wait().unwrap().success());
        Self::publish(&self.dir, None);
    }

    async fn query(&self) -> Query {
        loop {
            let (mut stream, _) = bounded(self.listener.accept()).await.unwrap();
            let mut header = [0; 14];
            bounded(stream.read_exact(&mut header)).await.unwrap();
            assert_eq!(&header[..6], b"i3-ipc");
            if header[10..] == 2u32.to_ne_bytes() {
                // Existing cases use polling; make an unsupported subscription
                // explicit and check that fallback still completes the launch.
                assert_eq!(&header[6..10], &10u32.to_ne_bytes());
                let mut body = [0u8; 10];
                bounded(stream.read_exact(&mut body)).await.unwrap();
                assert_eq!(&body, br#"["window"]"#);
                let _ = send_frame(&mut stream, 2, br#"{"success":false}"#).await;
                continue;
            }
            assert_eq!(&header[..10], b"i3-ipc\0\0\0\0");
            assert_eq!(&header[10..], &4u32.to_ne_bytes());
            return Query(stream, header);
        }
    }

    fn view_for(id: u64, pid: u32, shell: &str) -> Value {
        json!([{"id":id,"pid":pid,"type":"con","fullscreen_mode":1,
            "shell":shell,"window_properties":{"transient_for":null,"window_type":"normal"}}])
    }

    fn main_view(&self, shell: &str) -> Value {
        Self::view_for(39, self.game.pid, shell)
    }

    async fn event(&mut self) -> LaunchUpdate {
        let (id, event) = bounded(self.rx.recv()).await.unwrap();
        assert_eq!(id, APP);
        match event {
            LaunchUpdate::Scoped(receipt) => receipt.take_for(APP, Some(&self.ticket), true, None).expect("current run"),
            other => other,
        }
    }

    async fn leader_exit(&mut self) {
        self.leader.release();
        assert!(matches!(self.event().await, LaunchUpdate::LeaderExited(pid) if pid == self.leader.pid));
    }

    fn discard_samples(&mut self) {
        while self.samples.try_recv().is_ok() {}
    }

    async fn sample(&mut self, scope: Scope, windows: Windows) {
        bounded(async {
            while let Some(sample) = self.samples.recv().await {
                if sample == (scope, windows) { return; }
            }
            panic!("observer stopped before sample {scope:?} / {windows:?}");
        }).await;
    }

    async fn finish(mut self) {
        bounded(self.worker).await.unwrap();
        assert!(self.rx.recv().await.is_none(), "unexpected second terminal event");
    }
}

#[tokio::test]
async fn early_launcher_exit_then_wayland_handoff_waits_for_the_last_surface() {
    let mut case = Case::new(false, 0);
    case.leader_exit().await;
    Case::publish(&case.dir, Some(case.game.pid));
    case.query().await.reply(case.main_view("xdg_shell")).await;
    assert!(matches!(case.event().await, LaunchUpdate::Started(None)));
    case.close_game();
    // An unmapping surface can temporarily lose its PID.
    case.query().await.reply(json!([{"id":39,"type":"con"}])).await;
    case.query().await.reply(json!([])).await;
    assert!(matches!(case.event().await, LaunchUpdate::Exited(None)));
    case.finish().await;
}

#[tokio::test]
async fn queued_start_before_cancel_is_rechecked_and_an_exited_game_is_not_started() {
    let mut case = Case::new(true, 0);
    case.query().await.reply(case.main_view("xdg_shell")).await;
    let (id, LaunchUpdate::Scoped(offer)) = bounded(case.rx.recv()).await.unwrap() else { panic!("missing offer") };
    case.ticket.store(true, Ordering::Release);
    case.close_game();
    assert!(offer.take_for(id, Some(&case.ticket), true, None).is_none());
    case.leader.release();
    // An empty tree retires the previously observed surface. If the leader
    // has already reaped, its edge is queued first on the same run FIFO.
    case.query().await.reply(json!([])).await;
    assert!(matches!(case.event().await, LaunchUpdate::LeaderExited(_)));
    assert!(matches!(case.event().await, LaunchUpdate::Failed(_)));
    case.finish().await;
}

#[tokio::test]
async fn broken_ipc_then_xwayland_start_and_exit_are_reported_once() {
    let mut case = Case::new(true, 0);
    drop(case.query().await);
    let mut outside = case.main_view("xdg_shell");
    outside[0]["pid"] = json!(case.leader.pid);
    case.query().await.reply(outside).await;
    case.query().await.reply(case.main_view("xwayland")).await;
    assert!(matches!(case.event().await, LaunchUpdate::Started(None)));
    case.close_game();
    case.leader_exit().await;
    case.query().await.reply(json!([])).await;
    assert!(matches!(case.event().await, LaunchUpdate::Exited(None)));
    case.finish().await;
}

#[tokio::test]
async fn launcher_127_without_a_surface_is_failure_only() {
    let mut case = Case::new(true, 127);
    let opening = case.query().await;
    case.close_game();
    opening.reply(json!([])).await;
    case.leader_exit().await;
    assert!(matches!(case.event().await, LaunchUpdate::Failed(reason) if reason.contains("window")));
    case.finish().await;
}

#[tokio::test]
async fn untrusted_ipc_peer_receives_no_tree_request() {
    let (_root, listener, mut probe) = Case::endpoints();
    probe.sway = 0;
    assert_eq!(bounded(probe.tree()).await.unwrap_err().kind(), ErrorKind::PermissionDenied);
    let (mut peer, _) = bounded(listener.accept()).await.unwrap();
    assert_eq!(bounded(peer.read(&mut [0u8; 1])).await.unwrap(), 0);
}

fn w1a04_native(pid: u32) -> Value {
    json!({"type":"floating_con","id":71,"pid":pid,"shell":"xdg_shell",
           "app_id":"fixture-game","fullscreen_mode":0,"visible":true,
           "rect":{"width":640,"height":360}})
}

#[test]
fn w1a04_large_native_float_and_only_one_hidden_sample() {
    let members = BTreeSet::from([42]);
    let mut v = Views::default();
    let check = |v: &mut Views, node: &Value| v.inspect(
        &json!({"type":"root","nodes":[],"floating_nodes":[node]}), &members, |p| p == 42);
    let mut node = w1a04_native(42);
    node["visible"] = json!(false);
    assert_eq!(check(&mut v, &node), Windows::Other); // never seen
    node["visible"] = json!(true);
    assert_eq!(check(&mut v, &node), Windows::Game);
    node["visible"] = json!(false);
    assert_eq!(check(&mut v, &node), Windows::Game);
    assert_eq!(check(&mut v, &node), Windows::Other); // no sticky hidden start
    for bad in ["dialog", "popup", "xdg_popup"] {
        let mut secondary = w1a04_native(42);
        secondary["xdg_role"] = json!(bad);
        assert_eq!(check(&mut v, &secondary), Windows::Other);
    }
    let mut small = w1a04_native(42);
    small["rect"]["height"] = json!(1);
    assert_eq!(check(&mut v, &small), Windows::Other);
    assert_eq!(check(&mut v, &w1a04_native(51)), Windows::Empty);
    assert_eq!(poll_delay_ms(true, false, Scope::Unknown), 150);
    assert_eq!(poll_delay_ms(false, false, Scope::Active), 100);
}

#[tokio::test]
async fn w1a04_short_fullscreen_wakes_poll_and_rechecks_live_identity() {
    let (_root, listener, probe) = Case::endpoints();
    let wake = WindowWake::new(probe.socket.clone(), probe.sway, probe.uid);
    let (mut stream, _) = bounded(listener.accept()).await.unwrap();
    assert_eq!(bounded(read_frame(&mut stream, 2, 128)).await.unwrap(), json!(["window"]));
    send_frame(&mut stream, 2, br#"{"success":true}"#).await.unwrap();
    let mut native = w1a04_native(42);
    native["fullscreen_mode"] = json!(1);
    let event = json!({"change":"fullscreen_mode","container":native.clone()});
    send_frame(&mut stream, WINDOW_EVENT, &serde_json::to_vec(&event).unwrap()).await.unwrap();
    bounded(wake.ready.notified()).await;
    let hints = wake.take_flashes();
    assert_eq!(hints, vec![(71, 42)]);
    assert!(wake.take_flashes().is_empty());
    // The event was visible at 1; GET_TREE sees a hidden floating mode-0
    // surface. An event is not a substitute for matched live cgroup/PID.
    native["fullscreen_mode"] = json!(0);
    native["visible"] = json!(false);
    let make_tree = |n| json!({"type":"root","nodes":[],"floating_nodes":[n]});
    let members = BTreeSet::from([42]);
    let tree = make_tree(native.clone());
    let mut v = Views::default();
    assert_eq!(v.inspect_snapshot(APP, &tree, &BTreeSet::new(), &hints, |_| false), Windows::Empty);
    assert_eq!(v.inspect_snapshot(APP, &tree, &members, &hints, |_| false), Windows::Other);
    native["id"] = json!(72);
    assert_eq!(v.inspect_snapshot(APP, &make_tree(native), &members, &hints, |_| true), Windows::Other);
    let window = v.inspect_snapshot(APP, &tree, &members, &hints, |_| true);
    assert_eq!(window, Windows::Game);
    let mut state = State::default();
    assert_eq!(state.observe(Duration::ZERO, Leader::Live, Scope::Active, window, false), Some(Change::Started));
    assert_eq!(state.observe(Duration::from_millis(10), Leader::Live, Scope::Active, window, false), None);
}

#[tokio::test]
async fn replaced_scope_during_ipc_cannot_confirm_or_finish_a_game() {
    let mut case = Case::new(true, 0);
    let pending = case.query().await;
    fs::rename(&case.dir, case.dir.with_extension("old")).unwrap();
    fs::create_dir(&case.dir).unwrap();
    Case::publish(&case.dir, Some(case.game.pid));
    pending.reply(case.main_view("xdg_shell")).await;
    case.leader_exit().await;
    // Unknown ownership waits for the session to end, never a synthetic exit.
    case.rx.close();
    case.finish().await;
}

#[tokio::test]
async fn w53_brief_scope_restart_retracks_replacement_surface_before_exit() {
    restart_retracks_replacement_surface(false).await;
}

#[tokio::test]
async fn w53_stale_empty_reply_retracks_replacement_despite_retained_surface() {
    restart_retracks_replacement_surface(true).await;
}

async fn restart_retracks_replacement_surface(stale_empty: bool) {
    let (mut case, mut replacement) = Case::with_replacement(false, 0);
    // 1. Leader exits early, original game starts and registers container 39.
    case.leader_exit().await;
    Case::publish(&case.dir, Some(case.game.pid));
    case.query().await.reply(case.main_view("xdg_shell")).await;
    assert!(matches!(case.event().await, LaunchUpdate::Started(None)));

    // 2. Wait for the empty-scope GET_TREE to be outstanding, then publish the
    //    replacement either just before or immediately after verification.
    case.close_game();
    let empty = case.query().await;
    case.discard_samples();
    if stale_empty {
        // Force Empty -> Active while GET_TREE is in flight. The reply
        // must not clear container 39 even though it contains no nodes.
        Case::publish(&case.dir, Some(replacement.pid));
    } else {
        case.repopulate_after_empty.store(replacement.pid, Ordering::Release);
    }
    empty.reply_and_drain(json!([])).await;
    case.sample(Scope::Empty, if stale_empty { Windows::Unknown } else { Windows::Empty }).await;

    // 3. Repopulation must reissue GET_TREE until container 40 is verified,
    //    including while an old surface without a PID remains mapped.
    if stale_empty {
        case.query().await.reply(json!([{"id":39,"type":"con"}])).await;
        case.sample(Scope::Active, Windows::Other).await;
    }
    case.query().await.reply(json!([])).await;
    case.sample(Scope::Active, Windows::Empty).await;
    case.query().await.reply_and_drain(Case::view_for(40, replacement.pid, "xdg_shell")).await;
    case.sample(Scope::Active, Windows::Game).await;
    assert!(
        matches!(case.rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
        "retracking replacement surface must not emit duplicate start or premature exit"
    );
    // Once container 40 is tracked, steady Scope::Active returns to zero Sway IPC.
    assert!(
        timeout(Duration::from_millis(1200), case.query()).await.is_err(),
        "steady running scope with tracked surface must not poll Sway every second"
    );
    assert!(matches!(case.rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

    // 4. Replacement game exits while container 40 remains mapped in a
    //    missing-PID delayed-unmap state past the 250ms exit grace window.
    replacement.release();
    assert!(replacement.child.as_mut().unwrap().wait().unwrap().success());
    Case::publish(&case.dir, None);
    for _ in 0..4 {
        case.query().await.reply(json!([{"id":40,"type":"con"}])).await;
    }
    let final_query = case.query().await;
    assert!(
        matches!(case.rx.try_recv(), Err(mpsc::error::TryRecvError::Empty)),
        "delayed unmap of replacement container 40 must suppress premature Exited"
    );

    // 5. Once the tree becomes empty, emit a single LaunchUpdate::Exited(None).
    final_query.reply(json!([])).await;
    assert!(matches!(case.event().await, LaunchUpdate::Exited(None)));
    case.finish().await;
}
