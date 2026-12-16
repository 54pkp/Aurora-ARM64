//! Only an explicitly invoked keyboard can query the private compositor.
//! Validate the game scope, native surface and both peer sockets. Re-check
//! before a UTF-8 commit. No titles or process environments leave the worker.
use super::{Result, ipc};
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

#[derive(Clone, Copy)]
pub(crate) enum Owner {
    Game(u32),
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
        if node["focused"] == true
            && node["type"] == "con"
            && let Some(shell) = shell
            && matches!(node["fullscreen_mode"].as_u64(), Some(1 | 2))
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

struct Session {
    path: PathBuf,
    compositor: i32,
    owner: Owner,
}

impl Session {
    fn current(owner: Owner) -> Result<Self> {
        // launch-aurora consumes AURORA_WAYLAND_SESSION and exports these
        // flags after selecting the private DRM or signed-out probe mode.
        if env::var("AURORA_ODIN_SESSION").as_deref() != Ok("1") {
            return Err("missing session marker".into());
        }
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
            Owner::Game(id)
                if id != 0 && env::var_os("AURORA_WAYLAND_PROBE").is_none() && env::var_os("AURORA_ISOLATED_PROBE").is_none() => {
            }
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
        let v = focused(&tree, matches!(self.owner, Owner::Demo)).ok_or("no focused fullscreen game")?;
        let valid = match self.owner {
            Owner::Demo => fs::read_link(format!("/proc/{}/exe", v.pid))? == Path::new("/app/odin3-present"),
            Owner::Game(id) => in_game_scope(
                &fs::read_to_string(format!("/proc/{}/cgroup", v.pid))?,
                id,
                std::process::id(),
            ),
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

    pub(crate) fn unchanged(&self) -> bool {
        self.rt.block_on(async {
            matches!(timeout(Duration::from_millis(300),self.session.view()).await,Ok(Ok(v)) if v==self.initial)
        })
    }

    #[allow(dead_code)]
    pub(crate) fn shell(&self) -> TargetShell {
        self.initial.shell
    }

    #[allow(dead_code)]
    pub(crate) fn is_xwayland(&self) -> bool {
        self.initial.shell == TargetShell::XWayland
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
            ("fullscreen_mode", json!(0)),
            ("app_id", json!("SteamInRust")),
        ] {
            let mut other = tree.clone();
            other["nodes"][0]["nodes"][0][k] = v;
            assert_eq!(focused(&other, false), None);
        }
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

        // Non-fullscreen or unfocused XWayland windows remain rejected.
        for (k, v) in [("focused", json!(false)), ("fullscreen_mode", json!(0))] {
            let mut rejected = tree.clone();
            rejected["nodes"][0]["nodes"][0][k] = v;
            assert_eq!(focused(&rejected, false), None);
        }
    }
}
