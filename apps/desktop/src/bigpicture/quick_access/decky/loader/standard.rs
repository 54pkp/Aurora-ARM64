//! Decky 3.3.1 ESM backend API. A session is bound to one native-verified
//! plugin. JavaScript supplies only a method and positional JSON arguments.
//! See upstream frontend/src/plugin-loader.tsx and backend/decky_loader/{loader,wsrouter}.py.

use super::super::inventory::{Plugin, Status, displayable};
use super::{
    CONNECTION, Failure, LIMIT, Socket, acknowledge, check_session, connect, decode_inventory, inventory_call, request_id,
    valid_label,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tracing::instrument::WithSubscriber;

const OPEN_TIME: Duration = Duration::from_secs(3);
const CALL_TIME: Duration = Duration::from_secs(10);
const CLOSE_TIME: Duration = Duration::from_millis(300);
const NPU: &str = "Odin3 NPU Power";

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
    let identity = Identity::from_plugin(plugin)?;
    let lease = CONNECTION.try_lock().map_err(|_| Failure::Busy)?;
    let opening = async {
        let socket = connect().await?;
        start(identity, socket, lease, check_session, async move { view.closed().await }).await
    };
    timeout(
        OPEN_TIME,
        opening.with_subscriber(tracing::subscriber::NoSubscriber::default()),
    )
    .await
    .map_err(|_| Failure::Timeout)?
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
