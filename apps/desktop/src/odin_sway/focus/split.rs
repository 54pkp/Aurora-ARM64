//! Native Wayland only. Temporarily remove the unfocused launcher from a
//! proven, equal split. Never target a game or infer ownership from a title.
use super::{STARTUP, View, Watch, eligible};
use serde_json::Value;
use std::time::Instant;
#[cfg(target_os = "linux")]
use std::{
    fs::File,
    os::unix::fs::{FileExt, MetadataExt},
    path::PathBuf,
};
#[cfg(target_os = "linux")]
use tokio::io::{Interest, unix::AsyncFd};

const PARK: &str = "9001";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Pair {
    game: View,
    launcher: View,
    home: u64,
}

fn children(node: &Value) -> Option<&[Value]> {
    node["floating_nodes"]
        .as_array()?
        .is_empty()
        .then_some(node["nodes"].as_array()?.as_slice())
}

fn rect(node: &Value) -> Option<(i64, i64, i64, i64)> {
    let r = &node["rect"];
    Some((
        r["x"].as_i64()?,
        r["y"].as_i64()?,
        r["width"].as_i64()?,
        r["height"].as_i64()?,
    ))
}

// GET_TREE includes inactive workspaces and __i3's hidden scratch containers.
fn workspaces(root: &Value) -> Option<&[Value]> {
    let [scratch, output] = children(root)? else { return None };
    let [hidden] = children(scratch)? else { return None };
    if root["type"] != "root"
        || scratch["name"] != "__i3"
        || hidden["name"] != "__i3_scratch"
        || !children(hidden)?.is_empty()
        || output["type"] != "output"
        || output["name"] != "DSI-1"
        || output["active"] != true
        || output["power"] != true
        || output["current_workspace"] != "1"
        || output["scale"].as_f64()? != 1.0
        || !matches!(output["transform"].as_str(), Some("90" | "270"))
        || rect(output)? != (0, 0, 1920, 1080)
    {
        return None;
    }
    let all = children(output)?;
    for ws in all {
        if ws["type"] != "workspace" || ws["output"] != "DSI-1" || ws["urgent"] != false || rect(ws)? != (0, 0, 1920, 1080) {
            return None;
        }
    }
    (all.first()?["name"] == "1").then_some(all)
}

fn native(v: &Value) -> Option<View> {
    (eligible(v) && v["shell"] == "xdg_shell" && v["fullscreen_mode"] == 0 && v["window"].is_null() && children(v)?.is_empty())
        .then_some(View::from(v)?)
}

impl<F: Fn(u32) -> Option<super::Process>> Watch<F> {
    /// Called before event() updates the previous fullscreen state.
    pub(crate) fn split_trigger(&mut self, event: &Value, now: Instant) -> Option<View> {
        let v = &event["container"];
        if event["change"] != "fullscreen_mode" || v["fullscreen_mode"] != 0 || self.mapped.len() != 1 {
            return None;
        }
        let view = View::from(v)?;
        let w = self.mapped.get_mut(&view.id)?;
        if view != w.view
            || !w.fullscreen
            || w.process.console
            || w.split_spent
            || now.saturating_duration_since(w.mapped) > STARTUP
        {
            return None;
        }
        w.split_spent = true;
        Some(view)
    }

    pub(crate) fn split_pair(&self, root: &Value, game: View, now: Instant) -> Option<Pair> {
        let w = self.still_owned(game)?;
        if self.mapped.len() != 1 || w.process.console || w.fullscreen || now.saturating_duration_since(w.mapped) > STARTUP {
            return None;
        }
        let [home] = workspaces(root)? else { return None };
        let [left, right] = children(home)? else { return None };
        if home["layout"] != "splith" || rect(left)? != (0, 0, 960, 1080) || rect(right)? != (960, 0, 960, 1080) {
            return None;
        }
        let (target, ui) = if native(left)? == game { (left, right) } else { (right, left) };
        let launcher = native(ui)?;
        (native(target)? == game
            && game.pid != self.launcher
            && game.id != launcher.id
            && target["focused"] == true
            && target["visible"] == true
            && ui["focused"] == false
            && ui["visible"] == true
            && launcher.pid == self.launcher
            && ui["app_id"] == "SteamInRust")
            .then_some(Pair {
                game,
                launcher,
                home: home["id"].as_u64()?,
            })
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn pin_split(&self, pair: Pair) -> Option<Lease> {
        let scope = &self.still_owned(pair.game)?.process.scope;
        // SAFETY: geteuid has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let expected = format!("user.slice/user-{uid}.slice/user@{uid}.service/app.slice/");
        let leaf = scope.strip_prefix(&expected)?;
        if leaf.contains('/') || super::launch_scope(&format!("0::/{scope}"), self.launcher)? != scope {
            return None;
        }
        let path = PathBuf::from("/sys/fs/cgroup").join(scope).join("cgroup.events");
        let file = File::open(&path).ok()?;
        // SAFETY: AsyncFd owns this File. Its descriptor is never replaced,
        // borrowed for closing, or transferred during registration.
        let fd = unsafe { AsyncFd::register_with_interest(file, Interest::PRIORITY | Interest::ERROR) }.ok()?;
        let lease = Lease { pair, path, fd };
        (lease.populated()? && self.still_owned(pair.game).is_some()).then_some(lease)
    }
}

impl Pair {
    pub(crate) fn game(self) -> View {
        self.game
    }
    pub(crate) fn interrupted<F: Fn(u32) -> Option<super::Process>>(self, event: &Value, watch: &Watch<F>) -> bool {
        let node = &event["container"];
        let view = View::from(node);
        // An in-process xdg transient is not a manual switch. Do not act on
        // the dialog. Keep the lease until both the game and scope close.
        if matches!(event["change"].as_str(), Some("focus" | "floating"))
            && node["type"] == "floating_con"
            && node["shell"] == "xdg_shell"
            && let Some(v) = view
            && v.pid == self.game.pid
            && v.id != self.game.id
            && let (Some(game), Some(dialog)) = (watch.still_owned(self.game), watch.still_owned(v))
            && game.process == dialog.process
        {
            return false;
        }
        match event["change"].as_str() {
            Some("close") => view == Some(self.launcher),
            Some("focus") => view != Some(self.game),
            Some("move") => view != Some(self.launcher),
            Some("floating") => true,
            _ => false,
        }
    }
    pub(crate) fn command(self, restore: bool) -> String {
        let (from, to) = if restore { (PARK, "1") } else { ("1", PARK) };
        let View { id, pid } = self.launcher;
        format!(
            r#"[con_id={id} pid={pid} app_id="^SteamInRust$" workspace="^{from}$" tiling] move container to workspace number {to}"#
        )
    }

    pub(crate) fn can_restore(self, root: &Value) -> bool {
        let Some([home, away]) = workspaces(root) else { return false };
        let Some([ui]) = children(away) else { return false };
        home["id"] == self.home
            && home["focused"] == true
            && children(home) == Some(&[][..])
            && away["name"] == PARK
            && away["focused"] == false
            && native(ui) == Some(self.launcher)
            && ui["app_id"] == "SteamInRust"
            && ui["focused"] == false
            && ui["visible"] == false
    }

    pub(crate) fn returned(self, root: &Value) -> bool {
        let Some([home]) = workspaces(root) else { return false };
        let Some([ui]) = children(home) else { return false };
        home["id"] == self.home
            && native(ui) == Some(self.launcher)
            && ui["app_id"] == "SteamInRust"
            && (home["focused"] == true || ui["focused"] == true)
    }

    pub(crate) fn launcher(self) -> View {
        self.launcher
    }
}

#[cfg(target_os = "linux")]
pub(crate) struct Lease {
    pub(crate) pair: Pair,
    path: PathBuf,
    fd: AsyncFd<File>,
}

#[cfg(target_os = "linux")]
impl Lease {
    // Pin the events inode, not just the reusable unit name. A failed read
    // or a replacement with the same name grants no permission to move.
    pub(crate) fn populated(&self) -> Option<bool> {
        let file = self.fd.get_ref();
        let now = match self.path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
            Err(_) => return None,
        };
        let old = file.metadata().ok()?;
        if (old.dev(), old.ino()) != (now.dev(), now.ino()) {
            return None;
        }
        let mut bytes = [0; 512];
        let n = file.read_at(&mut bytes, 0).ok()?;
        let mut rows = std::str::from_utf8(&bytes[..n])
            .ok()?
            .lines()
            .filter(|s| s.starts_with("populated "));
        match (rows.next(), rows.next()) {
            (Some("populated 0"), None) => Some(false),
            (Some("populated 1"), None) => Some(true),
            _ => None,
        }
    }

    pub(crate) async fn retired(&self) -> bool {
        while self.populated() == Some(true) {
            let Ok(mut notice) = self.fd.ready(Interest::PRIORITY | Interest::ERROR).await else {
                return false;
            };
            notice.clear_ready();
        }
        self.populated() == Some(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;
    const GAME: View = View { id: 8, pid: 313 };
    fn process(pid: u32) -> Option<super::super::Process> {
        (pid == GAME.pid).then(|| super::super::Process {
            scope: "app.slice/app-aurora-game42-99.scope".into(),
            started: 44,
            console: false,
        })
    }

    fn event(change: &str, id: u64, pid: u32, mode: u8) -> Value {
        json!({"change":change,"container":{"id":id,"pid":pid,"fullscreen_mode":mode}})
    }
    fn ready(now: Instant) -> Watch<impl Fn(u32) -> Option<super::super::Process>> {
        let mut w = Watch::new(99, process);
        w.event(&event("new", 8, 313, 0), now);
        w.event(&event("fullscreen_mode", 8, 313, 1), now);
        let leave = event("fullscreen_mode", 8, 313, 0);
        assert_eq!(w.split_trigger(&leave, now), Some(GAME));
        w.event(&leave, now);
        w
    }
    fn scene() -> Value {
        let rect = json!({"x":0,"y":0,"width":1920,"height":1080});
        let view = |id: u64, pid: u32, game: bool| {
            json!({"id":id,"pid":pid,"shell":"xdg_shell","type":"con",
            "focused":game,"visible":true,"app_id":if game {"test"} else {"SteamInRust"},
            "rect":{"x":if game {960} else {0},"y":0,"width":960,"height":1080},
            "nodes":[],"floating_nodes":[],"fullscreen_mode":0})
        };
        let ws = json!({"type":"workspace","name":"1","id":3,"layout":"splith","output":"DSI-1",
            "urgent":false,"rect":rect,"nodes":[view(7,99,false),view(8,313,true)],"floating_nodes":[]});
        json!({"type":"root","nodes":[
            {"name":"__i3","nodes":[{"name":"__i3_scratch","nodes":[],"floating_nodes":[]}],"floating_nodes":[]},
            {"type":"output","name":"DSI-1","current_workspace":"1","active":true,"power":true,"scale":1.0,
             "transform":"90","rect":rect,"nodes":[ws],"floating_nodes":[]}],"floating_nodes":[]})
    }

    #[test]
    fn native_split_only_moves_the_exact_unfocused_launcher() {
        let now = Instant::now();
        let mut watch = ready(now);
        let t = scene();
        let pair = watch.split_pair(&t, GAME, now).unwrap();
        assert_eq!(pair.game(), GAME);
        assert_eq!(pair.launcher(), View { id: 7, pid: 99 });
        assert_eq!(
            pair.command(false),
            r#"[con_id=7 pid=99 app_id="^SteamInRust$" workspace="^1$" tiling] move container to workspace number 9001"#
        );
        assert_eq!(watch.split_trigger(&event("fullscreen_mode", 8, 313, 0), now), None);
        assert_eq!(watch.split_pair(&t, GAME, now + Duration::from_secs(3)), None);
        for (pointer, value) in [
            ("/nodes/1/name", json!("DP-1")),
            ("/nodes/1/current_workspace", json!("9001")),
            ("/nodes/1/nodes/0/nodes/0/focused", json!(true)),
            ("/nodes/1/nodes/0/nodes/0/pid", json!(101)),
            ("/nodes/1/nodes/0/nodes/0/app_id", json!("Other")),
            ("/nodes/1/nodes/0/nodes/1/focused", json!(false)),
            ("/nodes/1/nodes/0/nodes/1/shell", json!("xwayland")),
            ("/nodes/1/nodes/0/nodes/1/rect/width", json!(950)),
            ("/nodes/1/nodes/0/nodes/1/fullscreen_mode", json!(1)),
            ("/nodes/1/nodes/0/floating_nodes", json!([{"type":"floating_con"}])),
            ("/nodes/0/nodes/0/floating_nodes", json!([{}])),
        ] {
            let mut bad = t.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert_eq!(watch.split_pair(&bad, GAME, now), None, "{pointer}");
        }
        let mut third = t.clone();
        third["nodes"][1]["nodes"][0]["nodes"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":9}));
        assert_eq!(watch.split_pair(&third, GAME, now), None);
        watch.mapped.get_mut(&8).unwrap().process.started += 1;
        assert_eq!(watch.split_pair(&t, GAME, now), None);
    }

    #[test]
    fn native_split_requires_own_new_game_and_observed_fullscreen_exit() {
        let now = Instant::now();
        let leave = event("fullscreen_mode", 8, 313, 0);
        let mut watch = Watch::new(99, process);
        watch.event(&event("new", 8, 314, 0), now);
        assert_eq!(watch.split_trigger(&leave, now), None);
        watch.event(&event("new", 8, 313, 0), now);
        assert_eq!(watch.split_trigger(&leave, now), None);
        watch.event(&event("fullscreen_mode", 8, 313, 1), now);
        watch.event(&event("focus", 7, 99, 0), now);
        assert_eq!(watch.split_trigger(&leave, now), None);
    }

    #[test]
    fn native_split_return_requires_original_empty_focused_workspace() {
        let now = Instant::now();
        let mut t = scene();
        let mut watch = ready(now);
        let pair = watch.split_pair(&t, GAME, now).unwrap();
        assert!(pair.interrupted(&event("focus", 7, 99, 0), &watch));
        assert!(pair.interrupted(&event("focus", 20, 401, 0), &watch));
        assert!(!pair.interrupted(&event("move", 7, 99, 0), &watch));
        watch.event(&event("new", 10, 313, 0), now);
        let mut dialog = event("focus", 10, 313, 0);
        dialog["container"]["type"] = json!("floating_con");
        dialog["container"]["shell"] = json!("xdg_shell");
        assert!(!pair.interrupted(&dialog, &watch));
        watch.mapped.get_mut(&10).unwrap().process.started += 1;
        assert!(pair.interrupted(&dialog, &watch));
        let all = t["nodes"][1]["nodes"].as_array_mut().unwrap();
        let mut away = all[0].clone();
        away["name"] = json!("9001");
        away["id"] = json!(9);
        away["focused"] = json!(false);
        away["nodes"].as_array_mut().unwrap().pop();
        away["nodes"][0]["visible"] = json!(false);
        all[0]["nodes"] = json!([]);
        all[0]["focused"] = json!(true);
        all.push(away);
        assert!(pair.can_restore(&t));
        assert!(!pair.returned(&t));
        for (pointer, value) in [
            ("/nodes/1/current_workspace", json!("9001")),
            ("/nodes/1/nodes/0/focused", json!(false)),
            ("/nodes/1/nodes/0/id", json!(10)),
            ("/nodes/1/nodes/0/nodes", json!([{"pid":313}])),
            ("/nodes/1/nodes/1/nodes/0/pid", json!(44)),
            ("/nodes/1/nodes/1/nodes/0/visible", json!(true)),
        ] {
            let mut bad = t.clone();
            *bad.pointer_mut(pointer).unwrap() = value;
            assert!(!pair.can_restore(&bad), "{pointer}");
        }
        let all = t["nodes"][1]["nodes"].as_array_mut().unwrap();
        let ui = all.pop().unwrap();
        all[0]["nodes"] = ui["nodes"].clone();
        all[0]["nodes"][0]["visible"] = json!(true);
        assert!(pair.returned(&t));
    }
}
