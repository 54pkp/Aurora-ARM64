//! Read-only foreground evidence for one official Steam delegation.
//! The native AppID is only a cross-check; an original process pin is required.
use super::steam_terminal::{Pin, Run};
use serde::Deserialize;
use std::{
    collections::BTreeSet,
    env, fs,
    io::Read,
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, net::UnixStream};

const TREE: u32 = 4;
const MAX_REPLY: usize = 2 * 1024 * 1024;
const MAX_NODES: usize = 4096;
const BUDGET: Duration = Duration::from_millis(380);

pub(super) enum Sample {
    Matched((u32, u64), Pin),
    Absent,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Stamp {
    pid: u32,
    parent: u32,
    birth: u64,
}

fn parse_stat(pid: u32, stat: &[u8]) -> Option<Stamp> {
    // The name inside parentheses may itself have spaces, non-UTF8 or ')'.
    let start = stat.iter().position(|&b| b == b' ')?;
    if stat.get(start + 1) != Some(&b'(')
        || std::str::from_utf8(&stat[..start]).ok()?.parse::<u32>().ok()? != pid
    {
        return None;
    }
    let end = stat.windows(2).rposition(|w| w == b") ")?;
    if end <= start { return None; }
    let mut fields = std::str::from_utf8(&stat[end + 2..]).ok()?.split_ascii_whitespace();
    let state = fields.next()?;
    if state.len() != 1 || matches!(state, "Z" | "X" | "x") { return None; }
    let parent = fields.next()?.parse().ok()?;
    let birth = fields.nth(17)?.parse().ok()?;
    (birth != 0).then_some(Stamp { pid, parent, birth })
}

fn proc_bytes(dir: &Path, uid: u32, leaf: &str, cap: u64) -> Option<Vec<u8>> {
    let before = fs::symlink_metadata(dir).ok()?;
    if !before.is_dir() || before.uid() != uid { return None; }
    let mut bytes = Vec::new();
    fs::File::open(dir.join(leaf)).ok()?.take(cap + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > cap || bytes.last() != Some(&b'\n') { return None; }
    let after = fs::symlink_metadata(dir).ok()?;
    (after.uid() == uid && (after.dev(), after.ino()) == (before.dev(), before.ino())).then_some(bytes)
}

fn process(pid: u32, uid: u32) -> Option<Stamp> {
    if pid < 2 || pid > i32::MAX as u32 { return None; }
    let dir = PathBuf::from(format!("/proc/{pid}"));
    parse_stat(pid, &proc_bytes(&dir, uid, "stat", 4096)?)
}

fn run_is_current(run: Run, stamp: impl Fn(u32) -> Option<Stamp>) -> bool {
    run.app != 0 && run.launch != 0 && run.client.0 != run.reaper.0
        && stamp(run.client.0).is_some_and(|p| (p.pid, p.birth) == run.client)
        && stamp(run.reaper.0).is_some_and(|p| (p.pid, p.birth) == run.reaper)
}

#[derive(Debug, PartialEq, Eq)]
struct Session {
    socket: PathBuf,
    socket_key: (u64, u64),
    runtime_key: (u64, u64),
    launcher: Stamp,
    supervisor: Stamp,
    sway: Stamp,
    uid: u32,
}

impl Session {
    fn current(uid: u32) -> Option<Self> {
        if env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1")
            || env::var("XDG_SESSION_TYPE").as_deref() != Ok("wayland")
            || env::var("XDG_CURRENT_DESKTOP").as_deref() != Ok("sway")
            || env::var("AURORA_WAYLAND_SESSION").as_deref() != Ok("drm")
            || ["AURORA_ISOLATED_PROBE", "AURORA_WAYLAND_PROBE", "AURORA_MENU_PROBE", "WAYLAND_SOCKET"]
                .into_iter().any(|key| env::var_os(key).is_some())
            || env::var_os("WAYLAND_DISPLAY").is_none_or(|value| value.is_empty())
        { return None; }
        let runtime = PathBuf::from(env::var_os("XDG_RUNTIME_DIR")?);
        let socket = PathBuf::from(env::var_os("SWAYSOCK")?);
        if !runtime.is_absolute() || runtime.canonicalize().ok()? != runtime
            || socket.parent() != Some(runtime.as_path())
        { return None; }
        let base = fs::symlink_metadata(&runtime).ok()?;
        let endpoint = fs::symlink_metadata(&socket).ok()?;
        if !base.is_dir() || base.uid() != uid || base.mode() & 0o077 != 0
            || !endpoint.file_type().is_socket() || endpoint.uid() != uid
        { return None; }
        let launcher = process(std::process::id(), uid)?;
        let supervisor = process(launcher.parent, uid)?;
        let sway = process(env::var("AURORA_SWAY_PID").ok()?.parse().ok()?, uid)?;
        // The signed launcher supervisor starts both Sway and the UI. Reject
        // a replacement that started after that UI inherited the socket.
        if sway.pid == launcher.pid || sway.pid == supervisor.pid || sway.parent != supervisor.pid
            || supervisor.birth > sway.birth || sway.birth > launcher.birth
        { return None; }
        Some(Self { socket, socket_key: (endpoint.dev(), endpoint.ino()),
            runtime_key: (base.dev(), base.ino()), launcher, supervisor, sway, uid })
    }

    fn still_current(&self) -> bool {
        Self::current(self.uid).as_ref() == Some(self)
    }
}

fn same_peer(socket: &UnixStream, pid: u32, uid: u32) -> bool {
    socket.peer_cred().is_ok_and(|peer| {
        peer.pid().and_then(|p| u32::try_from(p).ok()) == Some(pid) && peer.uid() == uid
    })
}

// GET_TREE is read-only. Types project only needed window metadata, not
// titles, captions, surface contents, output names or unrelated properties.
#[derive(Deserialize)]
struct Node {
    #[serde(rename = "type")]
    kind: String,
    nodes: Vec<Node>,
    floating_nodes: Vec<Node>,
    id: Option<u64>,
    shell: Option<String>,
    app_id: Option<String>,
    pid: Option<i64>,
    visible: Option<bool>,
    focused: Option<bool>,
    rect: Option<Size>,
    geometry: Option<Size>,
    transient_for: Option<u64>,
    window_type: Option<String>,
    window_role: Option<String>,
    shell_role: Option<String>,
    xdg_role: Option<String>,
    window_properties: Option<Roles>,
    dialog: Option<bool>,
    popup: Option<bool>,
    sticky: Option<bool>,
    scratchpad_state: Option<String>,
}

#[derive(Deserialize)]
struct Roles {
    transient_for: Option<u64>,
    window_type: Option<String>,
    window_role: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
struct Size {
    width: i32,
    height: i32,
}

fn auxiliary_role(role: &str) -> bool {
    matches!(role, "dialog" | "xdg_popup" | "popup" | "popup_menu" | "menu" | "tooltip"
        | "splash" | "utility" | "notification" | "toolbar" | "dock" | "desktop"
        | "launcher" | "installer" | "overlay" | "panel" | "auxiliary")
}

impl Node {
    fn is_auxiliary(&self) -> bool {
        let props = self.window_properties.as_ref();
        self.transient_for.is_some() || self.dialog == Some(true) || self.popup == Some(true)
            || self.sticky == Some(true) || self.scratchpad_state.as_deref().is_some_and(|s| s != "none")
            || props.is_some_and(|p| p.transient_for.is_some())
            || [self.window_type.as_deref(), self.window_role.as_deref(), self.shell_role.as_deref(),
                self.xdg_role.as_deref(), props.and_then(|p| p.window_type.as_deref()),
                props.and_then(|p| p.window_role.as_deref())]
                .into_iter().flatten().any(auxiliary_role)
    }
}

async fn get_tree(socket: &mut UnixStream) -> Option<Node> {
    let mut header = [0u8; 14];
    header[..6].copy_from_slice(b"i3-ipc");
    header[10..].copy_from_slice(&TREE.to_ne_bytes());
    socket.write_all(&header).await.ok()?;
    socket.read_exact(&mut header).await.ok()?;
    let len = u32::from_ne_bytes(header[6..10].try_into().ok()?) as usize;
    if &header[..6] != b"i3-ipc" || header[10..] != TREE.to_ne_bytes() || !(1..=MAX_REPLY).contains(&len) {
        return None;
    }
    let mut bytes = vec![0u8; len];
    socket.read_exact(&mut bytes).await.ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct View {
    id: u64,
    pid: u32,
    rect: Size,
    geometry: Size,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Observation {
    None,
    View(View),
    Unknown,
}

fn observe(tree: &Node, app: u32) -> Observation {
    if tree.kind != "root" || app == 0 { return Observation::Unknown; }
    let expected = format!("steam_app_{app}");
    let mut todo = vec![(tree, false)];
    let mut ids = BTreeSet::new();
    let mut visited = 0;
    let mut focus = None;
    let mut candidate = None;
    while let Some((node, floating)) = todo.pop() {
        visited += 1;
        if visited + todo.len() + node.nodes.len() + node.floating_nodes.len() > MAX_NODES {
            return Observation::Unknown;
        }
        todo.extend(node.nodes.iter().map(|child| (child, floating)));
        todo.extend(node.floating_nodes.iter().map(|child| (child, true)));
        if node.id.is_some_and(|id| id > 0 && !ids.insert(id)) { return Observation::Unknown; }
        let view_node = matches!(node.kind.as_str(), "con" | "floating_con") && node.shell.is_some();
        if view_node && node.focused == Some(true) {
            let Some(id) = node.id.filter(|&id| id > 0) else { return Observation::Unknown };
            if focus.replace(id).is_some() { return Observation::Unknown; }
        }
        // No XWayland/class/title fallback.
        if !view_node || node.shell.as_deref() != Some("xdg_shell")
            || node.app_id.as_deref() != Some(expected.as_str())
            || node.is_auxiliary() || node.visible == Some(false)
        { continue; }
        let (Some(rect), Some(geometry)) = (node.rect, node.geometry) else {
            return Observation::Unknown;
        };
        // Outer tiling cannot turn a small client buffer into a main window.
        let (min_w, min_h) = if floating || node.kind == "floating_con" { (640, 360) } else { (320, 200) };
        let eligible = |s: Size| s.width >= min_w && s.height >= min_h && s.width >= s.height;
        if !eligible(rect) || !eligible(geometry) { continue; }
        if node.visible != Some(true) || node.focused.is_none()
            || !node.nodes.is_empty() || !node.floating_nodes.is_empty()
        { return Observation::Unknown; }
        let pid = node.pid.and_then(|p| u32::try_from(p).ok()).filter(|&p| (2..=i32::MAX as u32).contains(&p));
        let (Some(id), Some(pid)) = (node.id.filter(|&id| id > 0), pid) else { return Observation::Unknown; };
        if candidate.replace(View { id, pid, rect, geometry }).is_some() { return Observation::Unknown; }
    }
    match candidate {
        Some(view) if focus == Some(view.id) => Observation::View(view),
        _ => Observation::None,
    }
}

fn eligible_comm(game: Stamp, uid: u32) -> Option<bool> {
    let dir = PathBuf::from(format!("/proc/{}", game.pid));
    let raw = proc_bytes(&dir, uid, "comm", 32)?;
    let comm = raw.strip_suffix(b"\n")?;
    if comm.is_empty() { return None; }
    // Read comm only after Pin established lineage, and never log/disclose it.
    let helper = [b"steam".as_slice(), b"steamwebhelper", b"reaper", b"pressure-vessel",
        b"pv-bwrap", b"bwrap", b"systemd-run", b"conhost.exe", b"conhost", b"wineconsole.exe",
        b"wineconsole", b"wineboot.exe", b"wineboot", b"launcher.exe", b"launcher",
        b"installer.exe", b"installer", b"setup.exe", b"setup"]
        .into_iter().any(|known| comm.eq_ignore_ascii_case(known));
    (process(game.pid, uid) == Some(game)).then_some(!helper)
}

async fn inspect(session: &Session, run: Run) -> Option<Sample> {
    let mut socket = UnixStream::connect(&session.socket).await.ok()?;
    if !same_peer(&socket, session.sway.pid, session.uid) || !session.still_current()
        || !run_is_current(run, |pid| process(pid, session.uid))
    { return None; }
    let first = observe(&get_tree(&mut socket).await?, run.app);
    let matched = match first {
        Observation::Unknown => return None,
        Observation::None => None,
        Observation::View(view) => {
            if view.pid == run.client.0 || view.pid == run.reaper.0 { return None; }
            let game = process(view.pid, session.uid)?;
            let pin = Pin::bind(run, (game.pid, game.birth))?;
            if !eligible_comm(game, session.uid)? { return None; }
            Some((game, pin))
        }
    };
    // Fresh geometry, visibility, uniqueness and foreground focus must
    // survive acquisition of the original PID/birth pin.
    let last = observe(&get_tree(&mut socket).await?, run.app);
    if last != first || !session.still_current() || !same_peer(&socket, session.sway.pid, session.uid)
        || !run_is_current(run, |pid| process(pid, session.uid))
    { return None; }
    match matched {
        Some((game, pin)) if process(game.pid, session.uid) == Some(game) =>
            Some(Sample::Matched((game.pid, game.birth), pin)),
        Some(_) => None,
        None => Some(Sample::Absent),
    }
}

pub(super) fn sample(run: Run) -> Sample {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let Some(session) = Session::current(uid) else { return Sample::Unknown };
    // Only the existing spawn_blocking Steam launch worker calls this.
    let Ok(rt) = tokio::runtime::Handle::try_current() else { return Sample::Unknown };
    rt.block_on(async { tokio::time::timeout(BUDGET, inspect(&session, run)).await.ok().flatten() })
        .unwrap_or(Sample::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn view(id: u64, pid: u32) -> Value {
        json!({"type":"con","nodes":[],"floating_nodes":[],"id":id,"pid":pid,
            "shell":"xdg_shell","app_id":"steam_app_42","focused":true,"visible":true,
            "rect":{"width":1280,"height":720},"geometry":{"width":1280,"height":720}})
    }

    fn tree(nodes: Vec<Value>) -> Value {
        json!({"type":"root","nodes":nodes,"floating_nodes":[]})
    }

    fn read(v: Value) -> Observation {
        observe(&serde_json::from_value(v).unwrap(), 42)
    }

    #[test]
    fn w21_steam_window_native_app_focused_not_title_or_xwayland() {
        let a = view(11, 61);
        assert!(matches!(read(tree(vec![a.clone()])), Observation::View(View { id: 11, pid: 61, .. })));
        let mut x = a.clone();
        x["shell"] = json!("xwayland");
        x["window_properties"] = json!({"class":"steam_app_42"});
        assert_eq!(read(tree(vec![x])), Observation::None);
        let mut other = a.clone();
        other["name"] = json!("steam_app_42");
        other["app_id"] = json!("steam_app_43");
        assert_eq!(read(tree(vec![other])), Observation::None);
        let mut unfocused = a;
        unfocused["focused"] = json!(false);
        assert_eq!(read(tree(vec![unfocused])), Observation::None);
    }

    #[test]
    fn w21_steam_window_rejects_companions_duplicates_and_incomplete() {
        let a = view(11, 61);
        let mut b = view(12, 62);
        b["focused"] = json!(false);
        assert_eq!(read(tree(vec![a.clone(), b.clone()])), Observation::Unknown);
        b["transient_for"] = json!(11);
        assert!(matches!(read(tree(vec![a.clone(), b])), Observation::View(_)));
        assert_eq!(read(tree(vec![a.clone(), a.clone()])), Observation::Unknown);
        let mut no_owner = a.clone();
        no_owner["pid"] = Value::Null;
        assert_eq!(read(tree(vec![no_owner])), Observation::Unknown);
        let mut launcher = a;
        launcher["type"] = json!("floating_con");
        launcher["geometry"] = json!({"width":420,"height":230});
        assert_eq!(read(tree(vec![launcher])), Observation::None);
    }

    #[test]
    fn w21_steam_window_old_reaper_and_changed_birth_are_not_current() {
        let run = Run { app: 42, launch: 9, client: (50, 100), reaper: (55, 110) };
        let stamp = |pid, birth| Some(Stamp { pid, parent: 20, birth });
        assert!(run_is_current(run, |p| if p == 50 { stamp(50, 100) } else { stamp(55, 110) }));
        assert!(!run_is_current(run, |p| if p == 50 { stamp(50, 100) } else { stamp(55, 111) }));
        assert!(!run_is_current(run, |p| if p == 50 { stamp(51, 100) } else { stamp(55, 110) }));
        assert!(!run_is_current(run, |p| if p == 50 { stamp(50, 100) } else { None }));
        let suffix = format!("50 (test) ) S 20 {}100\n", "0 ".repeat(17));
        assert_eq!(parse_stat(50, suffix.as_bytes()), stamp(50, 100));
        assert!(parse_stat(51, suffix.as_bytes()).is_none());
    }

    #[test]
    fn w21_steam_window_private_socket_read_only_frame() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build().unwrap();
        rt.block_on(async {
            let (mut client, mut server) = UnixStream::pair().unwrap();
            // Only a private self-created fixture socket; no compositor.
            let uid = unsafe { libc::geteuid() };
            assert!(same_peer(&client, std::process::id(), uid));
            assert!(!same_peer(&client, std::process::id() + 1, uid));
            assert!(!same_peer(&client, std::process::id(), uid.wrapping_add(1)));
            let payload = serde_json::to_vec(&tree(vec![view(11, 61)])).unwrap();
            let mock = async {
                let mut header = [0u8; 14];
                server.read_exact(&mut header).await.unwrap();
                assert_eq!(&header[..6], b"i3-ipc");
                assert_eq!(&header[6..10], &[0; 4]);
                assert_eq!(&header[10..], &TREE.to_ne_bytes());
                header[6..10].copy_from_slice(&(payload.len() as u32).to_ne_bytes());
                server.write_all(&header).await.unwrap();
                server.write_all(&payload).await.unwrap();
            };
            let (reply, _) = tokio::time::timeout(BUDGET, async {
                tokio::join!(get_tree(&mut client), mock)
            }).await.unwrap();
            assert!(matches!(observe(&reply.unwrap(), 42), Observation::View(_)));
        });
    }

    #[test]
    fn w21_steam_window_oversized_truncated_or_incomplete_reply_is_unknown() {
        let rt = tokio::runtime::Builder::new_current_thread().enable_io().enable_time().build().unwrap();
        rt.block_on(async {
            for advertised in [MAX_REPLY + 1, 6, 2] {
                let (mut client, mut server) = UnixStream::pair().unwrap();
                let mock = async move {
                    let mut header = [0u8; 14];
                    server.read_exact(&mut header).await.unwrap();
                    header[6..10].copy_from_slice(&(advertised as u32).to_ne_bytes());
                    server.write_all(&header).await.unwrap();
                    server.write_all(b"{}").await.unwrap();
                    server.shutdown().await.unwrap();
                };
                let (reply, _) = tokio::time::timeout(BUDGET, async {
                    tokio::join!(get_tree(&mut client), mock)
                }).await.unwrap();
                assert!(reply.is_none());
            }
        });
    }
}
