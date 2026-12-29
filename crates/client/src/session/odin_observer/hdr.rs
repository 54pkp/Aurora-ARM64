//! Optional capability for one accepted, scoped game. A normal start, a
//! compositor focus notification or an advertised Steam class alone cannot
//! create it. Sway also checks the live surface and process on presentation.
use super::{AppId, LivePeer, Probe, WindowWake, odin_stop, read_frame, read_payload, send_frame, sway_socket};
use crate::launch::TearingLaunch;
use odin_stop::{ExitProof, Owned};
use serde_json::Value;
use std::{
    env, fs, io,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{
        Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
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

// The separate V1 receipt is capability admission only. It carries no KMS
// commit, presentation or client-hint evidence. Duplicate/extra fields fail.
#[derive(Debug, PartialEq, Eq)]
enum TearAck { Admitted, Rejected, Unconfirmed }

fn tear_ack(bytes: &[u8], expected: u64) -> TearAck {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Ack { success: bool, ticket: Option<u64> }
    if expected == 0 || bytes.len() > 128 { return TearAck::Unconfirmed; }
    match serde_json::from_slice::<[Ack; 1]>(bytes) {
        Ok([Ack { success: true, ticket: Some(n) }]) if n == expected => TearAck::Admitted,
        Ok([Ack { success: false, ticket: None }]) => TearAck::Rejected,
        _ => TearAck::Unconfirmed,
    }
}

fn take_serial(last: &AtomicU64) -> Option<u64> {
    last.fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1)).ok()?.checked_add(1)
}

fn tear_request(app: AppId, pid: u32, birth: u64, scope: (u64, u64), view: u64, ticket: u64) -> Option<String> {
    if app == 0 || pid <= 1 || birth == 0 || scope.1 == 0 || view == 0 || ticket == 0 { return None; }
    Some(format!("TEAR1 {app} {pid} {birth} {} {} {view} {ticket}", scope.0, scope.1))
}

// Only the matched compositor can offer this reviewed source fit. An
// admission is not evidence of a flip; receipt scope stays on the BIND fd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct G22Selection {
    app: AppId,
    view: u64,
    birth: u64,
    revision: u64,
}

impl G22Selection {
    fn offer(bytes: &[u8], auto_sdr: bool, app: AppId, view: u64, birth: u64) -> Option<Self> {
        if !auto_sdr || app == 0 || view == 0 || birth == 0 || bytes.len() > 128 { return None; }
        let prefix = format!("G22_OFFER1 {app} {view} {birth} ");
        let text = std::str::from_utf8(bytes).ok()?.strip_prefix(&prefix)?.strip_suffix(" 2")?;
        let revision = text.parse::<u64>().ok()?;
        (revision != 0 && revision.to_string() == text).then_some(Self { app, view, birth, revision })
    }

    fn fields(self) -> String {
        format!("{} {} {} {} 2", self.app, self.view, self.birth, self.revision)
    }

    fn applied(self, bytes: &[u8]) -> Option<u32> {
        if bytes.len() > 128 { return None; }
        let prefix = format!("G22_APPLIED1 {} ", self.fields());
        let text = std::str::from_utf8(bytes).ok()?.strip_prefix(&prefix)?;
        let sequence = text.parse::<u32>().ok()?;
        // The compositor compares the exact wrapping wlr_output.commit_seq.
        (sequence.to_string() == text).then_some(sequence)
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
    native_hdr: bool,
    tearing: Option<TearingLaunch>,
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
        tearing: Option<TearingLaunch>,
    ) -> Option<Self> {
        let native_hdr = env::var("WLR_ODIN_DSI_NATIVE_HDR").as_deref() == Ok("1")
            && env::var("ARMADA_HDR_NITS").as_deref() == Ok("650")
            && env::var_os("WLR_ODIN_DSI_HDR").is_none();
        if (!native_hdr && tearing.is_none())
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
            native_hdr, tearing,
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
            // Neither lane owns the other. A NACK/EOF on TEAR1 cannot drop
            // an existing HDR BIND. Closing this task drops both owned streams.
            let Ok(fd) = self.peer.handle.try_clone() else { return };
            let Ok(exit) = tokio::io::unix::AsyncFd::new(fd) else { return };
            tokio::select! {
                _ = async { tokio::join!(self.hdr_lifetime(), self.tearing_lifetime()); } => (),
                _ = exit.readable() => (),
            }
        }))
    }

    async fn hdr_lifetime(&self) {
        if !self.native_hdr { return; }
        let Ok(Ok((mut stream, selection))) = tokio::time::timeout(Duration::from_secs(15), self.bind()).await else {
            tracing::warn!(app_id = self.app, "native HDR display binding unavailable");
            return;
        };
        tracing::info!(app_id = self.app, view = self.view, "native HDR display binding accepted");
        if let Some(selected) = selection {
            // A game may never submit an eligible frame. Do not synthesize a
            // deadline success or make the binding dependent on a timer.
            let Ok(bytes) = read_payload(&mut stream, REQUEST, 128).await else { return };
            let Some(seq) = selected.applied(&bytes).filter(|_| self.current()) else { return };
            tracing::info!(app_id = selected.app, view = selected.view, revision = selected.revision,
                commit_seq = seq, "G22 709-to-native table verified on presented frame");
        }
        let mut byte = [0u8; 1];
        let _ = stream.read(&mut byte).await;
    }

    async fn tearing_lifetime(&self) {
        let Some(grant) = self.tearing else { return };
        let opening = tokio::time::timeout(Duration::from_secs(15), self.open_tearing(grant));
        tokio::pin!(opening);
        let mut check = tokio::time::interval(Duration::from_millis(250));
        let opened = loop {
            tokio::select! {
                result = &mut opening => break result,
                _ = check.tick() => {
                    if (!grant.pending() && !grant.active())
                        || !self.ticket.upgrade().is_some_and(|f| !f.load(Ordering::Acquire)) {
                        tracing::debug!(app_id=self.app, "stale tearing request withdrawn");
                        return; // Also drops an outstanding request's socket.
                    }
                }
            }
        };
        let (mut stream, serial) = match opened {
            Ok(Ok(pair)) => pair,
            Err(_) => { tracing::debug!(app_id=self.app, "tearing request expired before admission"); return; }
            Ok(Err(err)) => {
                let outcome = match err.kind() {
                    io::ErrorKind::NotFound => "stale launch or view",
                    io::ErrorKind::PermissionDenied => "not authorized or rejected by compositor",
                    io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof =>
                        "unsupported or unrecognized reply/view",
                    _ => "transport unavailable",
                };
                tracing::debug!(app_id=self.app, outcome, "no confirmed tearing lease");
                return;
            }
        };
        tracing::info!(app_id=self.app, view=self.view, ticket=serial,
            "single-view tearing lease admitted; physical flip unconfirmed");
        // Sway owns the native root surface, focus and output generation. It
        // retires its independent connection when any changes. Locally stop on
        // the exact original session/ticket; never reacquire on another view.
        let mut byte = [0u8; 1];
        let reason = loop {
            tokio::select! {
                _ = stream.read(&mut byte) => break "peer ended lease",
                _ = check.tick() => {
                    if !grant.active() || !self.ticket.upgrade().is_some_and(|f| !f.load(Ordering::Acquire)) {
                        break "session retired lease";
                    }
                }
            }
        };
        drop(stream); // Withdraw our ticket, not the application's current hint.
        tracing::debug!(app_id=self.app, ticket=serial, reason, "tearing lease closed; no restoration or flip inferred");
    }

    async fn open_tearing(&self, grant: TearingLaunch) -> io::Result<(UnixStream, u64)> {
        // UI observation of the exact worker's accepted start may follow
        // confirm_play. Do not adopt another grant if that observation is late.
        while !grant.active() {
            if !grant.pending() || !self.current() { return Err(io::ErrorKind::NotFound.into()); }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !grant.owns(self.peer.pid, self.peer.birth) || !self.current() {
            return Err(io::ErrorKind::NotFound.into());
        }
        let events = WindowWake::new(self.socket.clone(), self.sway, self.uid);
        // Keep tree replies separate. On the lease socket send one TEAR1,
        // never negotiate down to BIND, a raw Sway command or global policy.
        let mut tree_socket = sway_socket(&self.socket, self.sway, self.uid).await?;
        loop {
            if !grant.active() || !self.current() { return Err(io::ErrorKind::NotFound.into()); }
            send_frame(&mut tree_socket, 4, &[]).await?;
            let tree = read_frame(&mut tree_socket, 4, 2 * 1024 * 1024).await?;
            match focused_game_for(&tree, self.view, self.peer.pid, true) {
                Some(true) => break,
                Some(false) => events.wait(Duration::from_millis(250)).await,
                None => return Err(io::ErrorKind::InvalidData.into()),
            }
        }
        drop(tree_socket);
        drop(events);
        let mut stream = sway_socket(&self.socket, self.sway, self.uid).await?;
        if !self.current() || !grant.owns(self.peer.pid, self.peer.birth) { return Err(io::ErrorKind::NotFound.into()); }
        static LAST: AtomicU64 = AtomicU64::new(0);
        let serial = take_serial(&LAST).ok_or(io::ErrorKind::InvalidInput)?;
        let payload = tear_request(self.app, self.peer.pid, self.peer.birth, self.identity, self.view, serial)
            .ok_or(io::ErrorKind::InvalidInput)?;
        send_frame(&mut stream, REQUEST, payload.as_bytes()).await?;
        let reply = read_payload(&mut stream, REQUEST, 128).await?;
        if !self.current() || !grant.owns(self.peer.pid, self.peer.birth) { return Err(io::ErrorKind::NotFound.into()); }
        match tear_ack(&reply, serial) {
            TearAck::Admitted => Ok((stream, serial)),
            TearAck::Rejected => Err(io::ErrorKind::PermissionDenied.into()),
            TearAck::Unconfirmed => Err(io::ErrorKind::InvalidData.into()),
        }
    }

    async fn bind(&self) -> io::Result<(UnixStream, Option<G22Selection>)> {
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
        let reply = read_payload(&mut stream, REQUEST, 128).await?;
        if !self.current() { return Err(io::ErrorKind::NotFound.into()); }
        if let Some(selected) = G22Selection::offer(&reply, mode == " AUTO_SDR", self.app, self.view, self.peer.birth) {
            let fields = selected.fields();
            send_frame(&mut stream, REQUEST, format!("G22_SET1 {fields}").as_bytes()).await?;
            if read_payload(&mut stream, REQUEST, 128).await? != format!("G22_ACCEPTED1 {fields}").as_bytes()
                || !self.current() {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            return Ok((stream, Some(selected)));
        }
        if reply.len() > 64 || serde_json::from_slice::<Value>(&reply).ok() != Some(serde_json::json!([{"success": true}])) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok((stream, None))
    }
}

// Missing or ambiguous peer, wrong output and lost view are terminal.
// Only a known view still waiting for initial focus may wait for a new tree.
fn focused_game(tree: &Value, view: u64, pid: u32) -> Option<bool> {
    focused_game_for(tree, view, pid, false)
}

fn focused_game_for(tree: &Value, view: u64, pid: u32, xdg_only: bool) -> Option<bool> {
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
                    || (xdg_only && node["shell"] != "xdg_shell")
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
    fn w52_g22_offer_and_verified_frame_are_bound_to_one_game_and_revision() {
        let offer = b"G22_OFFER1 42 81 1200 7 2";
        let selected = G22Selection::offer(offer, true, 42, 81, 1200).unwrap();
        assert_eq!(selected.fields(), "42 81 1200 7 2");
        assert_eq!(selected.applied(b"G22_APPLIED1 42 81 1200 7 2 13"), Some(13));
        assert!(G22Selection::offer(offer, false, 42, 81, 1200).is_none());
        for wire in ["G22_OFFER1 42 81 1200 7 1", "G22_OFFER1 42 81 1200 0 2",
            "G22_OFFER1 42 81 1200 07 2", "G22_OFFER1 42 81 1200 7 2 extra"] {
            assert!(G22Selection::offer(wire.as_bytes(), true, 42, 81, 1200).is_none());
        }
        for wire in ["G22_ACCEPTED1 42 81 1200 7 2", "G22_APPLIED1 41 81 1200 7 2 13",
            "G22_APPLIED1 42 82 1200 7 2 13", "G22_APPLIED1 42 81 1201 7 2 13",
            "G22_APPLIED1 42 81 1200 8 2 13", "G22_APPLIED1 42 81 1200 7 1 13",
            "G22_APPLIED1 42 81 1200 7 2 4294967296", "G22_APPLIED1 42 81 1200 7 2 13 extra"] {
            assert_eq!(selected.applied(wire.as_bytes()), None);
        }
    }

    #[test]
    fn tearing_v1_accepts_only_its_own_exact_ack_and_never_wraps() {
        let seq = AtomicU64::new(u64::MAX - 1);
        assert_eq!(take_serial(&seq), Some(u64::MAX));
        assert_eq!(take_serial(&seq), None);
        assert_eq!(tear_request(4, 5, 6, (7, 8), 9, 10).as_deref(), Some("TEAR1 4 5 6 7 8 9 10"));
        assert!(tear_request(4, 5, 6, (7, 8), 9, 0).is_none());
        assert_eq!(tear_ack(br#"[{"success":true,"ticket":10}]"#,10), TearAck::Admitted);
        assert_eq!(tear_ack(br#"[{"success":false}]"#,10), TearAck::Rejected);
        for bad in [r#"[{"success":true}]"#,r#"[{"success":true,"ticket":9}]"#,
            r#"[{"success":true,"ticket":"10"}]"#,r#"[{"success":true,"ticket":10,"flip":true}]"#,
            r#"[{"success":true,"ticket":9,"ticket":10}]"#,r#"[{"success":true,"ticket":10},{}]"#] {
            assert_eq!(tear_ack(bad.as_bytes(),10), TearAck::Unconfirmed);
        }
        assert_eq!(tear_ack(&[b' '; 129],10), TearAck::Unconfirmed);
    }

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
        assert_eq!(focused_game_for(&tree, 7, 42, true), None); // Legacy HDR unchanged; never TEAR1.
        assert_eq!(focused_game(&tree, 8, 42), None);
        assert_eq!(focused_game(&tree, 7, 43), None);
        tree["nodes"][0]["nodes"][0]["nodes"][0]["shell"] = json!("xdg_shell");
        assert_eq!(focused_game(&tree, 7, 42), Some(true));
        assert_eq!(focused_game_for(&tree, 7, 42, true), Some(true));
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
