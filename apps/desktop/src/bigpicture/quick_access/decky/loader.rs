//! Decky Loader 3.3.x transport. Inventory and standard plugin sessions share
//! one foreground frontend slot. Never reconnect or replay a lost request.

pub(super) mod manage;
pub(super) mod standard;

use super::inventory::valid_label;
#[cfg(test)]
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
#[cfg(test)]
use tokio::time::timeout;
#[cfg(test)]
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
#[cfg(test)]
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
            "steam" | "steam.sh" | "steamwebhelper" | "steamhost" => return Err(Failure::Steam),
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
    value.len() == 36
        && value.bytes().enumerate().all(|(i, b)| match i {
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
    let mut response = client
        .get("http://127.0.0.1:1337/auth/token")
        .header(reqwest::header::CONNECTION, "close")
        .send()
        .await
        .map_err(|_| Failure::Unreachable)?;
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

// Decky's reply cache is shared between connections. Do not reuse a WebKit
// request number or send a full sync that could discard someone else's work.
fn request_id() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
    LAST.fetch_max(now, Ordering::Relaxed);
    LAST.fetch_add(1, Ordering::Relaxed)
}

fn inventory_call(id: u64) -> Value {
    json!({"type": 0, "id": id, "route": "loader/get_plugins", "args": []})
}

fn acknowledge(id: u64) -> Value {
    json!({"type": 3, "id": id})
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
#[cfg(test)]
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

// v3.3.1 unconditionally disconnects an existing frontend AFTER upgrading.
// Inspect the server side of established connections before the upgrade,
// allowing only our own loopback TCP pair. This is a snapshot, not an atomic
// lock against a different client racing us. Fail closed on unreadable procfs.
fn check_frontend_slot(table: &str, own_port: u16) -> Result<bool, Failure> {
    let mut found = false;
    if !table.lines().next().is_some_and(|line| line.contains("local_address")) {
        return Err(Failure::Session);
    }
    for row in table.lines().skip(1) {
        let mut fields = row.split_ascii_whitespace();
        let local = fields.nth(1).ok_or(Failure::Session)?;
        let remote = fields.next().ok_or(Failure::Session)?;
        let state = fields.next().ok_or(Failure::Session)?;
        let (local_ip, port) = local.rsplit_once(':').ok_or(Failure::Session)?;
        if port != "0539" || !matches!(state, "01" | "03") {
            continue;
        }
        let (ip, port) = remote.rsplit_once(':').ok_or(Failure::Session)?;
        if found
            || ip != local_ip
            || !matches!(ip, "0100007F" | "0000000000000000FFFF00000100007F")
            || u16::from_str_radix(port, 16) != Ok(own_port)
        {
            return Err(Failure::Busy);
        }
        found = state == "01";
    }
    Ok(found)
}

async fn check_slot(own_port: u16) -> Result<(), Failure> {
    tokio::task::spawn_blocking(move || {
        let mut found = false;
        for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
            match std::fs::read_to_string(path) {
                Ok(table) => found |= check_frontend_slot(&table, own_port)?,
                Err(e) if path.ends_with('6') && e.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return Err(Failure::Session),
            }
        }
        found.then_some(()).ok_or(Failure::Session)
    })
    .await
    .map_err(|_| Failure::Session)?
}

async fn connect() -> Result<Socket, Failure> {
    check_session().await?;
    let auth = authentication().await?;
    // Check again immediately before taking Decky's sole frontend slot.
    check_session().await?;
    let stream = tokio::net::TcpStream::connect("127.0.0.1:1337")
        .await
        .map_err(|_| Failure::Unreachable)?;
    let _ = stream.set_nodelay(true);
    check_slot(stream.local_addr().map_err(|_| Failure::Session)?.port()).await?;
    let config = WebSocketConfig::default()
        .max_frame_size(Some(LIMIT))
        .max_message_size(Some(LIMIT));
    let url = format!("ws://127.0.0.1:1337/ws?auth={auth}");
    drop(auth);
    let (ws, _) = tokio_tungstenite::client_async_with_config(url.as_str(), stream, Some(config))
        .await
        .map_err(|_| Failure::Auth)?;
    Ok(ws)
}

// The short-lived inventory connection can only query the plugin list.
// Plugin calls and events belong to a single bound standard::Session.
#[cfg(test)]
async fn inventory_exchange(ws: &mut Socket) -> Result<Vec<Loaded>, Failure> {
    let id = request_id();
    ws.send(Message::Text(inventory_call(id).to_string().into()))
        .await
        .map_err(|_| Failure::Interrupted)?;
    while let Some(msg) = ws.next().await {
        match msg.map_err(|_| Failure::Interrupted)? {
            Message::Text(data) => {
                if let Some(response) = reply(data.as_str(), id) {
                    ws.send(Message::Text(acknowledge(id).to_string().into()))
                        .await
                        .map_err(|_| Failure::Interrupted)?;
                    return decode_inventory(response?);
                }
            }
            Message::Ping(_) => ws.flush().await.map_err(|_| Failure::Interrupted)?,
            Message::Close(_) => break,
            _ => {}
        }
    }
    Err(Failure::Interrupted)
}

#[cfg(test)]
pub(super) async fn list() -> Result<Vec<Loaded>, Failure> {
    let _lease = CONNECTION.try_lock().map_err(|_| Failure::Busy)?;
    let query = async {
        let mut ws = connect().await?;
        let response = inventory_exchange(&mut ws).await;
        let _ = ws.close(None).await;
        response
    };
    // Keep HTTP and WS tracing, including the private handshake URL, out of logs.
    let future = query.with_subscriber(tracing::subscriber::NoSubscriber::default());
    timeout(Duration::from_millis(2600), future)
        .await
        .map_err(|_| Failure::Timeout)?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_use_steam_frontend_slot() {
        for name in ["steam", "steamwebhelper", "steam.sh", "steamhost"] {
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
    fn inventory_request_is_read_only_and_correlated() {
        assert_eq!(
            inventory_call(7),
            json!({"id":7,"type":0,"route":"loader/get_plugins","args":[]})
        );
        assert_eq!(reply(r#"{"type":5,"event":"loader/import_plugin"}"#, 7), None);
        assert_eq!(reply(r#"{"id":1,"type":1,"result":[]}"#, 7), None);
        let data = r#"{"id":7,"type":1,"result":[{"name":"Vela","version":"0.25.1","load_type":1,"disabled":false}]}"#;
        assert_eq!(
            reply(data, 7).map(|r| r.and_then(decode_inventory)),
            Some(Ok(vec![Loaded {
                name: "Vela".into(),
                version: Some("0.25.1".into()),
                disabled: false
            }]))
        );
        assert_eq!(acknowledge(7), json!({"id":7,"type":3}));
        assert_eq!(reply(r#"{"id":7,"type":-1,"error":{}}"#, 7), Some(Err(Failure::Rejected)));
        assert_eq!(reply(r#"{"id":7,"type":2}"#, 7), Some(Err(Failure::Interrupted)));
        assert_eq!(
            reply(r#"{"id":7,"type":1,"result":[{"name":"Vela"}]}"#, 7).map(|r| r.and_then(decode_inventory)),
            Some(Err(Failure::Invalid))
        );
    }
}
