//! Keyboard and explicit game-window selection in the private compositor.
//! Validate focus, ownership and compositor peer before acting. No titles
//! or process environments leave the worker.
use super::{Result, focus, ipc};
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
    xid: Option<u32>,
}

impl View {
    fn from_node(node: &Value, con: u64, pid: u32, shell: TargetShell) -> Option<Self> {
        // On XWayland the same process can replace a client inside the same
        // container. When Sway supplies an X11 id, bind that identity too.
        let xid = match (shell, node.get("window")) {
            (TargetShell::XWayland, Some(v)) if !v.is_null() => {
                Some(u32::try_from(v.as_u64()?).ok().filter(|id| *id != 0)?)
            }
            _ => None,
        };
        Some(Self { con, pid, shell, xid })
    }
}

fn focused(tree: &Value, demo: bool) -> Option<View> {
    focused_app(tree, demo, None)
}

fn keyboard_view(node: &Value, demo: bool, app: Option<u32>) -> Option<View> {
    let shell = match node["shell"].as_str()? {
        "xdg_shell" => TargetShell::Wayland,
        "xwayland" if !demo => TargetShell::XWayland,
        _ => return None,
    };
    if !matches!(node["type"].as_str(), Some("con" | "floating_con"))
        || !matches!(node["fullscreen_mode"].as_u64(), Some(0..=2))
        || (shell == TargetShell::Wayland && focus::is_transient_or_placeholder_focus(node))
        || node["visible"] == false || node["sticky"] == true
        || node["scratchpad_state"].as_str().is_some_and(|v| v != "none")
        || [node["app_id"].as_str(), node["window_properties"]["class"].as_str()]
            .into_iter().flatten().any(|s| s.eq_ignore_ascii_case("SteamInRust"))
        || node["window_properties"]["window_type"].as_str().is_some_and(|v|
            matches!(v, "dock" | "desktop" | "notification" | "tooltip" | "popup_menu"))
        || app.zip(focus::steam_app_id(node)).is_some_and(|(wanted, actual)| wanted != actual)
        || (demo && (node["type"] != "con" || node["fullscreen_mode"] == 0
            || node["app_id"] != "org.aurora.Odin3Present"))
    {
        return None;
    }
    View::from_node(
        node, node["id"].as_u64().filter(|&id| id > 0)?,
        u32::try_from(node["pid"].as_u64()?).ok().filter(|&pid| pid > 1)?, shell,
    )
}

fn focused_app(tree: &Value, demo: bool, app: Option<u32>) -> Option<View> {
    focused_app_and_workspace(tree, demo, app).map(|(view, _)| view)
}

fn focused_app_and_workspace(tree: &Value, demo: bool, app: Option<u32>) -> Option<(View, Option<u64>)> {
    // An invalid second focused client makes the seat ambiguous too.
    let mut leaves = Vec::new();
    let mut nodes = vec![tree];
    while let Some(node) = nodes.pop() {
        if node["focused"] == true && (node["shell"].is_string() || node["pid"].is_number()) {
            leaves.push(keyboard_view(node, demo, app));
            if leaves.len() > 1 { return None; }
        }
        for list in ["nodes", "floating_nodes"] {
            nodes.extend(node[list].as_array().into_iter().flatten());
        }
    }
    let view = leaves.pop().flatten()?;
    let workspace = if view.shell == TargetShell::Wayland {
        let (seat, scene) = focus::focused_native_view(tree)?;
        if seat.id != view.con || seat.pid != view.pid { return None; }
        scene.workspace
    } else {
        None
    };
    Some((view, workspace))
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
        if in_output && keyboard_view(node, false, None) == Some(window)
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
    // For native Sway clients, the IPC rect already starts below any Sway
    // titlebars (including stacked ones); window_rect is relative to it.
    // Use live client size, not the unscaled/requested "geometry".
    let mut client = GeometryRect::parse(&node["window_rect"])?;
    if initial.shell == TargetShell::XWayland && client.origin[1] == 0
        && let Some(title_height) = node["deco_rect"]["height"].as_u64()
    {
        // Leave the existing XWayland projection unchanged.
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

fn stable_placement(first: Option<FloatingPlacement>, last: Option<FloatingPlacement>) -> Option<FloatingPlacement> {
    let first = first?;
    (last == Some(first)).then_some(first)
}

// Geometry is optional, but a focus change already read from the compositor
// is not. Publish each seat observation before the next cancellable IPC read:
// a timeout, malformed reply or disconnect must not revive the old editor.
async fn sample_floating_placement<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin>(
    socket: &mut S, initial: OwnedWindow, app: u32, pid: u32, layer_output: &str,
    mut observe: impl FnMut(bool) -> bool,
) -> Result<Option<FloatingPlacement>> {
    let current = |tree: &Value| focused_app_and_workspace(tree, false, Some(app))
        == Some((initial.view, initial.native_workspace));
    let before = ipc::outputs(socket).await?;
    let native = initial.view.shell == TargetShell::Wayland;
    let first = ipc::window_tree(socket).await?;
    let first_current = current(&first);
    if native && !first_current {
        observe(false);
        return Ok(None);
    }
    let last = ipc::window_tree(socket).await?;
    let last_current = current(&last);
    if native && !last_current {
        observe(false);
        return Ok(None);
    }
    let after = ipc::outputs(socket).await?;
    // Geometry still requires both matching trees, stable outputs and a live
    // local ticket. Keep the existing XWayland route and its check order.
    let mut placement = |tree: &Value, current| {
        if !observe(current) { return None; }
        floating_placement_from_tree(initial.view, pid, layer_output, tree, &before, &after)
    };
    Ok(stable_placement(placement(&first, first_current), placement(&last, last_current)))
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

    async fn view(&self) -> Result<OwnedWindow> {
        let mut socket = self.connect(&self.path).await?;
        let tree = ipc::window_tree(&mut socket).await?;
        let app = match self.owner { Owner::Game(id) => Some(id), _ => None };
        let (v, native_workspace) = focused_app_and_workspace(&tree, matches!(self.owner, Owner::Demo), app)
            .ok_or("no unique focused game window")?;
        // A container/PID pair alone cannot distinguish two X11 clients
        // replaced in place. Keep geometry/focus discovery separate from
        // permission to type when the compositor cannot identify that client.
        if v.shell == TargetShell::XWayland && v.xid.is_none() {
            return Err("unverified X11 input target".into());
        }
        let started = process_start(v.pid).ok_or("unavailable input process")?;
        let valid = match self.owner {
            Owner::Demo => fs::read_link(format!("/proc/{}/exe", v.pid))? == Path::new("/app/odin3-present"),
            Owner::Game(id) => owned_window_start(v.pid, id) == Some(started),
            Owner::Shortcut => same_uid_non_launcher(v.pid),
        };
        if !valid {
            return Err("wrong input owner".into());
        }
        if process_start(v.pid) != Some(started) { return Err("input process changed".into()); }
        Ok(OwnedWindow { view: v, started, native_workspace })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct OwnedWindow {
    view: View,
    started: u64,
    native_workspace: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct GameWindowSwitch {
    app_id: u32,
    compositor: i32,
    compositor_started: Option<u64>,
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
        let Some(view) = View::from_node(node, v.id, v.pid, shell) else { continue };
        if v.pid == std::process::id() && shell == TargetShell::Wayland
            && node["type"] == "con" && node["app_id"] == "SteamInRust"
        {
            if home.replace(OwnedWindow { view, started: 0, native_workspace: None }).is_some() { return None; }
        } else {
            let Some(role) = focus::surface_role(node) else { continue };
            if focus::steam_app_id(node).is_some_and(|id| id != app_id) { continue; }
            let Some(stamp) = started(v.pid) else { continue };
            windows.push((OwnedWindow { view, started: stamp, native_workspace: None }, role));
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
    Some(GameWindowSwitch { app_id, compositor, compositor_started: None, from, to,
        release: release.filter(|v| v.id != to.view.con), promote: role == focus::SurfaceRole::Main })

}

fn process_start(pid: u32) -> Option<u64> {
    let raw = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (comm, tail) = raw.rsplit_once(") ")?;
    let comm = comm.split_once(" (")?.1;
    if ["conhost.exe", "wineconsole.exe", "winedbg"].iter().any(|name| comm.eq_ignore_ascii_case(name))
        || tail.starts_with("Z ") || tail.starts_with("X ") { return None; }
    tail.split_ascii_whitespace().nth(19)?.parse::<u64>().ok().filter(|&v| v != 0)
}

fn owned_window_start(pid: u32, app_id: u32) -> Option<u64> {
    if !same_uid_non_launcher(pid) { return None; }
    let before = process_start(pid)?;
    let group = fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    (in_game_scope(&group, app_id, std::process::id()) && process_start(pid) == Some(before)).then_some(before)
}

/// Identity of the one real local non-Steam child tracked by Library. This
/// is not an AppID and conveys no right to use the Steam navigation protocol.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ShortcutBatteryScope {
    pub owner: u64,
    pub login: u64,
    pub account_generation: u64,
    pub serial: u64,
    pub pid: u32,
    pub birth: u64,
}

impl ShortcutBatteryScope {
    pub(crate) fn valid(self) -> bool {
        self.owner != 0 && self.login != 0 && self.account_generation != 0
            && self.serial != 0 && self.pid > 1 && self.birth != 0
    }
}

/// Refuse arbitrary same-UID windows or a profile-derived AppID. Only a
/// still-live, direct child with the actual PID returned by Library is
/// supported here; an unproved wrapper/descendant is intentionally OPEN.
pub(crate) fn shortcut_battery_birth(pid: u32) -> Option<u64> {
    if !same_uid_non_launcher(pid) { return None; }
    let started = process_start(pid)?;
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tail = stat.rsplit_once(") ")?.1;
    let parent = tail.split_ascii_whitespace().nth(1)?.parse::<u32>().ok()?;
    (parent == std::process::id() && process_start(pid) == Some(started)).then_some(started)
}

// The existing exclusive native menu can hide explicit focus while keeping
// the remembered focus path. Only use that path when the worker separately
// owns an actual, unrevoked keyboard Enter on its mapped surface.
#[derive(Clone, Debug, PartialEq, Eq)]
struct ShortcutBatteryView {
    view: View,
    workspace: u64,
    output: String,
    output_id: u64,
    bounds: [i64; 4],
}

fn shortcut_battery_view(tree: &Value, pid: u32, exclusive: bool) -> Option<ShortcutBatteryView> {
    let target = if exclusive { switch_focus_id(tree)? } else { focused_app(tree, false, None)?.con };
    let workspace = ipc::active_workspace_one(tree)?;
    let workspace_id = workspace["id"].as_u64().filter(|&id| id != 0)?;
    // active_workspace_one has proved this workspace belongs to the only
    // active managed output. Bind the actual connector (not a category),
    // its compositor object and its logical bounds across both observations.
    let output = tree["nodes"].as_array()?.iter()
        .find(|o| o["type"] == "output" && o["active"] == true && o["name"] == workspace["output"])?;
    let name = output["name"].as_str()?;
    let output_id = output["id"].as_u64().filter(|&id| id != 0)?;
    let rect = &output["rect"];
    let bounds = [rect["x"].as_i64()?, rect["y"].as_i64()?,
                  rect["width"].as_i64()?, rect["height"].as_i64()?];
    let mut stack = vec![workspace];
    let mut result = None;
    while let Some(node) = stack.pop() {
        for name in ["nodes", "floating_nodes"] {
            stack.extend(node[name].as_array().into_iter().flatten());
        }
        if !node["shell"].is_string() || node["visible"] != true { continue; }
        // Reject mixed visible targets, even if they share the same process.
        let view = keyboard_view(node, false, None)?;
        if node["type"] != "con" || view.shell != TargetShell::Wayland
            || view.pid != pid || view.con != target || result.replace(view).is_some()
        { return None; }
    }
    result.map(|view| ShortcutBatteryView {
        view, workspace: workspace_id, output: name.to_owned(), output_id, bounds,
    })
}

/// Read-only proof held by the same Wayland worker. Both acquisition and
/// use require the actual compositor peer, one seat, two identical snapshots,
/// and the original exact native window plus direct child birth.
pub(crate) struct ShortcutBatteryWindow {
    scope: ShortcutBatteryScope,
    session: Session,
    compositor_birth: u64,
    rt: Runtime,
    view: ShortcutBatteryView,
}

impl ShortcutBatteryWindow {
    pub(crate) fn begin(scope: ShortcutBatteryScope, fd: std::os::fd::RawFd) -> Option<Self> {
        if !scope.valid() { return None; }
        let session = Session::current(Owner::Shortcut).ok()?;
        let peer = u32::try_from(session.compositor).ok()?;
        let compositor_birth = process_start(peer)?;
        crate::odin_session::verify_sway_fd(fd, peer).ok()?;
        let rt = Builder::new_current_thread().enable_io().enable_time().build().ok()?;
        let view = Self::observe(&rt, &session, scope, false)?;
        (process_start(peer) == Some(compositor_birth)).then_some(Self {
            scope, session, compositor_birth, rt, view,
        })
    }

    fn observe(rt: &Runtime, session: &Session, scope: ShortcutBatteryScope, exclusive: bool) -> Option<ShortcutBatteryView> {
        if shortcut_battery_birth(scope.pid) != Some(scope.birth) { return None; }
        let result = rt.block_on(async {
            timeout(Duration::from_millis(150), async {
                let mut s = session.connect(&session.path).await.ok()?;
                if !ipc::one_seat(&mut s).await.ok()? { return None; }
                let first = shortcut_battery_view(&ipc::window_tree(&mut s).await.ok()?, scope.pid, exclusive)?;
                let second = shortcut_battery_view(&ipc::window_tree(&mut s).await.ok()?, scope.pid, exclusive)?;
                (first == second).then_some(first)
            }).await.ok().flatten()
        })?;
        (shortcut_battery_birth(scope.pid) == Some(scope.birth)).then_some(result)
    }

    pub(crate) fn recheck(&self, scope: ShortcutBatteryScope, fd: std::os::fd::RawFd) -> bool {
        let Ok(session) = Session::current(Owner::Shortcut) else { return false; };
        let Ok(peer) = u32::try_from(session.compositor) else { return false; };
        scope == self.scope && session.path == self.session.path
            && session.compositor == self.session.compositor
            && process_start(peer) == Some(self.compositor_birth)
            && crate::odin_session::verify_sway_fd(fd, peer).is_ok()
            && Self::observe(&self.rt, &self.session, scope, true).as_ref() == Some(&self.view)
            && process_start(peer) == Some(self.compositor_birth)
    }
}

// Passive native HUD must observe the real direct child and unique foreground
// window independently of the menu's cancel-only witness. The layer's own
// output and the compositor's current physical activation are both required.
fn shortcut_hud_activation(outputs: &Value) -> Option<u64> {
    let mut active = outputs.as_array()?.iter().filter(|o| o["active"] == true);
    let output = active.next()?;
    if active.next().is_some() || output["name"] != "DSI-1"
        || output["non_desktop"] == true { return None; }
    let live = output.get("aurora_live_output")?;
    (live["version"].as_u64() == Some(1)).then_some(())?;
    live["activation"].as_u64().filter(|v| *v != 0)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
pub(crate) fn observe_shortcut_hud(
    lease: &crate::builtin::library::ShortcutRunLease,
    fd: std::os::fd::RawFd, output_generation: u64, output_name: &str,
) -> Option<crate::overlay::ManagedShortcutHudKey> {
    use crate::overlay::ManagedShortcutHudKey;
    if output_generation == 0 || output_name != "DSI-1" || !lease.is_live()
        || shortcut_battery_birth(lease.pid) != Some(lease.start_ticks) { return None; }
    let session = Session::current(Owner::Shortcut).ok()?;
    let peer = u32::try_from(session.compositor).ok()?;
    let compositor_birth = process_start(peer)?;
    crate::odin_session::verify_sway_fd(fd, peer).ok()?;
    let rt = Builder::new_current_thread().enable_io().enable_time().build().ok()?;
    let (view, activation) = rt.block_on(async {
        timeout(Duration::from_millis(150), async {
            let mut s = session.connect(&session.path).await.ok()?;
            if !ipc::one_seat(&mut s).await.ok()? { return None; }
            let activation = shortcut_hud_activation(&ipc::outputs(&mut s).await.ok()?)?;
            let first = shortcut_battery_view(&ipc::window_tree(&mut s).await.ok()?, lease.pid, false)?;
            let second = shortcut_battery_view(&ipc::window_tree(&mut s).await.ok()?, lease.pid, false)?;
            let after = shortcut_hud_activation(&ipc::outputs(&mut s).await.ok()?)?;
            (first == second && first.output == "DSI-1" && activation == after).then_some((first, activation))
        }).await.ok().flatten()
    })?;
    if !lease.is_live() || shortcut_battery_birth(lease.pid) != Some(lease.start_ticks)
        || process_start(peer) != Some(compositor_birth)
        || crate::odin_session::verify_sway_fd(fd, peer).is_err() { return None; }
    let key = ManagedShortcutHudKey { owner: lease.owner, launch_epoch: lease.launch_epoch,
        shortcut: lease.key, serial: lease.serial, pid: lease.pid, start_ticks: lease.start_ticks,
        window: view.view.con, workspace: view.workspace, compositor_pid: peer, compositor_birth,
        output_activation: activation, output_generation };
    key.matches_lease(lease).then_some(key)
}

#[cfg(test)]
#[test]
fn w33_shortcut_hud_requires_current_physical_output_activation() {
    use serde_json::json;
    let good = json!([{"name":"DSI-1","active":true,"non_desktop":false,
        "aurora_live_output":{"version":1,"activation":71,"commit_seq":0,"present_ns":0,"direct":null}}]);
    assert_eq!(shortcut_hud_activation(&good), Some(71)); // activation, not a frame receipt
    for bad in [
        json!([{"name":"DSI-1","active":true}]),
        json!([{"name":"DSI-1","active":false,"aurora_live_output":{"version":1,"activation":71}}]),
        json!([{"name":"HEADLESS-1","active":true,"aurora_live_output":{"version":1,"activation":71}}]),
        json!([{"name":"DSI-1","active":true,"aurora_live_output":{"version":1,"activation":0}}]),
        json!([good[0].clone(), {"name":"HDMI-A-1","active":true}]),
        json!([good[0].clone(), good[0].clone()]),
    ] { assert_eq!(shortcut_hud_activation(&bad), None); }
}

#[cfg(test)]
#[test]
fn w26_shortcut_battery_window_requires_unique_exact_native_target() {
    use serde_json::json;
    let game = json!({"id":41,"pid":500,"type":"con","shell":"xdg_shell","app_id":"fixture",
                      "visible":true,"focused":true,"fullscreen_mode":1,"nodes":[],"floating_nodes":[]});
    let scene = |children: Vec<Value>| json!({"type":"root","focus":[2],"nodes":[{
        "id":2,"type":"output","name":"DSI-1","active":true,"current_workspace":"1","focus":[3],
        "rect": {"x": 0, "y": 0, "width": 1920, "height": 1080},
        "nodes":[{"id":3,"type":"workspace","name":"1","output":"DSI-1","focus":[41],
                  "rect":{"x":0,"y":0,"width":1920,"height":1080},
                  "nodes":children,"floating_nodes":[]}]
    }]});
    let first = shortcut_battery_view(&scene(vec![game.clone()]), 500, false).unwrap();
    assert_eq!(first.view.con, 41);
    assert!(shortcut_battery_view(&scene(vec![game.clone()]), 501, false).is_none());
    let mut hidden_focus = game.clone();
    hidden_focus["focused"] = json!(false);
    assert!(shortcut_battery_view(&scene(vec![hidden_focus.clone()]), 500, false).is_none());
    assert_eq!(shortcut_battery_view(&scene(vec![hidden_focus]), 500, true).as_ref(), Some(&first));
    let mut other = game.clone(); other["id"] = json!(42); other["focused"] = json!(false);
    assert!(shortcut_battery_view(&scene(vec![game.clone(), other]), 500, true).is_none());
    let mut changed = game.clone(); changed["id"] = json!(42);
    assert_ne!(shortcut_battery_view(&scene(vec![changed]), 500, true), Some(first));
    let mut x11 = game; x11["shell"] = json!("xwayland");
    assert!(shortcut_battery_view(&scene(vec![x11]), 500, true).is_none());
}

#[cfg(test)]
#[test]
fn w53_shortcut_binding_rejects_connection_or_mode_changes_between_reads() {
    use serde_json::json;
    let scene = |name: &str, id: u64, x: i64, width: i64| {
        let rect = json!({"x":x, "y":0, "width":width, "height":1440});
        json!({"type":"root","focus":[id],"nodes":[{
            "type":"output","name":name,"id":id,"active":true,"current_workspace":"1","focus":[3],
            "rect":rect.clone(),"nodes":[{
                "id":3,"type":"workspace","name":"1","output":name,"focus":[41],"rect":rect,
                "floating_nodes":[],"nodes":[{
                    "id":41,"pid":500,"type":"con","shell":"xdg_shell","app_id":"fixture",
                    "visible":true,"focused":true,"fullscreen_mode":1,"nodes":[],"floating_nodes":[]
                }]
            }]
        }]})
    };
    let observe = |tree: &Value| shortcut_battery_view(tree, 500, false);
    let original = observe(&scene("DP-1", 2, -2560, 2560)).unwrap();
    assert_eq!(original.output, "DP-1");
    assert_eq!(observe(&scene("DP-1", 2, -2560, 2560)).as_ref(), Some(&original));
    // Reacquiring can see a valid new target; it may never satisfy the old
    // binding, even when PID, workspace ID, and window ID were reused.
    for changed in [
        scene("DP-2", 2, -2560, 2560), scene("HDMI-A-1", 2, -2560, 2560),
        scene("DP-1", 92, -2560, 2560), scene("DP-1", 2, 0, 2560),
        scene("DP-1", 2, -2560, 3840),
    ] {
        assert_ne!(observe(&changed).unwrap(), original);
    }
    for name in ["WL-1", "X11-1", "HEADLESS-2"] {
        assert!(observe(&scene(name, 2, 0, 1920)).is_none());
    }
    assert!(observe(&scene("DP-1", 0, 0, 1920)).is_none());
    let mut mixed = scene("DP-1", 2, 0, 2560);
    mixed["nodes"].as_array_mut().unwrap().push(json!({"type":"output","name":"HDMI-A-1",
        "id":42,"active":true,"current_workspace":"2","nodes":[]}));
    assert!(observe(&mixed).is_none());
}

/// Run only on the menu's worker; caller shows the row only for a proven pair.
pub(crate) fn probe_game_window_switch(app_id: u32) -> Option<GameWindowSwitch> {
    let session = Session::current(Owner::Game(app_id)).ok()?;
    let birth = process_start(u32::try_from(session.compositor).ok()?)?;
    let rt = Builder::new_current_thread().enable_io().enable_time().build().ok()?;
    rt.block_on(async {
        timeout(Duration::from_millis(500), async {
            let mut socket = session.connect(&session.path).await.ok()?;
            let tree = ipc::window_tree(&mut socket).await.ok()?;
            let mut plan = owned_window_switch(&tree, app_id, session.compositor, |pid| owned_window_start(pid, app_id))?;
            if process_start(session.compositor as u32) != Some(birth) { return None; }
            plan.compositor_started = Some(birth);
            Some(plan)
        }).await.ok().flatten()
    })
}

pub(crate) fn switch_game_window(plan: GameWindowSwitch, cancelled: &std::sync::atomic::AtomicBool) -> bool {
    use std::sync::atomic::Ordering;
    let Ok(session) = Session::current(Owner::Game(plan.app_id)) else { return false };
    let Some(birth) = plan.compositor_started else { return false };
    if session.compositor != plan.compositor || process_start(session.compositor as u32) != Some(birth) || cancelled.load(Ordering::Acquire) {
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
            let fresh = fresh.map(|mut p| { p.compositor_started = process_start(session.compositor as u32); p });
            if fresh != Some(plan) || cancelled.load(Ordering::Acquire) { return Ok(false); }
            // The exact plan still includes the covering view. Leave it
            // untouched until Sway applies the verified target itself.
            let target = focus::View { id: plan.to.view.con, pid: plan.to.view.pid };
            if cancelled.load(Ordering::Acquire) || !ipc::present_owned(&mut socket, target, plan.promote).await? {
                return Ok::<_, Box<dyn std::error::Error>>(false);
            }
            let tree = ipc::window_tree(&mut socket).await?;
            let verified = owned_window_switch(&tree, plan.app_id, session.compositor, |pid| {
                owned_window_start(pid, plan.app_id)
            });
            Ok(!cancelled.load(Ordering::Acquire) && process_start(session.compositor as u32) == Some(birth)
                && verified.is_some_and(|switch| switch.from == plan.to))
        }).await.is_ok_and(|result| result.is_ok_and(|focused| focused))
    })
}

// Once a checked target is lost, a later matching IPC sample cannot renew its
// lease. Only a new keyboard request may capture a new target.
#[derive(Default)]
struct InputLease(std::sync::atomic::AtomicBool);

impl InputLease {
    fn live(&self) -> bool {
        !self.0.load(std::sync::atomic::Ordering::Acquire)
    }

    fn observe(&self, stable: bool) -> bool {
        if !stable {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
        self.live()
    }
}

pub(crate) struct Guard {
    lease: InputLease,
    rt: Runtime,
    session: Session,
    initial: OwnedWindow,
    ticket: u64,
}

impl Guard {
    pub(crate) fn connect(owner: Owner, ticket: u64) -> Result<(Option<Self>, Connection)> {
        // The host reserves before spawning this worker. A slow predecessor
        // can no longer obtain a new ticket after a replacement was opened.
        if let Owner::Game(app) = owner {
            if !pending_focus(RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), ticket, app) {
                return Err("retired keyboard request".into());
            }
        } else if ticket != 0 { return Err("invalid keyboard request".into()); }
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
        if let Owner::Game(app) = owner
            && !bind_focus(&mut RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner()),
                ticket, app, session.compositor, initial)
        {
            return Err("retired keyboard request".into());
        }
        eprintln!("aurora-osk: target={}", match initial.map(|w| w.view.shell) {
            Some(TargetShell::Wayland) => "wayland", Some(TargetShell::XWayland) => "xwayland", None => "unverified",
        });
        Ok((initial.map(|initial| Self { rt, session, initial, ticket, lease: InputLease::default() }), conn))
    }

    fn owns_ticket(&self) -> bool {
        self.ticket == 0 || ticket_can_deliver(
            RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), self.ticket, self.initial)
    }

    fn observe_target(&self, stable: bool) -> bool {
        let live = self.lease.observe(stable && self.owns_ticket());
        if !live && self.ticket != 0 {
            if let Some(r) = RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner()).as_mut()
                && r.ticket == self.ticket {
                r.original = None;
                r.revoked = true;
            }
        }
        live
    }

    pub(crate) fn can_locate_floating(&self, pid: u32) -> bool {
        let Owner::Game(app) = self.session.owner else { return false; };
        self.lease.live() && self.owns_ticket() && self.initial.view.pid == pid
            && owned_window_start(pid, app) == Some(self.initial.started)
    }

    /// Rendering metadata only; this does not grant permission to deliver input.
    pub(crate) fn floating_is_xwayland(&self) -> bool {
        self.initial.view.shell == TargetShell::XWayland
    }

    pub(crate) fn floating_placement(&self, pid: u32, layer_output: &str) -> Option<FloatingPlacement> {
        let Owner::Game(app) = self.session.owner else { return None; };
        if !self.can_locate_floating(pid) { return None; }
        let placement = self.rt.block_on(async {
            timeout(Duration::from_millis(35), async {
                let mut socket = self.session.connect(&self.session.path).await?;
                sample_floating_placement(&mut socket, self.initial, app, pid, layer_output,
                    |stable| self.observe_target(stable)).await
            })
            .await
            .ok()?
            .ok()?
        })?;
        self.can_locate_floating(pid).then_some(placement)
    }

    /// Enqueue one local input transaction while its Aurora request ticket is
    /// still current. The Sway samples validate the external window; this
    /// lock closes the local race with a newer keyboard taking its ticket.
    pub(crate) fn with_current_focus<R>(&self, send: impl FnOnce() -> R) -> Option<R> {
        if !self.unchanged() { return None; }
        if self.ticket == 0 { return self.lease.live().then(send); }
        let owner = RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner());
        let current = ticket_can_deliver(owner.as_ref(), self.ticket, self.initial);
        self.lease.observe(current).then(send)
    }

    pub(crate) fn unchanged(&self) -> bool {
        if !self.lease.live() || !self.owns_ticket() {
            return self.lease.observe(false);
        }
        let stable = self.rt.block_on(async {
            // A Proton child or a native transient can share a PID with its
            // predecessor. Require the exact container, shell and process
            // generation to survive both seat samples within one total budget.
            timeout(Duration::from_millis(300), async {
                if self.session.view().await? != self.initial { return Ok(false); }
                Ok::<_, Box<dyn std::error::Error>>(self.session.view().await? == self.initial)
            }).await.is_ok_and(|result| result.unwrap_or(false))
        });
        // A newer request can have acquired the same game window while the
        // two queries were in flight. It must not inherit this editor's text.
        self.observe_target(stable)
    }
}


/// The native menu worker owns this lease from before its actual layer map to
/// the teardown roundtrip. Neither a namespace nor cached UI state authorizes
/// a fullscreen command. While the exclusive layer is active Sway's command
/// can transiently focus the underlying game, so we only observe there.
#[cfg(target_os = "linux")]
pub(crate) struct ManagedMenuFullscreen {
    rt: Runtime,
    session: Session,
    original: focus::MenuFullscreen,
    dropped_under_layer: bool,
}

#[cfg(target_os = "linux")]
impl ManagedMenuFullscreen {
    pub(crate) fn begin() -> Option<Self> {
        let session = Session::current(Owner::Shortcut).ok()?;
        let rt = Builder::new_current_thread().enable_io().enable_time().build().ok()?;
        let launcher = std::process::id();
        let original = rt.block_on(async {
            timeout(Duration::from_millis(250), async {
                let mut s = session.connect(&session.path).await.ok()?;
                if !ipc::one_seat(&mut s).await.ok()? { return None; }
                let first = focus::managed_menu_scene(&ipc::window_tree(&mut s).await.ok()?, launcher,
                    None, focus::MenuPhase::Before, |pid| focus::process(pid, launcher))?;
                focus::managed_menu_scene(&ipc::window_tree(&mut s).await.ok()?, launcher,
                    Some(&first), focus::MenuPhase::Before, |pid| focus::process(pid, launcher))
            }).await.ok().flatten()
        })?;
        Some(Self { rt, session, original, dropped_under_layer: false })
    }

    /// Only a PID crosses this boundary. A nested output is never allowed
    /// to mint a fullscreen restoration lease or issue a focus command.
    pub(crate) fn navigation_peer(
        physical: Option<&Self>, fd: std::os::fd::RawFd, game: (u64, u32, u64),
    ) -> std::result::Result<u32, &'static str> {
        let launcher = std::process::id();
        let (owner, app, _) = game;
        if owner == 0 || app == 0
            || !matches!(env::var("AURORA_COMPOSITOR").as_deref(), Ok("sway" | "sway-vk"))
        { return Err("no_peer"); }
        let session = Session::current(Owner::Game(app)).map_err(|_| "no_peer")?;
        let peer = session.compositor.try_into().map_err(|_| "no_peer")?;
        crate::odin_session::verify_sway_fd(fd, peer).map_err(|_| "no_peer")?;
        let nested = env::var("AURORA_WAYLAND_SESSION").as_deref() == Ok("nested");
        let rt = Builder::new_current_thread().enable_io().enable_time().build().map_err(|_| "no_peer")?;
        rt.block_on(async {
            timeout(Duration::from_millis(250), async {
                let mut s = session.connect(&session.path).await.map_err(|_| "no_peer")?;
                if !ipc::one_seat(&mut s).await.map_err(|_| "seat")? { return Err("seat"); }
                let proof = if nested {
                    let first = focus::navigation_scene(&ipc::window_tree(&mut s).await.map_err(|_| "scene")?,
                        &session.path, peer, game, None)?;
                    focus::navigation_scene(&ipc::window_tree(&mut s).await.map_err(|_| "doublecheck")?,
                        &session.path, peer, game, Some(&first)).map_err(|_| "doublecheck")?
                } else {
                    let prior = physical.ok_or("scene")?;
                    if prior.session.compositor != session.compositor || prior.session.path != session.path {
                        return Err("no_peer");
                    }
                    focus::managed_menu_scene(&ipc::window_tree(&mut s).await.map_err(|_| "doublecheck")?, launcher,
                        Some(&prior.original), focus::MenuPhase::Before, |pid| focus::process(pid, launcher)).ok_or("doublecheck")?
                };
                proof.owns_game(app, launcher).then_some(proof.game.pid).ok_or("scene")
            }).await.unwrap_or(Err("ipc_timeout"))
        })
    }

    /// The Wayland worker calls this only while its own mapped exclusive
    /// keyboard still has a real Enter and no intervening Leave. No mutation.
    pub(crate) fn before_unmap(&mut self) {
        let launcher = std::process::id();
        self.dropped_under_layer = self.rt.block_on(async {
            timeout(Duration::from_millis(250), async {
                let mut s = self.session.connect(&self.session.path).await.ok()?;
                for _ in 0..2 {
                    focus::managed_menu_scene(&ipc::window_tree(&mut s).await.ok()?, launcher,
                        Some(&self.original), focus::MenuPhase::Exclusive, |pid| focus::process(pid, launcher))?;
                }
                Some(())
            }).await.ok().flatten().is_some()
        });
    }

    /// This call is made AFTER clearing layer interactivity, null commit,
    /// destruction, and compositor roundtrip. A directly focused same
    /// original game is necessary; no independent focus or game search.
    pub(crate) fn after_unmap(self) {
        if !self.dropped_under_layer { return; }
        let launcher = std::process::id();
        self.rt.block_on(async {
            let _ = timeout(Duration::from_millis(300), async {
                let mut s = self.session.connect(&self.session.path).await.ok()?;
                ipc::restore_managed_menu(&mut s, &self.original, launcher,
                    |pid| focus::process(pid, launcher)).await.ok()
            }).await;
        });
    }
}
// OSK layers are keyboard-interactivity=None: when the original client still
// owns the seat, restoration is deliberately a no-op. Do not select some other
// game window by app id when that client disappears or the user changes focus.
#[derive(Clone, Copy)]
struct ReturnFocus {
    ticket: u64, app: u32, compositor: i32, original: Option<OwnedWindow>,
    revoked: bool, retired: Option<std::time::Instant>,
}
impl ReturnFocus {
    fn pending(ticket: u64, app: u32) -> Self {
        Self { ticket, app, compositor: 0, original: None, revoked: false, retired: None }
    }
}
fn pending_focus(record: Option<&ReturnFocus>, ticket: u64, app: u32) -> bool {
    ticket != 0 && record.is_some_and(|r| r.ticket == ticket && r.app == app
        && r.compositor == 0 && !r.revoked && r.retired.is_none())
}
fn bind_focus(slot: &mut Option<ReturnFocus>, ticket: u64, app: u32,
    compositor: i32, original: Option<OwnedWindow>) -> bool {
    if compositor <= 1 || !pending_focus(slot.as_ref(), ticket, app) { return false; }
    let r = slot.as_mut().expect("exact reservation checked");
    r.compositor = compositor;
    r.original = original;
    r.revoked = original.is_none();
    true
}
fn revoke_record(slot: &mut Option<ReturnFocus>, ticket: u64, retired: Option<std::time::Instant>) {
    if let Some(r) = slot.as_mut().filter(|r| ticket != 0 && r.ticket == ticket) {
        r.revoked = true;
        if let Some(at) = retired { r.retired.get_or_insert(at); }
    }
}
fn ticket_can_deliver(record: Option<&ReturnFocus>, ticket: u64, window: OwnedWindow) -> bool {
    record.is_some_and(|r| r.ticket == ticket && r.compositor > 1 && !r.revoked
        && r.retired.is_none() && r.original == Some(window))
}

static RETURN_FOCUS: std::sync::Mutex<Option<ReturnFocus>> = std::sync::Mutex::new(None);

// Synchronous Host creation order, not asynchronous worker connect order.
pub(crate) fn reserve_focus_ticket(owner: Owner) -> u64 {
    let Owner::Game(app) = owner else { return 0; };
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let mut slot = RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner());
    // Same lock as ordinary Overlay close: an OSK visit always supersedes a
    // queued generic return; the keyboard's exact-ticket rules do not change.
    revoke_overlay_focus_return();
    let ticket = NEXT.fetch_add(1, Ordering::Relaxed);
    *slot = Some(ReturnFocus::pending(ticket, app));
    ticket
}

// Close/cancel revokes delivery immediately, independently of worker teardown.
pub(crate) fn revoke_focus_ticket(ticket: u64) {
    if ticket != 0 { revoke_record(&mut RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner()), ticket, None); }
}
pub(crate) fn retire_focus_ticket(ticket: u64) {
    if ticket != 0 { revoke_record(&mut RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner()), ticket, Some(std::time::Instant::now())); }
}

#[cfg(test)]
#[test]
fn w36a_new_target_generation_or_ticket_rejects_queued_input() {
    let w = OwnedWindow { view: View { con: 2, pid: 3, shell: TargetShell::XWayland, xid: Some(4) }, started: 5, native_workspace: None };
    let mut r = ReturnFocus { ticket: 8, app: 1, compositor: 7, original: Some(w), revoked: false, retired: None };
    assert!(ticket_can_deliver(Some(&r), 8, w));
    assert!(!ticket_can_deliver(Some(&r), 9, w));
    assert!(!ticket_can_deliver(Some(&r), 8, OwnedWindow { started: 6, ..w }));
    r.retired = Some(std::time::Instant::now());
    assert!(!ticket_can_deliver(Some(&r), 8, w));
}

#[cfg(test)]
#[test]
fn w33_observed_focus_loss_cannot_revive_old_input_lease() {
    let lease = InputLease::default();
    assert!(lease.observe(true));
    assert!(!lease.observe(false));
    // Returning to the original con or a same-title replacement does not revive it.
    assert!(!lease.observe(true));
    assert!(InputLease::default().observe(true));
}

impl Drop for Guard {
    fn drop(&mut self) {
        retire_focus_ticket(self.ticket);
    }
}

// Only our own foreground launcher, on the original workspace, may hand the
// seat back. Never focus through somebody else's active client, even one from
// the same game process. Neither the window title nor any text is consulted.
fn may_return_from_home(tree: &Value, original: View, app: u32, launcher: u32) -> bool {
    let mut targets = Vec::new();
    let mut active = Vec::new();
    let mut nodes = vec![(tree, None)];
    while let Some((n, parent_ws)) = nodes.pop() {
        let ws = if n["type"] == "workspace" { n["id"].as_u64().filter(|&id| id != 0) } else { parent_ws };
        if n["focused"] == true && (n["shell"].is_string() || n["pid"].is_number()) {
            let own_home = n["pid"].as_u64() == Some(u64::from(launcher))
                && n["shell"] == "xdg_shell" && n["app_id"] == "SteamInRust";
            active.push(ws.filter(|_| own_home));
        }
        if n["id"].as_u64() == Some(original.con) {
            targets.push(ws.filter(|_| keyboard_view(n, false, Some(app)) == Some(original)));
        }
        for key in ["nodes", "floating_nodes"] {
            nodes.extend(n[key].as_array().into_iter().flatten().map(|child| (child, ws)));
        }
    }
    matches!((active.as_slice(), targets.as_slice()), ([Some(a)], [Some(t)]) if a == t)
}

async fn focus_exact(socket: &mut UnixStream, view: View, ticket: u64) -> Result<bool> {
    use tokio::io::AsyncReadExt;
    // A focus-only I3 RunCommand. The existing presentation operation also
    // changes borders, and is not appropriate when merely closing an IME.
    let cmd = format!("[con_id={} pid={}] focus", view.con, view.pid);
    let mut msg = b"i3-ipc".to_vec();
    msg.extend_from_slice(&(cmd.len() as u32).to_ne_bytes());
    msg.extend_from_slice(&0u32.to_ne_bytes());
    msg.extend_from_slice(cmd.as_bytes());
    // Wait for socket readiness without holding the generation lock, then
    // enqueue the exact small focus-only command under that same lock. A
    // partial/non-ready send is abandoned, never retried into a newer visit.
    socket.writable().await?;
    let sent = {
        let record = RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner());
        return_ticket_current(record.as_ref(), ticket, std::time::Instant::now())
            && socket.try_write(&msg).is_ok_and(|n| n == msg.len())
    };
    if !sent { return Ok(false); }
    let mut header = [0u8; 14];
    socket.read_exact(&mut header).await?;
    if &header[..6] != b"i3-ipc" || header[10..] != [0u8; 4] { return Ok(false); }
    let len = u32::from_ne_bytes(header[6..10].try_into()?) as usize;
    if !(1..=8192).contains(&len) { return Ok(false); }
    let mut buf = vec![0; len];
    socket.read_exact(&mut buf).await?;
    let reply: Value = serde_json::from_slice(&buf)?;
    Ok(reply.as_array().is_some_and(|rows| rows.len() == 1 && rows[0]["success"] == true))
}

enum FocusReturn {
    NotKeyboard,
    LeaveUnchanged,
    Exact { ticket: u64, app: u32, compositor: i32, original: OwnedWindow },
}

fn take_focus_return(
    slot: &mut Option<ReturnFocus>, app_id: Option<u32>, expected: Option<u64>, now: std::time::Instant,
) -> FocusReturn {
    let Some(r) = *slot else {
        return if expected.is_some() { FocusReturn::LeaveUnchanged } else { FocusReturn::NotKeyboard };
    };
    // An exact old drawer may never consume, clear, or fall back through a
    // different ticket, even for the same app. Unscoped menu returns must
    // also leave a recent keyboard visit alone rather than stealing it.
    if expected.is_some_and(|ticket| ticket != r.ticket || Some(r.app) != app_id) {
        return FocusReturn::LeaveUnchanged;
    }
    let expired = r.retired.is_some_and(|t| now.saturating_duration_since(t) > Duration::from_secs(3));
    if expired {
        *slot = None;
        return if expected.is_some() { FocusReturn::LeaveUnchanged } else { FocusReturn::NotKeyboard };
    }
    if expected.is_none() { return FocusReturn::LeaveUnchanged; }
    let legacy = r.original.is_some_and(|w| w.view.shell == TargetShell::XWayland);
    // Native return requires real teardown; keep the established XWayland
    // early return only after this exact host has synchronously revoked.
    if !r.revoked || (r.retired.is_none() && !legacy) { return FocusReturn::LeaveUnchanged; }
    *slot = Some(ReturnFocus { original: None, ..r });
    match r.original {
        Some(original) => FocusReturn::Exact { ticket: r.ticket, app: r.app, compositor: r.compositor, original },
        None => FocusReturn::LeaveUnchanged,
    }
}

fn return_ticket_current(record: Option<&ReturnFocus>, ticket: u64, now: std::time::Instant) -> bool {
    record.is_some_and(|r| r.ticket == ticket && r.revoked && r.original.is_none()
        && r.retired.is_none_or(|at| now.saturating_duration_since(at) <= Duration::from_secs(3)))
}

pub(crate) fn revoke_overlay_focus_return() {
    focus::revoke_overlay_focus_return();
}

#[cfg(target_os = "linux")]
pub(crate) fn close_overlay_focus_via_sway(app: u32) {
    let mut slot = RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner());
    if matches!(take_focus_return(&mut slot, Some(app), None, std::time::Instant::now()), FocusReturn::NotKeyboard) {
        focus::queue_overlay_focus_return(app, || drop(slot));
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn restore_game_focus_via_sway(app_id: Option<u32>) -> bool {
    restore_game_focus(app_id, None)
}
#[cfg(target_os = "linux")]
pub(crate) fn restore_keyboard_focus_via_sway(app_id: Option<u32>, ticket: u64) -> bool {
    restore_game_focus(app_id, Some(ticket))
}
#[cfg(target_os = "linux")]
fn restore_game_focus(app_id: Option<u32>, expected: Option<u64>) -> bool {
    let plan = {
        let mut slot = RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner());
        take_focus_return(&mut slot, app_id, expected, std::time::Instant::now())
    };
    let (ticket, app, compositor, original) = match plan {
        FocusReturn::NotKeyboard => return focus::restore_game_focus_via_sway(app_id),
        FocusReturn::LeaveUnchanged => return false,
        FocusReturn::Exact { ticket, app, compositor, original } => (ticket, app, compositor, original),
    };
    let native = original.view.shell == TargetShell::Wayland;
    let still_current = move || return_ticket_current(
        RETURN_FOCUS.lock().unwrap_or_else(|e| e.into_inner()).as_ref(), ticket, std::time::Instant::now());
    // The host may call from its Tokio context. The bounded worker does not
    // nest block_on, emit keystrokes, promote windows or claim keyboard focus.
    let restored = std::thread::spawn(move || {
        let Ok(session) = Session::current(Owner::Game(app)) else { return false; };
        if session.compositor != compositor { return false; }
        let Ok(rt) = Builder::new_current_thread().enable_io().enable_time().build() else { return false; };
        rt.block_on(async {
            timeout(Duration::from_millis(250), async {
                if !still_current() { return Ok(false); }
                if session.view().await.is_ok_and(|now| now == original) { return Ok(still_current()); }
                let mut s = session.connect(&session.path).await?;
                let mut native_home = None;
                // The exact Home and workspace must survive both samples.
                for _ in 0..2 {
                    let tree = ipc::window_tree(&mut s).await?;
                    if !still_current() || owned_window_start(original.view.pid, app) != Some(original.started) {
                        return Ok(false);
                    }
                    if focused_app_and_workspace(&tree, false, Some(app))
                        == Some((original.view, original.native_workspace)) { return Ok(true); }
                    if native {
                        let target = focus::View { id: original.view.con, pid: original.view.pid };
                        let Some(exact) = focus::exact_native_view(&tree, target) else { return Ok(false); };
                        let Some((home, workspace)) = focus::native_return_from_home(&tree, target, std::process::id())
                        else { return Ok(false); };
                        if Some(workspace) != original.native_workspace
                            || keyboard_view(exact.node, false, Some(app)) != Some(original.view)
                            || native_home.replace(home).is_some_and(|before| before != home)
                        {
                            return Ok(false);
                        }
                    } else if !may_return_from_home(&tree, original.view, app, std::process::id()) {
                        return Ok(false);
                    }
                }
                if !still_current() || !focus_exact(&mut s, original.view, ticket).await? { return Ok(false); }
                Ok::<_, Box<dyn std::error::Error>>(session.view().await.is_ok_and(|now| now == original) && still_current())
            }).await.is_ok_and(|r| r.unwrap_or(false))
        })
    }).join().unwrap_or(false);
    eprintln!("aurora-osk: focus_return={}", if restored { "original" } else { "left-unchanged" });
    restored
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

        // A transient can keep its parent's PID and field coordinates while
        // changing container or switching between Wayland and XWayland.
        for member in ["id", "shell", "pid"] {
            let mut latest = tree.clone();
            latest["nodes"][0]["nodes"][0][member] = match member {
                "id" => json!(18), "shell" => json!("xwayland"), _ => json!(124),
            };
            assert_eq!(stable_placement(
                floating_placement_from_tree(target, 123, "fixture-panel", &tree, &outputs, &outputs),
                floating_placement_from_tree(target, 123, "fixture-panel", &latest, &outputs, &outputs),
            ), None);
        }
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
    fn m44r_native_floating_uses_decoration_adjusted_client_rect_on_entered_output() {
        let dock = json!({"x":-1440,"y":80,"width":1440,"height":960});
        let internal = json!({"x":0,"y":0,"width":1280,"height":800});
        let outputs = json!([
            {"name":"internal","active":true,"scale":1.0,"rect":internal},
            {"name":"dock","active":true,"scale":1.5,"rect":dock},
        ]);
        // Sway's IPC rect already skips both stacked titlebars, while
        // deco_rect describes one titlebar and window_rect starts at client Y=0.
        let window = json!({
            "type":"con","id":17,"pid":123,"app_id":"steam_app_7","shell":"xdg_shell",
            "focused":true,"visible":true,"fullscreen_mode":0,
            "rect":{"x":-1440,"y":132,"width":1440,"height":908},
            "deco_rect":{"x":0,"y":26,"width":1440,"height":26},
            "window_rect":{"x":4,"y":0,"width":1432,"height":908},
            "geometry":{"x":0,"y":0,"width":1920,"height":1080}
        });
        let scene = |window| json!({"type":"root","nodes":[
            {"type":"output","name":"internal","active":true,"rect":internal,"nodes":[]},
            {"type":"output","name":"dock","active":true,"rect":dock,"current_workspace":"game",
             "nodes":[{"type":"workspace","id":10,"name":"game","visible":true,"nodes":[
                 {"type":"con","id":11,"layout":"stacked","nodes":[
                     {"type":"con","id":16,"pid":124,"shell":"xdg_shell","visible":false,"focused":false},
                     window
                 ]}
             ]}]}
        ]});
        let tree = scene(window.clone());
        let target = focused(&tree, false).unwrap();
        let sample = |tree: &Value, output| {
            floating_placement_from_tree(target, 123, output, tree, &outputs, &outputs)
        };
        let original = FloatingPlacement {
            output_size_px: [1440, 960], window_origin_px: [4, 52],
            window_size_px: [1432, 908], max_game_pixel_scale: 2,
        };
        assert_eq!(sample(&tree, "dock"), Some(original), "IPC rect already includes titlebars");
        assert_eq!(sample(&tree, "internal"), None, "wrong entered output");

        // A real client inset is still applied. A changed size must not be
        // published from a mixed sample; identical successors are usable.
        let mut resized = window.clone();
        resized["window_rect"] = json!({"x":4,"y":8,"width":1392,"height":870});
        let resized_tree = scene(resized.clone());
        let settled = FloatingPlacement {
            window_origin_px: [4, 60], window_size_px: [1392, 870], ..original
        };
        assert_eq!(sample(&resized_tree, "dock"), Some(settled));
        assert_eq!(stable_placement(sample(&tree, "dock"), sample(&resized_tree, "dock")), None);
        assert_eq!(stable_placement(sample(&resized_tree, "dock"), sample(&resized_tree, "dock")), Some(settled));
        resized["window_rect"]["height"] = json!(901);
        assert_eq!(sample(&scene(resized), "dock"), None, "client exceeds the verified rect");

        // The existing XWayland interpretation is frozen by this change.
        let mut xwayland = window;
        xwayland["shell"] = json!("xwayland");
        let xtree = scene(xwayland);
        let xtarget = focused(&xtree, false).unwrap();
        assert_eq!(floating_placement_from_tree(xtarget, 123, "dock", &xtree, &outputs, &outputs), None);
    }

    #[test]
    fn floating_geometry_must_survive_the_second_focus_and_size_sample() {
        let a = FloatingPlacement {
            output_size_px: [1920, 1080], window_origin_px: [32, 48],
            window_size_px: [640, 400], max_game_pixel_scale: 2,
        };
        assert_eq!(stable_placement(Some(a), Some(a)), Some(a));
        assert_eq!(stable_placement(Some(a), None), None);
        assert_eq!(stable_placement(None, Some(a)), None);
        assert_eq!(stable_placement(Some(a), Some(FloatingPlacement { window_origin_px: [36, 48], ..a })), None);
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
                xid: None,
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
                xid: None,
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
                xid: None,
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
                xid: None,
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
                xid: None,
            })
        );
    }

    #[test]
    fn w12_only_one_authorized_client_may_be_the_focused_text_target() {
        for (shell, kind, fs) in [("xdg_shell", "con", 2), ("xwayland", "floating_con", 0)] {
            let mut v = json!({"id":42,"pid":123,"focused":true,"visible":true,"shell":shell,
                "type":kind,"fullscreen_mode":fs,"app_id":"steam_app_7",
                "window_properties":{"class":"steam_app_7"}});
            assert!(focused_app(&v, false, Some(7)).is_some());
            assert!(focused_app(&v, false, Some(8)).is_none());
            let invalid = json!({"id":44,"pid":77,"focused":true,"type":"con","shell":"layer"});
            assert!(focused_app(&json!({"nodes":[v.clone(), invalid]}), false, Some(7)).is_none());
            v["visible"] = false.into();
            assert!(focused_app(&v, false, Some(7)).is_none());
        }
    }

    #[test]
    fn native_text_requires_a_unique_visible_toplevel_and_keeps_workspace_identity() {
        let live = json!({"id":42,"pid":123,"focused":true,"visible":true,"shell":"xdg_shell",
            "type":"con","fullscreen_mode":0,"app_id":"steam_app_7","name":"Same title"});
        let make = |work, visible, nodes| json!({"type":"root","nodes":[{"type":"workspace",
            "id":work,"visible":visible,"nodes":nodes}]});
        let first = focused_app_and_workspace(&make(10, true, vec![live.clone()]), false, Some(7)).unwrap();
        assert_eq!(first.0.con, 42);
        assert_eq!(first.1, Some(10));
        let moved = focused_app_and_workspace(&make(20, true, vec![live.clone()]), false, Some(7)).unwrap();
        assert_eq!(moved.0, first.0);
        assert_ne!(moved, first);
        let mut popup = live.clone();
        popup["shell_role"] = "xdg_popup".into();
        assert!(focused_app(&make(10, true, vec![popup]), false, Some(7)).is_none());
        assert!(focused_app(&make(10, false, vec![live.clone()]), false, Some(7)).is_none());
        for other in [
            json!({"id":42,"type":"con"}),
            json!({"id":43,"type":"floating_con","focused":true,"popup":true}),
        ] {
            assert!(focused_app(&make(10, true, vec![live.clone(), other]), false, Some(7)).is_none());
        }
        let mut replacement = live.clone();
        replacement["id"] = 43.into();
        assert_ne!(focused_app(&make(10, true, vec![replacement]), false, Some(7)), Some(first.0));
    }

    #[test]
    fn m43m_observed_replacement_retires_input_even_if_later_geometry_never_arrives() {
        use tokio::io::{AsyncWriteExt, duplex};
        let rt = tokio::runtime::Builder::new_current_thread().enable_time().build().unwrap();
        rt.block_on(async {
            let bounds = json!({"x":0, "y":0, "width":1280, "height":720});
            let outputs = json!([{"name":"panel", "active":true, "scale":1, "rect":bounds}]);
            let scene = |con, popup| json!({"type":"root", "nodes":[{"type":"output", "name":"panel",
                "active":true, "rect":bounds, "current_workspace":"game", "nodes":[{"type":"workspace",
                "id":5,"name":"game","visible":true,"nodes":[{"type":"con","id":con,"pid":77,
                "shell":"xdg_shell","app_id":"steam_app_7","fullscreen_mode":1,"focused":true,
                "visible":true,"popup":popup,"rect":bounds,"window_rect":bounds}]}]}]});
            let original = scene(41, false);
            let replacement = scene(42, false); // same live game process and geometry
            let menu = scene(41, true); // now a transient, not a valid text target
            let window = |con| OwnedWindow { view: View { con, pid:77, shell:TargetShell::Wayland,
                xid:None }, started:10, native_workspace:Some(5) };

            // Reply frames for real GET_OUTPUTS / GET_TREE, carried only on an
            // in-memory duplex stream. EOF after the last synthetic reply.
            async fn replay(
                replies: &[(u32, &Value)], window: OwnedWindow, lease: &InputLease,
            ) -> Result<Option<FloatingPlacement>> {
                let (mut client, mut peer) = duplex(32 * 1024);
                for &(kind, value) in replies {
                    let body = serde_json::to_vec(value)?;
                    peer.write_all(b"i3-ipc").await?;
                    peer.write_all(&(body.len() as u32).to_ne_bytes()).await?;
                    peer.write_all(&kind.to_ne_bytes()).await?;
                    peer.write_all(&body).await?;
                }
                peer.shutdown().await?;
                sample_floating_placement(&mut client, window, 7, 77, "panel",
                    |stable| lease.observe(stable)).await
            }

            for other in [&replacement, &menu] {
                for second in [false, true] {
                    let old = InputLease::default();
                    let mut frames = vec![(3, &outputs)];
                    if second { frames.push((4, &original)); }
                    frames.push((4, other));
                    let interrupted = replay(&frames, window(41), &old).await;
                    assert!(!old.live(), "observed wrong target must retire before the next read");
                    assert!(interrupted.unwrap().is_none());
                    // A delayed report of the old window must not rearm it.
                    let returned = [(3, &outputs), (4, &original), (4, &original), (3, &outputs)];
                    assert!(replay(&returned, window(41), &old).await.unwrap().is_none());
                }
            }
            let fresh = InputLease::default();
            // Geometry loss alone is not a target change. An independent
            // editor on the actual replacement still gets a verified placement.
            assert!(replay(&[(3, &outputs), (4, &replacement), (4, &replacement)],
                window(42), &fresh).await.is_err());
            assert!(fresh.live());
            let valid = [(3, &outputs), (4, &replacement), (4, &replacement), (3, &outputs)];
            assert_eq!(replay(&valid, window(42), &fresh).await.unwrap().unwrap().window_size_px, [1280, 720]);
        });
    }

    #[test]
    fn native_return_ticket_is_not_consumed_live_or_reused_after_take() {
        let now = std::time::Instant::now();
        let w = OwnedWindow { view: View { con: 2, pid: 3, shell: TargetShell::Wayland, xid: None },
            started: 5, native_workspace: Some(10) };
        let mut slot = Some(ReturnFocus { ticket: 8, app: 1, compositor: 7, original: Some(w), revoked: false, retired: None });
        assert!(matches!(take_focus_return(&mut slot, Some(2), Some(8), now), FocusReturn::LeaveUnchanged));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(8), now), FocusReturn::LeaveUnchanged));
        assert!(ticket_can_deliver(slot.as_ref(), 8, w));
        revoke_record(&mut slot, 8, Some(now));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(8), now),
            FocusReturn::Exact { ticket: 8, original, .. } if original == w));
        assert!(!ticket_can_deliver(slot.as_ref(), 8, w));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(8), now), FocusReturn::LeaveUnchanged));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(8), now + Duration::from_secs(4)), FocusReturn::LeaveUnchanged));
        assert!(slot.is_none());
    }

    #[test]
    fn w53_m29d_same_game_reservation_rejects_late_worker_bind_cancel_and_focus_return() {
        let now = std::time::Instant::now();
        let window = OwnedWindow {
            view: View { con: 2, pid: 3, shell: TargetShell::Wayland, xid: None },
            started: 5, native_workspace: Some(10),
        };
        // Old worker starts, then same-app replacement reserves before either
        // connects. Late old connect/cancel cannot make the new owner stale.
        let mut slot = Some(ReturnFocus::pending(8, 1));
        assert!(pending_focus(slot.as_ref(), 8, 1));
        slot = Some(ReturnFocus::pending(9, 1));
        assert!(!bind_focus(&mut slot, 8, 1, 7, Some(window)));
        revoke_record(&mut slot, 8, Some(now));
        assert!(pending_focus(slot.as_ref(), 9, 1));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(8), now), FocusReturn::LeaveUnchanged));
        assert!(bind_focus(&mut slot, 9, 1, 7, Some(window)));
        assert!(!bind_focus(&mut slot, 9, 1, 7, Some(window)));
        assert!(!ticket_can_deliver(slot.as_ref(), 8, window));
        assert!(ticket_can_deliver(slot.as_ref(), 9, window));
        revoke_record(&mut slot, 8, None);
        assert!(ticket_can_deliver(slot.as_ref(), 9, window));
        // Actual close revokes immediately, before asynchronous teardown.
        revoke_record(&mut slot, 9, None);
        assert!(!ticket_can_deliver(slot.as_ref(), 9, window));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(9), now), FocusReturn::LeaveUnchanged));
        revoke_record(&mut slot, 9, Some(now));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(8), now), FocusReturn::LeaveUnchanged));
        assert!(matches!(take_focus_return(&mut slot, Some(1), None, now), FocusReturn::LeaveUnchanged));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(9), now), FocusReturn::Exact { ticket: 9, .. }));
        assert!(return_ticket_current(slot.as_ref(), 9, now));
        // A same-window replacement invalidates an already prepared return.
        slot = Some(ReturnFocus::pending(10, 1));
        assert!(!return_ticket_current(slot.as_ref(), 9, now));
        revoke_record(&mut slot, 10, None);
        assert!(!bind_focus(&mut slot, 10, 1, 7, Some(window)));
        assert!(!ticket_can_deliver(slot.as_ref(), 10, window));
    }


    #[test]
    fn m46d_native_reentry_keeps_new_target_while_old_cancel_and_delivery_arrive() {
        let old = OwnedWindow {
            view: View { con: 2, pid: 3, shell: TargetShell::Wayland, xid: None },
            started: 5, native_workspace: Some(10),
        };
        let new = OwnedWindow {
            view: View { con: 11, ..old.view },
            ..old
        };
        let mut slot = Some(ReturnFocus::pending(8, 1));
        assert!(bind_focus(&mut slot, 8, 1, 7, Some(old)));
        assert!(ticket_can_deliver(slot.as_ref(), 8, old));
        slot = Some(ReturnFocus::pending(9, 1));
        assert!(!ticket_can_deliver(slot.as_ref(), 8, old));
        assert!(!ticket_can_deliver(slot.as_ref(), 9, new));
        assert!(!bind_focus(&mut slot, 8, 1, 7, Some(old)));
        assert!(bind_focus(&mut slot, 9, 1, 7, Some(new)));

        let now = std::time::Instant::now();
        revoke_record(&mut slot, 8, None);
        revoke_record(&mut slot, 8, Some(now));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(8), now), FocusReturn::LeaveUnchanged));
        assert!(!ticket_can_deliver(slot.as_ref(), 8, new));
        assert!(!ticket_can_deliver(slot.as_ref(), 9, old));
        assert!(ticket_can_deliver(slot.as_ref(), 9, new));

        revoke_record(&mut slot, 9, None);
        assert!(!ticket_can_deliver(slot.as_ref(), 9, new));
        assert!(matches!(take_focus_return(&mut slot, Some(1), Some(9), now), FocusReturn::LeaveUnchanged));
    }

    #[test]
    fn m48y_reopened_editor_rejects_queued_text_and_late_return_after_target_replacement() {
        // The next visit may retain the labels, PID and container while a
        // native workspace moves or a Proton client supplies a new XID.
        for (shell, from_workspace, to_workspace, from_xid, to_xid) in [
            ("xdg_shell", 10, 20, None, None),
            ("xwayland", 10, 10, Some(41), Some(42)),
        ] {
            let snapshot = |workspace, xid, app| {
                let label = format!("steam_app_{app}");
                json!({"type":"root","nodes":[{"type":"workspace","id":workspace,
                    "visible":true,"nodes":[{"id":33,"pid":99,"type":"con","shell":shell,
                    "name":"Same title","app_id":label,"window_properties":{"class":label},
                    "focused":true,"visible":true,"fullscreen_mode":1,"window":xid}]}]})
            };
            let capture = |tree: Value| {
                focused_app_and_workspace(&tree, false, Some(7)).map(|(view, native_workspace)| {
                    OwnedWindow { view, started: 15, native_workspace }
                })
            };
            let old = capture(snapshot(from_workspace, from_xid, 7)).unwrap();
            let replacement = capture(snapshot(to_workspace, to_xid, 7)).unwrap();
            assert_ne!(old, replacement, "{shell}");
            assert!(capture(snapshot(to_workspace, to_xid, 8)).is_none(), "{shell}");

            let now = std::time::Instant::now();
            let old_input = InputLease::default();
            let mut slot = Some(ReturnFocus::pending(11, 7));
            assert!(bind_focus(&mut slot, 11, 7, 50, Some(old)));
            assert!(old_input.observe(ticket_can_deliver(slot.as_ref(), 11, old)));
            assert!(!ticket_can_deliver(slot.as_ref(), 11, replacement));
            revoke_record(&mut slot, 11, None);
            assert!(!old_input.observe(ticket_can_deliver(slot.as_ref(), 11, old)));
            revoke_record(&mut slot, 11, Some(now));
            assert!(matches!(take_focus_return(&mut slot, Some(7), Some(11), now),
                FocusReturn::Exact { original, .. } if original == old));
            assert!(return_ticket_current(slot.as_ref(), 11, now));

            slot = Some(ReturnFocus::pending(12, 7));
            assert!(!return_ticket_current(slot.as_ref(), 11, now));
            assert!(!bind_focus(&mut slot, 11, 7, 50, Some(old)));
            revoke_record(&mut slot, 11, Some(now));
            assert!(matches!(take_focus_return(&mut slot, Some(7), Some(11), now),
                FocusReturn::LeaveUnchanged));
            assert!(bind_focus(&mut slot, 12, 7, 50, Some(replacement)));
            assert!(!ticket_can_deliver(slot.as_ref(), 12, old));
            assert!(InputLease::default().observe(ticket_can_deliver(slot.as_ref(), 12, replacement)));
            assert!(!old_input.observe(ticket_can_deliver(slot.as_ref(), 11, replacement)));
            assert!(!return_ticket_current(slot.as_ref(), 11, now));
        }
    }

    #[test]
    fn w12_restore_is_exact_only_from_our_home_on_the_same_workspace() {
        let target = View { con: 42, pid: 123, shell: TargetShell::XWayland, xid: None };
        let game = json!({"id":42,"pid":123,"type":"floating_con","shell":"xwayland",
            "fullscreen_mode":0,"window_properties":{"class":"steam_app_7"}});
        let home = json!({"id":4,"pid":58,"focused":true,"shell":"xdg_shell","app_id":"SteamInRust"});
        let ws = |id, nodes| json!({"type":"workspace","id":id,"nodes":nodes});
        let tree = |nodes| json!({"type":"root","nodes":nodes});
        let make = |game: Value| tree(vec![ws(10, vec![home.clone(), game])]);
        assert!(may_return_from_home(&make(game.clone()), target, 7, 58));
        assert!(!may_return_from_home(&make(game.clone()), target, 8, 58));
        assert!(!may_return_from_home(&make(game.clone()), target, 7, 99));
        assert!(!may_return_from_home(&tree(vec![ws(10,vec![home.clone()]),ws(20,vec![game.clone()])]), target, 7, 58));
        let mut other = game.clone();
        other["id"] = 43.into(); other["focused"] = true.into();
        assert!(!may_return_from_home(&tree(vec![ws(10, vec![home, game, other])]), target, 7, 58));
    }

    #[test]
    fn w28b_return_focus_rejects_replaced_x11_client_and_expired_ticket() {
        let game = json!({"id":42,"pid":123,"type":"floating_con","shell":"xwayland",
            "window":456,"fullscreen_mode":0,"window_properties":{"class":"steam_app_7"}});
        let original = keyboard_view(&game, false, Some(7)).unwrap();
        let home = json!({"id":3,"pid":58,"focused":true,"shell":"xdg_shell","app_id":"SteamInRust"});
        let tree = |game: Value| json!({"type":"workspace","id":10,"nodes":[home.clone(),game]});
        assert!(may_return_from_home(&tree(game.clone()), original, 7, 58));
        for xid in [json!(789), json!(null), json!(0), json!(4294967296_u64)] {
            let mut replaced = game.clone();
            replaced["window"] = xid;
            assert!(!may_return_from_home(&tree(replaced), original, 7, 58));
        }
        let now = std::time::Instant::now();
        let own = OwnedWindow { view: original, started: 111, native_workspace: None };
        let ticket = ReturnFocus { ticket: 17, app: 7, compositor: 112, original: Some(own), revoked: true, retired: Some(now) };
        let mut slot = Some(ticket);
        assert!(matches!(take_focus_return(&mut slot, Some(8), Some(17), now), FocusReturn::LeaveUnchanged));
        assert!(matches!(take_focus_return(&mut slot, Some(7), None, now), FocusReturn::LeaveUnchanged));
        assert!(matches!(take_focus_return(&mut slot, Some(7), Some(17), now),
            FocusReturn::Exact { original, .. } if original == own));
        assert!(return_ticket_current(slot.as_ref(), 17, now));
        slot = Some(ticket);
        assert!(matches!(take_focus_return(&mut slot, Some(7), Some(17), now + Duration::from_secs(4)),
            FocusReturn::LeaveUnchanged));
        assert!(slot.is_none());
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
                xid: None,
            })
        );
        let mut launcher_tree = shortcut_tree;
        launcher_tree["nodes"][0]["nodes"][0]["app_id"] = json!("SteamInRust");
        assert_eq!(focused(&launcher_tree, false), None);
    }
}
