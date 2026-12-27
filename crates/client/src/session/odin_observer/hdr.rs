//! Optional capability for one accepted, scoped game. A normal start, a
//! compositor focus notification or an advertised Steam class alone cannot
//! create it. Sway also checks the live surface and process on presentation.
use super::{AppId, LivePeer, Probe, WindowWake, odin_stop, read_frame, send_frame, sway_socket};
use odin_stop::{ExitProof, Owned};
use serde_json::Value;
use std::{
    env, fs, io,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{
        Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{io::AsyncReadExt, net::UnixStream};

const REQUEST: u32 = 0x4f44_494e;

// A request alone has no authority. Sway requires an exact prior OWNER
// nomination from its parent. Spend at most once, even across logins.
fn request_mode(app: AppId, requested: Option<&str>, spent: &AtomicBool) -> &'static str {
    if app != 0 && requested.is_some_and(|value| value == app.to_string()) && !spent.swap(true, Ordering::AcqRel) {
        " AUTO_SDR"
    } else {
        ""
    }
}

pub(in crate::session) struct Lease(tokio::task::JoinHandle<()>);

impl Drop for Lease {
    fn drop(&mut self) {
        // An authenticated connection is the lease. Never send CLEAR
        // through a new socket, which could refer to a different game.
        self.0.abort();
    }
}

pub(in crate::session) struct Candidate {
    app: AppId,
    peer: LivePeer,
    view: u64,
    scope: PathBuf,
    identity: (u64, u64),
    socket: PathBuf,
    sway: i32,
    uid: u32,
    ticket: Weak<AtomicBool>,
}

impl Candidate {
    pub(super) fn capture(
        probe: &Probe,
        scope: &odin_stop::Scope,
        peer: &LivePeer,
        ticket: Weak<AtomicBool>,
    ) -> Option<Self> {
        if env::var("WLR_ODIN_DSI_NATIVE_HDR").as_deref() != Ok("1")
            || env::var("ARMADA_HDR_NITS").as_deref() != Ok("650")
            || env::var_os("WLR_ODIN_DSI_HDR").is_some()
            || !matches!(env::var("AURORA_COMPOSITOR").as_deref(), Ok("sway" | "sway-vk"))
            || scope.app() != probe.app_id
            || !scope.matches(&probe.dir, probe.identity)
            || !peer.current(scope)
        {
            return None;
        }
        let (view, pid) = probe.views.unique_direct_view()?;
        if peer.pid != pid {
            return None;
        }
        Some(Self {
            app: probe.app_id,
            view,
            peer: LivePeer {
                pid,
                birth: peer.birth,
                handle: peer.handle.try_clone().ok()?,
            },
            scope: probe.dir.clone(),
            identity: probe.identity?,
            ticket,
            socket: probe.socket.clone(),
            sway: probe.sway,
            uid: probe.uid,
        })
    }

    fn current(&self) -> bool {
        !self.peer.handle.exited()
            && self.ticket.upgrade().is_some_and(|flag| !flag.load(Ordering::Acquire))
            && fs::symlink_metadata(&self.scope).is_ok_and(|m| m.is_dir() && (m.dev(), m.ino()) == self.identity)
            && fs::read_to_string(self.scope.join("cgroup.procs"))
                .is_ok_and(|members| members.lines().any(|p| p.parse::<u32>() == Ok(self.peer.pid)))
    }

    pub(in crate::session) fn activate(self) -> Lease {
        Lease(tokio::spawn(async move {
            // The first direct game view may still be behind the launcher.
            // Wait only for that view, never adopt a later replacement.
            let Ok(Ok(mut stream)) = tokio::time::timeout(Duration::from_secs(15), self.bind()).await else {
                tracing::warn!(app_id = self.app, "native HDR display binding unavailable");
                return;
            };
            tracing::info!(app_id = self.app, view = self.view, "native HDR display binding accepted");
            // The compositor pins the task too. Close on pidfd readiness,
            // unsolicited IPC, peer exit, or cancellation of this session task.
            let Ok(exit) = tokio::io::unix::AsyncFd::new(self.peer.handle) else {
                return;
            };
            // Read a byte rather than treating cached readiness from the
            // successful ACK as a disconnect.
            let mut byte = [0u8; 1];
            tokio::select! {
                _ = stream.read(&mut byte) => (),
                _ = exit.readable() => (),
            }
        }))
    }

    async fn bind(&self) -> io::Result<UnixStream> {
        let events = WindowWake::new(self.socket.clone(), self.sway, self.uid);
        let mut stream = sway_socket(&self.socket, self.sway, self.uid).await?;
        loop {
            if !self.current() {
                return Err(io::ErrorKind::NotFound.into());
            }
            send_frame(&mut stream, 4, &[]).await?;
            let tree = read_frame(&mut stream, 4, 2 * 1024 * 1024).await?;
            match focused_game(&tree, self.view, self.peer.pid) {
                Some(true) => break,
                Some(false) => events.wait(Duration::from_secs(1)).await,
                None => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
        if !self.current() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let (dev, ino) = self.identity;
        static SPENT: AtomicBool = AtomicBool::new(false);
        let mode = request_mode(self.app, env::var("AURORA_ODIN_UNTAGGED_SDR_REQUEST").ok().as_deref(), &SPENT);
        let payload = format!(
            "BIND {} {} {} {dev} {ino} {}{mode}",
            self.app, self.peer.pid, self.peer.birth, self.view
        );
        send_frame(&mut stream, REQUEST, payload.as_bytes()).await?;
        if read_frame(&mut stream, REQUEST, 64).await? != serde_json::json!([{"success": true}]) || !self.current() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(stream)
    }
}

// Missing or ambiguous peer, wrong output and lost view are terminal.
// Only a known view still waiting for initial focus may wait for a new tree.
fn focused_game(tree: &Value, view: u64, pid: u32) -> Option<bool> {
    if tree["type"] != "root" || view == 0 || pid <= 1 {
        return None;
    }
    let mut found = None;
    for out in tree["nodes"].as_array()? {
        if out["type"] != "output" {
            continue;
        }
        for ws in out["nodes"].as_array()? {
            if ws["type"] != "workspace" {
                continue;
            }
            let mut stack = vec![ws];
            while let Some(node) = stack.pop() {
                for key in ["nodes", "floating_nodes"] {
                    if let Some(children) = node.get(key) {
                        stack.extend(children.as_array()?);
                    }
                }
                if node["pid"].as_u64() != Some(pid.into()) {
                    continue;
                }
                if found.is_some()
                    || node["id"].as_u64()? != view
                    || node["type"] != "con"
                    || !matches!(node["shell"].as_str(), Some("xdg_shell" | "xwayland"))
                    || out["name"] != "DSI-1"
                    || out["active"] != true
                    || out["current_workspace"] != "1"
                    || ws["name"] != "1"
                    || ws["output"] != "DSI-1"
                {
                    return None;
                }
                let rect = &node["rect"];
                found = Some(
                    node["focused"].as_bool()?
                        && node["visible"].as_bool()?
                        && matches!(node["fullscreen_mode"].as_u64()?, 1 | 2)
                        && rect["x"] == 0
                        && rect["y"] == 0
                        && rect["width"] == 1920
                        && rect["height"] == 1080,
                );
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn untagged_sdr_request_is_exact_and_single_use() {
        let consumed = AtomicBool::new(false);
        for request in [None, Some("0"), Some("042"), Some("43"), Some("*")] {
            assert_eq!(request_mode(42, request, &consumed), "");
        }
        assert_eq!(request_mode(42, Some("42"), &consumed), " AUTO_SDR");
        assert_eq!(request_mode(42, Some("42"), &consumed), "");
    }

    #[test]
    fn hdr_binding_requires_exact_current_view_on_the_active_panel() {
        let leaf = json!({"type":"con","pid":42,"id":7,"shell":"xwayland","visible":true,
            "focused":true,"fullscreen_mode":1,"rect":{"x":0,"y":0,"width":1920,"height":1080}});
        let mut tree = json!({"type":"root","nodes":[{"type":"output","active":true,
            "name":"DSI-1","current_workspace":"1","nodes":[{"type":"workspace","name":"1",
            "output":"DSI-1","nodes":[leaf]}]}]});
        assert_eq!(focused_game(&tree, 7, 42), Some(true));
        assert_eq!(focused_game(&tree, 8, 42), None);
        assert_eq!(focused_game(&tree, 7, 43), None);
        tree["nodes"][0]["nodes"][0]["nodes"][0]["shell"] = json!("xdg_shell");
        assert_eq!(focused_game(&tree, 7, 42), Some(true));
        tree["nodes"][0]["nodes"][0]["nodes"][0]["shell"] = json!("unknown");
        assert_eq!(focused_game(&tree, 7, 42), None);
        tree["nodes"][0]["nodes"][0]["nodes"][0]["shell"] = json!("xwayland");
        tree["nodes"][0]["name"] = json!("WL-1");
        assert_eq!(focused_game(&tree, 7, 42), None);
        tree["nodes"][0]["name"] = json!("DSI-1");
        tree["nodes"][0]["nodes"][0]["nodes"][0]["focused"] = json!(false);
        assert_eq!(focused_game(&tree, 7, 42), Some(false));
        tree["nodes"][0]["nodes"][0]["floating_nodes"] = json!([leaf]);
        assert_eq!(focused_game(&tree, 7, 42), None);
    }
}
