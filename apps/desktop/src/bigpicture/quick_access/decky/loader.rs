//! Decky Loader 3.x transport. Inventory and standard plugin sessions share
//! one foreground frontend slot. Never reconnect or replay a lost request.

pub(super) mod manage;
pub(super) mod standard;

use super::inventory::valid_label;
#[cfg(test)]
use futures_util::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant as StdInstant, SystemTime, UNIX_EPOCH};
use tokio::sync::Mutex;
#[cfg(test)]
use tokio::time::timeout;
#[cfg(test)]
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
#[cfg(test)]
use tracing::instrument::WithSubscriber;

const LIMIT: usize = 8 * 1024 * 1024;
const BUSY_RETRY_DELAY: Duration = Duration::from_millis(50);
pub(super) const BACKOFF_BASE: Duration = Duration::from_millis(500);
pub(super) const BACKOFF_MAX: Duration = Duration::from_secs(30);
const BACKOFF_MAX_SHIFT: u32 = 8;
static CONNECTION: Mutex<()> = Mutex::const_new(());
static CONNECT_BACKOFF: StdMutex<ReconnectBackoff> = StdMutex::new(ReconnectBackoff::new());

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
    NotDeckyService,
    Timeout,
    Invalid,
    Rejected,
    Interrupted,
    Version,
    Unavailable,
}

/// Bounded exponential backoff shared across Decky Loader inspection and
/// plugin sessions. Prevents tight-loop reconnect storms and preserves
/// `Failure::Steam` during cooldown so Aurora never fights an active official
/// Steam Decky frontend.
#[derive(Clone, Copy, Debug)]
pub(super) struct ReconnectBackoff {
    failures: u32,
    blocked_until: Option<StdInstant>,
    last_failure: Option<Failure>,
}

impl ReconnectBackoff {
    pub(super) const fn new() -> Self {
        Self {
            failures: 0,
            blocked_until: None,
            last_failure: None,
        }
    }

    pub(super) fn delay_for(failures: u32) -> Duration {
        if failures == 0 {
            return Duration::ZERO;
        }
        let shift = failures.saturating_sub(1).min(BACKOFF_MAX_SHIFT);
        let factor = 1u32 << shift;
        BACKOFF_BASE.saturating_mul(factor).min(BACKOFF_MAX)
    }

    pub(super) fn check(&self, now: StdInstant) -> Result<(), Failure> {
        if self.blocked_until.is_some_and(|until| now < until) {
            return Err(match self.last_failure {
                Some(Failure::Steam) => Failure::Steam,
                _ => Failure::Busy,
            });
        }
        Ok(())
    }

    pub(super) fn should_backoff(failure: Failure) -> bool {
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

    pub(super) fn record_failure(&mut self, failure: Failure, now: StdInstant) -> Duration {
        if !Self::should_backoff(failure) {
            return Duration::ZERO;
        }
        self.failures = self.failures.saturating_add(1);
        let delay = Self::delay_for(self.failures);
        self.blocked_until = now.checked_add(delay);
        self.last_failure = Some(failure);
        delay
    }

    pub(super) fn record_success(&mut self) {
        self.failures = 0;
        self.blocked_until = None;
        self.last_failure = None;
    }

    #[cfg(test)]
    pub(super) fn failures(&self) -> u32 {
        self.failures
    }

    #[cfg(test)]
    pub(super) fn remaining(&self, now: StdInstant) -> Duration {
        self.blocked_until
            .map_or(Duration::ZERO, |until| until.saturating_duration_since(now))
    }
}

pub(super) fn check_connect_backoff(now: StdInstant) -> Result<(), Failure> {
    let guard = CONNECT_BACKOFF.lock().unwrap_or_else(|e| e.into_inner());
    guard.check(now)
}

pub(super) fn reset_connect_backoff() {
    let mut guard = CONNECT_BACKOFF.lock().unwrap_or_else(|e| e.into_inner());
    guard.record_success();
}

pub(super) fn record_connect_outcome<T>(result: &Result<T, Failure>, cancelled: bool, now: StdInstant) {
    let mut guard = CONNECT_BACKOFF.lock().unwrap_or_else(|e| e.into_inner());
    match result {
        Ok(_) => guard.record_success(),
        Err(failure) if !cancelled => {
            let _ = guard.record_failure(*failure, now);
        }
        Err(_) => {}
    }
}

pub(super) fn is_read_only_probe_route(route: &str) -> bool {
    matches!(
        route,
        "loader/get_plugins" | "updater/get_version_info" | "utilities/settings/get"
    )
}

/// Accept any Decky Loader v3.x semver string (`>= 3.0.0 && < 4.0.0`), with
/// optional leading `v`/`V` and optional pre-release/build metadata.
#[allow(dead_code)]
pub(super) fn is_compatible_loader_version(version: &str) -> bool {
    let raw = version.trim();
    if raw.is_empty() || raw.len() > 64 || !raw.bytes().all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b)) {
        return false;
    }
    let stripped = raw.strip_prefix('v').or_else(|| raw.strip_prefix('V')).unwrap_or(raw);
    let core = stripped.split(['-', '+']).next().unwrap_or("");
    let mut parts = core.split('.');
    let Some(major) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return false;
    };
    let Some(minor) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return false;
    };
    let Some(patch) = parts.next().and_then(|s| s.parse::<u32>().ok()) else {
        return false;
    };
    parts.next().is_none() && major == 3 && minor <= 999 && patch <= 999
}

fn classify_process_name(name: &str) -> Option<Result<bool, Failure>> {
    match name.trim() {
        "steam" | "steam.sh" | "steamwebhelper" | "steamhost" | "steam-jupiter" => {
            Some(Err(Failure::Steam))
        }
        "PluginLoader" => Some(Ok(true)),
        other if other.starts_with("Decky Loader") => Some(Ok(true)),
        _ => None,
    }
}

#[cfg(test)]
fn process_gate<'a>(names: impl Iterator<Item = &'a str>) -> Result<(), Failure> {
    let mut found = false;
    for name in names {
        if let Some(decision) = classify_process_name(name) {
            found |= decision?;
        }
    }
    found.then_some(()).ok_or(Failure::NoLoader)
}

async fn check_session() -> Result<(), Failure> {
    if !super::dedicated_session() {
        return Err(Failure::Session);
    }
    tokio::task::spawn_blocking(|| {
        use std::io::Read;
        let entries = std::fs::read_dir("/proc").map_err(|_| Failure::Session)?;
        let mut found = false;
        let mut buf = [0u8; 64];
        for entry in entries {
            let entry = entry.map_err(|_| Failure::Session)?;
            if entry.file_name().as_encoded_bytes().iter().all(u8::is_ascii_digit) {
                // Linux truncates comm to 15 bytes (+ newline) and can cut a UTF-8 character.
                match std::fs::File::open(entry.path().join("comm")) {
                    Ok(mut file) => match file.read(&mut buf) {
                        Ok(n) => {
                            let name = String::from_utf8_lossy(&buf[..n]);
                            if let Some(decision) = classify_process_name(&name) {
                                found |= decision?;
                            }
                        }
                        Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {}
                        Err(_) => return Err(Failure::Session),
                    },
                    Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ESRCH)) => {} // Process just exited.
                    Err(_) => return Err(Failure::Session),
                }
            }
        }
        found.then_some(()).ok_or(Failure::NoLoader)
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

fn classify_auth_transport_error(is_timeout: bool) -> Failure {
    if is_timeout {
        Failure::Timeout
    } else {
        Failure::Unreachable
    }
}

fn classify_auth_body_error(is_timeout: bool) -> Failure {
    if is_timeout {
        Failure::Timeout
    } else {
        Failure::Interrupted
    }
}

fn classify_auth_status(status: reqwest::StatusCode) -> Result<(), Failure> {
    match status {
        reqwest::StatusCode::OK => Ok(()),
        reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN => Err(Failure::Auth),
        reqwest::StatusCode::REQUEST_TIMEOUT | reqwest::StatusCode::GATEWAY_TIMEOUT => Err(Failure::Timeout),
        reqwest::StatusCode::CONFLICT
        | reqwest::StatusCode::LOCKED
        | reqwest::StatusCode::TOO_MANY_REQUESTS
        | reqwest::StatusCode::SERVICE_UNAVAILABLE => Err(Failure::Busy),
        _ => Err(Failure::NotDeckyService),
    }
}

fn classify_tcp_connect_error(err: std::io::Error) -> Failure {
    match err.kind() {
        std::io::ErrorKind::TimedOut => Failure::Timeout,
        std::io::ErrorKind::AddrInUse => Failure::Busy,
        std::io::ErrorKind::PermissionDenied => Failure::Auth,
        _ => Failure::Unreachable,
    }
}

fn classify_ws_http_status(status: u16) -> Failure {
    match status {
        408 | 504 => Failure::Timeout,
        409 | 423 | 429 | 503 => Failure::Busy,
        401 | 403 => Failure::Auth,
        _ => Failure::NotDeckyService,
    }
}

fn classify_ws_handshake_error(err: tokio_tungstenite::tungstenite::Error) -> Failure {
    use tokio_tungstenite::tungstenite::{Error, error::ProtocolError};
    match err {
        Error::ConnectionClosed | Error::AlreadyClosed => Failure::Interrupted,
        Error::Io(io_err) => match io_err.kind() {
            std::io::ErrorKind::TimedOut => Failure::Timeout,
            std::io::ErrorKind::ConnectionRefused => Failure::Unreachable,
            _ => Failure::Interrupted,
        },
        Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => Failure::Interrupted,
        Error::Http(resp) => classify_ws_http_status(resp.status().as_u16()),
        _ => Failure::Auth,
    }
}

#[allow(dead_code)]
pub(super) fn classify_ws_stream_error(err: &tokio_tungstenite::tungstenite::Error) -> Failure {
    use tokio_tungstenite::tungstenite::{Error, error::ProtocolError};
    match err {
        Error::Io(io_err) if io_err.kind() == std::io::ErrorKind::TimedOut => Failure::Timeout,
        Error::ConnectionClosed
        | Error::AlreadyClosed
        | Error::Io(_)
        | Error::Protocol(ProtocolError::ResetWithoutClosingHandshake) => Failure::Interrupted,
        _ => Failure::Interrupted,
    }
}

fn auth_client() -> Result<&'static reqwest::Client, Failure> {
    static CLIENT: OnceLock<Option<reqwest::Client>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(Duration::from_millis(1200))
                .build()
                .ok()
        })
        .as_ref()
        .ok_or(Failure::Unreachable)
}

async fn authentication() -> Result<String, Failure> {
    let client = auth_client()?;
    let mut response = client
        .get("http://127.0.0.1:1337/auth/token")
        .header(reqwest::header::CONNECTION, "close")
        .send()
        .await
        .map_err(|e| classify_auth_transport_error(e.is_timeout()))?;
    classify_auth_status(response.status())?;
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|e| classify_auth_body_error(e.is_timeout()))?
    {
        if data.len() + chunk.len() > 36 {
            return Err(Failure::NotDeckyService);
        }
        data.extend_from_slice(&chunk);
    }
    let auth = String::from_utf8(data).map_err(|_| Failure::NotDeckyService)?;
    if !valid_auth(&auth) {
        return Err(Failure::NotDeckyService);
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

/// Retry a transient `Failure::Busy` once after `delay` (e.g. when a previous
/// short-lived loopback frontend socket is still tearing down). Never retries
/// `Failure::Steam` or any non-`Busy` error.
async fn retry_transient_busy<F, Fut>(delay: Duration, mut op: F) -> Result<(), Failure>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<(), Failure>>,
{
    match op().await {
        Ok(()) => Ok(()),
        Err(Failure::Busy) => {
            tokio::time::sleep(delay).await;
            op().await
        }
        Err(other) => Err(other),
    }
}

async fn connect() -> Result<Socket, Failure> {
    check_session().await?;
    let auth = authentication().await?;
    // Check again immediately before taking Decky's sole frontend slot.
    check_session().await?;
    let stream = tokio::net::TcpStream::connect("127.0.0.1:1337")
        .await
        .map_err(classify_tcp_connect_error)?;
    let _ = stream.set_nodelay(true);
    let own_port = stream.local_addr().map_err(|_| Failure::Session)?.port();
    retry_transient_busy(BUSY_RETRY_DELAY, || async move {
        check_session().await?;
        check_slot(own_port).await
    })
    .await?;
    let config = WebSocketConfig::default()
        .max_frame_size(Some(LIMIT))
        .max_message_size(Some(LIMIT));
    let url = format!("ws://127.0.0.1:1337/ws?auth={auth}");
    drop(auth);
    let (ws, _) = tokio_tungstenite::client_async_with_config(url.as_str(), stream, Some(config))
        .await
        .map_err(classify_ws_handshake_error)?;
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
        match msg.map_err(|e| classify_ws_stream_error(&e))? {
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
        for name in ["steam", "steamwebhelper", "steam.sh", "steamhost", "steam-jupiter"] {
            assert_eq!(process_gate(["PluginLoader", name].into_iter()), Err(Failure::Steam));
            assert_eq!(process_gate([name, "PluginLoader"].into_iter()), Err(Failure::Steam));
            assert_eq!(process_gate([name].into_iter()), Err(Failure::Steam));
        }
        assert_eq!(process_gate(["aurora"].into_iter()), Err(Failure::NoLoader));
        assert_eq!(process_gate(["aurora", "PluginLoader\n"].into_iter()), Ok(()));
        assert_eq!(process_gate(["Decky Loader 3.3.1\n"].into_iter()), Ok(()));
    }

    #[test]
    fn auth_and_handshake_errors_classify_timeout_unreachable_drop_and_auth() {
        assert_eq!(classify_auth_transport_error(true), Failure::Timeout);
        assert_eq!(classify_auth_transport_error(false), Failure::Unreachable);
        assert_eq!(classify_auth_body_error(true), Failure::Timeout);
        assert_eq!(classify_auth_body_error(false), Failure::Interrupted);
        assert_eq!(classify_auth_status(reqwest::StatusCode::OK), Ok(()));
        for rejected in [
            reqwest::StatusCode::UNAUTHORIZED,
            reqwest::StatusCode::FORBIDDEN,
        ] {
            assert_eq!(classify_auth_status(rejected), Err(Failure::Auth));
        }
        for non_decky in [
            reqwest::StatusCode::NOT_FOUND,
            reqwest::StatusCode::METHOD_NOT_ALLOWED,
            reqwest::StatusCode::INTERNAL_SERVER_ERROR,
        ] {
            assert_eq!(classify_auth_status(non_decky), Err(Failure::NotDeckyService));
        }
        assert_eq!(classify_ws_http_status(404), Failure::NotDeckyService);
        assert_eq!(classify_ws_http_status(500), Failure::NotDeckyService);
        assert_eq!(
            classify_ws_handshake_error(tokio_tungstenite::tungstenite::Error::ConnectionClosed),
            Failure::Interrupted
        );
        assert_eq!(
            classify_ws_handshake_error(tokio_tungstenite::tungstenite::Error::AlreadyClosed),
            Failure::Interrupted
        );
        assert_eq!(
            classify_ws_handshake_error(tokio_tungstenite::tungstenite::Error::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "reset"
            ))),
            Failure::Interrupted
        );
        assert_eq!(
            classify_ws_handshake_error(tokio_tungstenite::tungstenite::Error::Protocol(
                tokio_tungstenite::tungstenite::error::ProtocolError::HandshakeIncomplete
            )),
            Failure::Auth
        );
    }

    #[test]
    fn probe_routes_are_strictly_read_only() {
        for route in [
            "loader/get_plugins",
            "updater/get_version_info",
            "utilities/settings/get",
        ] {
            assert!(is_read_only_probe_route(route), "expected {route} to be read-only");
        }
        for side_effecting in [
            "loader/call_plugin_method",
            "loader/reload_plugin",
            "loader/unload_plugin",
            "utilities/settings/set",
            "utilities/enable_plugin",
            "utilities/disable_plugin",
            "updater/do_update",
        ] {
            assert!(
                !is_read_only_probe_route(side_effecting),
                "side-effecting route {side_effecting} must never be allowed during probe"
            );
        }
    }

    #[test]
    fn frontend_slot_guard_blocks_foreign_and_syn_recv_connections() {
        let header = "sl local_address rem_address st\n";
        // Foreign SYN-RECV (state 03) on port 1337 (0x0539) must be rejected as Busy.
        let syn_recv = format!("{header}0: 0100007F:0539 0100007F:9999 03\n");
        assert_eq!(check_frontend_slot(&syn_recv, 0x8135), Err(Failure::Busy));
        // Duplicate established own connection must be rejected as Busy.
        let dup = format!(
            "{header}0: 0100007F:0539 0100007F:8135 01\n1: 0100007F:0539 0100007F:8135 01\n"
        );
        assert_eq!(check_frontend_slot(&dup, 0x8135), Err(Failure::Busy));
        // Unrelated port does not interfere with our own pair.
        let unrelated = format!(
            "{header}0: 0100007F:1234 0100007F:9999 01\n1: 0100007F:0539 0100007F:8135 01\n"
        );
        assert_eq!(check_frontend_slot(&unrelated, 0x8135), Ok(true));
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

    #[test]
    fn ws_payload_limit_is_8mib_and_semver_3x_is_accepted() {
        assert_eq!(LIMIT, 8 * 1024 * 1024);
        for ok in ["v3.3.1", "3.3.1", "v3.3.2", "3.4.0", "v3.0.0", "V3.9.12-beta.1", "3.3.1+build.4"] {
            assert!(is_compatible_loader_version(ok), "expected {ok} to be compatible");
        }
        for bad in ["", "v2.12.0", "2.12.0", "v4.0.0", "4.0.0", "3.3", "3.3.1.0", "3.x.1", "v3.3.1/evil"] {
            assert!(!is_compatible_loader_version(bad), "expected {bad} to be rejected");
        }
    }

    #[tokio::test]
    async fn transient_busy_retries_once_without_retrying_steam_or_auth() {
        use std::sync::atomic::AtomicUsize;

        let attempts = AtomicUsize::new(0);
        let res = retry_transient_busy(Duration::from_millis(1), || {
            let n = attempts.fetch_add(1, Ordering::SeqCst);
            async move { if n == 0 { Err(Failure::Busy) } else { Ok(()) } }
        })
        .await;
        assert_eq!(res, Ok(()));
        assert_eq!(attempts.load(Ordering::SeqCst), 2);

        let persistent = AtomicUsize::new(0);
        let res = retry_transient_busy(Duration::from_millis(1), || {
            persistent.fetch_add(1, Ordering::SeqCst);
            async { Err(Failure::Busy) }
        })
        .await;
        assert_eq!(res, Err(Failure::Busy));
        assert_eq!(persistent.load(Ordering::SeqCst), 2);

        for non_retryable in [Failure::Steam, Failure::Auth, Failure::NoLoader] {
            let count = AtomicUsize::new(0);
            let res = retry_transient_busy(Duration::from_millis(1), || {
                count.fetch_add(1, Ordering::SeqCst);
                async move { Err(non_retryable) }
            })
            .await;
            assert_eq!(res, Err(non_retryable));
            assert_eq!(count.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn classifies_occupied_port_steam_auth_401_403_timeout_and_socket_eof_distinctly() {
        use tokio_tungstenite::tungstenite::{Error as WsError, error::ProtocolError};

        // 1. Occupied port (foreign established connection on 1337 / 0x0539) => Failure::Busy
        //    vs official Steam running => Failure::Steam.
        let header = "sl local_address rem_address st\n";
        let foreign_established = format!(
            "{header}0: 0100007F:0539 0100007F:9999 01\n1: 0100007F:0539 0100007F:8135 01\n"
        );
        assert_eq!(check_frontend_slot(&foreign_established, 0x8135), Err(Failure::Busy));
        assert_eq!(process_gate(["PluginLoader", "steam"].into_iter()), Err(Failure::Steam));
        assert_eq!(
            classify_tcp_connect_error(std::io::Error::new(std::io::ErrorKind::AddrInUse, "in use")),
            Failure::Busy
        );

        // 2. Auth rejection: HTTP 401/403 on token endpoint or WS upgrade => Failure::Auth.
        assert_eq!(classify_auth_status(reqwest::StatusCode::UNAUTHORIZED), Err(Failure::Auth));
        assert_eq!(classify_auth_status(reqwest::StatusCode::FORBIDDEN), Err(Failure::Auth));
        for status in [401u16, 403u16] {
            assert_eq!(classify_ws_http_status(status), Failure::Auth);
        }

        // 3. Busy HTTP status codes (409/423/503) => Failure::Busy (never collapsed to Auth).
        assert_eq!(classify_auth_status(reqwest::StatusCode::CONFLICT), Err(Failure::Busy));
        assert_eq!(classify_auth_status(reqwest::StatusCode::SERVICE_UNAVAILABLE), Err(Failure::Busy));
        for status in [409u16, 423u16, 503u16] {
            assert_eq!(classify_ws_http_status(status), Failure::Busy);
        }

        // 4. Timeouts => Failure::Timeout.
        assert_eq!(classify_auth_status(reqwest::StatusCode::REQUEST_TIMEOUT), Err(Failure::Timeout));
        assert_eq!(classify_auth_status(reqwest::StatusCode::GATEWAY_TIMEOUT), Err(Failure::Timeout));
        for status in [408u16, 504u16] {
            assert_eq!(classify_ws_http_status(status), Failure::Timeout);
        }
        assert_eq!(
            classify_tcp_connect_error(std::io::Error::new(std::io::ErrorKind::TimedOut, "timeout")),
            Failure::Timeout
        );
        assert_eq!(
            classify_ws_handshake_error(WsError::Io(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "ws timeout"
            ))),
            Failure::Timeout
        );

        // 5. Socket EOF / mid-stream close => Failure::Interrupted.
        let eof = WsError::Io(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "eof"));
        assert_eq!(classify_ws_handshake_error(eof), Failure::Interrupted);
        let reset = WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake);
        assert_eq!(classify_ws_handshake_error(reset), Failure::Interrupted);
        assert_eq!(
            classify_ws_stream_error(&WsError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "mid-stream eof"
            ))),
            Failure::Interrupted
        );
        assert_eq!(
            classify_ws_stream_error(&WsError::ConnectionClosed),
            Failure::Interrupted
        );
        assert_eq!(
            classify_ws_stream_error(&WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake)),
            Failure::Interrupted
        );
    }
}
