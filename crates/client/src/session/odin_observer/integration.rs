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
}

struct Case {
    rx: mpsc::UnboundedReceiver<(AppId, LaunchUpdate)>,
    listener: UnixListener,
    worker: JoinHandle<()>,
    leader: Actor,
    game: Actor,
    dir: PathBuf,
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
        };
        (root, listener, probe)
    }

    fn new(active: bool, status: u8) -> Self {
        let (root, listener, probe) = Self::endpoints();
        let dir = probe.dir.clone();
        let mut leader = Actor::new(root.path(), status);
        let game = Actor::new(root.path(), 0);
        let (tx, rx) = mpsc::unbounded_channel();
        let (pid, reported, local) = (game.pid, game.group.clone(), dir.clone());
        Self::publish(&dir, active.then_some(pid));
        let child = leader.child.take().unwrap();
        let worker = tokio::task::spawn_blocking(move || {
            let stop = AtomicBool::new(false);
            probe.wait_with(child, &stop, &tx, |candidate, raw, unit| {
                // Map only our live actor's exact self-reported cgroup. No
                // access to the real cgroup's process list or display.
                (candidate == pid && unit == UNIT && raw.lines().any(|s| Some(s) == reported.lines().next())).then(|| local.clone())
            });
        });
        Self {
            rx,
            listener,
            worker,
            leader,
            game,
            dir,
            _root: root,
        }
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
        let (mut stream, _) = bounded(self.listener.accept()).await.unwrap();
        let mut header = [0; 14];
        bounded(stream.read_exact(&mut header)).await.unwrap();
        assert_eq!(&header[..10], b"i3-ipc\0\0\0\0");
        assert_eq!(&header[10..], &4u32.to_ne_bytes());
        Query(stream, header)
    }

    fn main_view(&self, shell: &str) -> Value {
        json!([{"id":39,"pid":self.game.pid,"type":"con","fullscreen_mode":1,
            "shell":shell,"window_properties":{"transient_for":null,"window_type":"normal"}}])
    }

    async fn event(&mut self) -> LaunchUpdate {
        let (id, event) = bounded(self.rx.recv()).await.unwrap();
        assert_eq!(id, APP);
        event
    }

    async fn leader_exit(&mut self) {
        self.leader.release();
        assert!(matches!(self.event().await, LaunchUpdate::LeaderExited(pid) if pid == self.leader.pid));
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
