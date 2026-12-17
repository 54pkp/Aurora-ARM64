"""Run Odin sleep tests offline in a throwaway crate with a loopback D-Bus peer.

Use python tools/test_odin3_resume.py with Cargo and the cached dependencies
available. Neither a running dbus-daemon nor a system/session bus is needed.
"""

import shutil
import subprocess
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DESKTOP = ROOT / "apps" / "desktop" / "src"

MANIFEST = """\
[workspace]
[package]
name = "odin3-resume-probe"
version = "0.0.0"
edition = "2024"
publish = false

[dependencies]
tokio = { version = "1", features = ["rt-multi-thread", "macros", "time", "sync", "net"] }
futures-util = { version = "0.3", default-features = false, features = ["sink", "std"] }
zbus = { version = "5", default-features = false, features = ["tokio", "p2p"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tracing = "0.1"
i18n = { path = "stubs/i18n" }
client = { path = "stubs/client" }

[dev-dependencies]
tempfile = "3"
"""

STUB_I18N_TOML = """\
[package]
name = "i18n"
version = "0.0.0"
edition = "2024"
"""

STUB_I18N_LIB = """\
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    English,
    SimplifiedChinese,
}
"""

STUB_CLIENT_TOML = """\
[package]
name = "client"
version = "0.0.0"
edition = "2024"
"""

STUB_CLIENT_LIB = """\
pub mod store {
    pub fn config_dir() -> std::path::PathBuf {
        std::env::temp_dir().join("odin3-resume-probe-config")
    }
}
"""

PROBE = r"""
#![allow(dead_code)]
mod bigpicture {
    pub(crate) mod system {
        pub(crate) mod armada_power;
        pub(crate) mod display_ergonomics;
        pub(crate) mod panel_refresh;
    }
}
mod odin_resume;

use futures_util::StreamExt;
use odin_resume::{
    Action::{self, *},
    Monitor, start_test,
};
use std::time::Duration;
use tokio::{net::TcpListener, runtime::Handle, sync::mpsc, time::timeout};
use zbus::{
    Connection, Guid, Message, MessageStream,
    connection::{AuthMechanism, Builder},
    zvariant::Value,
};

const BUS: &str = "org.freedesktop.DBus";
const LOGIN: &str = "org.freedesktop.login1";
const MANAGER: &str = "org.freedesktop.login1.Manager";
const PATH: &str = "/org/freedesktop/login1";
const OWNER: &str = ":1.70";
const OTHER: &str = ":1.71";
const UID: u32 = 501;
const WAIT: Duration = Duration::from_secs(5);
const QUIET: Duration = Duration::from_millis(120);

#[derive(Clone, Copy)]
enum Snapshot {
    Awake,
    Sleep,
    FullCycle,
    LostOwner,
    WrongSender,
}

struct Test {
    listener: TcpListener,
    actions: mpsc::UnboundedReceiver<Action>,
}

impl Test {
    async fn start() -> (Self, Monitor) {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let address = format!("tcp:host=127.0.0.1,port={port},family=ipv4");
        let (tx, actions) = mpsc::unbounded_channel();
        let monitor = start_test(&Handle::current(), &address, UID, move |a| {
            tx.send(a).unwrap();
        });
        (Self { listener, actions }, monitor)
    }

    async fn expect(&mut self, action: Action) {
        assert_eq!(timeout(WAIT, self.actions.recv()).await.unwrap(), Some(action));
    }

    async fn quiet(&mut self) {
        assert!(timeout(QUIET, self.actions.recv()).await.is_err(), "unexpected callback");
    }

    async fn stopped(&mut self) {
        assert_eq!(timeout(WAIT, self.actions.recv()).await.unwrap(), None);
    }

    // Use zbus for the actual D-Bus authentication, framing and message delivery.
    // Serve only the monitor's read-only calls. No real service is contacted.
    async fn connect(&self, uid: u32, pid: u32, snapshot: Snapshot) -> Peer {
        let (socket, _) = timeout(WAIT, self.listener.accept()).await.unwrap().unwrap();
        socket.set_nodelay(true).unwrap();
        let server = Builder::tcp_stream(socket)
            .server(Guid::generate())
            .unwrap()
            .auth_mechanism(AuthMechanism::Anonymous)
            .p2p()
            .build();
        let bus = timeout(WAIT, server).await.unwrap().unwrap();
        let messages = MessageStream::from(&bus);
        let mut peer = Peer { bus, messages };
        let mut requests = 0;
        let mut owner_checked = false;
        let mut checked_uid = false;
        let mut checked_pid = false;
        let mut owner_changed = false;
        let mut prepare = false;
        loop {
            requests += 1;
            assert!(requests <= 10, "unexpected setup loop");
            let msg = timeout(WAIT, peer.messages.next()).await.unwrap().unwrap().unwrap();
            let h = msg.header();
            let member = h.member().unwrap().as_str();
            let dest = h.destination().unwrap().as_str();
            let body = msg.body();
            let reply = Message::method_return(&h).unwrap();
            let mut done = false;
            let reply = if member == "Get" {
                assert!(owner_checked && checked_uid && checked_pid && owner_changed && prepare);
                assert!(uid == UID && pid > 0);
                assert_eq!(dest, OWNER);
                assert_eq!(h.path().unwrap().as_str(), PATH);
                assert_eq!(h.interface().unwrap().as_str(), "org.freedesktop.DBus.Properties");
                assert_eq!(body.deserialize::<(&str, &str)>().unwrap(), (MANAGER, "PreparingForSleep"));
                done = true;
                // Queue messages during setup to exercise the snapshot boundary.
                match snapshot {
                    Snapshot::FullCycle => {
                        peer.sleep(OWNER, true).await;
                        peer.sleep(OWNER, false).await;
                    }
                    Snapshot::LostOwner => peer.replace(BUS).await,
                    _ => {}
                }
                let sender = if matches!(snapshot, Snapshot::WrongSender) { OTHER } else { OWNER };
                let preparing = !matches!(snapshot, Snapshot::Awake | Snapshot::FullCycle);
                reply.sender(sender).unwrap().build(&Value::from(preparing))
            } else {
                assert_eq!(dest, BUS);
                assert_eq!(h.path().unwrap().as_str(), "/org/freedesktop/DBus");
                assert_eq!(h.interface().unwrap().as_str(), BUS);
                let reply = reply.sender(BUS).unwrap();
                match member {
                    "Hello" => reply.build(&":1.42"),
                    "AddMatch" => {
                        let rule: &str = body.deserialize().unwrap();
                        owner_changed |= rule.contains("NameOwnerChanged")
                            && rule.contains("sender='org.freedesktop.DBus'")
                            && rule.contains("arg0='org.freedesktop.login1'");
                        prepare |=
                            rule.contains("PrepareForSleep") && rule.contains(&format!("sender='{OWNER}'"));
                        reply.build(&())
                    }
                    "GetNameOwner" => {
                        assert_eq!(body.deserialize::<&str>().unwrap(), LOGIN);
                        assert!(owner_changed, "missing owner watch before GetNameOwner");
                        owner_checked = true;
                        reply.build(&OWNER)
                    }
                    "GetConnectionUnixUser" => {
                        assert_eq!(body.deserialize::<&str>().unwrap(), OWNER);
                        checked_uid = true;
                        done = uid != UID;
                        reply.build(&uid)
                    }
                    "GetConnectionUnixProcessID" => {
                        assert_eq!(body.deserialize::<&str>().unwrap(), OWNER);
                        checked_pid = true;
                        done = pid == 0;
                        reply.build(&pid)
                    }
                    _ => panic!("unexpected bus method {member}"),
                }
            };
            peer.send(reply.unwrap()).await;
            if done {
                return peer;
            }
        }
    }
}

struct Peer {
    bus: Connection,
    messages: MessageStream,
}

impl Peer {
    async fn send(&self, message: Message) {
        self.bus.send(&message).await.unwrap();
    }

    fn signal<'a>(path: &'a str, sender: &'a str) -> zbus::message::Builder<'a> {
        Message::signal(path, MANAGER, "PrepareForSleep").unwrap().sender(sender).unwrap()
    }

    async fn sleep(&self, sender: &str, active: bool) {
        self.send(Self::signal(PATH, sender).build(&active).unwrap()).await;
    }

    async fn replace(&self, sender: &str) {
        self.send(
            Message::signal("/org/freedesktop/DBus", BUS, "NameOwnerChanged")
                .unwrap()
                .sender(sender)
                .unwrap()
                .build(&(LOGIN, OWNER, OTHER))
                .unwrap(),
        )
        .await;
    }

    async fn closed(mut self) {
        timeout(WAIT, async {
            while let Some(Ok(msg)) = self.messages.next().await {
                assert_eq!(msg.header().member().unwrap().as_str(), "RemoveMatch");
                let reply =
                    Message::method_return(&msg.header()).unwrap().sender(BUS).unwrap().build(&()).unwrap();
                let _ = self.bus.send(&reply).await;
            }
        })
        .await
        .expect("monitor retained its private bus connection");
    }
}

#[tokio::test]
async fn deduplicates_and_rejects_untrusted_signals() {
    let (mut test, mut monitor) = Test::start().await;
    let input = monitor.input();
    let peer = test.connect(UID, 707, Snapshot::Awake).await;
    peer.sleep(OTHER, true).await;
    peer.replace(OTHER).await;
    peer.send(Peer::signal(PATH, OWNER).build(&1u32).unwrap()).await;
    peer.send(Peer::signal(PATH, OWNER).destination(":1.42").unwrap().build(&true).unwrap()).await;
    peer.send(Peer::signal("/wrong", OWNER).build(&true).unwrap()).await;
    peer.sleep(OWNER, false).await;
    test.quiet().await;
    for _ in 0..2 {
        let before = input.stamp();
        assert!(input.accepts(before));
        peer.sleep(OWNER, true).await;
        peer.sleep(OWNER, true).await;
        test.expect(PrepareForSleep).await;
        assert!(!input.accepts(input.stamp()));
        peer.sleep(OTHER, false).await;
        test.quiet().await;
        peer.sleep(OWNER, false).await;
        peer.sleep(OWNER, false).await;
        test.expect(Resume).await;
        assert!(!input.accepts(before));
        assert!(input.accepts(input.stamp()));
        assert_eq!(monitor.take_action(), Some(Resume));
        assert_eq!(monitor.take_action(), None);
    }
    test.quiet().await;
    timeout(WAIT, monitor.shutdown()).await.unwrap();
    peer.closed().await;
    test.stopped().await;
    assert!(!input.accepts(input.stamp()));
}

#[tokio::test]
async fn rejects_invalid_owner_before_property_access() {
    for (uid, pid) in [(UID + 1, 707), (UID, 0)] {
        let (mut test, monitor) = Test::start().await;
        test.connect(uid, pid, Snapshot::Awake).await.closed().await;
        test.quiet().await;
        drop(monitor);
        test.stopped().await;
    }
}

#[tokio::test]
async fn dropped_bus_resyncs_and_owner_change_invalidates() {
    let (mut test, monitor) = Test::start().await;
    let peer = test.connect(UID, 707, Snapshot::Sleep).await;
    test.expect(PrepareForSleep).await;
    peer.bus.close().await.unwrap();
    test.expect(MonitorLost).await;
    assert!(timeout(QUIET, test.listener.accept()).await.is_err(), "busy reconnect");
    let next = test.connect(UID, 708, Snapshot::Awake).await;
    test.expect(Reconnected).await;
    next.replace(BUS).await;
    test.expect(MonitorLost).await;
    next.closed().await;
    let last = test.connect(UID, 709, Snapshot::Sleep).await;
    test.expect(PrepareForSleep).await;
    last.sleep(OWNER, false).await;
    test.expect(Resume).await;
    drop(monitor);
    last.closed().await;
    test.stopped().await;
}

#[tokio::test]
async fn shutdown_interrupts_pending_authentication() {
    let (mut test, monitor) = Test::start().await;
    let _socket = timeout(WAIT, test.listener.accept()).await.unwrap().unwrap();
    timeout(Duration::from_secs(1), monitor.shutdown()).await.unwrap();
    test.stopped().await;
}

#[tokio::test]
async fn setup_checks_snapshot_sender_and_owner_lifetime() {
    for snapshot in [Snapshot::WrongSender, Snapshot::LostOwner] {
        let (mut test, monitor) = Test::start().await;
        test.connect(UID, 707, snapshot).await.closed().await;
        test.quiet().await;
        drop(monitor);
        test.stopped().await;
    }
}

#[tokio::test]
async fn setup_preserves_cycle_before_awake_snapshot() {
    let (mut test, mut monitor) = Test::start().await;
    let peer = test.connect(UID, 707, Snapshot::FullCycle).await;
    test.expect(PrepareForSleep).await;
    test.expect(Resume).await;
    assert_eq!(monitor.take_action(), Some(Resume));
    drop(monitor);
    peer.closed().await;
    test.stopped().await;
}
"""


def main():
    with tempfile.TemporaryDirectory(prefix="odin3-resume-") as temp:
        project = Path(temp)
        src = project / "src"
        src.mkdir()
        (project / "Cargo.toml").write_text(MANIFEST, encoding="utf-8")
        # Seed dependency resolution, including locked versions yanked upstream.
        shutil.copyfile(ROOT / "Cargo.lock", project / "Cargo.lock")
        shutil.copyfile(DESKTOP / "odin_resume.rs", src / "odin_resume.rs")
        shutil.copytree(DESKTOP / "odin_resume", src / "odin_resume")
        system_dst = src / "bigpicture" / "system"
        system_dst.mkdir(parents=True)
        for name in ("armada_power.rs", "display_ergonomics.rs", "panel_refresh.rs"):
            shutil.copyfile(DESKTOP / "bigpicture" / "system" / name, system_dst / name)
        for stub_name, toml_text, lib_text in (
            ("i18n", STUB_I18N_TOML, STUB_I18N_LIB),
            ("client", STUB_CLIENT_TOML, STUB_CLIENT_LIB),
        ):
            stub_src = project / "stubs" / stub_name / "src"
            stub_src.mkdir(parents=True)
            (stub_src.parent / "Cargo.toml").write_text(toml_text, encoding="utf-8")
            (stub_src / "lib.rs").write_text(lib_text, encoding="utf-8")
        (src / "lib.rs").write_text(PROBE, encoding="utf-8")
        subprocess.run(
            [
                "cargo", "test", "--offline", "--lib", "--jobs", "2",
                "--target-dir", str(project / "target"),
            ],
            cwd=project,
            check=True,
        )


if __name__ == "__main__":
    main()
