//! Keyboard and explicit game-window selection in the private compositor.
//! Validate focus, ownership and compositor peer before acting. No titles
//! or process environments leave the worker.
use super::{Result, focus, ipc};
#[cfg(target_os = "linux")]
pub(crate) use super::focus::restore_game_focus_via_sway;
use serde_json::Value;
use std::{
    env, fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    net::UnixStream,
    runtime::{Builder, Runtime},
    time::timeout,
};
use wayland_client::Connection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Owner {
    Game(u32),
    Shortcut,
    Demo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TargetShell {
    Wayland,
    XWayland,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct View {
    con: u64,
    pid: u32,
    shell: TargetShell,
}

fn focused(tree: &Value, demo: bool) -> Option<View> {
    fn walk(node: &Value, views: &mut Vec<View>, demo: bool) {
        let shell = match node["shell"].as_str() {
            Some("xdg_shell") => Some(TargetShell::Wayland),
            Some("xwayland") if !demo => Some(TargetShell::XWayland),
            _ => None,
        };
        let valid_type = if demo {
            node["type"] == "con"
        } else {
            matches!(node["type"].as_str(), Some("con" | "floating_con"))
        };
        let valid_fs = if demo {
            matches!(node["fullscreen_mode"].as_u64(), Some(1 | 2))
        } else {
            matches!(node["fullscreen_mode"].as_u64(), Some(0 | 1 | 2))
        };
        if node["focused"] == true
            && valid_type
            && let Some(shell) = shell
            && valid_fs
            && node["app_id"] != "SteamInRust"
            && (!demo || node["app_id"] == "org.aurora.Odin3Present")
            && let Some(con) = node["id"].as_u64().filter(|&id| id > 0)
            && let Some(pid) = node["pid"]
                .as_u64()
                .and_then(|id| u32::try_from(id).ok())
                .filter(|&id| id > 1)
        {
            views.push(View { con, pid, shell });
        }
        for list in ["nodes", "floating_nodes"] {
            for child in node[list].as_array().into_iter().flatten() {
                walk(child, views, demo);
            }
        }
    }
    let mut views = Vec::new();
    walk(tree, &mut views, demo);
    match views.as_slice() {
        [v] => Some(*v),
        _ => None,
    }
}

/// Layer configure units relative to the output actually entered by the surface.
/// At output scale 1 these are also game-window pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FloatingPlacement {
    pub output_size_px: [u32; 2],
    pub window_origin_px: [i32; 2],
    pub window_size_px: [u32; 2],
    /// Sway does not expose a guest's buffer scale. At HiDPI avoid the union
    /// of possible logical/physical field positions rather than guess one.
    pub max_game_pixel_scale: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct GeometryRect {
    origin: [i32; 2],
    size: [u32; 2],
}

impl GeometryRect {
    fn parse(rect: &Value) -> Option<Self> {
        let origin = [
            i32::try_from(rect["x"].as_i64()?).ok()?,
            i32::try_from(rect["y"].as_i64()?).ok()?,
        ];
        let size = [
            u32::try_from(rect["width"].as_u64()?).ok()?,
            u32::try_from(rect["height"].as_u64()?).ok()?,
        ];
        (size[0] != 0 && size[1] != 0).then_some(Self { origin, size })
    }

    /// Keep partially visible windows: a docked monitor may begin at a
    /// negative global origin. Field coordinates are clipped at paint time.
    fn visible_offset_in(self, outer: Self) -> Option<[i32; 2]> {
        let mut offset = [0; 2];
        for (axis, value) in offset.iter_mut().enumerate() {
            let start = i64::from(self.origin[axis]) - i64::from(outer.origin[axis]);
            if start >= i64::from(outer.size[axis]) || start + i64::from(self.size[axis]) <= 0 {
                return None;
            }
            *value = i32::try_from(start).ok()?;
        }
        Some(offset)
    }

    fn offset_in(self, outer: Self) -> Option<[u32; 2]> {
        let mut offset = [0; 2];
        for (axis, result) in offset.iter_mut().enumerate() {
            let distance = i64::from(self.origin[axis]) - i64::from(outer.origin[axis]);
            *result = u32::try_from(distance).ok()?;
            if (*result).checked_add(self.size[axis])? > outer.size[axis] {
                return None;
            }
        }
        Some(offset)
    }
}

fn named_output(outputs: &Value, name: &str) -> Option<(GeometryRect, f64)> {
    // Multiple active outputs are normal for a dock. Only the surface's single
    // entered wl_output can establish which Sway logical origin to subtract.
    let mut matches = outputs.as_array()?.iter().filter(|o| o["name"].as_str() == Some(name));
    let output = matches.next()?;
    let scale = output["scale"].as_f64()?;
    if name.is_empty() || matches.next().is_some() || output["active"] != true
        || output["power"] == false || output["dpms"] == false
        || !scale.is_finite() || !(1.0..=8.0).contains(&scale)
    {
        return None;
    }
    Some((GeometryRect::parse(&output["rect"])?, scale))
}

fn floating_placement_from_tree(
    initial: View,
    request_pid: u32,
    layer_output: &str,
    tree: &Value,
    before: &Value,
    after: &Value,
) -> Option<FloatingPlacement> {
    fn locate<'a>(
        node: &'a Value,
        window: View,
        output_name: &str,
        output_rect: GeometryRect,
        in_output: bool,
    ) -> Option<&'a Value> {
        let in_output = if node["type"] == "output" {
            if node["name"].as_str() != Some(output_name)
                || GeometryRect::parse(&node["rect"]) != Some(output_rect)
            {
                return None;
            }
            true
        } else {
            in_output
        };
        if in_output && node["id"].as_u64() == Some(window.con)
            && node["focused"] == true && node["visible"] == true
        {
            return Some(node);
        }
        ["nodes", "floating_nodes"].into_iter()
            .flat_map(|key| node[key].as_array().into_iter().flatten())
            .find_map(|child| locate(child, window, output_name, output_rect, in_output))
    }

    if initial.pid != request_pid
        || focused(tree, false) != Some(initial)
    {
        return None;
    }
    let (output_rect, scale) = named_output(before, layer_output)?;
    if named_output(after, layer_output)? != (output_rect, scale) {
        return None;
    }
    let node = locate(tree, initial, layer_output, output_rect, false)?;
    let container = GeometryRect::parse(&node["rect"])?;
    // Sway's window_rect is relative to the container, excluding its decorations.
    let client = GeometryRect::parse(&node["window_rect"])?;
    // Sway's "geometry" is natural (requested) size, not the live client
    // surface. A resized game does not acquire a different input origin.
    // Current Sway reports window_rect.y=0 when a titlebar is present.
    let mut client = client;
    if client.origin[1] == 0 && let Some(title_height) = node["deco_rect"]["height"].as_u64() {
        client.origin[1] = i32::try_from(title_height).ok()?;
    }
    let client_in_layout = GeometryRect {
        origin: [
            container.origin[0].checked_add(client.origin[0])?,
            container.origin[1].checked_add(client.origin[1])?,
        ],
        size: client.size,
    };
    client_in_layout.offset_in(container)?;
    Some(FloatingPlacement {
        output_size_px: output_rect.size,
        window_origin_px: client_in_layout.visible_offset_in(output_rect)?,
        window_size_px: client.size,
        max_game_pixel_scale: scale.ceil() as u32,
    })
}

fn in_game_scope(cgroup: &str, app: u32, owner: u32) -> bool {
    focus::in_game_scope(cgroup, app, owner)
}

fn private_session_owner_allowed(
    owner: Owner,
    odin_session: Option<&str>,
    wayland_probe_set: bool,
    isolated_probe_set: bool,
) -> bool {
    if odin_session != Some("1") || wayland_probe_set || isolated_probe_set {
        return false;
    }
    match owner {
        Owner::Game(id) => id != 0,
        Owner::Shortcut => true,
        Owner::Demo => false,
    }
}

fn is_same_uid_non_launcher_pid(
    view_pid: u32,
    launcher_pid: u32,
    view_uid: Option<u32>,
    launcher_uid: u32,
) -> bool {
    view_pid > 1 && view_pid != launcher_pid && view_uid == Some(launcher_uid)
}

fn same_uid_non_launcher(pid: u32) -> bool {
    use std::os::unix::fs::MetadataExt;
    let view_uid = fs::metadata(format!("/proc/{pid}")).ok().map(|m| m.uid());
    // SAFETY: geteuid has no arguments and cannot fail.
    let launcher_uid = unsafe { libc::geteuid() };
    is_same_uid_non_launcher_pid(pid, std::process::id(), view_uid, launcher_uid)
}

struct Session {
    path: PathBuf,
    compositor: i32,
    owner: Owner,
}

impl Session {
    fn current(owner: Owner) -> Result<Self> {
        // launch-aurora consumes AURORA_WAYLAND_SESSION and exports these
        // flags after selecting the private DRM or signed-out probe mode.
        let odin_session = env::var("AURORA_ODIN_SESSION").ok();
        if odin_session.as_deref() != Some("1") {
            return Err("missing session marker".into());
        }
        let wayland_probe_set = env::var_os("AURORA_WAYLAND_PROBE").is_some();
        let isolated_probe_set = env::var_os("AURORA_ISOLATED_PROBE").is_some();
        match owner {
            Owner::Demo
                if env::var("AURORA_WAYLAND_PROBE").as_deref() == Ok("1")
                    && env::var("HOME").as_deref() == Ok("/tmp/home")
                    && env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1")
                    && env::var("AURORA_TEXT_FIXTURE").as_deref() == Ok("1")
                    && env::var("XDG_RUNTIME_DIR").as_deref() == Ok("/tmp/run")
                    && !Path::new("/dev/input").exists()
                    && !Path::new("/dev/dri/card1").exists()
                    && ["--demo", "--no-local", "--no-auto-login", "--separate"]
                        .iter()
                        .all(|k| env::args().any(|a| a == *k)) => {}
            Owner::Game(_) | Owner::Shortcut
                if private_session_owner_allowed(
                    owner,
                    odin_session.as_deref(),
                    wayland_probe_set,
                    isolated_probe_set,
                ) => {}
            _ => return Err("keyboard outside a private game session".into()),
        }
        let path = PathBuf::from(env::var_os("SWAYSOCK").ok_or("no private IPC socket")?);
        let compositor = env::var("AURORA_SWAY_PID")?.parse::<i32>()?;
        if compositor <= 1 || !path.is_absolute() || env::var_os("WAYLAND_SOCKET").is_some() {
            return Err("invalid compositor".into());
        }
        Ok(Self { path, compositor, owner })
    }

    async fn connect(&self, path: &Path) -> Result<UnixStream> {
        let s = UnixStream::connect(path).await?;
        let cred = s.peer_cred()?;
        // SAFETY: geteuid has no arguments and cannot fail.
        if cred.pid() != Some(self.compositor) || cred.uid() != unsafe { libc::geteuid() } {
            return Err("wrong private compositor".into());
        }
        Ok(s)
    }

    async fn view(&self) -> Result<View> {
        let mut socket = self.connect(&self.path).await?;
        let tree = ipc::window_tree(&mut socket).await?;
        let v = focused(&tree, matches!(self.owner, Owner::Demo)).ok_or("no focused game window")?;
        let valid = match self.owner {
            Owner::Demo => fs::read_link(format!("/proc/{}/exe", v.pid))? == Path::new("/app/odin3-present"),
            Owner::Game(id) => {
                let in_scope = fs::read_to_string(format!("/proc/{}/cgroup", v.pid))
                    .ok()
                    .is_some_and(|cg| in_game_scope(&cg, id, std::process::id()));
                // Proton/Wine or Steam-handoff helpers may live outside the
                // launcher's transient systemd scope; accept same-UID live
                // non-launcher processes when an active game session owns the focus.
                in_scope || same_uid_non_launcher(v.pid)
            }
            Owner::Shortcut => same_uid_non_launcher(v.pid),
        };
        if !valid {
            return Err("wrong input owner".into());
        }
        Ok(v)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnedWindow {
    view: View,
    started: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GameWindowSwitch {
    app_id: u32,
    compositor: i32,
    from: OwnedWindow,
    to: OwnedWindow,
    release: Option<focus::View>,
    promote: bool,
}

// An exclusive layer-shell drawer may retain keyboard focus while the seat's
// focus stack records its underlying window. If no view reports direct focus,
// follow the first child at each level; never fall back to an arbitrary window.
fn switch_focus_id(tree: &Value) -> Option<u64> {
    fn children(node: &Value) -> impl Iterator<Item = &Value> {
        ["nodes", "floating_nodes"]
            .into_iter()
            .flat_map(move |key| node[key].as_array().into_iter().flatten())
    }
    fn explicit_focus(node: &Value, ids: &mut Vec<Option<u64>>) {
        if node["focused"] == true && (node["shell"].is_string() || node["pid"].is_number()) {
            ids.push(node["id"].as_u64());
        }
        for child in children(node) {
            explicit_focus(child, ids);
        }
    }
    let mut focused = Vec::new();
    explicit_focus(tree, &mut focused);
    match focused.as_slice() {
        [id] => return *id,
        [] => {}
        _ => return None,
    }

    let mut node = tree;
    loop {
        let id = node["focus"].as_array()?.first()?.as_u64()?;
        let mut matches = children(node).filter(|child| child["id"].as_u64() == Some(id));
        let child = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        if matches!(child["shell"].as_str(), Some("xdg_shell" | "xwayland")) {
            return Some(id);
        }
        node = child;
    }
}

fn owned_window_switch(
    tree: &Value, app_id: u32, compositor: i32, started: impl Fn(u32) -> Option<u64>,
) -> Option<GameWindowSwitch> {
    fn workspace_of<'a>(node: &'a Value, ws: &'a Value, id: u64) -> Option<&'a Value> {
        let ws = if node["type"] == "workspace" { node } else { ws };
        if node["id"].as_u64() == Some(id) { return Some(ws); }
        ["nodes", "floating_nodes"].into_iter()
            .flat_map(|key| node[key].as_array().into_iter().flatten())
            .find_map(|child| workspace_of(child, ws, id))
    }
    let active = switch_focus_id(tree)?;
    let workspace = workspace_of(tree, tree, active)?;
    let mut stack = vec![workspace];
    let mut windows = Vec::new();
    let mut home = None;
    let mut release = None;
    while let Some(node) = stack.pop() {
        for key in ["nodes", "floating_nodes"] {
            stack.extend(node[key].as_array().into_iter().flatten());
        }
        let Some(v) = focus::View::from(node) else { continue };
        let shell = match node["shell"].as_str() {
            Some("xdg_shell") => TargetShell::Wayland,
            Some("xwayland") => TargetShell::XWayland,
            _ => continue,
        };
        let view = View { con: v.id, pid: v.pid, shell };
        if v.pid == std::process::id() && shell == TargetShell::Wayland
            && node["type"] == "con" && node["app_id"] == "SteamInRust"
        {
            if home.replace(OwnedWindow { view, started: 0 }).is_some() { return None; }
        } else {
            let Some(role) = focus::surface_role(node) else { continue };
            if focus::steam_app_id(node).is_some_and(|id| id != app_id) { continue; }
            let Some(stamp) = started(v.pid) else { continue };
            windows.push((OwnedWindow { view, started: stamp }, role));
        }
        if node["fullscreen_mode"] == 1 && release.replace(v).is_some() { return None; }
    }
    windows.sort_unstable_by_key(|(w, _)| w.view.con);
    if windows.len() < 2 || windows.windows(2).any(|p| p[0].0.view.con == p[1].0.view.con) {
        return None;
    }
    let (from, index) = if let Some(home) = home.filter(|h| h.view.con == active) {
        (home, 0)
    } else {
        let i = windows.iter().position(|(w, _)| w.view.con == active)?;
        (windows[i].0, (i + 1) % windows.len())
    };
    let (to, role) = windows[index];
    Some(GameWindowSwitch { app_id, compositor, from, to,
        release: release.filter(|v| v.id != to.view.con), promote: role == focus::SurfaceRole::Main })

}

fn owned_window_start(pid: u32, app_id: u32) -> Option<u64> {
    // Unlike IME focus fallback, switching requires exact launch ownership.
    // A same-UID helper, title match or arbitrary compositor window is not enough.
    if !same_uid_non_launcher(pid) {
        return None;
    }
    let proc = format!("/proc/{pid}");
    let stamp = || {
        let raw = fs::read_to_string(format!("{proc}/stat")).ok()?;
        let (comm, tail) = raw.rsplit_once(") ")?;
        let comm = comm.split_once(" (")?.1;
        if ["conhost.exe", "wineconsole.exe", "winedbg"].iter().any(|name| comm.eq_ignore_ascii_case(name))
            || tail.starts_with("Z ") || tail.starts_with("X ")
        {
            return None;
        }
        tail.split_ascii_whitespace().nth(19)?.parse::<u64>().ok()
    };
    let before = stamp()?;
    let group = fs::read_to_string(format!("{proc}/cgroup")).ok()?;
    (in_game_scope(&group, app_id, std::process::id()) && stamp() == Some(before)).then_some(before)
}

/// Run only on the menu's worker; caller shows the row only for a proven pair.
pub(crate) fn probe_game_window_switch(app_id: u32) -> Option<GameWindowSwitch> {
    let session = Session::current(Owner::Game(app_id)).ok()?;
    let rt = Builder::new_current_thread().enable_io().enable_time().build().ok()?;
    rt.block_on(async {
        timeout(Duration::from_millis(500), async {
            let mut socket = session.connect(&session.path).await.ok()?;
            let tree = ipc::window_tree(&mut socket).await.ok()?;
            owned_window_switch(&tree, app_id, session.compositor, |pid| owned_window_start(pid, app_id))
        }).await.ok().flatten()
    })
}

pub(crate) fn switch_game_window(plan: GameWindowSwitch, cancelled: &std::sync::atomic::AtomicBool) -> bool {
    use std::sync::atomic::Ordering;
    let Ok(session) = Session::current(Owner::Game(plan.app_id)) else { return false };
    if session.compositor != plan.compositor || cancelled.load(Ordering::Acquire) {
        return false;
    }
    let Ok(rt) = Builder::new_current_thread().enable_io().enable_time().build() else { return false };
    rt.block_on(async {
        timeout(Duration::from_millis(750), async {
            let mut socket = session.connect(&session.path).await?;
            let tree = ipc::window_tree(&mut socket).await?;
            let fresh = owned_window_switch(&tree, plan.app_id, session.compositor, |pid| {
                owned_window_start(pid, plan.app_id)
            });
            if fresh != Some(plan) || cancelled.load(Ordering::Acquire) { return Ok(false); }
            if let Some(cover) = plan.release {
                if !ipc::lower_fullscreen(&mut socket, cover).await? { return Ok(false); }
                let tree = ipc::window_tree(&mut socket).await?;
                let again = owned_window_switch(&tree, plan.app_id, session.compositor, |pid| {
                    owned_window_start(pid, plan.app_id)
                });
                // Disabling fullscreen can itself focus the desired surface.
                // Never silently retarget if the focus or process generation changed.
                if !again.is_some_and(|p| p.release.is_none() && (p.from == plan.to
                    || (p.from == plan.from && p.to == plan.to && p.promote == plan.promote)))
                { return Ok(false); }
            }
            let target = focus::View { id: plan.to.view.con, pid: plan.to.view.pid };
            if cancelled.load(Ordering::Acquire) || !ipc::present_owned(&mut socket, target, plan.promote).await? {
                return Ok::<_, Box<dyn std::error::Error>>(false);
            }
            let tree = ipc::window_tree(&mut socket).await?;
            let verified = owned_window_switch(&tree, plan.app_id, session.compositor, |pid| {
                owned_window_start(pid, plan.app_id)
            });
            Ok(verified.is_some_and(|switch| switch.from == plan.to))
        }).await.is_ok_and(|result| result.is_ok_and(|focused| focused))
    })
}

pub(crate) struct Guard {
    rt: Runtime,
    session: Session,
    initial: View,
}

impl Guard {
    pub(crate) fn connect(owner: Owner) -> Result<(Option<Self>, Connection)> {
        let session = Session::current(owner)?;
        let name = env::var("WAYLAND_DISPLAY")?;
        if !name.starts_with("wayland-") || name.contains('/') {
            return Err("invalid display".into());
        }
        let path = PathBuf::from(env::var("XDG_RUNTIME_DIR")?).join(name);
        let rt = Builder::new_current_thread().enable_io().enable_time().build()?;
        let (initial, socket) = rt.block_on(async {
            timeout(Duration::from_millis(500), async {
                // An unrecognized target can see a brief explanation on this
                // private display but can never receive an input method.
                let current = session.view().await.ok();
                Ok::<_, Box<dyn std::error::Error>>((current, session.connect(&path).await?.into_std()?))
            })
            .await
        })??;
        socket.set_nonblocking(false)?;
        let conn = Connection::from_socket(socket)?;
        Ok((initial.map(|initial| Self { rt, session, initial }), conn))
    }

    pub(crate) fn can_locate_floating(&self, pid: u32) -> bool {
        matches!(self.session.owner, Owner::Game(_))
            && self.initial.pid == pid
    }

    /// Rendering metadata only; this does not grant permission to deliver input.
    pub(crate) fn floating_is_xwayland(&self) -> bool {
        self.initial.shell == TargetShell::XWayland
    }

    pub(crate) fn floating_placement(&self, pid: u32, layer_output: &str) -> Option<FloatingPlacement> {
        if !self.can_locate_floating(pid) {
            return None;
        }
        self.rt.block_on(async {
            timeout(Duration::from_millis(35), async {
                let mut socket = self.session.connect(&self.session.path).await?;
                let before = ipc::outputs(&mut socket).await?;
                let tree = ipc::window_tree(&mut socket).await?;
                let after = ipc::outputs(&mut socket).await?;
                Ok::<_, Box<dyn std::error::Error>>(floating_placement_from_tree(
                    self.initial, pid, layer_output, &tree, &before, &after,
                ))
            })
            .await
            .ok()?
            .ok()?
        })
    }

    pub(crate) fn unchanged(&self) -> bool {
        self.rt.block_on(async {
            matches!(timeout(Duration::from_millis(300),self.session.view()).await,Ok(Ok(v)) if v==self.initial)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn g11_03_floating_placement_requires_same_window_and_named_entered_output() {
        let panel = json!({"x":-640,"y":90,"width":1920,"height":1080});
        let window = json!({
            "id":17,"pid":123,"shell":"xdg_shell","type":"con","focused":true,"visible":true,
            "fullscreen_mode":0,"app_id":"fixture",
            "rect":{"x":-414,"y":634,"width":1468,"height":518},
            "window_rect":{"x":14,"y":26,"width":1440,"height":480},
            "geometry":{"x":0,"y":0,"width":1440,"height":480}
        });
        let tree = json!({"nodes":[{"type":"output","name":"fixture-panel","rect":panel,"nodes":[window]}]});
        let outputs = json!([{"name":"fixture-panel","active":true,"scale":1.0,"rect":panel}]);
        let target = focused(&tree, false).unwrap();
        assert_eq!(
            floating_placement_from_tree(target, 123, "fixture-panel", &tree, &outputs, &outputs),
            Some(FloatingPlacement {
                output_size_px: [1920, 1080],
                window_origin_px: [240, 570],
                window_size_px: [1440, 480],
                max_game_pixel_scale: 1,
            })
        );
        assert_eq!(floating_placement_from_tree(target, 124, "fixture-panel", &tree, &outputs, &outputs), None);
        assert_eq!(floating_placement_from_tree(target, 123, "other-panel", &tree, &outputs, &outputs), None);

        let mut other_tree = tree.clone();
        other_tree["nodes"][0]["nodes"][0]["id"] = json!(18);
        assert_eq!(floating_placement_from_tree(target, 123, "fixture-panel", &other_tree, &outputs, &outputs), None);
        let mut stale = tree.clone();
        stale["nodes"][0]["nodes"][0]["visible"] = json!(false);
        assert_eq!(floating_placement_from_tree(target, 123, "fixture-panel", &stale, &outputs, &outputs), None);
        let mut ambiguous = tree.clone();
        ambiguous["nodes"][0]["nodes"][0]["geometry"]["width"] = json!(1280);
        // Natural/requested size can differ after a tiling resize.
        assert_eq!(floating_placement_from_tree(target, 123, "fixture-panel", &ambiguous, &outputs, &outputs),
                   floating_placement_from_tree(target, 123, "fixture-panel", &tree, &outputs, &outputs));
        ambiguous["nodes"][0]["nodes"][0]["window_rect"]["width"] = json!(2500);
        assert!(floating_placement_from_tree(target, 123, "fixture-panel", &ambiguous, &outputs, &outputs).is_none());
        let mut scaled = outputs.clone();
        scaled[0]["scale"] = json!(1.5);
        assert_eq!(floating_placement_from_tree(target, 123, "fixture-panel", &tree, &outputs, &scaled), None);
        let mut second = outputs.clone();
        second.as_array_mut().unwrap().push(json!({"name":"other","active":true,"scale":1.0}));
        // The layer is on the named panel; an unrelated active output is harmless.
        assert_eq!(floating_placement_from_tree(target, 123, "fixture-panel", &tree, &second, &second),
                   floating_placement_from_tree(target, 123, "fixture-panel", &tree, &outputs, &outputs));
        let mut xtree = tree.clone();
        xtree["nodes"][0]["nodes"][0]["shell"] = json!("xwayland");
        let xview = focused(&xtree, false).unwrap();
        let p = floating_placement_from_tree(xview, 123, "fixture-panel", &xtree, &scaled, &scaled).unwrap();
        assert_eq!((p.window_origin_px, p.max_game_pixel_scale), ([240, 570], 2));
        assert!(floating_placement_from_tree(xview, 124, "fixture-panel", &xtree, &scaled, &scaled).is_none());
        assert!(floating_placement_from_tree(target, 123, "fixture-panel", &xtree, &scaled, &scaled).is_none());
        second.as_array_mut().unwrap().push(outputs[0].clone());
        assert!(floating_placement_from_tree(target, 123, "fixture-panel", &tree, &second, &second).is_none());
    }

    #[test]
    fn switch_plan_requires_two_distinct_owned_windows_and_current_focus() {
        let view = |id: u64, pid: u32, current: bool, w: u32| json!({
            "id": id, "pid": pid, "type": "con", "shell": "xdg_shell",
            "focused": current, "fullscreen_mode": if current { 1 } else { 0 },
            "rect": {"width": w, "height": 200},
        });
        let first = view(11, 101, true, 300);
        let other = view(12, 102, false, 240);
        let unrelated = view(13, 999, false, 400);
        let placeholder = view(14, 102, false, 1);
        let candidate = |pid| (pid == 101 || pid == 102).then_some(133u64);
        let tree = json!({"nodes": [unrelated.clone(), first.clone(), placeholder.clone(), other.clone()]});
        let plan = owned_window_switch(&tree, 440, 7, candidate).unwrap();
        assert_eq!((plan.from.view.con, plan.to.view.con), (11, 12));
        assert_ne!(owned_window_switch(&tree, 440, 7, |pid| candidate(pid).map(|s| s + 1)), Some(plan));

        // Exclusive drawer holds keyboard focus; only the recorded, proven
        // underlying focus is actionable. A stale or unrelated focus is not.
        let mut layer_focus = json!({"focus": [70], "nodes": [{
            "id": 70, "type": "workspace", "focus": [11, 12, 13],
            "nodes": [view(11, 101, false, 300), other.clone(), unrelated.clone()],
        }]});
        layer_focus["nodes"][0]["nodes"][0]["fullscreen_mode"] = json!(1);
        assert_eq!(owned_window_switch(&layer_focus, 440, 7, candidate), Some(plan));
        layer_focus["nodes"][0]["focus"] = json!([13, 11, 12]);
        assert!(owned_window_switch(&layer_focus, 440, 7, candidate).is_none());
        layer_focus["nodes"][0]["focus"] = json!([404]);
        assert!(owned_window_switch(&layer_focus, 440, 7, candidate).is_none());
        for tree in [
            json!({"nodes": [first.clone(), unrelated.clone(), placeholder]}),
            json!({"nodes": [first.clone(), other.clone(), other.clone()]}),
            json!({"nodes": [first.clone(), view(12, 102, true, 240)]}),
            json!({"nodes": [view(11, 101, false, 300), other.clone(), view(13, 999, true, 400)]}),
        ] {
            assert!(owned_window_switch(&tree, 440, 7, candidate).is_none());
        }
    }

    #[test]
    fn w9a_menu_switches_from_fullscreen_home_then_between_only_this_launch() {
        let home = json!({"id":5,"pid":std::process::id(),"type":"con","shell":"xdg_shell",
            "app_id":"SteamInRust","focused":true,"fullscreen_mode":1});
        let small = json!({"id":9,"pid":1479192,"type":"floating_con","shell":"xdg_shell",
            "app_id":"steam_app_210970","focused":false,"fullscreen_mode":0,"visible":false,
            "rect":{"width":344,"height":372}});
        let mut main = small.clone();
        main["id"] = json!(10);
        main["shell"] = json!("xwayland");
        main["app_id"] = Value::Null;
        main["window_properties"] = json!({"class":"steam_app_210970","window_type":"normal"});
        main["rect"] = json!({"width":1728,"height":972});
        let mut other = small.clone();
        other["id"] = json!(7);
        other["pid"] = json!(400);
        let mut wrong = main.clone();
        wrong["id"] = json!(8);
        wrong["window_properties"]["class"] = json!("steam_app_551730");
        let check = |pid| (pid == 1479192).then_some(208);
        let mut tree = json!({"type":"root","nodes":[{"type":"workspace","nodes":[home],
            "floating_nodes":[main,wrong,other,small]}]});
        let first = owned_window_switch(&tree, 210970, 77, check).unwrap();
        assert_eq!((first.from.view.con, first.to.view.con, first.promote), (5,9,false));
        assert_eq!(first.release, Some(focus::View {id:5,pid:std::process::id()}));
        let ws = &mut tree["nodes"][0];
        ws["nodes"][0]["fullscreen_mode"] = json!(0);
        ws["nodes"][0]["focused"] = json!(false);
        ws["floating_nodes"][3]["focused"] = json!(true);
        let second = owned_window_switch(&tree,210970,77,check).unwrap();
        assert_eq!((second.from.view.con, second.to.view.con, second.promote), (9,10,true));
        assert!(second.release.is_none());
        let ws = &mut tree["nodes"][0];
        ws["floating_nodes"][3]["focused"] = json!(false);
        ws["floating_nodes"][0]["focused"] = json!(true);
        ws["floating_nodes"][0]["fullscreen_mode"] = json!(1);
        let back = owned_window_switch(&tree,210970,77,check).unwrap();
        assert_eq!(back.to.view.con,9);
        assert_eq!(back.release,Some(focus::View {id:10,pid:1479192}));
        assert!(owned_window_switch(&tree,551730,77,check).is_none());
    }

    #[test]
    fn requires_one_focused_native_fullscreen_view_in_the_launchers_own_scope() {
        let window = json!({"id":17,"pid":123,"shell":"xdg_shell","focused":true,"fullscreen_mode":1,"type":"con","app_id":"org.aurora.Odin3Present"});
        let mut tree = json!({"nodes":[{"nodes":[window.clone()]}]});
        assert_eq!(
            focused(&tree, true),
            Some(View {
                con: 17,
                pid: 123,
                shell: TargetShell::Wayland,
            })
        );
        for (k, v) in [
            ("id", json!(-1)),
            ("pid", json!(0)),
            ("shell", json!("unknown")),
            ("focused", json!(false)),
            ("app_id", json!("SteamInRust")),
        ] {
            let mut other = tree.clone();
            other["nodes"][0]["nodes"][0][k] = v;
            assert_eq!(focused(&other, false), None);
        }
        // Demo mode strictly rejects non-fullscreen windows; live games allow borderless/windowed (fullscreen_mode=0).
        let mut windowed = tree.clone();
        windowed["nodes"][0]["nodes"][0]["fullscreen_mode"] = json!(0);
        assert_eq!(focused(&windowed, true), None);
        assert_eq!(
            focused(&windowed, false),
            Some(View {
                con: 17,
                pid: 123,
                shell: TargetShell::Wayland,
            })
        );
        tree["floating_nodes"] = json!([window]);
        assert_eq!(focused(&tree, false), None);
        assert!(in_game_scope("0::/app.slice/app-aurora-game42-789.scope", 42, 789));
        for s in [
            "1::/app-aurora-game42-789.scope",
            "0::/app-aurora-game42-789.scope.bad",
            "0::/app-aurora-game42-7890.scope",
            "0::/app-aurora-game43-789.scope",
        ] {
            assert!(!in_game_scope(s, 42, 789));
        }
    }

    #[test]
    fn accepts_focused_xwayland_game_view_in_non_demo_mode_only() {
        let proton_window = json!({
            "id": 42,
            "pid": 4567,
            "shell": "xwayland",
            "focused": true,
            "fullscreen_mode": 1,
            "type": "con",
            "app_id": null
        });
        let tree = json!({"nodes":[{"nodes":[proton_window.clone()]}]});
        assert_eq!(
            focused(&tree, false),
            Some(View {
                con: 42,
                pid: 4567,
                shell: TargetShell::XWayland,
            })
        );
        // Demo mode strictly restricts to native xdg_shell org.aurora.Odin3Present.
        assert_eq!(focused(&tree, true), None);

        // Fullscreen mode 2 (global fullscreen) is also accepted for XWayland games.
        let mut global_fs = tree.clone();
        global_fs["nodes"][0]["nodes"][0]["fullscreen_mode"] = json!(2);
        assert_eq!(
            focused(&global_fs, false),
            Some(View {
                con: 42,
                pid: 4567,
                shell: TargetShell::XWayland,
            })
        );

        // Unfocused XWayland windows remain rejected; non-fullscreen XWayland game windows are accepted.
        let mut unfocused = tree.clone();
        unfocused["nodes"][0]["nodes"][0]["focused"] = json!(false);
        assert_eq!(focused(&unfocused, false), None);

        let mut windowed = tree.clone();
        windowed["nodes"][0]["nodes"][0]["fullscreen_mode"] = json!(0);
        assert_eq!(
            focused(&windowed, false),
            Some(View {
                con: 42,
                pid: 4567,
                shell: TargetShell::XWayland,
            })
        );
    }

    #[test]
    fn shortcut_owner_enforces_private_session_gate_and_non_launcher_view() {
        // Private session gate: requires AURORA_ODIN_SESSION=1 and rejects probe envs.
        assert!(private_session_owner_allowed(Owner::Shortcut, Some("1"), false, false));
        assert!(!private_session_owner_allowed(Owner::Shortcut, None, false, false));
        assert!(!private_session_owner_allowed(Owner::Shortcut, Some("0"), false, false));
        assert!(!private_session_owner_allowed(Owner::Shortcut, Some("1"), true, false));
        assert!(!private_session_owner_allowed(Owner::Shortcut, Some("1"), false, true));
        assert!(!private_session_owner_allowed(Owner::Shortcut, Some("1"), true, true));

        // Game(0) and Demo are rejected by the live private-session gate; Game(id > 0) is accepted.
        assert!(private_session_owner_allowed(Owner::Game(42), Some("1"), false, false));
        assert!(!private_session_owner_allowed(Owner::Game(0), Some("1"), false, false));
        assert!(!private_session_owner_allowed(Owner::Demo, Some("1"), false, false));

        // Non-launcher same-UID validation rejects launcher PID, wrong UID, missing /proc, and PID <= 1.
        assert!(is_same_uid_non_launcher_pid(4567, 1000, Some(1000), 1000));
        assert!(!is_same_uid_non_launcher_pid(1000, 1000, Some(1000), 1000));
        assert!(!is_same_uid_non_launcher_pid(4567, 1000, Some(0), 1000));
        assert!(!is_same_uid_non_launcher_pid(4567, 1000, None, 1000));
        assert!(!is_same_uid_non_launcher_pid(1, 1000, Some(1000), 1000));

        // Shortcut views use focused(&tree, false): accept non-SteamInRust windows, reject Aurora itself.
        let shortcut_window = json!({
            "id": 88,
            "pid": 9001,
            "shell": "xdg_shell",
            "focused": true,
            "fullscreen_mode": 1,
            "type": "con",
            "app_id": "org.nonsteam.Game"
        });
        let shortcut_tree = json!({"nodes": [{"nodes": [shortcut_window]}]});
        assert_eq!(
            focused(&shortcut_tree, false),
            Some(View {
                con: 88,
                pid: 9001,
                shell: TargetShell::Wayland,
            })
        );
        let mut launcher_tree = shortcut_tree;
        launcher_tree["nodes"][0]["nodes"][0]["app_id"] = json!("SteamInRust");
        assert_eq!(focused(&launcher_tree, false), None);
    }
}
