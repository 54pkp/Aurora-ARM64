//! Decky Loader 3.3.x transport. The Loader allows only one frontend.
//! Never compete with Steam or reconnect in the background. NPU is
//! read-only. A Turnip write requires an explicit per-game confirmation.

pub(super) mod turnip;

use super::{inventory::valid_label, npu};
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
use tracing::instrument::WithSubscriber;

const LIMIT: usize = 256 * 1024;
static CONNECTION: Mutex<()> = Mutex::const_new(());

#[derive(Deserialize, Debug, PartialEq)]
pub(super) struct Loaded {
    pub name: String,
    pub version: Option<String>,
    pub disabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Failure {
    Session,
    Steam,
    NoLoader,
    Busy,
    Unreachable,
    Auth,
    Timeout,
    Invalid,
    Rejected,
    Interrupted,
    Version,
    Unavailable,
}

fn process_gate<'a>(names: impl Iterator<Item = &'a str>) -> Result<(), Failure> {
    let mut found = false;
    for name in names {
        match name.trim() {
            "steam" | "steam.sh" | "steamwebhelper" => return Err(Failure::Steam),
            "PluginLoader" => found = true,
            other if other.starts_with("Decky Loader") => found = true,
            _ => {}
        }
    }
    found.then_some(()).ok_or(Failure::NoLoader)
}

async fn check_session() -> Result<(), Failure> {
    if !super::dedicated_session() {
        return Err(Failure::Session);
    }
    tokio::task::spawn_blocking(|| {
        let entries = std::fs::read_dir("/proc").map_err(|_| Failure::Session)?;
        let mut names = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|_| Failure::Session)?;
            if entry.file_name().as_encoded_bytes().iter().all(u8::is_ascii_digit) {
                // Linux truncates comm by byte and can cut a UTF-8 character.
                match std::fs::read(entry.path().join("comm")) {
                    Ok(bytes) => names.push(String::from_utf8_lossy(&bytes).into_owned()),
                    Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {} // Process just exited.
                    Err(_) => return Err(Failure::Session),
                }
            }
        }
        process_gate(names.iter().map(String::as_str))
    })
    .await
    .map_err(|_| Failure::Session)?
}

// Never accept URL syntax from the response. Loader v3 issues a UUID.
fn valid_auth(value: &str) -> bool {
    value.len() == 36 && value.bytes().enumerate().all(|(i, b)| match i {
        8 | 13 | 18 | 23 => b == b'-',
        _ => b.is_ascii_hexdigit(),
    })
}

async fn authentication() -> Result<String, Failure> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(1200))
        .build()
        .map_err(|_| Failure::Unreachable)?;
    let mut response = client.get("http://127.0.0.1:1337/auth/token").send().await.map_err(|_| Failure::Unreachable)?;
    if response.status() != reqwest::StatusCode::OK {
        return Err(Failure::Auth);
    }
    let mut data = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Auth)? {
        if data.len() + chunk.len() > 36 {
            return Err(Failure::Auth);
        }
        data.extend_from_slice(&chunk);
    }
    let auth = String::from_utf8(data).map_err(|_| Failure::Auth)?;
    if !valid_auth(&auth) {
        return Err(Failure::Auth);
    }
    Ok(auth)
}

fn inventory_call(id: u64) -> Value {
    json!({"type": 0, "id": id, "route": "loader/get_plugins", "args": []})
}

fn acknowledge(id: u64) -> Value {
    json!({"type": 3, "id": id})
}

// Only native operations represented by these variants can cross the wire.
// No caller supplies arbitrary plugin names, method names, routes or parameters.
enum Request<'a> {
    Inventory,
    ReadNpu,
    ReadTurnip,
    SetTurnip(&'a client::odin_turnip::Change),
}

impl Request<'_> {
    fn message(&self, id: u64) -> Value {
        let args = match self {
            Self::Inventory => return inventory_call(id),
            Self::ReadNpu => json!([npu::NAME, "get_npu_status"]),
            Self::ReadTurnip => json!([turnip::NAME, "patch_tweaks", []]),
            Self::SetTurnip(change) => json!([turnip::NAME, "patch_tweaks", [change.patch()]]),
        };
        json!({"type": 0, "id": id, "route": "loader/call_plugin_method", "args": args})
    }
}

fn decode_inventory(result: Value) -> Result<Vec<Loaded>, Failure> {
    let list: Vec<Loaded> = serde_json::from_value(result).map_err(|_| Failure::Invalid)?;
    let mut names = std::collections::HashSet::new();
    for item in &list {
        if !valid_label(&item.name) || item.version.as_deref().is_some_and(|v| !valid_label(v)) || !names.insert(&item.name) {
            return Err(Failure::Invalid);
        }
    }
    Ok(list)
}

// Ignore unrelated events and never expose backend tracebacks in the UI.
fn reply(text: &str, id: u64) -> Option<Result<Value, Failure>> {
    let Ok(mut msg) = serde_json::from_str::<Value>(text) else {
        return Some(Err(Failure::Invalid));
    };
    if msg["id"].as_u64() != Some(id) {
        return None;
    }
    match msg["type"].as_i64() {
        Some(1) if msg.get("result").is_some() => Some(Ok(msg["result"].take())),
        Some(-1) => Some(Err(Failure::Rejected)),
        Some(2) => Some(Err(Failure::Interrupted)),
        _ => Some(Err(Failure::Invalid)),
    }
}

type Socket = tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>;

async fn connect() -> Result<Socket, Failure> {
    check_session().await?;
    let auth = authentication().await?;
    // Check again immediately before taking Decky's sole frontend slot.
    check_session().await?;
    let stream = tokio::net::TcpStream::connect("127.0.0.1:1337").await.map_err(|_| Failure::Unreachable)?;
    let config = WebSocketConfig::default().max_frame_size(Some(LIMIT)).max_message_size(Some(LIMIT));
    let url = format!("ws://127.0.0.1:1337/ws?auth={auth}");
    drop(auth);
    let (ws, _) = tokio_tungstenite::client_async_with_config(url.as_str(), stream, Some(config))
        .await
        .map_err(|_| Failure::Auth)?;
    Ok(ws)
}

// Keep this helper private. Only the typed requests above can be sent.
async fn exchange(ws: &mut Socket, request: Request<'_>) -> Result<Value, Failure> {
    // No FULL_SYNC: it can discard another frontend's pending operations.
    let id = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
    ws.send(Message::Text(request.message(id).to_string().into())).await.map_err(|_| Failure::Interrupted)?;
    while let Some(msg) = ws.next().await {
        match msg.map_err(|_| Failure::Interrupted)? {
            Message::Text(data) => {
                if let Some(response) = reply(data.as_str(), id) {
                    ws.send(Message::Text(acknowledge(id).to_string().into())).await.map_err(|_| Failure::Interrupted)?;
                    return response;
                }
            }
            Message::Ping(_) => ws.flush().await.map_err(|_| Failure::Interrupted)?,
            Message::Close(_) => break,
            _ => {}
        }
    }
    Err(Failure::Interrupted)
}

async fn session<T>(duration: Duration, query: impl std::future::Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
    let _lease = CONNECTION.try_lock().map_err(|_| Failure::Busy)?;
    // Keep HTTP and WS tracing, including the private handshake URL, out of logs.
    let future = query.with_subscriber(tracing::subscriber::NoSubscriber::default());
    timeout(duration, future).await.map_err(|_| Failure::Timeout)?
}

pub(super) async fn list() -> Result<Vec<Loaded>, Failure> {
    session(Duration::from_millis(2600), async {
        let mut ws = connect().await?;
        let response = exchange(&mut ws, Request::Inventory).await;
        let _ = ws.close(None).await;
        decode_inventory(response?)
    }).await
}

fn require_npu(list: &[Loaded]) -> Result<(), Failure> {
    let plugin = list.iter().find(|p| p.name == npu::NAME && !p.disabled).ok_or(Failure::Unavailable)?;
    if plugin.version.as_deref() != Some(npu::VERSION) {
        return Err(Failure::Version);
    }
    Ok(())
}

pub(super) async fn npu_status() -> Result<npu::Snapshot, Failure> {
    session(Duration::from_secs(6), async {
        let mut ws = connect().await?;
        // A hot reload may have changed the plugin since opening the drawer.
        require_npu(&decode_inventory(exchange(&mut ws, Request::Inventory).await?)?)?;
        let response = exchange(&mut ws, Request::ReadNpu).await;
        let _ = ws.close(None).await;
        npu::Snapshot::decode(response?)
    }).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_use_steam_frontend_slot() {
        for name in ["steam", "steamwebhelper", "steam.sh"] {
            assert_eq!(process_gate(["PluginLoader", name].into_iter()), Err(Failure::Steam));
        }
        assert_eq!(process_gate(["aurora"].into_iter()), Err(Failure::NoLoader));
        assert_eq!(process_gate(["aurora", "PluginLoader\n"].into_iter()), Ok(()));
    }

    #[test]
    fn reject_unsafe_handshake_values() {
        let sample = "00000000-0000-0000-0000-000000000000";
        assert!(valid_auth(sample));
        assert!(!valid_auth(&format!("{sample}&other=1")));
        assert!(!valid_auth(&sample.replace('-', "/")));
        assert!(!valid_auth("invalid"));
    }

    #[test]
    fn npu_read_requires_exact_version_and_active_loader_entry() {
        let mut installed = Loaded { name: npu::NAME.to_owned(), version: Some("0.1.2".into()), disabled: false };
        assert_eq!(require_npu(std::slice::from_ref(&installed)), Err(Failure::Version));
        installed.version = Some(npu::VERSION.into());
        assert_eq!(require_npu(std::slice::from_ref(&installed)), Ok(()));
        installed.disabled = true;
        assert_eq!(require_npu(&[installed]), Err(Failure::Unavailable));
        assert_eq!(require_npu(&[]), Err(Failure::Unavailable));
    }

    #[test]
    fn inventory_npu_status_and_armada_turnip_have_fixed_rpc_shapes() {
        fn expected(request: Request<'_>) -> Value {
            let args = match request {
                Request::Inventory => return json!({"id":5,"type":0,"route":"loader/get_plugins","args":[]}),
                Request::ReadNpu => json!(["Odin3 NPU Power","get_npu_status"]),
                Request::ReadTurnip => json!(["Armada Control","patch_tweaks",[]]),
                Request::SetTurnip(_) => json!(["Armada Control","patch_tweaks",[
                    {"path":["games","73","env","TU_DEBUG"],"value":"sysmem"}
                ]]),
            };
            json!({"id":5,"type":0,"route":"loader/call_plugin_method","args":args})
        }
        let prefs = client::odin_turnip::Settings::from_tweaks(73, &json!({"global":{},"games":{}})).unwrap();
        let change = prefs.change(client::odin_turnip::Mode::Sysmem).unwrap();
        for request in [Request::Inventory, Request::ReadNpu, Request::ReadTurnip, Request::SetTurnip(&change)] {
            assert_eq!(request.message(5), expected(request));
        }
    }

    #[test]
    fn inventory_request_is_read_only_and_correlated() {
        assert_eq!(inventory_call(7), json!({"id":7,"type":0,"route":"loader/get_plugins","args":[]}));
        assert_eq!(reply(r#"{"type":5,"event":"loader/import_plugin"}"#, 7), None);
        assert_eq!(reply(r#"{"id":1,"type":1,"result":[]}"#, 7), None);
        let data = r#"{"id":7,"type":1,"result":[{"name":"Vela","version":"0.25.1","load_type":1,"disabled":false}]}"#;
        assert_eq!(reply(data, 7).map(|r| r.and_then(decode_inventory)), Some(Ok(vec![Loaded { name: "Vela".into(), version: Some("0.25.1".into()), disabled: false }])));
        assert_eq!(acknowledge(7), json!({"id":7,"type":3}));
        assert_eq!(reply(r#"{"id":7,"type":-1,"error":{}}"#, 7), Some(Err(Failure::Rejected)));
        assert_eq!(reply(r#"{"id":7,"type":2}"#, 7), Some(Err(Failure::Interrupted)));
        assert_eq!(reply(r#"{"id":7,"type":1,"result":[{"name":"Vela"}]}"#, 7).map(|r| r.and_then(decode_inventory)), Some(Err(Failure::Invalid)));
    }
}
