//! Only an explicitly invoked keyboard can query the private compositor.
//! Validate the game scope, native surface and both peer sockets. Re-check
//! before a UTF-8 commit. No titles or process environments leave the worker.
use super::{Result, ipc};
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

/// Pixel coordinates relative to the single output on which the layer is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FloatingPlacement {
    pub output_size_px: [u32; 2],
    pub window_origin_px: [u32; 2],
    pub window_size_px: [u32; 2],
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

fn single_unscaled_output(outputs: &Value) -> Option<(&str, GeometryRect)> {
    let mut active = outputs.as_array()?.iter().filter(|entry| entry["active"] == true);
    let output = active.next()?;
    if active.next().is_some()
        || output["scale"].as_f64() != Some(1.0)
        || output["power"] == false
        || output["dpms"] == false
    {
        return None;
    }
    let name = output["name"].as_str().filter(|s| !s.is_empty())?;
    Some((name, GeometryRect::parse(&output["rect"])?))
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

    if initial.pid != request_pid || initial.shell != TargetShell::Wayland
        || focused(tree, false) != Some(initial)
    {
        return None;
    }
    let (name, output_rect) = single_unscaled_output(before)?;
    if name != layer_output || single_unscaled_output(after)? != (name, output_rect) {
        return None;
    }
    let node = locate(tree, initial, name, output_rect, false)?;
    let container = GeometryRect::parse(&node["rect"])?;
    // Sway's window_rect is relative to the container, excluding its decorations.
    let client = GeometryRect::parse(&node["window_rect"])?;
    let geometry = GeometryRect::parse(&node["geometry"])?;
    // Leave precise avoidance off for compositor resizing or a surface origin
    // we cannot relate to the game's window-relative pixel coordinates.
    if geometry.origin != [0, 0] || geometry.size != client.size {
        return None;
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
        window_origin_px: client_in_layout.offset_in(output_rect)?,
        window_size_px: client.size,
    })
}

fn in_game_scope(cgroup: &str, app: u32, owner: u32) -> bool {
    if app == 0 || owner <= 1 {
        return false;
    }
    let scope = format!("app-aurora-game{app}-{owner}.scope");
    cgroup
        .lines()
        .filter_map(|s| s.strip_prefix("0::/"))
        .any(|s| s.split('/').any(|part| part == scope))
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
            && self.initial.shell == TargetShell::Wayland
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
    fn g11_03_floating_placement_requires_same_window_and_single_unscaled_output() {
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
        assert_eq!(floating_placement_from_tree(target, 123, "fixture-panel", &ambiguous, &outputs, &outputs), None);
        let mut scaled = outputs.clone();
        scaled[0]["scale"] = json!(1.5);
        assert_eq!(floating_placement_from_tree(target, 123, "fixture-panel", &tree, &outputs, &scaled), None);
        let mut second = outputs.clone();
        second.as_array_mut().unwrap().push(json!({"name":"other","active":true,"scale":1.0}));
        assert_eq!(floating_placement_from_tree(target, 123, "fixture-panel", &tree, &second, &second), None);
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
