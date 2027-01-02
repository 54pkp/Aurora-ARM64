"""Run Odin sleep tests offline in a throwaway crate with a loopback D-Bus peer.

Use python tools/test_odin3_resume.py with Cargo and the cached dependencies
available. Neither a running dbus-daemon nor a system/session bus is needed.
"""

import json
import shutil
import subprocess
import tempfile
import tomllib
import unittest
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
libc = "0.2"
tokio = { version = "1", features = ["rt-multi-thread", "macros", "time", "sync", "net", "process"] }
futures-util = { version = "0.3", default-features = false, features = ["sink", "std"] }
zbus = { version = "5", default-features = false, features = ["tokio", "p2p"] }
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tracing = "0.1"
egui = { version = "0.37", features = ["monochrome_emoji_fonts"] }
i18n = { path = "stubs/i18n" }
client = { path = "stubs/client" }

[dev-dependencies]
tempfile = "3"
"""

def _resume_manifest() -> str:
    # [patch] is workspace-root-only. The isolated probe intentionally
    # declares its own workspace, so the main workspace's vendored epaint
    # override is not inherited from the lockfile. Use its actual source
    # directory (not a registry copy), preserving relative includes.
    root_manifest = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    patch = root_manifest["patch"]["crates-io"]["epaint"]
    epaint = (ROOT / patch["path"]).resolve(strict=True)
    if not epaint.is_relative_to(ROOT) or not (epaint / "Cargo.toml").is_file():
        raise ValueError("resume probe epaint patch is not a repository crate")
    # JSON basic-string quoting is valid TOML for ordinary filesystem paths;
    # use forward slashes so Windows backslashes cannot turn into escapes.
    path = json.dumps(epaint.as_posix(), ensure_ascii=False)
    return MANIFEST + "\n[patch.crates-io]\nepaint = { path = " + path + " }\n"


STUB_I18N_TOML = """\
[package]
name = "i18n"
version = "0.0.0"
edition = "2024"
"""

STUB_I18N_LIB = """\
use std::sync::atomic::{AtomicU8, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    English,
    SimplifiedChinese,
    Spanish,
    French,
    Russian,
}

impl Lang {
    pub const ALL: [Lang; 5] = [
        Lang::English,
        Lang::SimplifiedChinese,
        Lang::Spanish,
        Lang::French,
        Lang::Russian,
    ];
}

static ACTIVE: AtomicU8 = AtomicU8::new(0);

pub fn language() -> Lang {
    match ACTIVE.load(Ordering::Relaxed) {
        1 => Lang::SimplifiedChinese,
        2 => Lang::Spanish,
        3 => Lang::French,
        4 => Lang::Russian,
        _ => Lang::English,
    }
}

pub fn set_language(lang: Lang) {
    let code = match lang {
        Lang::English => 0,
        Lang::SimplifiedChinese => 1,
        Lang::Spanish => 2,
        Lang::French => 3,
        Lang::Russian => 4,
    };
    ACTIVE.store(code, Ordering::Relaxed);
}

pub const fn fixed_label(lang: Lang, key: &'static str) -> &'static str {
    match (lang, key.as_bytes()) {
__POWER_PROFILE_LOCALE_ARMS__
        (_, b"Eco") => "Eco",
        (_, b"Balanced|power_profile") => "Balanced",
        (_, b"Performance") => "Performance",
        _ => key,
    }
}

pub fn tr(key: &'static str) -> &'static str {
    fixed_label(language(), key)
}

#[macro_export]
macro_rules! t {
    ($s:literal) => {
        $s
    };
    ($s:literal, $($k:ident = $v:expr),+ $(,)?) => {{
        let mut out = String::from($s);
        $(out = out.replace(concat!("{", stringify!($k), "}"), &format!("{}", $v));)+
        out
    }};
}
"""

def _rust_string_literal(value: str) -> str:
    """Quote a repository translation as a Rust UTF-8 string, not source code."""
    escaped = {"\\": "\\\\", '"': '\\"', "\n": "\\n", "\r": "\\r", "\t": "\\t"}
    return '"' + "".join(
        escaped[ch] if ch in escaped else ch if ch.isprintable() else f"\\u{{{ord(ch):x}}}"
        for ch in value
    ) + '"'


def _resume_i18n_stub() -> str:
    # Only the three power-profile labels are specialized in this stub.
    # Consult the same checked-in locale catalog as production, rather than
    # copying translations into a second fixture that can silently drift.
    locales = ROOT / "crates" / "i18n" / "locales"
    arms = []
    for lang, code in (
        ("SimplifiedChinese", "zh-CN"), ("Spanish", "es"),
        ("French", "fr"), ("Russian", "ru"),
    ):
        with (locales / f"{code}.toml").open("rb") as catalog:
            strings = tomllib.load(catalog)
        for key in ("Eco", "Balanced|power_profile", "Performance"):
            value = strings[key]  # Missing keys must fail the fixture, never fallback.
            if not isinstance(value, str) or not value:
                raise ValueError(f"invalid resume probe translation {code}: {key}")
            arms.append(f'        (Lang::{lang}, b"{key}") => {_rust_string_literal(value)},')
    return STUB_I18N_LIB.replace("__POWER_PROFILE_LOCALE_ARMS__", "\n".join(arms), 1)


STUB_CLIENT_TOML = """\
[package]
name = "client"
version = "0.0.0"
edition = "2024"

# Already used by the parent offline probe; no additional crate or tool.
[dependencies]
serde = { version = "1", features = ["derive"] }
serde_json = "1"
tracing = "0.1"
"""

STUB_CLIENT_LIB = """\
// The power transition test calls the real public State::apply. Keep the
// hardware/profile adapters isolated while binding those two production types.
pub use real_client::{Event, State};

pub mod store {
    pub fn config_dir() -> std::path::PathBuf {
        // This stub crate is created under the probe's unique TempDir.
        // Never reuse a process-global temp name or the actual user profile.
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("config")
    }

    pub fn preview_root() -> Option<std::path::PathBuf> {
        None
    }
}

pub mod pads {
__RESUME_WAKE_PAD_TYPES__
    pub fn active_game_app_id() -> u32 {
        0
    }
}

__RESUME_PERF_PROFILE__
"""

def _resume_client_manifest() -> str:
    # The lifecycle regression uses State::apply and its complete event
    # admission/reduction path. Re-export the real dependency: copying a
    # two-event State or faking a revision counter would bypass that test.
    client = (ROOT / "crates" / "client").resolve(strict=True)
    manifest = client / "Cargo.toml"
    if not client.is_relative_to(ROOT) or not manifest.is_file():
        raise ValueError("resume probe client dependency is not a repository crate")
    config = tomllib.loads(manifest.read_text(encoding="utf-8"))
    if config["package"]["name"] != "client":
        raise ValueError("resume probe client package identity changed")
    path = json.dumps(client.as_posix(), ensure_ascii=False)
    # Use an alias so the probe's existing no-device fixture crate can retain
    # its 'client' name and private config/passive profile adapters.
    return STUB_CLIENT_TOML + '\nreal_client = { package = "client", path = ' + path + " }\n"


def _resume_wake_pad_types(source: Path) -> str:
    """Copy only the published identity value types, never a reader or registry."""
    row = _snapshot_struct(
        source, "#[derive(Clone, Debug, PartialEq, Eq)]\npub struct ConnectedPadIdentity {",
    )
    transport = _policy_span(
        source, "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum WakePadTransport {",
        "#[cfg(any(not(windows), test))]\nimpl WakePadTransport {",
    ).rstrip()
    variants = transport.partition("pub enum WakePadTransport {")[2]
    if not variants.endswith("}") or not all(
        name.strip().isidentifier() for name in variants[:-1].strip().rstrip(",").split(",")
    ):
        raise ValueError("resume probe wake pad transport is not a fieldless enum")
    if _snapshot_fields(row, "device_id", "transport") != row:
        raise ValueError("resume probe wake pad identity fields changed")
    return transport + "\n\n" + row


def _resume_client_stub() -> str:
    # Follow the same exact production-span mechanism as the other isolated
    # policies below. Compile the real data, active-scope edits and passive
    # reader, but not the launch/environment/hardware routines surrounding
    # them. Every boundary is unique or the fixture fails closed.
    source = ROOT / "crates" / "client" / "src" / "perf_profile.rs"
    model = ROOT / "crates" / "model" / "src" / "lib.rs"
    app_id = "pub type AppId = u32;"
    if model.read_text(encoding="utf-8").splitlines().count(app_id) != 1:
        raise ValueError("resume probe AppId identity changed")
    spans = (
        ("pub const SCHEMA_VERSION:", "pub const SCALING_MODE_HINT:"),
        (
            '#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]\n'
            '#[serde(rename_all = "snake_case")]\npub enum FpsLimit {',
            "/// Sway v3 per-root texture choices.",
        ),
        (
            "/// Portable power profile preset mapped 1:1",
            "/// Identity of the running game owning a native performance operation.",
        ),
        ("fn default_version() -> u32 {", "// ---- Atomic JSON persistence ----"),
        (
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum LoadStatus {",
            "#[derive(Clone, Copy, Debug, PartialEq, Eq)]\npub enum ProfilePersistenceStatus",
        ),
        (
            "pub fn default_profiles_path() -> PathBuf {",
            "/// Read the very same persisted profiles as QAM",
        ),
        (
            "/// Passive readers never create a user's configuration directory.",
            "/// The editor is ready after this completes",
        ),
        (
            "fn read_profiles(path: &Path, editing: bool)",
            "fn open_unique_temp(",
        ),
    )
    parts = [_policy_span(source, first, last).rstrip() for first, last in spans]
    policy = "\n\n".join(parts)
    # No production launch hooks, subprocess, or write/persistence routine
    # may silently enter the standalone client's copied data/reader subset.
    if any(mark in policy for mark in (
        "crate::launch", "std::process", "Command::", "save_to_path(",
        "std::fs::write(", "std::fs::rename(", "OpenOptions::",
    )):
        raise ValueError("resume probe profile span crossed its passive policy boundary")
    header = (
        "pub mod perf_profile {\n"
        "    use serde::{Deserialize, Serialize};\n"
        "    use std::collections::BTreeMap;\n"
        "    use std::io::Read;\n"
        "    use std::path::{Path, PathBuf};\n"
        f"    {app_id}\n"
    )
    # Preserve the old fixture spelling as an exact alias of production's
    # real GameProfileEntry, not a divergent test-only structure.
    module = header + policy + "\n    pub type PerGameEntry = GameProfileEntry;\n}\n"
    pad_types = _resume_wake_pad_types(source.with_name("pads.rs"))
    return STUB_CLIENT_LIB.replace("__RESUME_WAKE_PAD_TYPES__", pad_types, 1).replace(
        "__RESUME_PERF_PROFILE__", module, 1,
    )


PROBE = r"""
#![allow(dead_code)]
#[cfg(test)]
mod test_textures;
mod builtin {
    pub(crate) fn with_language<R>(lang: i18n::Lang, f: impl FnOnce() -> R) -> R {
        let prev = i18n::language();
        i18n::set_language(lang);
        let out = f();
        i18n::set_language(prev);
        out
    }
}
mod bigpicture {
    use egui::{vec2, Rect};
__RESUME_ROOT_SCALE__
    pub(crate) mod color_pass {
        pub(crate) fn live_output_hdr_active() -> bool { false }
    }
    pub(crate) mod system {
        pub(crate) mod dock_profile;
        pub(crate) mod accessibility;
        pub(crate) mod armada_power;
        pub(crate) mod display_ergonomics;
        pub(crate) mod hardware_info;
        pub(crate) mod panel_refresh;
        #[cfg(test)]
        pub(crate) mod power;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        mod controls;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        pub use controls::Backlight;
__RESUME_SYSTEM_STATUS__
__RESUME_OUTPUT_DENSITY__
    }
}
mod odin_resume;

// Real production profile types and methods in the isolated stub client.
// No launch/tuning work or profile from the user is used by this test.
#[test]
fn w52_resume_profile_fixture_uses_real_scope_and_passive_load_status() {
    use client::perf_profile::{FpsLimit, LoadStatus, PerGameEntry, ProfileStore, load_from_path};
    let tmp = tempfile::TempDir::new().unwrap();
    let path = tmp.path().join("profile.json");
    assert_eq!(load_from_path(&path), (ProfileStore::default(), LoadStatus::Missing));
    assert!(!path.exists());
    std::fs::write(&path, b"").unwrap();
    assert_eq!(load_from_path(&path), (ProfileStore::default(), LoadStatus::CorruptFallback));
    std::fs::write(&path, b"{bad").unwrap();
    assert_eq!(load_from_path(&path), (ProfileStore::default(), LoadStatus::CorruptFallback));
    assert_eq!(load_from_path(tmp.path()), (ProfileStore::default(), LoadStatus::CorruptFallback));

    let mut store = ProfileStore::default();
    assert!(!store.set_per_game_enabled(0, true));
    assert!(!store.set_per_game_enabled(42, false));
    assert!(store.update_active(None, |p| { p.manual_gpu_clock_mhz = Some(501); p.cpu_lavd = Some(true); p.fps_limit = FpsLimit::Fps60; }));
    assert!(store.update_active(None, |p| p.fps_limit = FpsLimit::Off));
    assert_eq!(store.remembered_fps(None), Some(FpsLimit::Fps60));
    let global = store.global;
    assert!(store.set_per_game_enabled(42, true));
    assert!(!store.set_per_game_enabled(42, true));
    assert_eq!(store.per_game.get(&42), Some(&PerGameEntry { enabled: true, profile: global }));
    assert_eq!(store.remembered_fps(Some(42)), Some(FpsLimit::Fps60));
    assert!(store.update_active(Some(42), |p| { p.manual_gpu_clock_mhz = Some(616); p.cpu_lavd = Some(false); }));
    assert_eq!(store.global, global);
    assert_eq!(store.active_profile(Some(43)), global);
    assert!(!store.update_active(Some(42), |p| p.manual_gpu_clock_mhz = Some(616)));
    assert!(store.set_per_game_enabled(42, false));
    assert!(!store.set_per_game_enabled(42, false));
    assert_eq!(store.active_profile(Some(42)), global);
    assert!(store.update_active(Some(42), |p| p.manual_gpu_clock_mhz = Some(0)));
    assert_eq!(store.global.manual_gpu_clock_mhz, None); // production sanitizer
    assert!(store.set_per_game_enabled(42, true));
    assert_eq!(store.active_profile(Some(42)).manual_gpu_clock_mhz, Some(616));
    assert_eq!(store.active_profile(Some(0)), store.global);

    std::fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
    assert_eq!(load_from_path(&path), (store, LoadStatus::Loaded));
    // The default path is inside this generated crate, not a shared user
    // directory. Do not write it; the explicit TempDir above owns the test.
    assert!(client::perf_profile::default_profiles_path().starts_with(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("stubs/client/config")));
}

use bigpicture::system::display_ergonomics::KeepAliveWhat;
use futures_util::StreamExt;
use odin_resume::{
    Action::{self, *},
    KeepAliveRequest, Monitor, start_test, start_test_with_inhibitor,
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

#[tokio::test]
async fn dynamic_keepalive_inhibitor_acquires_and_releases() {
    let tmp = tempfile::TempDir::new().unwrap();
    let sock_path = tmp.path().join("logind-loopback.sock");
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let address = format!("unix:path={}", sock_path.display());
    let (tx, mut actions) = mpsc::unbounded_channel();
    let monitor = start_test_with_inhibitor(&Handle::current(), &address, UID, move |a| {
        let _ = tx.send(a);
    });

    let (stream, _) = timeout(WAIT, listener.accept()).await.unwrap().unwrap();
    let bus = timeout(
        WAIT,
        Builder::unix_stream(stream)
            .server(Guid::generate())
            .unwrap()
            .auth_mechanism(AuthMechanism::Anonymous)
            .p2p()
            .build(),
    )
    .await
    .unwrap()
    .unwrap();
    let mut messages = MessageStream::from(&bus);
    let mut delay_rx: Option<tokio::net::UnixStream> = None;

    // Complete setup handshake + initial delay inhibitor acquisition.
    for _ in 0..12 {
        let msg = timeout(WAIT, messages.next()).await.unwrap().unwrap().unwrap();
        let h = msg.header();
        let member = h.member().unwrap().as_str();
        let reply = Message::method_return(&h).unwrap();
        match member {
            "Hello" => {
                bus.send(&reply.sender(BUS).unwrap().build(&":1.42").unwrap()).await.unwrap();
            }
            "AddMatch" => {
                bus.send(&reply.sender(BUS).unwrap().build(&()).unwrap()).await.unwrap();
            }
            "GetNameOwner" => {
                bus.send(&reply.sender(BUS).unwrap().build(&OWNER).unwrap()).await.unwrap();
            }
            "GetConnectionUnixUser" => {
                bus.send(&reply.sender(BUS).unwrap().build(&UID).unwrap()).await.unwrap();
            }
            "GetConnectionUnixProcessID" => {
                bus.send(&reply.sender(BUS).unwrap().build(&707u32).unwrap()).await.unwrap();
            }
            "Get" => {
                bus.send(&reply.sender(OWNER).unwrap().build(&Value::from(false)).unwrap())
                    .await
                    .unwrap();
            }
            "Inhibit" => {
                let (what, who, _why, mode): (String, String, String, String) =
                    msg.body().deserialize().unwrap();
                assert_eq!(what, "sleep");
                assert_eq!(who, "Aurora");
                assert_eq!(mode, "delay");
                let (rx_std, tx_std) = std::os::unix::net::UnixStream::pair().unwrap();
                rx_std.set_nonblocking(true).unwrap();
                delay_rx = Some(tokio::net::UnixStream::from_std(rx_std).unwrap());
                let fd = zbus::zvariant::OwnedFd::from(std::os::fd::OwnedFd::from(tx_std));
                bus.send(&reply.sender(OWNER).unwrap().build(&fd).unwrap()).await.unwrap();
                break;
            }
            other => panic!("unexpected setup method {other}"),
        }
    }
    let delay_rx = delay_rx.expect("expected initial delay inhibitor");

    // 1. Dynamically acquire keep-alive block inhibitor ("idle:sleep", "Aurora", ..., "block").
    monitor.set_keepalive(KeepAliveRequest {
        active: true,
        active_download: false,
        what: KeepAliveWhat::IdleAndSleep,
        reason: "Download or install active in Aurora".into(),
    });
    let msg = timeout(WAIT, messages.next()).await.unwrap().unwrap().unwrap();
    let h = msg.header();
    assert_eq!(h.member().unwrap().as_str(), "Inhibit");
    assert_eq!(h.destination().unwrap().as_str(), OWNER);
    let (what, who, why, mode): (String, String, String, String) =
        msg.body().deserialize().unwrap();
    assert_eq!(what, "idle:sleep");
    assert_eq!(who, "Aurora");
    assert_eq!(why, "Download or install active in Aurora");
    assert_eq!(mode, "block");
    let (ka_rx_std, ka_tx_std) = std::os::unix::net::UnixStream::pair().unwrap();
    ka_rx_std.set_nonblocking(true).unwrap();
    let ka_rx = tokio::net::UnixStream::from_std(ka_rx_std).unwrap();
    let ka_fd = zbus::zvariant::OwnedFd::from(std::os::fd::OwnedFd::from(ka_tx_std));
    let reply = Message::method_return(&h).unwrap().sender(OWNER).unwrap().build(&ka_fd).unwrap();
    bus.send(&reply).await.unwrap();
    drop(reply);
    drop(ka_fd);

    // Verify keep-alive fd is held open while active.
    tokio::time::sleep(Duration::from_millis(40)).await;
    let mut buf = [0u8; 8];
    assert_eq!(
        ka_rx.try_read(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // 2. Release keep-alive -> OwnedFd closes cleanly (EOF on peer), while delay inhibitor stays held!
    monitor.set_keepalive(KeepAliveRequest::default());
    timeout(WAIT, ka_rx.readable()).await.unwrap().unwrap();
    assert_eq!(ka_rx.try_read(&mut buf).unwrap(), 0, "keepalive fd must close on release");
    assert_eq!(
        delay_rx.try_read(&mut buf).unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock,
        "delay inhibitor fd must remain held independently"
    );

    timeout(WAIT, monitor.shutdown()).await.unwrap();
    assert_eq!(timeout(WAIT, actions.recv()).await.unwrap(), None);
}
"""


def _policy_span(source: Path, first: str, last: str) -> str:
    """Read the exact production pure-policy block; reject ambiguous boundaries."""
    text = source.read_text(encoding="utf-8")
    if text.count(first) != 1 or text.count(last) != 1:
        raise ValueError(f"resume fixture policy boundaries changed: {source}")
    begin, end = text.index(first), text.index(last)
    if begin >= end:
        raise ValueError(f"resume fixture policy boundaries reversed: {source}")
    return text[begin:end]


def _snapshot_struct(source: Path, first: str) -> str:
    """Extract one top-level field-only struct, never a following item."""
    text = source.read_text(encoding="utf-8")
    if not first.endswith(" {") or text.count(first) != 1:
        raise ValueError(f"resume fixture snapshot declaration changed: {source}")
    begin = text.index(first)
    body = begin + len(first)
    if (begin and text[begin - 1] != "\n") or text[body:body + 1] != "\n":
        raise ValueError(f"resume fixture snapshot declaration boundary changed: {source}")
    end = body + 1
    # The production structs have one indented field/attribute/comment per
    # line. A column-zero closing brace ends this exact declaration; an
    # intervening top-level item instead means the boundary is malformed.
    # _snapshot_fields still validates the full field list before projection.
    for line in text[end:].splitlines(keepends=True):
        end += len(line)
        if line.rstrip("\n") == "}":
            return text[begin:end]
        if line.strip() and not line.startswith((" ", "\t")):
            raise ValueError(f"resume fixture snapshot struct boundary changed: {source}")
    raise ValueError(f"resume fixture snapshot struct boundary changed: {source}")


def _snapshot_fields(block: str, *fields: str) -> str:
    # Copy the declaration/derives and exactly the requested data fields,
    # preserving field visibility, type, order and any cfg attributes.
    header, split, body = block.rstrip().partition(" {\n")
    if not split or not body.endswith("\n}"):
        raise ValueError("resume fixture snapshot struct boundary changed")
    found, attrs, selected = set(), [], []
    for line in body.splitlines()[:-1]:
        if line.lstrip().startswith("#["):
            attrs.append(line)
            continue
        if not line.strip() or line.lstrip().startswith("//"):
            continue
        prefix, colon, ty = line.strip().partition(": ")
        if not colon or not ty.endswith(","):
            raise ValueError(f"resume fixture snapshot field boundary changed: {line}")
        field = prefix.split()[-1]
        if field in fields:
            if field in found:
                raise ValueError(f"duplicate resume fixture snapshot field: {field}")
            found.add(field)
            selected.extend([*attrs, line])
        attrs.clear()
    if found != set(fields):
        raise ValueError(f"missing resume fixture snapshot fields: {sorted(set(fields) - found)}")
    return header + " {\n" + "\n".join(selected) + "\n}\n"


class ResumeSnapshotBoundaryTests(unittest.TestCase):
    MARKER = "#[derive(Default)]\npub struct Snapshot {"

    def _project(self, source: str, *fields: str) -> str:
        with tempfile.TemporaryDirectory(prefix="resume-snapshot-boundary-") as temp:
            path = Path(temp) / "snapshot.rs"
            path.write_text(source, encoding="utf-8")
            return _snapshot_fields(_snapshot_struct(path, self.MARKER), *fields)

    def test_resume_wake_pad_fixture_copies_only_passive_identity_types(self):
        source = ROOT / "crates" / "client" / "src" / "pads.rs"
        types = _resume_wake_pad_types(source)
        self.assertIn(types, _resume_client_stub())
        self.assertIn("pub enum WakePadTransport", types)
        self.assertIn("pub struct ConnectedPadIdentity", types)
        self.assertNotIn("fn ", types)
        self.assertNotIn("static ", types)

    def test_snapshot_stops_before_adjacent_test_or_impl(self):
        body = (
            self.MARKER + "\n"
            '    #[cfg(target_os = "linux")]\n'
            "    pub(crate) revision: u64,\n"
            "    unselected: Option<String>,\n"
            "    pub value: Option<u32>,\n}\n"
        )
        source = body + (
            "\n#[cfg(test)]\n#[test]\nfn inserted() {\n"
            "    let _ = Snapshot::default();\n"
            "}\n\nimpl Snapshot {\n}\n"
        )
        self.assertEqual(
            self._project(source, "value", "revision"),
            self.MARKER + "\n"
            '    #[cfg(target_os = "linux")]\n'
            "    pub(crate) revision: u64,\n"
            "    pub value: Option<u32>,\n}\n",
        )
        # A unique, properly closed declaration at EOF is also exact.
        self.assertEqual(
            self._project(body.rstrip("\n"), "value"),
            self.MARKER + "\n    pub value: Option<u32>,\n}\n",
        )

    def test_snapshot_rejects_missing_ambiguous_or_malformed_boundary(self):
        valid = self.MARKER + "\n    pub value: u32,\n}\n"
        for source in (
            valid.replace("Snapshot", "Other"),
            valid + valid,
            "not a declaration " + valid,
            valid.replace(" {\n", " { other\n"),
            valid[:-2],
            valid[:-2] + "\n#[test]\nfn other() {\n}\n",
        ):
            with self.subTest(source=source), self.assertRaises(ValueError):
                self._project(source, "value")

    def test_snapshot_rejects_missing_duplicate_or_invalid_field(self):
        for body in (
            "    other: u32,\n",
            "    pub value: u32,\n    value: u32,\n",
            "    pub value: u32\n",
            "    invalid field line\n    pub value: u32,\n",
        ):
            with self.subTest(body=body), self.assertRaises(ValueError):
                self._project(self.MARKER + "\n" + body + "}\n", "value")


def _resume_guardian_boundary(desktop_src: Path) -> str:
    # The complete production panel_refresh.rs (including the process-wide
    # resolution lease and its writer guards) is compiled in the probe. Only
    # the compositor-facing poll crosses into odin_sway::output_mode: it needs
    # the real guardian client lock, update and IPC submission. They do not
    # exist in this no-device crate. Never invent a successful readback, release
    # the lease, or return a fabricated conflict status.
    source = desktop_src / "odin_sway" / "output_mode" / "internal.rs"
    signature = "pub(crate) fn refresh_conflict() -> bool {"
    if source.read_text(encoding="utf-8").splitlines().count(signature) != 1:
        raise ValueError("resume probe guardian boundary signature changed")
    return r'''
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
mod odin_sway {
    pub(crate) mod output_mode {
        pub(crate) mod internal {
            __RESUME_GUARDIAN_SIGNATURE__
                panic!("resume probe must not contact the output guardian");
            }

            #[cfg(test)]
            #[test]
            #[should_panic(expected = "resume probe must not contact the output guardian")]
            fn refresh_conflict_without_guardian_fails_closed() {
                let _ = refresh_conflict();
            }
        }
    }
}
'''.replace("__RESUME_GUARDIAN_SIGNATURE__", signature, 1)


def _resume_root_scale(desktop_src: Path) -> str:
    # Compile the actual root renderer's entire pure scaling calculation,
    # including zoom round-trip handling and current-output identity gating.
    block = _policy_span(
        desktop_src / "bigpicture" / "mod.rs",
        "/// Size everything for the screen: 1.0 on a 1080p TV, bigger on 4K, readable on 1280×800 handhelds.",
        "// A value from the actual launcher layout, not a second read of live settings.",
    )
    functions = [
        line.split("(", 1)[0] for line in block.splitlines() if line.startswith("fn ")
    ]
    if functions != [
        "fn scale", "fn native_points", "fn picture_scale",
        "fn resolve_auto_root_scale_ppi", "fn resolve_root_scale_ppi",
    ]:
        raise ValueError("resume probe root scale function boundary changed")
    return block


def _resume_output_density(desktop_src: Path) -> str:
    source = desktop_src / "bigpicture" / "system.rs"
    # These value declarations and their validation methods are independent
    # of the physically active output readers between the two spans.
    return _policy_span(
        source,
        "/// Physical output rotation from a live read-only compositor output provider.",
        "// This is the static part of two observations from the authenticated Sway",
    ) + _policy_span(
        source,
        "/// Why no verified current-output physical density is available for Auto root scale.",
        "#[derive(Default)]\nstruct HostHardwareInfo {",
    )


def _resume_probe_source(desktop_src: Path) -> str:
    # display_ergonomics exercises crate-root QA persistence, including
    # directory/file identity and fail-closed permission checks. Compile
    # those actual definitions at the probe root; neither a dummy policy
    # nor the GUI entry point belongs in this standalone fixture.
    qa_persistence = _policy_span(
        desktop_src / "main.rs",
        '#[cfg(target_os = "linux")]\nstruct OdinQaAccessibilityRoot {',
        "\nfn should_skip_boot_window_icon(",
    )
    status = _snapshot_fields(
        _snapshot_struct(
            desktop_src / "bigpicture" / "system.rs",
            "/// Read-only snapshot rendered by the top bar, Quick Access drawer, and System settings.\n"
            "#[derive(Clone, Debug, Default, PartialEq)]\npub struct SystemStatus {",
        ),
        "controls", "brightness_percent",
    )
    status = "\n".join("        " + line for line in status.rstrip().splitlines())
    return (
        PROBE.replace("__RESUME_SYSTEM_STATUS__", status, 1)
        .replace("__RESUME_ROOT_SCALE__", _resume_root_scale(desktop_src), 1)
        .replace("__RESUME_OUTPUT_DENSITY__", _resume_output_density(desktop_src), 1)
        + "\n" + qa_persistence + "\n" + _resume_guardian_boundary(desktop_src)
    )


def _resume_header_battery(source: Path) -> str:
    """Bind the real passive header projection, never the GUI or power worker."""
    block = _policy_span(
        source,
        "/// A value-only view of the existing host battery observation.",
        "/// Passive battery presentation for one UI frame.",
    )
    # The generated module may use only the value types and their real impl.
    # Refuse a changed extraction edge rather than silently pulling the
    # remaining power page, worker or writer into the standalone test crate.
    declarations = [
        line for line in block.splitlines()
        if line and not line[0].isspace() and not line.startswith(("//", "#[")) and line != "}"
    ]
    if not block.rstrip().endswith("\n}") or block.splitlines().count("}") != 3 or declarations != [
        "pub(crate) enum HeaderBatteryKind {",
        "pub(crate) struct HeaderBatteryDisplay {",
        "impl HeaderBatteryDisplay {",
    ]:
        raise ValueError("resume fixture header battery boundary changed")
    return block


def _write_resume_snapshot_fixture(system_src: Path, system_dst: Path) -> None:
    # Armada needs the real status enum and parser, not the localization,
    # other telemetry types or an independent parser that could drift.
    battery = _policy_span(
        system_src / "hardware_info.rs",
        "/// Battery charge state reported by Linux",
        "/// Detailed battery health and power telemetry",
    )
    label = "\n    /// Catalog label for the explicitly requested UI language."
    parse, boundary, _ = battery.partition(label)
    if not boundary or not parse.rstrip().endswith("\n    }"):
        raise ValueError("resume fixture battery parser boundary changed")
    (system_dst / "hardware_info.rs").write_text(parse.rstrip() + "\n}\n", encoding="utf-8")

    # Armada's real battery-read test crosses into the passive presentation
    # mapping. Compile that exact policy at its actual sibling module path.
    # The full power page owns UI/worker dependencies outside this probe.
    (system_dst / "power.rs").write_text(
        _resume_header_battery(system_src / "power.rs"), encoding="utf-8",
    )

    # The ARM-only display adapters consume cached readback data. Copy only
    # the real endpoint identity and snapshot fields, not the system worker.
    source = system_src / "controls.rs"
    backlight = _policy_span(
        source,
        "#[derive(Clone, Debug, Eq, PartialEq)]\npub struct Backlight {",
        "\nimpl Backlight {",
    )
    controls = _snapshot_fields(
        _snapshot_struct(
            source,
            "#[derive(Clone, Default, Debug, PartialEq)]\npub struct Controls {",
        ),
        "light", "light_raw", "light_observation_revision", "light_route_revision",
        "pending_light", "unavailable", "loading",
    )
    check = r'''
#[cfg(test)]
#[test]
fn native_backlight_snapshot_contract_is_offline() {
    use super::display_ergonomics::{handheld_backlight, handheld_backlight_endpoint};

    let mut status = super::SystemStatus::default();
    assert!(handheld_backlight(&status, false).is_none());
    assert!(handheld_backlight_endpoint(&status).is_none());

    let key = Backlight { path: PathBuf::from("fixture-panel"), max: 4095 };
    status.brightness_percent = Some(43);
    status.controls.light = Some(key.clone());
    status.controls.light_raw = Some(628);
    status.controls.light_observation_revision = 19;
    status.controls.light_route_revision = 7;
    let observed = handheld_backlight(&status, false).unwrap();
    assert_eq!((observed.key, observed.raw, observed.percent, observed.revision), (&key, 628, 43, 19));
    assert_eq!(handheld_backlight_endpoint(&status), Some((7, key)));
    assert!(handheld_backlight(&status, true).is_none());

    status.controls.pending_light = true;
    assert!(handheld_backlight(&status, false).is_none());
    status.controls.pending_light = false;
    status.controls.loading = true;
    assert!(handheld_backlight_endpoint(&status).is_none());
    status.controls.loading = false;
    status.controls.unavailable = true;
    assert!(handheld_backlight(&status, false).is_none());
    assert!(handheld_backlight_endpoint(&status).is_none());
    status.controls.unavailable = false;
    status.controls.light_raw = None;
    assert!(handheld_backlight(&status, false).is_none());
    assert!(handheld_backlight_endpoint(&status).is_none());
}
'''
    (system_dst / "controls.rs").write_text(
        "use std::path::PathBuf;\n\n" + backlight + "\n" + controls + check,
        encoding="utf-8",
    )


def _resume_sway_reader(source: Path) -> str:
    """Copy only the Linux GET_OUTPUTS reader, never a compositor writer."""
    block = _policy_span(
        source,
        '#[cfg(target_os="linux")]\npub(crate) fn sway_outputs()',
        '#[cfg(target_os="linux")]\nfn sway_cmd(',
    )
    # A new sibling between otherwise unique anchors must not silently enter
    # the fixture. The production reader has an indented body and a single
    # column-zero closing brace, after its cfg and declaration lines.
    lines = block.rstrip().splitlines()
    if lines[-1] != "}" or any(line and not line[0].isspace() for line in lines[2:-1]):
        raise ValueError(f"resume fixture sway output reader boundary changed: {source}")
    return block


def _write_resume_policy_fixture(system_src: Path, system_dst: Path) -> None:
    # Keep the existing isolated hardware/locale adapters. Import the real
    # data models and pure policies, rather than inventing weaker stand-ins.
    # The physical output transaction adapters are native-only. Keep the
    # real presentation constants and pure display-plan models on either
    # side of that unrelated block in this isolated resume fixture.
    dock = _policy_span(
        system_src / "dock_profile.rs",
        "/// Default internal handheld display connector (Odin handheld DSI panel).",
        "// W24 physical output mode protocol.",
    ) + _policy_span(
        system_src / "dock_profile.rs",
        "/// Resolution and refresh rate mode for a display.",
        "/// Per-connector saved display mode, scaling, and preferred PipeWire audio sink.",
    )
    # Compile the real GET_OUTPUTS reader and its exact return type. The
    # fixture has no live session and must never execute a compositor tool.
    dock += _resume_sway_reader(system_src / "dock_profile.rs")
    dock_adapter = r"""
use serde::{Deserialize, Serialize};
pub(crate) fn is_external_connector_name(name: &str) -> bool {
    name.starts_with("DP-") || name.starts_with("HDMI-")
}
pub(crate) fn live_dock_session() -> bool { false }
#[cfg(target_os = "linux")]
fn run_command_output(_: &str, _: tokio::process::Command) -> Result<String, String> {
    panic!("resume probe must not run compositor commands")
}
#[cfg(all(test, target_os = "linux"))]
#[test]
fn resume_probe_has_no_live_outputs() {
    let read: fn() -> Result<serde_json::Value, String> = sway_outputs;
    assert!(read().is_err());
}
"""
    (system_dst / "dock_profile.rs").write_text(dock_adapter + dock, encoding="utf-8")

    accessibility = _policy_span(
        system_src / "accessibility.rs",
        "// Shared, pure policy compiled from the same source by native and headless painters.",
        "\n#[cfg(test)]\nmod tests {",
    )
    accessibility_adapter = r"""
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
macro_rules! const_label {
    ($lang:expr, t!($key:literal)) => {
        i18n::fixed_label($lang, $key)
    };
}
pub(crate) use const_label;
"""
    (system_dst / "accessibility.rs").write_text(
        accessibility_adapter + accessibility, encoding="utf-8",
    )
    shutil.copyfile(system_src / "ui_text_scale.rs", system_dst / "ui_text_scale.rs")
    # Compile the complete real display policy, including its new nested
    # saver module and all cfg(test) regressions. The saver uses egui's real
    # in-memory Context and the parent persistence policy; its test launcher
    # does not access a user profile or a physical display.
    shutil.copyfile(system_src / "display_ergonomics.rs", system_dst / "display_ergonomics.rs")
    saver_dst = system_dst / "display_ergonomics"
    saver_dst.mkdir()
    shutil.copyfile(system_src / "display_ergonomics" / "saver.rs", saver_dst / "saver.rs")
    # display_ergonomics declares the real ambient policy with
    # #[path = "controls/ambient_light.rs"], including in cfg(test).
    # Keep its actual sibling path and all synthetic IIO/cache tests intact.
    controls_dst = system_dst / "controls"
    controls_dst.mkdir()
    shutil.copyfile(system_src / "controls" / "ambient_light.rs", controls_dst / "ambient_light.rs")


def _write_resume_project(project: Path) -> None:
    src = project / "src"
    src.mkdir()
    (project / "Cargo.toml").write_text(_resume_manifest(), encoding="utf-8")
    # Seed dependency resolution, including locked versions yanked upstream.
    shutil.copyfile(ROOT / "Cargo.lock", project / "Cargo.lock")
    # The real wake-input tests finish egui frames through this crate-root
    # module. Copy the renderer-side cache and its tests, not a no-op adapter.
    shutil.copyfile(DESKTOP / "test_textures.rs", src / "test_textures.rs")
    shutil.copyfile(DESKTOP / "odin_resume.rs", src / "odin_resume.rs")
    shutil.copytree(DESKTOP / "odin_resume", src / "odin_resume")
    system_dst = src / "bigpicture" / "system"
    system_dst.mkdir(parents=True)
    for name in ("armada_power.rs", "panel_refresh.rs"):
        shutil.copyfile(DESKTOP / "bigpicture" / "system" / name, system_dst / name)
    armada_power_dst = system_dst / "armada_power"
    armada_power_dst.mkdir()
    shutil.copyfile(
        DESKTOP / "bigpicture" / "system" / "armada_power" / "managed_limit.rs",
        armada_power_dst / "managed_limit.rs",
    )
    system_src = DESKTOP / "bigpicture" / "system"
    _write_resume_policy_fixture(system_src, system_dst)
    _write_resume_snapshot_fixture(system_src, system_dst)
    for stub_name, toml_text, lib_text in (
        ("i18n", STUB_I18N_TOML, _resume_i18n_stub()),
        ("client", _resume_client_manifest(), _resume_client_stub()),
    ):
        stub_src = project / "stubs" / stub_name / "src"
        stub_src.mkdir(parents=True)
        (stub_src.parent / "Cargo.toml").write_text(toml_text, encoding="utf-8")
        (stub_src / "lib.rs").write_text(lib_text, encoding="utf-8")
    (src / "lib.rs").write_text(_resume_probe_source(DESKTOP), encoding="utf-8")


class ResumeDockBoundaryTests(unittest.TestCase):
    READER = '#[cfg(target_os="linux")]\npub(crate) fn sway_outputs()'
    WRITER = '#[cfg(target_os="linux")]\nfn sway_cmd('

    def test_real_project_retains_reader_and_wake_texture_consumer(self):
        with tempfile.TemporaryDirectory(prefix="resume-dock-project-") as temp:
            project = Path(temp)
            _write_resume_project(project)
            src = project / "src"
            module = Path("bigpicture/system/dock_profile.rs")
            production = (DESKTOP / module).read_text(encoding="utf-8")
            begin = production.index(self.READER)
            end = production.index("\n}\n", begin) + len("\n}\n")
            generated = (src / module).read_text(encoding="utf-8")
            self.assertIn(production[begin:end], generated)
            self.assertNotIn("fn sway_cmd(", generated)
            self.assertIn("fn live_dock_session() -> bool { false }", generated)
            self.assertIn('panic!("resume probe must not run compositor commands")', generated)
            self.assertIn("#[cfg(test)]\nmod test_textures;", (src / "lib.rs").read_text(encoding="utf-8"))
            for path in ("test_textures.rs", "odin_resume/input.rs"):
                self.assertEqual((src / path).read_bytes(), (DESKTOP / path).read_bytes())

    def test_real_project_keeps_scale_and_power_lifecycle_sources(self):
        with tempfile.TemporaryDirectory(prefix="resume-scale-power-project-") as temp:
            project = Path(temp)
            _write_resume_project(project)
            src = project / "src"
            generated = (src / "lib.rs").read_text(encoding="utf-8")
            self.assertIn(_resume_root_scale(DESKTOP), generated)
            self.assertIn(_resume_output_density(DESKTOP), generated)
            self.assertNotIn("struct HostHardwareInfo", generated)
            self.assertNotIn("struct DensityOutputTarget", generated)
            for marker in ("__RESUME_ROOT_SCALE__", "__RESUME_OUTPUT_DENSITY__"):
                self.assertNotIn(marker, generated)
            # Preserve both production regressions byte-for-byte; the
            # isolated root gains bindings rather than changing their tests.
            for name, test in (
                ("display_ergonomics.rs", "m47r_view_text_scale_restore_after_same_size_output_replug"),
                ("armada_power.rs", "m48j_no_empty_frame_relaunch_retires_only_readback"),
            ):
                path = Path("bigpicture/system") / name
                self.assertEqual((src / path).read_bytes(), (DESKTOP / path).read_bytes())
                self.assertIn("fn " + test + "(", (src / path).read_text(encoding="utf-8"))
            # The production Armada tests cross the battery reader/header
            # boundary and independently exercise the provider-restart guard.
            # Retain both tests and the exact projection, not a copied fake.
            system = Path("bigpicture/system")
            armada = (src / system / "armada_power.rs").read_text(encoding="utf-8")
            for test in (
                "partial_status_and_limit_recovery_do_not_invent_a_capacity_or_charge_bolt",
                "restarted_provider_cannot_confirm_the_same_limit_with_a_delayed_receipt",
            ):
                self.assertIn("fn " + test + "(", armada)
            self.assertIn("        #[cfg(test)]\n        pub(crate) mod power;", generated)
            battery = (src / system / "power.rs").read_text(encoding="utf-8")
            self.assertEqual(battery, _resume_header_battery(DESKTOP / system / "power.rs"))
            self.assertIn("pub(crate) fn from_active_charge(", battery)
            self.assertNotIn("struct BatteryUiSnapshot", battery)
            manifest = tomllib.loads((project / "stubs/client/Cargo.toml").read_text(encoding="utf-8"))
            actual = manifest["dependencies"]["real_client"]
            self.assertEqual(actual["package"], "client")
            self.assertEqual(Path(actual["path"]).resolve(), (ROOT / "crates/client").resolve())
            client_src = (project / "stubs/client/src/lib.rs").read_text(encoding="utf-8")
            self.assertIn("pub use real_client::{Event, State};", client_src)
            self.assertNotIn("pub struct State", client_src)
            self.assertNotIn("pub enum Event", client_src)
            self.assertIn('env!("CARGO_MANIFEST_DIR")', client_src)

    def test_header_battery_rejects_missing_duplicate_and_reversed_boundaries(self):
        source = DESKTOP / "bigpicture/system/power.rs"
        opening = "/// A value-only view of the existing host battery observation."
        closing = "/// Passive battery presentation for one UI frame."
        block = _resume_header_battery(source)
        with tempfile.TemporaryDirectory(prefix="resume-header-battery-") as temp:
            path = Path(temp) / "power.rs"
            for malformed in (
                block,
                closing + "\n" + block,
                block + opening + "\n" + closing,
                block + closing + "\n" + closing,
                block.replace("impl HeaderBatteryDisplay {", "impl Other {") + closing,
                block + "fn unrelated_worker() {}\n" + closing,
                block.rstrip()[:-1] + "\n" + closing,
            ):
                with self.subTest(malformed=malformed), self.assertRaises(ValueError):
                    path.write_text(malformed, encoding="utf-8")
                    _resume_header_battery(path)

    def test_sway_reader_rejects_missing_duplicate_reversed_and_crossed_boundaries(self):
        reader = self.READER + " -> usize {\n    7\n}\n"
        writer = self.WRITER + ") {}\n"
        with tempfile.TemporaryDirectory(prefix="resume-dock-boundary-") as temp:
            path = Path(temp) / "dock_profile.rs"
            for name, text, error in (
                ("missing reader", writer, "boundaries changed"),
                ("missing writer", reader, "boundaries changed"),
                ("duplicate reader", reader * 2 + writer, "boundaries changed"),
                ("duplicate writer", reader + writer * 2, "boundaries changed"),
                ("reversed", writer + reader, "boundaries reversed"),
                ("unclosed", reader.replace("\n}\n", "\n") + writer, "reader boundary changed"),
                ("new sibling", reader + "fn another_writer() {}\n" + writer, "reader boundary changed"),
            ):
                with self.subTest(name=name):
                    path.write_text(text, encoding="utf-8")
                    with self.assertRaisesRegex(ValueError, error):
                        _resume_sway_reader(path)


def main():
    # The standalone CI entry point also runs the pure extraction regressions
    # before generating or compiling the private-D-Bus probe.
    suite = unittest.TestSuite(
        unittest.defaultTestLoader.loadTestsFromTestCase(case)
        for case in (ResumeSnapshotBoundaryTests, ResumeDockBoundaryTests)
    )
    if not unittest.TextTestRunner().run(suite).wasSuccessful():
        raise SystemExit(1)
    with tempfile.TemporaryDirectory(prefix="odin3-resume-") as temp:
        project = Path(temp)
        _write_resume_project(project)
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
