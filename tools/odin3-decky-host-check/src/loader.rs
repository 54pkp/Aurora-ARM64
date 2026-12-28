//! The production Decky RPC implementation over a memory-only WebSocket pair.
//! This crate does not compile loader.rs's discovery, token, or TCP connector.
use super::{NAME, VERSION, inventory::valid_label};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use tokio::{sync::Mutex, task::JoinHandle};
use tokio_tungstenite::{
    WebSocketStream,
    tungstenite::{Message, protocol::Role},
};

include!(concat!(env!("OUT_DIR"), "/protocol.rs"));
include!(concat!(env!("OUT_DIR"), "/standard_module.rs"));

pub(crate) mod manage {
    use super::Failure;
    use serde_json::Value;

    pub(crate) fn validate_backend_call(
        _route: &str,
        _args: &[Value],
    ) -> std::result::Result<(), &'static str> {
        Err("backend routes disabled in offline host check")
    }

    pub(crate) async fn call_allowlisted_backend_route(
        _route: &str,
        _args: Vec<Value>,
    ) -> std::result::Result<Value, Failure> {
        Err(Failure::Rejected)
    }
}

type Socket = WebSocketStream<tokio::io::DuplexStream>;

// Memory transport has no kernel peer or authenticated plugin-handler binding.
// Do not touch host TCP, /proc or device files even when compiled for ARM64.
async fn verify_loader_peer_procfs(_: &mut Socket) -> Result<(), Failure> {
    Err(Failure::Unavailable)
}
static GATES: AtomicU64 = AtomicU64::new(0);
static CONNECTIONS: AtomicU64 = AtomicU64::new(0);
static SERVER: std::sync::Mutex<Option<JoinHandle<crate::Result<Report>>>> =
    std::sync::Mutex::new(None);

// The only installation authority in either test process is this explicit
// synthetic fixture. Do not read a real inventory or mint proof from the
// selected request, a Loader status, process environment, or peer response.
static FIXTURE_INSTALLATION: std::sync::Mutex<Option<crate::inventory::Plugin>> =
    std::sync::Mutex::new(None);
static FIXTURE_SCANS: AtomicU64 = AtomicU64::new(0);

fn fixture_manifest() -> crate::inventory::Plugin {
    crate::inventory::Plugin {
        name: NAME.into(),
        version: Some(VERSION.into()),
        api_version: Some(1),
        root: false,
        // This is the disk half of the synthetic receipt, not a live status,
        // permission or matching Loader acknowledgment.
        status: crate::inventory::Status::Unknown,
        loaded_version: None,
    }
}

/// Shared fixture-only implementation for the main and wire-only binaries.
/// No native home, path, metadata, manifest loading or external connector.
pub(crate) struct FixtureInventory {
    pub(crate) loader_installed: bool,
    pub(crate) version: Option<String>,
    pub(crate) unavailable: bool,
    manifest: Option<crate::inventory::Plugin>,
}

impl Default for FixtureInventory {
    fn default() -> Self {
        Self { loader_installed: false, version: None, unavailable: true, manifest: None }
    }
}

impl FixtureInventory {
    fn from_manifest(manifest: Option<crate::inventory::Plugin>) -> Self {
        Self { unavailable: manifest.is_none(), manifest, ..Self::default() }
    }

    pub(crate) fn scan() -> Self {
        // A reset arms one explicit manifest for one current in-memory
        // connector. Missing/finished connector and repeated scans fail closed.
        let server = SERVER.lock().unwrap();
        if CONNECTIONS.load(Ordering::SeqCst) != 1
            || server.as_ref().is_none_or(|peer| peer.is_finished())
        {
            return Self::default();
        }
        let manifest = FIXTURE_INSTALLATION.lock().unwrap().take();
        if manifest.is_some() {
            FIXTURE_SCANS.fetch_add(1, Ordering::SeqCst);
        }
        Self::from_manifest(manifest)
    }

    pub(crate) fn selection_is_current(&self, selected: &crate::inventory::Plugin) -> bool {
        // Exactly one independent synthetic manifest; no fabricated loaded
        // state and no unconditional success. The production verifier still
        // checks the live in-memory peer, disabled state and review/revocation.
        !self.unavailable && selected.version.is_some()
            && self.manifest.as_ref().is_some_and(|entry| {
                entry.name == selected.name
                    && entry.version == selected.version
                    && entry.api_version == selected.api_version
                    && entry.root == selected.root
            })
    }
}

pub(super) fn verify_fixture_inventory_contract() -> crate::Result<()> {
    let mut selected = fixture_manifest();
    // A synthetic caller claiming Loaded is never enough to create local proof.
    selected.status = crate::inventory::Status::Loaded;
    selected.loaded_version = selected.version.clone();
    let absent = FixtureInventory::scan();
    if !absent.unavailable || absent.loader_installed || absent.version.is_some()
        || absent.selection_is_current(&selected)
    {
        return Err("unarmed fixture inventory accepted");
    }
    {
        let mut slot = FIXTURE_INSTALLATION.lock().unwrap();
        if slot.is_some() {
            return Err("fixture inventory not initially retired");
        }
        *slot = Some(fixture_manifest());
    }
    let no_peer = FixtureInventory::scan();
    let still_armed = FIXTURE_INSTALLATION.lock().unwrap().take().is_some();
    if !no_peer.unavailable || no_peer.selection_is_current(&selected) || !still_armed {
        return Err("fixture inventory accepted or consumed without memory connector");
    }
    let exact = FixtureInventory::from_manifest(Some(fixture_manifest()));
    if exact.unavailable || !exact.selection_is_current(&selected) {
        return Err("exact independent synthetic manifest rejected");
    }
    let mut wrong_name = selected.clone();
    wrong_name.name = "wrong fixture".into();
    let mut wrong_version = selected.clone();
    wrong_version.version = Some("other-version".into());
    let mut missing_version = selected.clone();
    missing_version.version = None;
    let mut wrong_api = selected.clone();
    wrong_api.api_version = Some(2);
    let mut wrong_root = selected.clone();
    wrong_root.root = true;
    if [wrong_name, wrong_version, missing_version, wrong_api, wrong_root]
        .iter().any(|candidate| exact.selection_is_current(candidate))
    {
        return Err("mismatched fixture inventory accepted");
    }
    Ok(())
}

async fn check_session() -> Result<(), Failure> {
    GATES.fetch_add(1, Ordering::SeqCst);
    Ok(())
}

pub(crate) const BACKOFF_BASE: std::time::Duration = std::time::Duration::from_millis(500);
pub(crate) const BACKOFF_MAX: std::time::Duration = std::time::Duration::from_secs(30);

pub(crate) struct ReconnectBackoff;

impl ReconnectBackoff {
    pub(crate) fn should_backoff(failure: Failure) -> bool {
        matches!(
            failure,
            Failure::Steam
                | Failure::NoLoader
                | Failure::Unreachable
                | Failure::Busy
                | Failure::Auth
                | Failure::NotDeckyService
                | Failure::Timeout
                | Failure::Interrupted
                | Failure::Session
        )
    }
}

pub(crate) fn check_connect_backoff(_now: std::time::Instant) -> Result<(), Failure> {
    Ok(())
}

pub(crate) fn record_connect_outcome<T>(
    _result: &Result<T, Failure>,
    _cancelled: bool,
    _now: std::time::Instant,
) {
}

async fn connect() -> Result<Socket, Failure> {
    let (a, b) = tokio::io::duplex(512);
    let client = Socket::from_raw_socket(a, Role::Client, None).await;
    let peer = Socket::from_raw_socket(b, Role::Server, None).await;
    let mut runner = SERVER.lock().unwrap();
    if runner.is_some() {
        return Err(Failure::Busy);
    }
    CONNECTIONS.fetch_add(1, Ordering::SeqCst);
    *runner = Some(tokio::spawn(serve(peer)));
    Ok(client)
}

#[derive(Default, serde::Serialize)]
struct Report {
    inventories: u64,
    disabled_checks: u64,
    calls: u64,
    acknowledgements: u64,
    emitted: u64,
    closed: bool,
}
async fn send(socket: &mut Socket, v: Value) -> crate::Result<()> {
    socket
        .send(Message::Text(v.to_string().into()))
        .await
        .map_err(|_| "synthetic response")
}
async fn receive(socket: &mut Socket) -> crate::Result<Option<Value>> {
    match socket.next().await {
        Some(Ok(Message::Text(s))) => serde_json::from_str(&s)
            .map(Some)
            .map_err(|_| "non-JSON RPC"),
        Some(Ok(Message::Close(_))) => Ok(None),
        _ => Err("interrupted RPC"),
    }
}
async fn serve(mut socket: Socket) -> crate::Result<Report> {
    let mut record = Report::default();
    let mut ids = std::collections::HashSet::new();
    while let Some(msg) = receive(&mut socket).await? {
        let id = msg["id"].as_u64().ok_or("missing RPC id")?;
        if !ids.insert(id) {
            return Err("duplicate RPC id");
        }
        let result = match record.acknowledgements {
            0 | 2 if msg == json!({"type":0,"id":id,"route":"loader/get_plugins","args":[]}) => {
                record.inventories += 1;
                json!([{"name":NAME,"version":VERSION,"disabled":false,"load_type":1}])
            }
            1 | 3
                if msg
                    == json!({"type":0,"id":id,"route":"utilities/settings/get","args":["disabled_plugins",[]]}) =>
            {
                record.disabled_checks += 1;
                json!([])
            }
            4 if msg
                == json!({"type":0,"id":id,"route":"loader/call_plugin_method","args":[NAME,"apply_probe","确认",7]}) =>
            {
                record.calls += 1;
                // Events precede the RPC result. A foreign event of the same
                // name would settle the plugin's promise with the wrong text.
                for (plugin, text) in [("Unrelated fixture", "错误"), (NAME, "事件")] {
                    send(
                        &mut socket,
                        json!({"type":5,"event":"loader/plugin_event","args":[{
                          "plugin":plugin,"event":"progress","args":[text,17]
                        }]}),
                    )
                    .await?;
                    record.emitted += 1;
                }
                json!({"text":"确认回执"})
            }
            _ => return Err("unexpected method, approval, order or arguments"),
        };
        send(&mut socket, json!({"type":1,"id":id,"result":result})).await?;
        if receive(&mut socket).await? != Some(json!({"type":3,"id":id})) {
            return Err("missing exact ACK");
        }
        record.acknowledgements += 1;
    }
    record.closed = true;
    Ok(record)
}

pub(super) fn reset() {
    GATES.store(0, Ordering::SeqCst);
    CONNECTIONS.store(0, Ordering::SeqCst);
    if let Some(prev) = SERVER.lock().unwrap().take() {
        prev.abort();
    }
    FIXTURE_SCANS.store(0, Ordering::SeqCst);
    // Only the existing trusted test driver calls reset() for each case.
    // The requested plugin and real user/plugin environment are not inputs.
    *FIXTURE_INSTALLATION.lock().unwrap() = Some(fixture_manifest());
}

pub(super) async fn finish(case: &str, approved: bool) -> crate::Result<Value> {
    let connections = CONNECTIONS.load(Ordering::SeqCst);
    let scans = FIXTURE_SCANS.swap(0, Ordering::SeqCst);
    let unconsumed = FIXTURE_INSTALLATION.lock().unwrap().take().is_some();
    let Some(server) = SERVER.lock().unwrap().take() else {
        eprintln!(
            "loader-finish-missing-server: case={case}, approved={approved}, connections={connections}, gates={}",
            GATES.load(Ordering::SeqCst)
        );
        return Err("missing mock connection");
    };
    let r = server.await.map_err(|_| "mock stopped")??;
    let n = u64::from(approved);
    let gates = GATES.swap(0, Ordering::SeqCst);
    let service_ok = case != crate::SERVICE
        || (connections == 1
            && r.inventories == 1
            && r.disabled_checks == 1
            && r.calls == 0
            && r.acknowledgements == 2
            && r.emitted == 0
            && r.closed
            && gates == 0);
    if connections != 1
        || scans != 1
        || unconsumed
        || !service_ok
        || r.inventories != 1 + n
        || r.disabled_checks != 1 + n
        || r.calls != n
        || r.acknowledgements != 2 + 3 * n
        || r.emitted != 2 * n
        || !r.closed
        || gates != n
    {
        eprintln!(
            "loader-finish-accounting-mismatch: case={case}, connections={connections}, scans={scans}, unconsumed={unconsumed}, inventories={}, disabled_checks={}, calls={}, acks={}, emitted={}, closed={}, gates={gates}",
            r.inventories, r.disabled_checks, r.calls, r.acknowledgements, r.emitted, r.closed
        );
        return Err("failed wire accounting");
    }
    let mut report = json!(r);
    report["connections"] = json!(connections);
    Ok(report)
}

// The WebKit verifier consumes finish() directly; keep the portable wire receipt distinct.
pub(super) async fn wire_only_receipt(approved: bool) -> crate::Result<Value> {
    let case = if approved { "wire_only_approved" } else { "wire_only_rejected" };
    Ok(json!({"case": case, "wire": finish(case, approved).await?}))
}
