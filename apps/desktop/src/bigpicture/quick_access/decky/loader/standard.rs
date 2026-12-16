//! Decky 3.3.1 ESM backend API. A session is bound to one native-verified
//! plugin. JavaScript supplies only a method and positional JSON arguments.
//! See upstream frontend/src/plugin-loader.tsx and backend/decky_loader/{loader,wsrouter}.py.

use super::super::inventory::{Inventory, Plugin, Status, displayable};
use super::{
    CONNECTION, Failure, LIMIT, Socket, acknowledge, check_connect_backoff, check_session, connect, decode_inventory,
    inventory_call, record_connect_outcome, request_id, valid_label,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant as StdInstant};
use tokio::sync::{Mutex, MutexGuard, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tracing::instrument::WithSubscriber;

const OPEN_TIME: Duration = Duration::from_secs(3);
const CALL_TIME: Duration = Duration::from_secs(10);
const CLOSE_TIME: Duration = Duration::from_millis(300);
const NPU: &str = "Odin3 NPU Power";

/// Passive local installation facts observed without network, process, or
/// socket side-effect probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct LocalPresence {
    pub loader_installed: bool,
    pub plugins_dir_present: bool,
}

impl LocalPresence {
    #[allow(dead_code)] // Used by D02 passive detection diagnostics and unit tests.
    pub(in super::super) fn detect_at(home: &std::path::Path) -> Self {
        let homebrew = home.join("homebrew");
        let services = homebrew.join("services");
        let loader_installed = std::fs::symlink_metadata(services.join("PluginLoader"))
            .is_ok_and(|m| m.is_file())
            || std::fs::symlink_metadata(services.join(".loader.version"))
                .is_ok_and(|m| m.is_file());
        let plugins_dir_present = std::fs::symlink_metadata(homebrew.join("plugins"))
            .is_ok_and(|m| m.is_dir());
        Self {
            loader_installed,
            plugins_dir_present,
        }
    }

    pub(in super::super) fn from_inventory(local: &Inventory) -> Self {
        Self {
            loader_installed: local.loader_installed || local.version.is_some(),
            plugins_dir_present: !local.unavailable,
        }
    }
}

/// Side-effect-free D02 classification of Decky Loader runtime state.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum LoaderCondition {
    NotInstalled,
    Stopped,
    Unreachable,
    Busy,
    AuthFailed,
    Timeout,
    Disconnected,
    OfficialSteamRunning,
    Other(Failure),
}

impl LoaderCondition {
    /// Official Steam running and uninstalled Loader states must never trigger
    /// a connection or frontend-slot probe.
    #[allow(dead_code)]
    pub(in super::super) const fn may_connect(self) -> bool {
        !matches!(self, Self::OfficialSteamRunning | Self::NotInstalled)
    }

    #[allow(dead_code)]
    pub(in super::super) const fn is_transient(self) -> bool {
        matches!(
            self,
            Self::Stopped | Self::Unreachable | Self::Busy | Self::Timeout | Self::Disconnected
        )
    }

    #[allow(dead_code)]
    pub(in super::super) const fn to_failure(self) -> Failure {
        match self {
            Self::NotInstalled | Self::Stopped => Failure::NoLoader,
            Self::Unreachable => Failure::Unreachable,
            Self::Busy => Failure::Busy,
            Self::AuthFailed => Failure::Auth,
            Self::Timeout => Failure::Timeout,
            Self::Disconnected => Failure::Interrupted,
            Self::OfficialSteamRunning => Failure::Steam,
            Self::Other(failure) => failure,
        }
    }
}

/// Classify a Loader failure using only passive local presence metadata
/// (never performs network, process, or socket probes).
pub(in super::super) const fn classify_failure(failure: Failure, presence: LocalPresence) -> LoaderCondition {
    match failure {
        Failure::Steam => LoaderCondition::OfficialSteamRunning,
        Failure::NoLoader => {
            if presence.loader_installed {
                LoaderCondition::Stopped
            } else {
                LoaderCondition::NotInstalled
            }
        }
        Failure::Unreachable => {
            if presence.loader_installed {
                LoaderCondition::Unreachable
            } else {
                LoaderCondition::NotInstalled
            }
        }
        Failure::Busy => LoaderCondition::Busy,
        Failure::Auth => LoaderCondition::AuthFailed,
        Failure::Timeout => LoaderCondition::Timeout,
        Failure::Interrupted => LoaderCondition::Disconnected,
        other => LoaderCondition::Other(other),
    }
}

/// P01a.08: Format a Loader failure and optional diagnostic detail with strict
/// redaction of proxy URLs, subscription URLs, Bearer/secret tokens, WebDAV
/// credentials, and Authorization headers.
#[allow(dead_code)] // Used by diagnostic dumps and unit tests.
pub(in super::super) fn format_loader_error(failure: Failure, detail: Option<&str>) -> String {
    match detail {
        Some(raw) if !raw.trim().is_empty() => format!(
            "decky_loader failure={failure:?} detail={}",
            super::super::redaction::redact_log_text(raw)
        ),
        _ => format!("decky_loader failure={failure:?}"),
    }
}

fn check_open_backoff(now: StdInstant) -> Result<(), Failure> {
    check_connect_backoff(now)
}

fn finish_open_attempt(result: &Result<Session, Failure>, view_closed: bool, now: StdInstant) {
    record_connect_outcome(result, view_closed, now);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Access {
    ReadOnly,
    Confirm,
    Denied,
}

/// Created only by the trusted host. Bind the confirmation to this page,
/// method and exact arguments. Never deserialize it from a plugin message.
pub(in super::super) enum Approval {
    Automatic,
    Confirmed(u64),
}

#[derive(serde::Serialize)]
pub(in super::super) struct Event {
    pub name: String,
    pub args: Vec<Value>,
}

struct Identity {
    name: String,
    version: String,
    root: bool,
}

impl Identity {
    fn from_plugin(plugin: &Plugin) -> Result<Self, Failure> {
        if !displayable(&plugin.name) {
            return Err(Failure::Invalid);
        }
        if matches!(plugin.status, Status::Disabled | Status::Missing) {
            return Err(Failure::Unavailable);
        }
        // The modern backend manifest uses API 1. Frontend connect(2, name)
        // adds visibility handling and uses the same positional wire format.
        let version = plugin.version.as_deref().filter(|v| displayable(v)).ok_or(Failure::Version)?;
        if plugin.api_version != Some(1)
            || (plugin.name == NPU && version != "0.1.1")
            || plugin.loaded_version.as_deref().is_some_and(|loaded| loaded != version)
        {
            return Err(Failure::Version);
        }
        Ok(Self {
            name: plugin.name.clone(),
            version: version.to_owned(),
            root: plugin.root,
        })
    }

    fn access(&self, method: &str, args: &[Value]) -> Access {
        if !method.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            || method.len() > 96
            || !method.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        {
            return Access::Denied;
        }
        if self.name == NPU {
            return if method == "get_npu_status" && args.is_empty() {
                Access::ReadOnly
            } else {
                Access::Denied
            };
        }
        // K09 first phase: Wine Cellar's unmodified 0.1.7 frontend uses only
        // its own local WebSocket and never calls a Decky backend method.
        // Refuse every RPC (restart_backend, settings writes, etc.) instead of
        // offering a confirmation that could restart the backend.
        if self.name == "Wine Cellar" {
            return Access::Denied;
        }
        if matches!(method, "set_npu_power_mode" | "set_npu_profile" | "set_vela_service_enabled") {
            return Access::Denied;
        }
        // A get_* prefix is not a read capability. LSFG and Armada getters
        // can write state. Never infer permission from an on-mount call.
        Access::Confirm
    }

    fn verify(&self, result: Value) -> Result<(), Failure> {
        let modern = result
            .as_array()
            .is_some_and(|list| list.iter().any(|p| p["name"] == self.name && p["load_type"] == 1));
        let plugins = decode_inventory(result)?;
        let plugin = plugins
            .iter()
            .find(|p| p.name == self.name && !p.disabled)
            .ok_or(Failure::Unavailable)?;
        if !modern || plugin.version.as_deref() != Some(&self.version) {
            return Err(Failure::Version);
        }
        Ok(())
    }
}

struct Call {
    id: u64,
    message: Message,
    deadline: Instant,
    response: oneshot::Sender<Result<Value, Failure>>,
}

pub(in super::super) struct Session {
    identity: Arc<Identity>,
    reads: &'static [(&'static str, &'static str, &'static str)],
    last_confirmation: AtomicU64,
    commands: mpsc::Sender<Call>,
    events: Mutex<mpsc::Receiver<Event>>,
    worker: JoinHandle<()>,
}

impl Session {
    /// The host can provide a reviewed table of (name, version, no-argument
    /// method) triples compiled into the application. Never load this from
    /// plugin metadata. Elevated plugins still require native confirmation.
    #[allow(dead_code)] // Retained for host-configured reviewed read-only method tables and unit tests.
    pub(in super::super) fn set_reviewed_reads(&mut self, reads: &'static [(&'static str, &'static str, &'static str)]) {
        self.reads = reads;
    }

    pub(in super::super) fn access(&self, method: &str, args: &[Value]) -> Access {
        let access = self.identity.access(method, args);
        let plugin = &self.identity;
        if access == Access::Confirm
            && !plugin.root
            && args.is_empty()
            && !super::super::redaction::is_outbound_report_method(method)
            && !super::super::redaction::is_update_or_upgrade_method(method)
            && !matches!(plugin.name.as_str(), "LSFG-VK + SGSR" | "Armada Control")
            && self
                .reads
                .iter()
                .any(|&(name, version, read)| name == plugin.name && version == plugin.version && read == method)
        {
            return Access::ReadOnly;
        }
        access
    }

    pub(in super::super) async fn call(&self, method: &str, args: Vec<Value>, approval: Approval) -> Result<Value, Failure> {
        self.call_with_timeout(method, args, approval, CALL_TIME).await
    }

    async fn call_with_timeout(
        &self,
        method: &str,
        args: Vec<Value>,
        approval: Approval,
        limit: Duration,
    ) -> Result<Value, Failure> {
        let access = self.access(method, &args);
        match approval {
            Approval::Automatic if access != Access::ReadOnly => return Err(Failure::Rejected),
            Approval::Confirmed(seq) => {
                if self.last_confirmation.fetch_max(seq, Ordering::Relaxed) >= seq || access == Access::Denied {
                    return Err(Failure::Rejected);
                }
            }
            Approval::Automatic => {}
        }
        let id = request_id();
        let mut request = json!({"type":0, "id":id, "route":"loader/call_plugin_method", "args":[self.identity.name,method]});
        request["args"].as_array_mut().unwrap().extend(args);
        let text = request.to_string();
        if text.len() > LIMIT {
            return Err(Failure::Invalid);
        }
        let (response, rx) = oneshot::channel();
        let deadline = Instant::now() + limit;
        let call = Call {
            id,
            message: Message::Text(text.into()),
            deadline,
            response,
        };
        self.commands.try_send(call).map_err(|e| match e {
            mpsc::error::TrySendError::Closed(_) => Failure::Interrupted,
            mpsc::error::TrySendError::Full(_) => Failure::Busy,
        })?;
        let reply = timeout_at(deadline, rx)
            .await
            .map_err(|_| Failure::Timeout)?
            .unwrap_or(Err(Failure::Interrupted));
        // A reply can sit in the oneshot while its view is revoked. Preserve
        // failures, but never present an old success as current state.
        if reply.is_ok() && self.commands.is_closed() {
            return Err(Failure::Interrupted);
        }
        reply
    }

    pub(in super::super) async fn next_event(&self) -> Result<Event, Failure> {
        let mut events = self.events.lock().await;
        if events.is_closed() {
            return Err(Failure::Interrupted);
        }
        // recv can still drain a buffered event if the sender closed while
        // this task was asleep. Never deliver it to an invalidated view.
        let event = events.recv().await.ok_or(Failure::Interrupted)?;
        if events.is_closed() {
            return Err(Failure::Interrupted);
        }
        Ok(event)
    }

    pub(in super::super) async fn close(mut self) {
        self.events.get_mut().close();
        if timeout(CLOSE_TIME, &mut self.worker).await.is_err() {
            // abort() alone does not guarantee the connection lease is free.
            self.worker.abort();
            let _ = (&mut self.worker).await;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.worker.abort();
    }
}

// Each Host owns one fresh receiver. Its closure permanently revokes this
// generation, even before the renderer task drops its pending RPC futures.
pub(in super::super) async fn open<T: Send + 'static>(plugin: &Plugin, view: mpsc::Sender<T>) -> Result<Session, Failure> {
    if view.is_closed() {
        return Err(Failure::Interrupted);
    }
    let identity = Identity::from_plugin(plugin)?;
    check_open_backoff(StdInstant::now())?;
    let lease = CONNECTION.try_lock().map_err(|_| Failure::Busy)?;
    let view_probe = view.clone();
    let opening = async {
        let socket = connect().await?;
        start(identity, socket, lease, check_session, async move { view.closed().await }).await
    };
    let result = timeout(
        OPEN_TIME,
        opening.with_subscriber(tracing::subscriber::NoSubscriber::default()),
    )
    .await
    .map_err(|_| Failure::Timeout)
    .and_then(|inner| inner);
    finish_open_attempt(&result, view_probe.is_closed(), StdInstant::now());
    result
}

// Exactly one task owns the socket, including during idle event delivery.
// Waiting for a method never blocks the host from consuming progress events.
async fn start<F: Future<Output = Result<(), Failure>> + Send + 'static>(
    identity: Identity,
    socket: Socket,
    lease: MutexGuard<'static, ()>,
    gate: fn() -> F,
    revoked: impl Future<Output = ()> + Send + 'static,
) -> Result<Session, Failure> {
    let identity = Arc::new(identity);
    let (commands, mut rx) = mpsc::channel::<Call>(8);
    let (tx, events) = mpsc::channel(32);
    let mut wire = Wire {
        identity: identity.clone(),
        socket,
        events: tx,
        bound: false,
    };
    let mut revoked = Box::pin(revoked);
    tokio::select! {
        biased;
        _ = &mut revoked => return Err(Failure::Interrupted),
        result = wire.verify() => result?,
    }
    wire.bound = true;
    let task = async move {
        let _lease = lease;
        loop {
            tokio::select! {
                biased;
                _ = &mut revoked => break,
                _ = wire.events.closed() => break,
                frame = wire.socket.next() => {
                    if !matches!(timeout(CLOSE_TIME, wire.receive(frame, None)).await, Ok(Ok(None))) {
                        break;
                    }
                }
                command = rx.recv() => {
                    let Some(mut call) = command else { break };
                    if call.response.is_closed() {
                        continue;
                    }
                    if Instant::now() >= call.deadline {
                        let _ = call.response.send(Err(Failure::Timeout));
                        continue;
                    }
                    let check = async {
                        gate().await?;
                        wire.verify().await
                    };
                    let verified = tokio::select! {
                        biased;
                        _ = &mut revoked => break,
                        _ = call.response.closed() => break,
                        result = timeout_at(call.deadline, check) => result.unwrap_or(Err(Failure::Timeout)),
                    };
                    if let Err(error) = verified {
                        let _ = call.response.send(Err(error));
                        break;
                    }
                    // Recheck cancellation and the original deadline after
                    // preflight, before polling the first write to the socket.
                    if Instant::now() >= call.deadline {
                        let _ = call.response.send(Err(Failure::Timeout));
                        continue;
                    }
                    let result = tokio::select! {
                        biased;
                        _ = &mut revoked => break,
                        _ = call.response.closed() => break,
                        result = timeout_at(call.deadline, wire.request(call.id, call.message)) => result.unwrap_or(Err(Failure::Timeout)),
                    };
                    let fatal = !matches!(result, Ok(_) | Err(Failure::Rejected));
                    let _ = call.response.send(result);
                    if fatal {
                        break;
                    }
                }
            }
        }
        // Invalidate queued events before waiting for the close handshake.
        drop(rx);
        drop(wire.events);
        let _ = timeout(CLOSE_TIME, wire.socket.close(None)).await;
    };
    let worker = tokio::spawn(task.with_subscriber(tracing::subscriber::NoSubscriber::default()));
    Ok(Session {
        identity,
        reads: &[("Tech Collections", "0.1.3", "dataset")],
        commands,
        events: Mutex::new(events),
        worker,
        last_confirmation: AtomicU64::new(0),
    })
}

struct Wire {
    identity: Arc<Identity>,
    socket: Socket,
    events: mpsc::Sender<Event>,
    bound: bool,
}

impl Wire {
    async fn verify(&mut self) -> Result<(), Failure> {
        let id = request_id();
        let list = self.request(id, Message::Text(inventory_call(id).to_string().into())).await?;
        self.identity.verify(list)?;
        // utilities.py can persist a disable without updating plugin.disabled.
        // This fixed internal query must never be made available to scripts.
        let id = request_id();
        let query = json!({"type":0, "id":id, "route":"utilities/settings/get", "args":["disabled_plugins", []]});
        let disabled = self.request(id, Message::Text(query.to_string().into())).await?;
        let names: Vec<String> = serde_json::from_value(disabled).map_err(|_| Failure::Invalid)?;
        if names.contains(&self.identity.name) {
            return Err(Failure::Unavailable);
        }
        Ok(())
    }

    async fn request(&mut self, id: u64, message: Message) -> Result<Value, Failure> {
        self.socket.send(message).await.map_err(|_| Failure::Interrupted)?;
        loop {
            let frame = self.socket.next().await;
            if let Some(value) = self.receive(frame, Some(id)).await? {
                return Ok(value);
            }
        }
    }

    async fn receive(
        &mut self,
        frame: Option<tokio_tungstenite::tungstenite::Result<Message>>,
        active: Option<u64>,
    ) -> Result<Option<Value>, Failure> {
        let text = match frame {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_))) => {
                self.socket.flush().await.map_err(|_| Failure::Interrupted)?;
                return Ok(None);
            }
            Some(Ok(Message::Pong(_))) => return Ok(None),
            _ => return Err(Failure::Interrupted),
        };
        let mut msg: Value = serde_json::from_str(&text).map_err(|_| Failure::Invalid)?;
        let kind = msg["type"].as_i64().ok_or(Failure::Invalid)?;
        if kind == 5 {
            self.event(msg)?;
            return Ok(None);
        }
        let id = msg["id"].as_u64().ok_or(Failure::Invalid)?;
        if Some(id) != active {
            return Ok(None);
        }
        let result = match kind {
            1 if msg.get("result").is_some() => Ok(Some(msg["result"].take())),
            -1 => Err(Failure::Rejected),
            2 => Err(Failure::Interrupted),
            _ => return Err(Failure::Invalid),
        };
        self.socket
            .send(Message::Text(acknowledge(id).to_string().into()))
            .await
            .map_err(|_| Failure::Interrupted)?;
        result
    }

    fn event(&self, mut msg: Value) -> Result<(), Failure> {
        let name = &self.identity.name;
        match msg["event"].as_str() {
            Some("loader/import_plugin" | "loader/unload_plugin" | "loader/disable_plugin") => {
                let target = msg["args"][0].as_str().ok_or(Failure::Invalid)?;
                if target == name {
                    return Err(Failure::Unavailable);
                }
            }
            // While opening, discard data from any previous view, but keep
            // watching for unload, disable and import during verification.
            Some("loader/plugin_event") if self.bound => {
                let Some([payload]) = msg.get_mut("args").and_then(Value::as_array_mut).map(Vec::as_mut_slice) else {
                    return Err(Failure::Invalid);
                };
                if payload["plugin"].as_str() != Some(name) {
                    return Ok(());
                }
                let name = payload["event"]
                    .as_str()
                    .filter(|s| valid_label(s))
                    .ok_or(Failure::Invalid)?
                    .to_owned();
                let Value::Array(args) = payload["args"].take() else {
                    return Err(Failure::Invalid);
                };
                self.events.try_send(Event { name, args }).map_err(|_| Failure::Interrupted)?;
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod resilience_tests {
    use super::super::{BACKOFF_BASE, BACKOFF_MAX, ReconnectBackoff};
    use super::*;

    #[test]
    fn classify_failure_distinguishes_all_d02_loader_states_without_probes() {
        let absent = LocalPresence {
            loader_installed: false,
            plugins_dir_present: false,
        };
        let plugins_only = LocalPresence {
            loader_installed: false,
            plugins_dir_present: true,
        };
        let installed = LocalPresence {
            loader_installed: true,
            plugins_dir_present: true,
        };

        assert_eq!(classify_failure(Failure::NoLoader, absent), LoaderCondition::NotInstalled);
        assert_eq!(classify_failure(Failure::NoLoader, plugins_only), LoaderCondition::NotInstalled);
        assert_eq!(classify_failure(Failure::Unreachable, absent), LoaderCondition::NotInstalled);
        assert_eq!(classify_failure(Failure::NoLoader, installed), LoaderCondition::Stopped);
        assert_eq!(
            classify_failure(Failure::Unreachable, installed),
            LoaderCondition::Unreachable
        );
        assert_eq!(classify_failure(Failure::Busy, installed), LoaderCondition::Busy);
        assert_eq!(classify_failure(Failure::Auth, installed), LoaderCondition::AuthFailed);
        assert_eq!(classify_failure(Failure::Timeout, installed), LoaderCondition::Timeout);
        assert_eq!(classify_failure(Failure::Interrupted, installed), LoaderCondition::Disconnected);
        assert_eq!(
            classify_failure(Failure::Steam, absent),
            LoaderCondition::OfficialSteamRunning
        );
        assert_eq!(
            classify_failure(Failure::Steam, installed),
            LoaderCondition::OfficialSteamRunning
        );
        assert_eq!(
            classify_failure(Failure::Version, installed),
            LoaderCondition::Other(Failure::Version)
        );

        assert!(!LoaderCondition::OfficialSteamRunning.may_connect());
        assert!(!LoaderCondition::NotInstalled.may_connect());
        assert!(LoaderCondition::Stopped.may_connect());
        assert!(LoaderCondition::Unreachable.may_connect());
        assert!(LoaderCondition::Busy.may_connect());
        assert!(LoaderCondition::Unreachable.is_transient());
        assert!(LoaderCondition::Timeout.is_transient());
        assert!(LoaderCondition::Disconnected.is_transient());
        assert!(!LoaderCondition::AuthFailed.is_transient());
        assert!(!LoaderCondition::OfficialSteamRunning.is_transient());
        assert_eq!(LoaderCondition::OfficialSteamRunning.to_failure(), Failure::Steam);
        assert_eq!(LoaderCondition::Unreachable.to_failure(), Failure::Unreachable);
        assert_eq!(LoaderCondition::AuthFailed.to_failure(), Failure::Auth);
        assert_eq!(LoaderCondition::Disconnected.to_failure(), Failure::Interrupted);
    }

    #[test]
    fn passive_local_presence_detects_installed_loader_and_plugins_dir() {
        let home = tempfile::tempdir().unwrap();
        assert_eq!(
            LocalPresence::detect_at(home.path()),
            LocalPresence {
                loader_installed: false,
                plugins_dir_present: false,
            }
        );

        std::fs::create_dir_all(home.path().join("homebrew/plugins")).unwrap();
        assert_eq!(
            LocalPresence::detect_at(home.path()),
            LocalPresence {
                loader_installed: false,
                plugins_dir_present: true,
            }
        );

        let services = home.path().join("homebrew/services");
        std::fs::create_dir_all(&services).unwrap();
        std::fs::write(services.join("PluginLoader"), b"").unwrap();
        assert_eq!(
            LocalPresence::detect_at(home.path()),
            LocalPresence {
                loader_installed: true,
                plugins_dir_present: true,
            }
        );

        let inv = Inventory::scan_at(home.path());
        assert_eq!(
            LocalPresence::from_inventory(&inv),
            LocalPresence {
                loader_installed: true,
                plugins_dir_present: true,
            }
        );
    }

    #[test]
    fn reconnect_backoff_grows_exponentially_caps_and_resets_on_success() {
        let mut backoff = ReconnectBackoff::new();
        let t0 = StdInstant::now();
        assert_eq!(backoff.check(t0), Ok(()));

        let expected = [
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
            Duration::from_secs(16),
            BACKOFF_MAX,
            BACKOFF_MAX,
        ];
        let mut now = t0;
        for (step, want) in expected.into_iter().enumerate() {
            let delay = backoff.record_failure(Failure::Timeout, now);
            assert_eq!(delay, want, "step {step}");
            assert_eq!(backoff.check(now), Err(Failure::Busy));
            assert_eq!(backoff.check(now + delay - Duration::from_millis(1)), Err(Failure::Busy));
            assert_eq!(backoff.remaining(now), delay);
            assert_eq!(backoff.check(now + delay), Ok(()));
            now += delay;
        }

        // Saturates safely under a storm of 100 consecutive disconnects.
        for _ in 0..100 {
            assert_eq!(backoff.record_failure(Failure::Interrupted, now), BACKOFF_MAX);
        }
        assert_eq!(backoff.check(now + BACKOFF_MAX - Duration::from_millis(1)), Err(Failure::Busy));

        // A single successful connection clears all accumulated backoff.
        backoff.record_success();
        assert_eq!(backoff.failures(), 0);
        assert_eq!(backoff.check(now), Ok(()));
        assert_eq!(backoff.remaining(now), Duration::ZERO);
    }

    #[test]
    fn official_steam_backoff_preserves_steam_failure_and_ignores_plugin_errors() {
        let mut backoff = ReconnectBackoff::new();
        let now = StdInstant::now();

        // Plugin-specific verification failures do not trigger transport backoff.
        for err in [Failure::Version, Failure::Unavailable, Failure::Invalid, Failure::Rejected] {
            assert_eq!(backoff.record_failure(err, now), Duration::ZERO);
            assert_eq!(backoff.check(now), Ok(()));
        }

        // Official Steam running triggers backoff and preserves Failure::Steam
        // throughout cooldown so callers never re-probe or hijack its frontend.
        let delay = backoff.record_failure(Failure::Steam, now);
        assert_eq!(delay, BACKOFF_BASE);
        assert_eq!(backoff.check(now), Err(Failure::Steam));
        assert_eq!(backoff.check(now + delay), Ok(()));

        // Remote slot Busy (another frontend owns port 1337) also backs off.
        let delay2 = backoff.record_failure(Failure::Busy, now + delay);
        assert_eq!(delay2, Duration::from_secs(1));
        assert_eq!(backoff.check(now + delay), Err(Failure::Busy));
    }

    #[tokio::test]
    async fn open_short_circuits_for_already_closed_view_without_probing() {
        let plugin = Plugin {
            name: "Sample".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        let (tx, rx) = mpsc::channel::<()>(1);
        drop(rx);
        let result = open(&plugin, tx).await;
        assert!(matches!(result, Err(Failure::Interrupted)));
    }

    #[test]
    fn npu_0_1_1_remains_strictly_read_only() {
        let mut plugin = Plugin {
            name: NPU.into(),
            version: Some("0.1.1".into()),
            api_version: Some(1),
            root: true,
            status: Status::Loaded,
            loaded_version: Some("0.1.1".into()),
        };
        let id = Identity::from_plugin(&plugin).unwrap();
        assert_eq!(id.access("get_npu_status", &[]), Access::ReadOnly);
        assert_eq!(id.access("get_npu_status", &[json!(1)]), Access::Denied);
        for forbidden in [
            "set_npu_power_mode",
            "set_npu_profile",
            "set_vela_service_enabled",
            "get_profile",
        ] {
            assert_eq!(id.access(forbidden, &[]), Access::Denied, "{forbidden}");
        }
        plugin.version = Some("0.1.2".into());
        plugin.loaded_version = Some("0.1.2".into());
        assert!(matches!(Identity::from_plugin(&plugin), Err(Failure::Version)));
    }
}
