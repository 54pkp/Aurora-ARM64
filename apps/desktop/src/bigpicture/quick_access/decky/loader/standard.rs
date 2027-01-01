//! Decky 3.x ESM backend API. A session is bound to one native-verified
//! plugin. JavaScript supplies only a method and positional JSON arguments.
//! See upstream frontend/src/plugin-loader.tsx and backend/decky_loader/{loader,wsrouter}.py.

use super::super::grants::{LocalActionPermit, LocalReadPermit};
use super::super::inventory::{Inventory, Plugin, Status, displayable};
use super::{
    CONNECTION, Failure, LIMIT, Socket, acknowledge, check_connect_backoff, check_session, connect, decode_inventory,
    inventory_call, record_connect_outcome, request_id, valid_label,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::{Duration, Instant as StdInstant};
use tokio::sync::{MutexGuard, Notify, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::{Instant, sleep_until, timeout, timeout_at};
use tokio_tungstenite::tungstenite::Message;
use tracing::instrument::WithSubscriber;

const OPEN_TIME: Duration = Duration::from_secs(8);
/// Strict-consent RPC budget (fits within the 18s headroom after the 92s review queue).
const CALL_TIME: Duration = Duration::from_secs(15);
/// Default (non-strict) Steam-parity RPC budget for slow remote catalog/update calls
/// (e.g. Armada Store / F-Droid / Emulation / Vela), bounded safely below JS's 110s watchdog.
const DEFAULT_CALL_TIME: Duration = Duration::from_secs(60);
/// Default (non-strict) budget for JS `service`-backed cross-plugin/route calls,
/// bounded safely below JS's 30s `SERVICE_TIMEOUT`.
const DEFAULT_SERVICE_CALL_TIME: Duration = Duration::from_secs(25);
const CLOSE_TIME: Duration = Duration::from_millis(300);
const VERIFY_CACHE_TTL: Duration = Duration::from_secs(30);
/// Single end-to-end deadline from arrival of `loader/add_plugin_install_prompt`
/// through native Confirm/Cancel RPC completion (matches JS 30s service ceiling).
#[allow(dead_code)]
pub(in super::super) const INSTALL_PROMPT_DEADLINE: Duration = Duration::from_secs(30);
const INSTALL_PROMPT_QUEUE_CAPACITY: usize = 8;
const MAX_INSTALL_ORIGINS: usize = 8;
const MAX_SETTLED_INSTALL_IDS: usize = 64;
const MAX_LIFECYCLE_EPOCHS: usize = 64;
const MAX_RETIRED_IDS: usize = 64;
const MAX_IN_FLIGHT_CALLS: usize = 16;
const MAX_CONSECUTIVE_NONFATAL_TIMEOUTS: u8 = 3;
const AUTH_CIRCUIT_THRESHOLD: u8 = 2;
const AUTH_BURST_WINDOW: Duration = Duration::from_secs(60);
const AUTH_BACKOFF_ESCALATE_STEPS: usize = 8;
const NPU: &str = "Odin3 NPU Power";
static NEXT_SESSION_ID: AtomicU64 = AtomicU64::new(1);
static NEXT_INSTALL_ORIGIN_ID: AtomicU64 = AtomicU64::new(1);
static AUTH_RETRY_GUARD: std::sync::Mutex<AuthRetryGuard> =
    std::sync::Mutex::new(AuthRetryGuard::new());
/// Bounded drop-oldest ring buffer capacity for `decky.emit` bursts.
pub(in super::super) const EVENT_RING_CAPACITY: usize = 64;

/// Native-only, cumulative shape counters on this one WebSocket session.
/// They confer no ownership, ticket, or decision authority.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) struct InstallPromptObservation {
    pub total: u8,
    pub five_field_shape: u8,
    pub during_rpc: u8,
}

const INSTALL_OBSERVATION_CAP: u8 = 32;

impl InstallPromptObservation {
    pub(in super::super) fn capped(self) -> bool {
        self.total == INSTALL_OBSERVATION_CAP
    }

    // A sample is cumulative and bounded. Even a corrupt/reset counter must
    // never be represented as additional evidence or given a new sequence.
    pub(in super::super) fn follows(self, previous: Self) -> bool {
        let Some(delta) = self.total.checked_sub(previous.total) else { return false };
        self.total <= INSTALL_OBSERVATION_CAP
            && self.five_field_shape <= self.total
            && self.during_rpc <= self.total
            && self.five_field_shape.checked_sub(previous.five_field_shape).is_some_and(|n| n <= delta)
            && self.during_rpc.checked_sub(previous.during_rpc).is_some_and(|n| n <= delta)
    }
}

/// Decky Loader v3.3.1 `PluginInstallType` wire enum (`0=Install, 1=Reinstall, 2=Update`).
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum InstallType {
    Install,
    Reinstall,
    Update,
}

#[allow(dead_code)]
impl InstallType {
    pub(in super::super) fn from_wire(code: i64) -> Option<Self> {
        match code {
            0 => Some(Self::Install),
            1 => Some(Self::Reinstall),
            2 => Some(Self::Update),
            _ => None,
        }
    }

    pub(in super::super) fn wire_code(self) -> i64 {
        match self {
            Self::Install => 0,
            Self::Reinstall => 1,
            Self::Update => 2,
        }
    }
}

/// Native user decision for an active Decky Loader install prompt.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum InstallDecision {
    Confirm,
    Cancel,
}

#[allow(dead_code)]
impl InstallDecision {
    pub(in super::super) fn route(self) -> &'static str {
        match self {
            Self::Confirm => "utilities/confirm_plugin_install",
            Self::Cancel => "utilities/cancel_plugin_install",
        }
    }
}

#[derive(Default)]
struct TicketLease(Option<Weak<EventRing>>);

impl std::fmt::Debug for TicketLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TicketLease")
    }
}

impl PartialEq for TicketLease {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl Eq for TicketLease {}

/// Native-only, single-use (non-Clone, non-Deserialize) install prompt ticket
/// parsed from `loader/add_plugin_install_prompt` and bound to one live `Session`.
#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) struct InstallPromptTicket {
    session_id: u64,
    artifact: String,
    version: String,
    request_id: String,
    hash: String,
    install_type: InstallType,
    session_plugin: String,
    matches_session_plugin: bool,
    during_rpc: bool,
    origin_matched: bool,
    artifact_epoch: u64,
    received_at: Instant,
    deadline: Instant,
    lease: TicketLease,
}

impl Drop for InstallPromptTicket {
    fn drop(&mut self) {
        if let Some(ring) = self.lease.0.take().and_then(|weak| weak.upgrade()) {
            ring.release_dequeued_ticket(self.session_id, &self.request_id);
        }
    }
}

#[allow(dead_code)]
impl InstallPromptTicket {
    pub(in super::super) fn artifact(&self) -> &str {
        &self.artifact
    }

    pub(in super::super) fn version(&self) -> &str {
        &self.version
    }

    pub(in super::super) fn request_id(&self) -> &str {
        &self.request_id
    }

    pub(in super::super) fn hash(&self) -> &str {
        &self.hash
    }

    pub(in super::super) fn install_type(&self) -> InstallType {
        self.install_type
    }

    pub(in super::super) fn session_plugin(&self) -> &str {
        &self.session_plugin
    }

    pub(in super::super) fn matches_session_plugin(&self) -> bool {
        self.matches_session_plugin
    }

    pub(in super::super) fn during_rpc(&self) -> bool {
        self.during_rpc
    }

    pub(in super::super) fn origin_matched(&self) -> bool {
        self.origin_matched
    }

    pub(in super::super) fn deadline(&self) -> Instant {
        self.deadline
    }

    pub(in super::super) fn is_expired(&self, now: Instant) -> bool {
        now >= self.deadline
    }

    pub(in super::super) fn remaining(&self, now: Instant) -> Duration {
        self.deadline.saturating_duration_since(now)
    }

    #[cfg(test)]
    pub(in super::super) fn expire_for_test(&mut self) {
        self.deadline = self.received_at;
    }
}

/// Typed receipt for a native `confirm_plugin_install` / `cancel_plugin_install`
/// dispatch. A `null` reply from Decky Loader proves only RPC acknowledgement,
/// never completed installation or live backend health.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct InstallDecisionReceipt {
    pub decision: InstallDecision,
    pub artifact: String,
    pub version: String,
    pub request_id: String,
    pub rpc_ack_only: bool,
}

/// Native-validated install initiation request (`utilities/install_plugin`) that
/// binds a pending install origin to this `Session` before dispatching.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct InstallBeginRequest {
    pub artifact: String,
    pub version: String,
    pub download_url: String,
    pub hash: String,
    pub install_type: InstallType,
}

#[allow(dead_code)]
impl InstallBeginRequest {
    pub(in super::super) fn validate(&self) -> Result<(), Failure> {
        if self.artifact.is_empty()
            || self.artifact.len() > 128
            || !valid_label(&self.artifact)
            || super::super::grants::is_npu_plugin(&self.artifact)
            || HostSafetyPolicy::is_forbidden_write_path(&self.artifact)
        {
            return Err(Failure::Rejected);
        }
        if self.version.is_empty() || self.version.len() > 64 || !valid_label(&self.version) {
            return Err(Failure::Invalid);
        }
        if self.hash.len() > 128 || self.hash.chars().any(char::is_control) {
            return Err(Failure::Invalid);
        }
        let url = self.download_url.trim();
        let scheme_ok = url.starts_with("https://")
            || url.starts_with("http://127.0.0.1:")
            || url.starts_with("http://localhost:");
        if !scheme_ok
            || url.len() > 2048
            || url.chars().any(|c| c.is_control() || c.is_whitespace())
            || HostSafetyPolicy::is_forbidden_write_path(url)
        {
            return Err(Failure::Invalid);
        }
        Ok(())
    }
}

struct InstallOrigin {
    origin_id: u64,
    artifact: String,
    version: String,
    install_type: InstallType,
    expires_at: Instant,
}

#[allow(dead_code)]
struct InstallOriginGuard {
    events: Arc<EventRing>,
    origin_id: u64,
}

impl Drop for InstallOriginGuard {
    fn drop(&mut self) {
        self.events.remove_install_origin(self.origin_id);
    }
}

pub(super) fn valid_install_request_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id.bytes().all(|b| b.is_ascii_graphic())
}

pub(super) fn parse_install_prompt_fields(
    args: Option<&Value>,
) -> Option<(String, String, String, String, InstallType)> {
    let items = args?.as_array()?;
    if items.len() != 5 {
        return None;
    }
    let artifact = items[0].as_str()?;
    let version = items[1].as_str()?;
    let request_id = items[2].as_str()?;
    let hash = match &items[3] {
        Value::String(s) => s.as_str(),
        Value::Bool(false) | Value::Null => "",
        _ => return None,
    };
    let install_type = InstallType::from_wire(items[4].as_i64()?)?;
    if artifact.is_empty()
        || artifact.len() > 128
        || !valid_label(artifact)
        || super::super::grants::is_npu_plugin(artifact)
        || HostSafetyPolicy::is_forbidden_write_path(artifact)
    {
        return None;
    }
    if version.is_empty() || version.len() > 64 || !valid_label(version) {
        return None;
    }
    if !valid_install_request_id(request_id) {
        return None;
    }
    if hash.len() > 128 || hash.chars().any(char::is_control) {
        return None;
    }
    Some((
        artifact.to_owned(),
        version.to_owned(),
        request_id.to_owned(),
        hash.to_owned(),
        install_type,
    ))
}

struct EventRingState {
    queue: VecDeque<Event>,
    closed: bool,
    close_reason: Option<Failure>,
    dropped: u64,
    install_observation: Option<InstallPromptObservation>,
    install_observation_started: bool,
    install_prompts: VecDeque<InstallPromptTicket>,
    install_origins: VecDeque<InstallOrigin>,
    settled_install_ids: VecDeque<String>,
    plugin_lifecycle_epochs: BTreeMap<String, u64>,
    outstanding_install_tickets: usize,
}

fn record_settled_install_id(settled: &mut VecDeque<String>, request_id: &str) {
    if !valid_install_request_id(request_id) || settled.iter().any(|id| id == request_id) {
        return;
    }
    while settled.len() >= MAX_SETTLED_INSTALL_IDS {
        settled.pop_front();
    }
    settled.push_back(request_id.to_owned());
}

fn prune_expired_install_state_locked(state: &mut EventRingState, now: Instant) {
    state.install_origins.retain(|origin| origin.expires_at > now);
    let mut idx = 0;
    while idx < state.install_prompts.len() {
        if state.install_prompts[idx].is_expired(now) {
            if let Some(expired) = state.install_prompts.remove(idx) {
                record_settled_install_id(&mut state.settled_install_ids, &expired.request_id);
            }
        } else {
            idx += 1;
        }
    }
}

/// Bounded drop-oldest ring buffer for `loader/plugin_event` bursts.
/// Prevents bursty plugins (PowerTools, CSS Loader, Decky Recorder) from
/// overflowing a fixed channel and killing the Loader WebSocket session,
/// while preserving fail-closed revocation when the view closes.
/// Also holds the native-only install prompt queue, isolated from plugin JS events.
struct EventRing {
    session_id: u64,
    state: std::sync::Mutex<EventRingState>,
    notify: Notify,
    install_notify: Notify,
    closed_notify: Notify,
}

impl EventRing {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            session_id: NEXT_SESSION_ID.fetch_add(1, Ordering::Relaxed),
            state: std::sync::Mutex::new(EventRingState {
                queue: VecDeque::with_capacity(EVENT_RING_CAPACITY),
                closed: false,
                close_reason: None,
                dropped: 0,
                install_observation: None,
                install_observation_started: false,
                install_prompts: VecDeque::with_capacity(INSTALL_PROMPT_QUEUE_CAPACITY),
                install_origins: VecDeque::with_capacity(MAX_INSTALL_ORIGINS),
                settled_install_ids: VecDeque::with_capacity(MAX_SETTLED_INSTALL_IDS),
                plugin_lifecycle_epochs: BTreeMap::new(),
                outstanding_install_tickets: 0,
            }),
            notify: Notify::new(),
            install_notify: Notify::new(),
            closed_notify: Notify::new(),
        })
    }

    #[allow(dead_code)]
    fn record_install_origin(
        self: &Arc<Self>,
        req: &InstallBeginRequest,
        now: Instant,
    ) -> Result<InstallOriginGuard, Failure> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(state.close_reason.unwrap_or(Failure::Interrupted));
        }
        prune_expired_install_state_locked(&mut state, now);
        while state.install_origins.len() >= MAX_INSTALL_ORIGINS {
            state.install_origins.pop_front();
        }
        let origin_id = NEXT_INSTALL_ORIGIN_ID.fetch_add(1, Ordering::Relaxed);
        state.install_origins.push_back(InstallOrigin {
            origin_id,
            artifact: req.artifact.clone(),
            version: req.version.clone(),
            install_type: req.install_type,
            expires_at: now + INSTALL_PROMPT_DEADLINE,
        });
        drop(state);
        Ok(InstallOriginGuard {
            events: Arc::clone(self),
            origin_id,
        })
    }

    fn remove_install_origin(&self, origin_id: u64) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.install_origins.retain(|origin| origin.origin_id != origin_id);
    }

    fn release_dequeued_ticket(&self, ticket_session_id: u64, request_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if ticket_session_id != self.session_id {
            return;
        }
        state.outstanding_install_tickets = state.outstanding_install_tickets.saturating_sub(1);
        if !state.closed {
            record_settled_install_id(&mut state.settled_install_ids, request_id);
        }
    }

    fn next_install_expiry(&self) -> Option<Instant> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        let prompt_min = state.install_prompts.iter().map(|t| t.deadline).min();
        let origin_min = state.install_origins.iter().map(|o| o.expires_at).min();
        match (prompt_min, origin_min) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn prune_expired_install_state(&self, now: Instant) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.closed {
            prune_expired_install_state_locked(&mut state, now);
        }
    }

    fn evict_install_state_for_plugin(&self, plugin: &str, now: Instant) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        prune_expired_install_state_locked(&mut state, now);
        state.install_origins.retain(|origin| origin.artifact != plugin);
        let mut idx = 0;
        while idx < state.install_prompts.len() {
            if state.install_prompts[idx].artifact == plugin {
                if let Some(evicted) = state.install_prompts.remove(idx) {
                    record_settled_install_id(&mut state.settled_install_ids, &evicted.request_id);
                }
            } else {
                idx += 1;
            }
        }
        if !state.plugin_lifecycle_epochs.contains_key(plugin)
            && state.plugin_lifecycle_epochs.len() >= MAX_LIFECYCLE_EPOCHS
            && let Some(oldest_key) = state.plugin_lifecycle_epochs.keys().next().cloned()
        {
            state.plugin_lifecycle_epochs.remove(&oldest_key);
        }
        let epoch = state.plugin_lifecycle_epochs.entry(plugin.to_owned()).or_insert(0);
        *epoch = epoch.saturating_add(1);
    }

    fn enqueue_install_prompt(
        &self,
        args: Option<&Value>,
        session_plugin: &str,
        during_rpc: bool,
        now: Instant,
    ) {
        let Some((artifact, version, request_id, hash, install_type)) = parse_install_prompt_fields(args) else {
            return;
        };
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return;
        }
        // Expire stale queued prompts and origins before deduplication.
        prune_expired_install_state_locked(&mut state, now);
        if state.settled_install_ids.iter().any(|id| id == &request_id)
            || state.install_prompts.iter().any(|p| p.request_id == request_id)
        {
            return;
        }
        if state.install_prompts.len() >= INSTALL_PROMPT_QUEUE_CAPACITY {
            return;
        }
        let origin_matched = if let Some(pos) = state.install_origins.iter().position(|origin| {
            origin.artifact == artifact
                && origin.version == version
                && origin.install_type == install_type
        }) {
            state.install_origins.remove(pos);
            true
        } else {
            false
        };
        let artifact_epoch = state.plugin_lifecycle_epochs.get(&artifact).copied().unwrap_or(0);
        let matches_session_plugin = artifact == session_plugin;
        state.install_prompts.push_back(InstallPromptTicket {
            session_id: self.session_id,
            artifact,
            version,
            request_id,
            hash,
            install_type,
            session_plugin: session_plugin.to_owned(),
            matches_session_plugin,
            during_rpc,
            origin_matched,
            artifact_epoch,
            received_at: now,
            deadline: now + INSTALL_PROMPT_DEADLINE,
            lease: TicketLease::default(),
        });
        drop(state);
        self.install_notify.notify_one();
    }

    #[allow(dead_code)]
    fn try_recv_install_prompt(self: &Arc<Self>, now: Instant) -> Option<InstallPromptTicket> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return None;
        }
        prune_expired_install_state_locked(&mut state, now);
        let mut ticket = state.install_prompts.pop_front()?;
        ticket.lease = TicketLease(Some(Arc::downgrade(self)));
        state.outstanding_install_tickets = state.outstanding_install_tickets.saturating_add(1);
        Some(ticket)
    }

    #[allow(dead_code)]
    async fn recv_install_prompt(self: &Arc<Self>) -> Result<InstallPromptTicket, Failure> {
        loop {
            let notified = self.install_notify.notified();
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.closed {
                    return Err(state.close_reason.unwrap_or(Failure::Interrupted));
                }
                let now = Instant::now();
                prune_expired_install_state_locked(&mut state, now);
                if let Some(mut ticket) = state.install_prompts.pop_front() {
                    ticket.lease = TicketLease(Some(Arc::downgrade(self)));
                    state.outstanding_install_tickets = state.outstanding_install_tickets.saturating_add(1);
                    return Ok(ticket);
                }
            }
            notified.await;
        }
    }

    #[allow(dead_code)]
    fn claim_install_decision(
        &self,
        ticket: &InstallPromptTicket,
        now: Instant,
    ) -> Result<(), Failure> {
        if ticket.session_id != self.session_id || !valid_install_request_id(&ticket.request_id) {
            return Err(Failure::Rejected);
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(state.close_reason.unwrap_or(Failure::Interrupted));
        }
        prune_expired_install_state_locked(&mut state, now);
        if now >= ticket.deadline {
            record_settled_install_id(&mut state.settled_install_ids, &ticket.request_id);
            return Err(Failure::Timeout);
        }
        let current_epoch = state
            .plugin_lifecycle_epochs
            .get(&ticket.artifact)
            .copied()
            .unwrap_or(0);
        if ticket.artifact_epoch != current_epoch {
            record_settled_install_id(&mut state.settled_install_ids, &ticket.request_id);
            return Err(Failure::Unavailable);
        }
        if state.settled_install_ids.iter().any(|id| id == &ticket.request_id) {
            return Err(Failure::Rejected);
        }
        record_settled_install_id(&mut state.settled_install_ids, &ticket.request_id);
        Ok(())
    }

    fn arm_install_observation(&self) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed || state.install_observation_started {
            return false;
        }
        state.install_observation_started = true;
        state.install_observation = Some(InstallPromptObservation::default());
        true
    }

    // One lock consumes the snapshot and disables further capture. Never
    // restart this observer on a reused Session, even after a context change.
    fn retire_install_observation(&self) -> Option<InstallPromptObservation> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).install_observation.take()
    }

    fn observe_install_prompt(&self, args: Option<&Value>, active_rpc: bool) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(trace) = state.install_observation.as_mut() else { return };
        if trace.total >= INSTALL_OBSERVATION_CAP {
            return;
        }
        // Shape only: never retain argument content, IDs, name, hash or type value.
        let shape = args.and_then(Value::as_array).is_some_and(|v| {
            v.len() == 5 && v[..4].iter().all(Value::is_string) && v[4].is_i64()
        });
        trace.total += 1;
        trace.five_field_shape += u8::from(shape);
        trace.during_rpc += u8::from(active_rpc);
    }

    fn install_observation(&self) -> Option<InstallPromptObservation> {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).install_observation
    }

    fn push(&self, event: Event) -> Result<bool, Failure> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.closed {
            return Err(state.close_reason.unwrap_or(Failure::Interrupted));
        }
        let mut dropped_oldest = false;
        while state.queue.len() >= EVENT_RING_CAPACITY {
            state.queue.pop_front();
            state.dropped = state.dropped.saturating_add(1);
            dropped_oldest = true;
        }
        state.queue.push_back(event);
        drop(state);
        self.notify.notify_one();
        Ok(dropped_oldest)
    }

    async fn recv(&self) -> Result<Event, Failure> {
        loop {
            let notified = self.notify.notified();
            {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if state.closed {
                    return Err(state.close_reason.unwrap_or(Failure::Interrupted));
                }
                if let Some(event) = state.queue.pop_front() {
                    return Ok(event);
                }
            }
            notified.await;
        }
    }

    fn close(&self) {
        self.close_with(Failure::Interrupted);
    }

    fn close_with(&self, reason: Failure) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if !state.closed {
            state.closed = true;
            state.close_reason = Some(reason);
        }
        state.queue.clear();
        state.install_observation = None;
        state.install_prompts.clear();
        state.install_origins.clear();
        state.settled_install_ids.clear();
        state.plugin_lifecycle_epochs.clear();
        drop(state);
        self.notify.notify_waiters();
        self.install_notify.notify_waiters();
        self.closed_notify.notify_waiters();
    }

    async fn closed(&self) {
        loop {
            let notified = self.closed_notify.notified();
            if self.state.lock().unwrap_or_else(|e| e.into_inner()).closed {
                return;
            }
            notified.await;
        }
    }

    #[cfg(test)]
    fn dropped_count(&self) -> u64 {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).dropped
    }

    #[cfg(test)]
    fn install_counts(&self) -> (usize, usize, usize, usize, bool) {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (
            state.install_prompts.len(),
            state.install_origins.len(),
            state.outstanding_install_tickets,
            state.settled_install_ids.len(),
            state.closed,
        )
    }
}

/// Maximum serialized byte size for reviewable RPC arguments (64 KiB).
/// Replaces the legacy 512-char hard rejection while keeping previews bounded.
pub(in super::super) const MAX_REVIEWABLE_ARGS_BYTES: usize = 64 * 1024;
pub(in super::super) const REVIEW_PREVIEW_CHARS: usize = 512;

/// Single consolidated host safety policy for Decky plugin RPCs and host paths.
///
/// Enforces the Stage 2 safety redlines without global `npu` substring bans or
/// blanket per-plugin RPC blocks:
/// - The exact audited NPU status query is read-only. Known NPU/Vela
///   control shapes require native per-request review; executing them also
///   requires a verified native writer. Generic RPC never performs the write.
/// - Benign Vela status/update methods retain the regular plugin policy.
/// - Steam VDF files (`localconfig.vdf`, `sharedconfig.vdf`, `config.vdf`,
///   `shortcuts.vdf`) are strictly read-only.
/// - Wine Cellar, Vela, LSFG, Clash, Armada Control/Store/Emulation, Tech
///   Collections, and any third-party Decky v3 plugin operate uniformly.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in super::super) struct HostSafetyPolicy;

// Loader 3.3.1 install broadcasts do not bind to an authenticated
// initiating request or owner. Neither begin nor either decision is
// available through generic DeckyBackend.call, even in non-strict mode.
const UNBOUND_INSTALL_ROUTES: [&str; 4] = [
    "utilities/install_plugin",
    "utilities/install_plugins",
    "utilities/confirm_plugin_install",
    "utilities/cancel_plugin_install",
];

pub(in super::super) fn is_unbound_install_route(route: &str) -> bool {
    UNBOUND_INSTALL_ROUTES.contains(&route.trim())
}

pub(super) fn validate_allowlisted_backend_route(route: &str, args: &[Value]) -> Result<(), Failure> {
    if !matches!(
        route,
        "loader/get_plugins"
            | "utilities/get_user_info"
            | "loader/reload_plugin"
    ) {
        return Err(Failure::Rejected);
    }
    if args.len() > 8 || HostSafetyPolicy::has_forbidden_npu_path_arg(args) {
        return Err(Failure::Rejected);
    }
    if route == "loader/reload_plugin"
        && args
            .first()
            .and_then(Value::as_str)
            .is_some_and(super::super::grants::is_npu_plugin)
    {
        return Err(Failure::Rejected);
    }
    Ok(())
}

impl HostSafetyPolicy {
    // Native Decky operations belong to a local session, not an SSH shell or
    // isolated diagnostic run. The data itself (SSH peer/TTY) is never logged.
    pub(in super::super) fn local_surface() -> bool {
        let remote = ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"].iter().any(|key| {
            std::env::var_os(key).is_some_and(|value| !value.is_empty())
        });
        Self::local_surface_flags(remote, std::env::var("AURORA_ISOLATED_PROBE").as_deref() == Ok("1"))
    }

    fn local_surface_flags(remote: bool, isolated: bool) -> bool { !remote && !isolated }

    pub(in super::super) const NPU_PLUGIN: &'static str = NPU;
    pub(in super::super) const NPU_AUDITED_VERSION: &'static str = "0.1.1";
    pub(in super::super) const NPU_ALLOWED_METHOD: &'static str = "get_npu_status";
    const NPU_FORBIDDEN_WRITE_METHODS: &'static [&'static str] = &[
        "set_npu_power_mode",
        "set_npu_profile",
        "set_vela_service_enabled",
    ];
    const FORBIDDEN_WRITE_PATH_PREFIXES: &'static [&'static str] = &["/run/vela-npu/power"];
    const FORBIDDEN_STEAM_VDF_NAMES: &'static [&'static str] = &[
        "localconfig.vdf",
        "sharedconfig.vdf",
        "config.vdf",
        "shortcuts.vdf",
    ];
    const SENSITIVE_METHOD_TOKENS: &'static [&'static str] = &[
        "uninstall",
        "delete",
        "remove",
        "reset",
        "wipe",
        "format",
        "reboot",
        "shutdown",
        "restart",
        "kill",
        "terminate",
        "exec",
        "shell",
        "command",
    ];

    pub(in super::super) fn valid_method_name(method: &str) -> bool {
        method.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && method.len() <= 96
            && method.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
    }

    pub(in super::super) fn is_npu_plugin(plugin_name: &str) -> bool {
        plugin_name == Self::NPU_PLUGIN
    }

    /// Shape classification only. Neither this nor session trust grants file access.
    pub(in super::super) fn is_audited_npu_write(plugin_name: &str, method: &str, args: &serde_json::Value) -> bool {
        args.as_array().is_some_and(|args| NpuChange::from_rpc(plugin_name, method, args).is_some())
    }

    pub(in super::super) fn is_session_trust_eligible(plugin_name: &str, method: &str, args: &serde_json::Value) -> bool {
        use crate::bigpicture::system::process_guard::{ProcessContext, is_protected_termination_rpc};
        let Some(values) = args.as_array() else { return false };
        displayable(plugin_name)
            && !Self::is_npu_plugin(plugin_name) && !super::super::grants::is_npu_plugin(plugin_name)
            && !Self::is_sensitive_method(method) && !Self::is_non_readonly_getter(plugin_name, method)
            && !Self::reserved_npu_method(method)
            && !Self::has_forbidden_npu_path_arg(values)
            && !super::super::redaction::is_outbound_report_method(method)
            && !super::super::redaction::is_update_or_upgrade_method(method)
            && is_protected_termination_rpc(method, values, &ProcessContext::current(None)).is_none()
            && !Self::is_audited_npu_write(plugin_name, method, args)
            && format_reviewable_args(values).is_some()
    }

    /// True if writing to `path` would violate a host safety redline
    /// (`/run/vela-npu/power/` or Steam VDF files).
    pub(in super::super) fn is_forbidden_write_path(path: &str) -> bool {
        let normalized = path.replace('\\', "/").to_ascii_lowercase();
        if Self::names_native_endpoint(&normalized) { return true; }
        if Self::FORBIDDEN_WRITE_PATH_PREFIXES
            .iter()
            .any(|prefix| normalized == *prefix || normalized.starts_with(&format!("{prefix}/")))
        {
            return true;
        }
        let file_name = normalized.rsplit('/').next().unwrap_or("");
        Self::FORBIDDEN_STEAM_VDF_NAMES.contains(&file_name)
    }

    // A generic path-bearing RPC must not impersonate a typed native request.
    // Include both XDG suffixes; legitimate mode/profile payloads contain no paths.
    fn names_native_endpoint(normalized: &str) -> bool {
        normalized.contains("/vela-npu/diag/power_mode")
            || normalized.contains("/vela-npu/power_mode")
            || normalized.contains("/odin3-npu-governor/config.bin")
            || (normalized.contains("..") && (normalized.contains("/vela-npu/") || normalized.contains("/odin3-npu-governor/")))
    }

    /// True if any string argument recursively references a forbidden NPU power
    /// control path (`/run/vela-npu/power`).
    pub(in super::super) fn has_forbidden_npu_path_arg(args: &[Value]) -> bool {
        fn protected(text: &str) -> bool {
            let s = text.replace('\\', "/").to_ascii_lowercase();
            HostSafetyPolicy::names_native_endpoint(&s)
                || HostSafetyPolicy::FORBIDDEN_WRITE_PATH_PREFIXES.iter().any(|prefix| s.contains(prefix))
                || (s.contains("/run/vela-npu/") && s.split('/').any(|part| part == ".."))
        }
        fn walk(v: &Value, depth: usize) -> bool {
            if depth == 0 {
                // A subtree outside the review budget cannot be proven safe.
                return true;
            }
            match v {
                Value::String(s) => protected(s),
                Value::Array(items) => items.iter().any(|item| walk(item, depth - 1)),
                Value::Object(map) => map.iter().any(|(key, val)| protected(key) || walk(val, depth - 1)),
                _ => false,
            }
        }
        args.iter().any(|arg| walk(arg, 16))
    }

    /// The typed NPU control family. A generic RPC route must not reach it;
    /// only the dedicated typed handler (`call_npu`) may. This is a shape
    /// classification, never a grant: callers pair it with
    /// `has_forbidden_npu_path_arg` and the typed parser.
    pub(in super::super) fn reserved_npu_method(method: &str) -> bool {
        if Self::NPU_FORBIDDEN_WRITE_METHODS.iter().any(|forbidden| {
            forbidden.bytes().filter(|&b| b != b'_')
                .eq(method.bytes().filter(|&b| b != b'_').map(|b| b.to_ascii_lowercase()))
        }) {
            return true;
        }
        // An unknown setter in the control family must not fall through to
        // ordinary plugin RPC. Status/update polls and unrelated Vela features
        // are not classified as power settings by a global "npu" substring.
        let bytes = method.as_bytes();
        if !bytes.windows(3).any(|w| w.eq_ignore_ascii_case(b"npu"))
            && !bytes.windows(4).any(|w| w.eq_ignore_ascii_case(b"vela"))
        {
            return false;
        }
        let words = Self::action_words(method);
        let has = |expected: &[&str]| words.iter().any(|word| expected.contains(&word.as_str()));
        has(&["set", "write", "apply", "change", "configure", "toggle", "enable", "disable", "start", "stop"])
            && ((has(&["npu"]) && has(&["power", "profile", "preset", "voltage", "clock", "corner", "governor"]))
                || (has(&["vela"]) && has(&["service"])))
    }

    /// This is hardware-control availability, not permission to use other Vela RPCs.
    /// A writer may only be registered together with its native review/runtime integration.
    pub(in super::super) fn npu_writer_available() -> bool {
        registered_npu_writer().is_some()
    }

    // Split RPC identifiers, including stopSSHService and switchToDesktop.
    // These tokens only narrow access; they never authorize a getter.
    fn action_words(method: &str) -> Vec<String> {
        let bytes = method.as_bytes();
        let mut words = Vec::new();
        let mut word = String::new();
        for (i, &ch) in bytes.iter().enumerate() {
            let upper_boundary = ch.is_ascii_uppercase() && i > 0
                && (bytes[i - 1].is_ascii_lowercase()
                    || bytes[i - 1].is_ascii_uppercase()
                        && bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase));
            if (!ch.is_ascii_alphanumeric() || upper_boundary) && !word.is_empty() {
                words.push(std::mem::take(&mut word));
            }
            if ch.is_ascii_alphanumeric() {
                word.push(char::from(ch.to_ascii_lowercase()));
            }
        }
        if !word.is_empty() {
            words.push(word);
        }
        words
    }

    /// Some toggle/set operations can stop SSH even though the method is not
    /// literally called stop. Warn conservatively; do not probe peers or
    /// assume there is or is not a live connection.
    pub(in super::super) fn is_stop_ssh(method: &str) -> bool {
        let words = Self::action_words(method);
        Self::may_stop_ssh(&words)
    }

    fn may_stop_ssh(words: &[String]) -> bool {
        words.iter().any(|w| matches!(w.as_str(), "ssh" | "sshd"))
            && words.iter().any(|w| matches!(w.as_str(),
                "stop" | "disable" | "off" | "set" | "toggle" | "restart" | "kill" | "shutdown"))
    }

    /// These operations cannot be replayed from a remembered approval,
    /// trusted session or native read table. The individual review is fresh.
    pub(in super::super) fn is_sensitive_method(method: &str) -> bool {
        if !Self::valid_method_name(method)
            || Self::reserved_npu_method(method)
            || super::super::redaction::is_outbound_report_method(method)
            || super::super::redaction::is_update_or_upgrade_method(method)
        {
            return true;
        }
        let words = Self::action_words(method);
        let has = |expected: &[&str]| words.iter().any(|w| expected.contains(&w.as_str()));
        has(Self::SENSITIVE_METHOD_TOKENS)
            || has(&["root", "sudo", "poweroff"])
            || (has(&["desktop"]) && has(&["switch", "return", "enter", "launch", "start", "go"]))
            || (has(&["cache", "caches"]) && has(&["clear", "purge", "clean", "flush"]))
            || (has(&["external"]) && has(&["update", "updates", "upgrade", "upgrades"]))
            || (has(&["service", "services"]) && has(&["set", "stop", "disable", "toggle"]))
            || Self::may_stop_ssh(&words)
    }

    /// Base per-call access decision (before session trust or reviewed reads).
    pub(in super::super) fn base_access(plugin_name: &str, method: &str, args: &[Value]) -> Access {
        if !Self::valid_method_name(method) {
            return Access::Denied;
        }
        if Self::reserved_npu_method(method) {
            // Classify the shape for native review only. This is not authority
            // to dispatch; the session pins version/API and requires a writer.
            return if NpuChange::from_rpc(plugin_name, method, args).is_some() {
                Access::Confirm
            } else {
                Access::Denied
            };
        }
        if Self::is_npu_plugin(plugin_name) {
            return if method == Self::NPU_ALLOWED_METHOD && args.is_empty() {
                Access::ReadOnly
            } else {
                Access::Denied
            };
        }
        // Reserved identities are never downgraded to ordinary plugins.
        if super::super::grants::is_npu_plugin(plugin_name) || Self::has_forbidden_npu_path_arg(args) {
            return Access::Denied;
        }
        Access::Confirm
    }

    /// A view-wide boolean carries neither an owner, a verified content
    /// fingerprint, nor the exact reviewed method and arguments. It cannot
    /// authorize a call. Native scoped replay goes through SessionGrants.
    pub(in super::super) fn session_access(
        plugin_name: &str,
        method: &str,
        args: &[Value],
        _session_trusted: bool,
    ) -> Access {
        Self::base_access(plugin_name, method, args)
    }

    fn is_vela_npu_update_status(plugin_name: &str, method: &str) -> bool {
        plugin_name == "Vela" && matches!(method, "npu_update_status" | "get_npu_update_status")
    }

    /// Per-call native confirmation is still available. Never treat these as
    /// silent reads, even when a reviewed-reads table contains their names.
    /// Armada 0.1.0 builds its initial snapshot through system helpers and
    /// privileged IPC outside the bundle fingerprint; empty args are not an
    /// attestation that those components only read.
    pub(in super::super) fn is_non_readonly_getter(plugin_name: &str, method: &str) -> bool {
        // Vela 0.25.1 status(false), including the default, can invoke an
        // external privileged readiness helper. It is not a cache-only read;
        // the alternate getter spelling has no independently reviewed backend.
        Self::is_vela_npu_update_status(plugin_name, method) || matches!(
            (plugin_name, method),
            ("LSFG-VK + SGSR", "get_panel_state") | ("Armada Control", "get_initial_config")
        )
    }
}

/// Format RPC arguments for native review with a 64 KiB cap (replacing the
/// legacy 512-char hard rejection). Bidi and zero-width characters are still
/// rejected; payloads longer than 512 chars are truncated cleanly with their
/// exact byte length appended.
pub(in super::super) fn format_reviewable_args(args: &[Value]) -> Option<String> {
    let text = serde_json::to_string(args).ok()?;
    if text.len() > MAX_REVIEWABLE_ARGS_BYTES
        || text.chars().any(|c| {
            matches!(
                c,
                '\u{061c}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
            )
        })
    {
        return None;
    }
    if text.chars().count() <= REVIEW_PREVIEW_CHARS {
        return Some(text);
    }
    let preview: String = text.chars().take(REVIEW_PREVIEW_CHARS).collect();
    Some(format!("{preview}... ({} bytes)", text.len()))
}

/// Passive local installation facts observed without network, process, or
/// socket side-effect probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) struct LocalPresence {
    pub loader_installed: bool,
    pub plugins_dir_present: bool,
}

impl LocalPresence {
    #[cfg(test)]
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
    #[cfg(test)]
    pub(in super::super) const fn may_connect(self) -> bool {
        !matches!(self, Self::OfficialSteamRunning | Self::NotInstalled)
    }

    #[cfg(test)]
    pub(in super::super) const fn is_transient(self) -> bool {
        matches!(
            self,
            Self::Stopped | Self::Unreachable | Self::Busy | Self::Timeout | Self::Disconnected
        )
    }

    #[cfg(test)]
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
#[cfg(test)]
pub(in super::super) fn format_loader_error(failure: Failure, detail: Option<&str>) -> String {
    match detail {
        Some(raw) if !raw.trim().is_empty() => format!(
            "decky_loader failure={failure:?} detail={}",
            super::super::redaction::redact_log_text(raw)
        ),
        _ => format!("decky_loader failure={failure:?}"),
    }
}

/// Guards against authentication / handshake retry loops across plugin
/// reload, disable -> enable, and list refresh transitions.
///
/// - Preserves `Failure::Auth` / `Failure::NotDeckyService` during cooldown
///   instead of masking them as auto-recoverable `Failure::Busy` (which would
///   otherwise re-trigger `DisconnectRecovery` automatic retries).
/// - Escalates consecutive auth/handshake rejections within `AUTH_BURST_WINDOW`
///   directly to full `BACKOFF_MAX` cooldown while still allowing an explicit
///   manual `reset_connect_backoff()` to clear the circuit immediately.
#[derive(Clone, Copy, Debug)]
pub(super) struct AuthRetryGuard {
    last_auth_failure: Option<Failure>,
    consecutive_auth_failures: u8,
    last_auth_at: Option<StdInstant>,
    circuit_open_until: Option<StdInstant>,
}

impl AuthRetryGuard {
    pub(super) const fn new() -> Self {
        Self {
            last_auth_failure: None,
            consecutive_auth_failures: 0,
            last_auth_at: None,
            circuit_open_until: None,
        }
    }

    pub(super) const fn is_auth_failure(failure: Failure) -> bool {
        matches!(failure, Failure::Auth | Failure::NotDeckyService)
    }

    pub(super) fn check(
        &mut self,
        backoff_check: Result<(), Failure>,
        now: StdInstant,
    ) -> Result<(), Failure> {
        match backoff_check {
            Err(Failure::Steam) => Err(Failure::Steam),
            Err(Failure::Busy) => {
                if let Some(auth_err) = self.last_auth_failure {
                    Err(auth_err)
                } else {
                    Err(Failure::Busy)
                }
            }
            Err(other) => Err(other),
            Ok(()) => {
                // If shared connect backoff was cleared before our recorded
                // cooldown expired, an explicit manual reset occurred.
                if self.circuit_open_until.is_some_and(|until| now < until) {
                    self.reset();
                } else {
                    self.circuit_open_until = None;
                    if self
                        .last_auth_at
                        .is_some_and(|prev| now.saturating_duration_since(prev) > AUTH_BURST_WINDOW)
                    {
                        self.reset();
                    }
                }
                Ok(())
            }
        }
    }

    /// Updates auth-loop state and returns the number of `record_connect_outcome`
    /// steps to apply to the shared `CONNECT_BACKOFF`.
    pub(super) fn record_outcome(
        &mut self,
        result: Result<(), Failure>,
        cancelled: bool,
        now: StdInstant,
    ) -> usize {
        match result {
            Ok(()) => {
                self.reset();
                1
            }
            Err(_) if cancelled => 0,
            Err(failure) if Self::is_auth_failure(failure) => {
                if self
                    .last_auth_at
                    .is_some_and(|prev| now.saturating_duration_since(prev) > AUTH_BURST_WINDOW)
                {
                    self.consecutive_auth_failures = 0;
                }
                self.consecutive_auth_failures = self.consecutive_auth_failures.saturating_add(1);
                self.last_auth_failure = Some(failure);
                self.last_auth_at = Some(now);
                if self.consecutive_auth_failures >= AUTH_CIRCUIT_THRESHOLD {
                    self.circuit_open_until = now.checked_add(super::BACKOFF_MAX);
                    AUTH_BACKOFF_ESCALATE_STEPS
                } else {
                    self.circuit_open_until = now.checked_add(super::BACKOFF_BASE);
                    1
                }
            }
            Err(failure) => {
                // Non-auth outcomes clear the auth label so transient Busy/Timeout
                // or plugin-level Unavailable errors are never misreported as Auth.
                if !super::ReconnectBackoff::should_backoff(failure) {
                    self.reset();
                } else {
                    self.last_auth_failure = None;
                    self.circuit_open_until = None;
                }
                1
            }
        }
    }

    pub(super) fn reset(&mut self) {
        self.last_auth_failure = None;
        self.consecutive_auth_failures = 0;
        self.last_auth_at = None;
        self.circuit_open_until = None;
    }

    #[cfg(test)]
    pub(super) const fn consecutive_auth_failures(&self) -> u8 {
        self.consecutive_auth_failures
    }

    #[cfg(test)]
    pub(super) const fn is_circuit_tripped(&self) -> bool {
        self.consecutive_auth_failures >= AUTH_CIRCUIT_THRESHOLD
    }
}

pub(in super::super) fn check_guarded_connect_backoff(now: StdInstant) -> Result<(), Failure> {
    let backoff = check_connect_backoff(now);
    let mut guard = AUTH_RETRY_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    guard.check(backoff, now)
}

pub(super) fn reset_auth_retry_guard() {
    let mut guard = AUTH_RETRY_GUARD.lock().unwrap_or_else(|e| e.into_inner());
    guard.reset();
}

#[cfg(test)]
pub(super) fn auth_retry_guard_failures_for_test() -> u8 {
    AUTH_RETRY_GUARD
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .consecutive_auth_failures()
}

pub(in super::super) fn record_guarded_connect_outcome<T>(
    result: &Result<T, Failure>,
    cancelled: bool,
    now: StdInstant,
) {
    let unit = result.as_ref().map(|_| ()).map_err(|&e| e);
    let steps = {
        let mut guard = AUTH_RETRY_GUARD.lock().unwrap_or_else(|e| e.into_inner());
        guard.record_outcome(unit, cancelled, now)
    };
    if steps == 0 {
        return;
    }
    match unit {
        Ok(()) => record_connect_outcome(&Ok(()), false, now),
        Err(failure) => {
            for _ in 0..steps {
                record_connect_outcome::<()>(&Err(failure), false, now);
            }
        }
    }
}

fn check_open_backoff(now: StdInstant) -> Result<(), Failure> {
    check_guarded_connect_backoff(now)
}

fn finish_open_attempt<T>(result: Result<T, Failure>, view_closed: bool, now: StdInstant) -> Result<T, Failure> {
    // The opening may have completed in the same scheduling turn as retirement.
    // Never publish, or reset shared recovery from, a retired view's outcome.
    if view_closed {
        return Err(Failure::Interrupted);
    }
    record_guarded_connect_outcome(&result, false, now);
    result
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Access {
    ReadOnly,
    Confirm,
    Denied,
    /// Default (non-strict) product policy: a local plugin view authenticated
    /// through the host document-token bridge may call every Loader method
    /// without per-request review. Never produced for fixture/preview/public
    /// documents or when `AURORA_DECKY_STRICT_CONSENT` selects strict mode.
    Allow,
}

/// Created only by the trusted host. Bind the confirmation to this page,
/// method and exact arguments. Never deserialize it from a plugin message.
pub(in super::super) enum Approval {
    Automatic,
    LocalRead(BoundLocalRead),
    /// One single-use, capability-scoped local plugin action minted by the
    /// native host for this exact view generation and game context.
    LocalAction(BoundLocalAction),
    Confirmed(u64),
    /// Only a fresh native decision for this exact immutable request, never a saved grant.
    ExplicitConfirm(u64),
    /// Default (non-strict) full local allow for this exact local plugin view.
    /// The host only creates it through the document-token bridge gate.
    Allow,
}

/// Binds the native policy proof to this exact verified Loader session.
pub(in super::super) struct BoundLocalRead {
    identity: Arc<Identity>,
    permit: LocalReadPermit,
}

/// Binds a native single-use action permit to this exact verified session.
pub(in super::super) struct BoundLocalAction {
    identity: Arc<Identity>,
    permit: Arc<LocalActionPermit>,
}

#[derive(serde::Serialize)]
pub(in super::super) struct Event {
    pub name: String,
    pub args: Vec<Value>,
}

struct Identity {
    name: String,
    version: String,
    api_version: u32,
    root: bool,
}

impl Identity {
    fn from_plugin(plugin: &Plugin, strict_consent: bool) -> Result<Self, Failure> {
        if !displayable(&plugin.name) {
            return Err(Failure::Invalid);
        }
        // Only the audited display identity is eligible for the read-only NPU
        // session in strict mode; reserved NPU aliases are never treated as
        // generic plugins there. The default local policy has no name gate.
        if strict_consent
            && super::super::grants::is_npu_plugin(&plugin.name)
            && !HostSafetyPolicy::is_npu_plugin(&plugin.name)
        {
            return Err(Failure::Rejected);
        }
        if matches!(plugin.status, Status::Disabled | Status::Missing) {
            return Err(Failure::Unavailable);
        }
        // Accept modern (API 1, 2 & default-mode 3) and legacy (API 0) backend manifests.
        // Strict consent rejects API 3 (matching decky.rs::ready_for) and pins
        // Odin3 NPU Power to audited API 1 / version 0.1.1.
        let version = plugin.version.as_deref().filter(|v| displayable(v)).ok_or(Failure::Version)?;
        let Some(api_version @ (0 | 1 | 2 | 3)) = plugin.api_version else {
            return Err(Failure::Version);
        };
        if (strict_consent && api_version == 3)
            || (strict_consent
                && HostSafetyPolicy::is_npu_plugin(&plugin.name)
                && (api_version != 1 || version != HostSafetyPolicy::NPU_AUDITED_VERSION))
            || plugin.loaded_version.as_deref().is_some_and(|loaded| loaded != version)
        {
            return Err(Failure::Version);
        }
        Ok(Self {
            name: plugin.name.clone(),
            version: version.to_owned(),
            api_version,
            root: plugin.root,
        })
    }

    fn access(&self, method: &str, args: &[Value]) -> Access {
        if HostSafetyPolicy::reserved_npu_method(method) && NpuChange::parse(self, method, args).is_none() {
            return Access::Denied;
        }
        HostSafetyPolicy::base_access(&self.name, method, args)
    }

    fn verify(&self, result: Value) -> Result<(), Failure> {
        let load_type_ok = result.as_array().is_some_and(|list| {
            list.iter().any(|p| {
                p["name"] == self.name
                    && if self.api_version == 0 {
                        p["load_type"] == 0 || p["load_type"] == 1
                    } else if matches!(self.api_version, 2 | 3) {
                        p["load_type"] == 1 || p["load_type"] == 2
                    } else {
                        p["load_type"] == 1
                    }
            })
        });
        let plugins = decode_inventory(result)?;
        let plugin = plugins
            .iter()
            .find(|p| p.name == self.name && !p.disabled)
            .ok_or(Failure::Unavailable)?;
        if !load_type_ok || plugin.version.as_deref() != Some(&self.version) {
            return Err(Failure::Version);
        }
        Ok(())
    }
}

// These are the plugin RPC shapes, not a device filesystem ABI. No path,
// descriptor, arbitrary string or unrecognised key can reach a native writer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NpuChange {
    Profile { preset: &'static str, core: Option<u8>, bus: Option<u8>, sleep: Option<bool>, power: Option<u8> },
    Service(bool),
    Mode { mode: &'static str, auto_eco: Option<bool> },
}

impl NpuChange {
    fn parse(identity: &Identity, method: &str, args: &[Value]) -> Option<Self> {
        if identity.api_version != 1 || !matches!((identity.name.as_str(), identity.version.as_str()),
            (NPU, HostSafetyPolicy::NPU_AUDITED_VERSION) | ("Vela", "0.25.1"))
        {
            return None;
        }
        Self::from_rpc(&identity.name, method, args)
    }

    /// Only these presets have a deterministic UPNO readback contract in pinned
    /// 0.1.1 without trusting renderer-supplied options.
    /// `auto` (`preset_id = 3`, `mode = 2`, `power_mode = 0x01`, `sleep_disable = 0`)
    /// preserves the user's configured `core_max`/`bus_max` corners (`0x10..=0xA0`),
    /// encoded as `0` sentinels here and range-checked by the native observer.
    fn observable_fixed_profile(&self) -> Option<[u32; 5]> {
        let Self::Profile {preset, core: None, bus: None, sleep: None, power: None} = *self else {
            return None;
        };
        // [preset_id, core_max, bus_max, power_mode, sleep_disable], from build_fields.
        match preset {
            "eco" => Some([0, 0x50, 0x40, 0x08, 0]),
            "saver" => Some([1, 0x70, 0x60, 0x04, 0]),
            "balanced" => Some([2, 0x80, 0x70, 0x01, 0]),
            "auto" => Some([3, 0, 0, 0x01, 0]),
            _ => None,
        }
    }

    /// Rebuild Odin arguments only from the typed value; never forward renderer JSON.
    /// This describes the requested operation, not a capability to execute it.
    fn canonical_loader_args(&self) -> Option<(&'static str, Vec<Value>)> {
        match *self {
            Self::Profile { preset, core, bus, sleep, power } => {
                let mut opts = serde_json::Map::new();
                if let Some(x) = core { opts.insert("core_max".into(), Value::from(x)); }
                if let Some(x) = bus { opts.insert("bus_max".into(), Value::from(x)); }
                if let Some(x) = sleep { opts.insert("sleep_enable".into(), Value::from(x)); }
                if let Some(x) = power { opts.insert("power_mode".into(), Value::from(x)); }
                let mut args = vec![Value::from(preset)];
                if !opts.is_empty() { args.push(Value::Object(opts)); }
                Some(("set_npu_profile", args))
            }
            Self::Service(enabled) => Some(("set_vela_service_enabled", vec![Value::Bool(enabled)])),
            Self::Mode { .. } => None, // Vela uses its fixed native endpoint.
        }
    }

    fn from_rpc(name: &str, method: &str, args: &[Value]) -> Option<Self> {
        fn token(v: &Value, allowed: &[&'static str]) -> Option<&'static str> {
            let value = v.as_str()?;
            allowed.iter().copied().find(|&x| x == value)
        }
        match (name, method, args) {
            (NPU, "set_npu_profile", [preset] | [preset, _]) => {
                const PRESETS: [&str;8] = ["eco", "saver", "balanced", "auto", "high", "max", "custom", "passthrough"];
                let preset = if let Some(id) = preset.as_u64() { *PRESETS.get(usize::try_from(id).ok()?)? }
                    else { token(preset, &PRESETS)? };
                let (mut core, mut bus, mut sleep, mut power) = (None, None, None, None);
                if let Some(opts) = args.get(1).filter(|v| !v.is_null()) {
                    for (key, val) in opts.as_object()? {
                        if !matches!(preset, "custom" | "auto") { return None; }
                        match key.as_str() {
                            "core_max" => {
                                let n = u8::try_from(val.as_u64()?).ok()?;
                                if !(0x10..=0xA0).contains(&n) || ![16, 64, 96, 128, 144, 160].contains(&n) { return None; }
                                core = Some(n);
                            }
                            "bus_max" => {
                                let n = u8::try_from(val.as_u64()?).ok()?;
                                if !(0x10..=0xA0).contains(&n) || ![16, 64, 96, 128, 160].contains(&n) { return None; }
                                bus = Some(n);
                            }
                            "power_mode" => {
                                const MASK: u8 = 0x01 | 0x04 | 0x08 | 0x10;
                                let n = u8::try_from(val.as_u64()?).ok()?;
                                if n == 0 || n & !MASK != 0 { return None; }
                                power = Some(n);
                            }
                            "sleep_enable" => sleep = Some(val.as_bool()?),
                            _ => return None,
                        }
                    }
                }
                Some(Self::Profile { preset, core, bus, sleep, power })
            }
            (NPU, "set_vela_service_enabled", [flag]) => {
                Some(Self::Service(flag.as_bool()?))
            }
            ("Vela", "set_npu_power_mode", [mode] | [mode, _]) => {
                let mode = if mode.as_str() == Some("performance") { "perf" } else { token(mode, &["auto", "eco", "perf"])? };
                let auto_eco = match args.get(1) {
                    None | Some(Value::Null) => None,
                    Some(flag) => Some(flag.as_bool()?),
                };
                Some(Self::Mode { mode, auto_eco })
            }
            _ => None,
        }
    }
}

/// Only the native host can install a writer. An adapter must bind the live
/// owner, exact content identity and privilege level; an RPC name/version alone
/// is not provenance. Its write must use a fixed-target, no-follow operation
/// and attest again at the mutation boundary. Never use a generic Loader RPC.
struct NpuWriter {
    attest: fn(&Identity, NpuChange) -> bool,
    write: fn(&Identity, NpuChange) -> Result<Value, Failure>,
}

type NativeNpuAdapter = (
    fn(&str) -> Result<(), std::io::ErrorKind>,
    fn() -> Result<[u8; 128], std::io::ErrorKind>,
    fn(&[u8; 128], Option<&[u8; 128]>, [u32; 5]) -> Result<(), std::io::ErrorKind>,
);

/// The standalone memory-only host checker has no board adapter. The full
/// product provides an inherent board binding in system/armada_power.rs.
/// This fallback never probes the host, regardless of the checker's architecture.
// Only the board product has an inherent adapter that shadows this fallback.
#[cfg_attr(all(target_os = "linux", target_arch = "aarch64", not(test)), allow(dead_code))]
trait OfflineNpu {
    fn native_npu_adapter() -> Option<NativeNpuAdapter> { None }
}
impl OfflineNpu for crate::bigpicture::system::process_guard::ProcessContext {}

fn native_npu_adapter() -> Option<NativeNpuAdapter> {
    crate::bigpicture::system::process_guard::ProcessContext::native_npu_adapter()
}

// These pins identify on-disk files only. They do NOT identify the process
// that PluginLoader would dispatch to, its imports, or the outcome of an RPC.
const GOVERNOR_MAIN_SHA256: &str = "7bfc370a6121a9dec1e9d0d3da5ab558b314f1018ef5115fbc6eb9b299917a95";
const GOVERNOR_MANIFEST_SHA256: &str = "e90ac7204628e34332115684b09a38b9bc8c404038620698474223ec416d7914";

fn matching_governor_files(main: Option<&str>, manifest: Option<&str>) -> bool {
    main == Some(GOVERNOR_MAIN_SHA256) && manifest == Some(GOVERNOR_MANIFEST_SHA256)
}

fn check_governor_installation(id: &Identity) -> Result<(), Failure> {
    if id.name != NPU || id.version != HostSafetyPolicy::NPU_AUDITED_VERSION || id.api_version != 1 || !id.root {
        return Err(Failure::Rejected);
    }
    // Use the existing native unique-installation lookup and descriptor-relative
    // no-follow SHA-256 reader. Paths never come from the renderer or RPC args.
    let expected = Plugin {
        name: id.name.clone(), version: Some(id.version.clone()), api_version: Some(id.api_version),
        root: id.root, status: Status::Unknown, loaded_version: None,
    };
    let installed = super::super::bundle::load(&expected).map_err(|_| Failure::Rejected)?;
    let manifest = installed.file_sha256(&["plugin.json"]);
    if manifest.as_deref() != Some(GOVERNOR_MANIFEST_SHA256) { return Err(Failure::Rejected); }
    let main = installed.file_sha256(&["main.py"]);
    if !matching_governor_files(main.as_deref(), manifest.as_deref()) { return Err(Failure::Rejected); }
    Ok(())
}

static SYSTEM_NPU_WRITER: NpuWriter = NpuWriter {
    attest: |id, change| match change {
        // The daemon's 0.22.0 is not the version of the Vela Decky frontend.
        NpuChange::Mode { auto_eco: None, .. } =>
            id.name == "Vela" && !id.root && id.api_version == 1 && id.version == "0.25.1",
        NpuChange::Mode { .. } => false, // a second preference is not a mode-only transaction
        NpuChange::Profile { .. } | NpuChange::Service(_) =>
            id.name == NPU && id.root && id.api_version == 1 && id.version == HostSafetyPolicy::NPU_AUDITED_VERSION,
    },
    write: |_, change| {
        let (set_mode, _, _) = native_npu_adapter().ok_or(Failure::Unavailable)?;
        match change {
            NpuChange::Mode { mode, auto_eco: None } => {
                set_mode(mode).map_err(|e| match e {
                    std::io::ErrorKind::NotFound => Failure::Unavailable,
                    std::io::ErrorKind::WouldBlock => Failure::Rejected,
                    std::io::ErrorKind::InvalidData => Failure::Invalid,
                    _ => Failure::Interrupted, // rollback not verified; never auto-retry
                })?;
                Ok(json!(true))
            }
            NpuChange::Mode { .. } => Err(Failure::Unavailable),
            NpuChange::Profile { .. } | NpuChange::Service(_) => Err(Failure::Unavailable),
        }
    },
};

fn registered_npu_writer() -> Option<&'static NpuWriter> {
    native_npu_adapter().map(|_| &SYSTEM_NPU_WRITER)
}

struct NpuRequest {
    method: String,
    args: Vec<Value>,
    change: NpuChange,
    writer: &'static NpuWriter,
}

fn npu_profile_wire_request(call_id: u64, plugin_name: &str, method: &str, canonical: Vec<Value>) -> Value {
    let mut wire_args = Vec::with_capacity(canonical.len() + 2);
    wire_args.push(json!(plugin_name));
    wire_args.push(json!(method));
    wire_args.extend(canonical);
    json!({
        "type": 0,
        "id": call_id,
        "route": "loader/call_plugin_method",
        "args": wire_args,
    })
}

impl NpuRequest {
    fn commit(self, identity: &Identity) -> Result<Value, Failure> {
        self.validate(identity)?;
        if !matches!(self.change, NpuChange::Mode { .. }) { return Err(Failure::Unavailable); }
        (self.writer.write)(identity, self.change)
    }

    fn validate(&self, identity: &Identity) -> Result<(), Failure> {
        if NpuChange::parse(identity, &self.method, &self.args) != Some(self.change)
            || !(self.writer.attest)(identity, self.change)
            || HostSafetyPolicy::has_forbidden_npu_path_arg(&self.args)
        { Err(Failure::Rejected) } else { Ok(()) }
    }

    async fn commit_on_wire(self, wire: &mut Wire) -> Result<Value, Failure> {
        if matches!(self.change, NpuChange::Mode { .. }) { return self.commit(&wire.identity); }
        self.validate(&wire.identity)?;
        if matches!(self.change, NpuChange::Service(_)) { return Err(Failure::Unavailable); }
        let expected = self.change.observable_fixed_profile().ok_or(Failure::Unavailable)?;
        let (method, canonical) = self.change.canonical_loader_args().ok_or(Failure::Rejected)?;
        if method != self.method || method != "set_npu_profile" || canonical != self.args {
            return Err(Failure::Rejected);
        }
        let (_, snapshot, observe) = native_npu_adapter().ok_or(Failure::Unavailable)?;
        let identity = Arc::clone(&wire.identity);
        // The blocking worker only hashes and reads the read-only UPNO config.
        let before = tokio::task::spawn_blocking(move || {
            check_governor_installation(&identity)?;
            let before = snapshot().map_err(|e| match e {
                std::io::ErrorKind::InvalidData | std::io::ErrorKind::WouldBlock => Failure::Invalid,
                _ => Failure::Unavailable,
            })?;
            observe(&before, None, expected).map_err(|_| Failure::Invalid)?;
            Ok::<[u8; 128], Failure>(before)
        }).await.map_err(|_| Failure::Unavailable)??;
        super::verify_loader_peer_procfs(&mut wire.socket).await?;
        let call_id = request_id();
        let req = npu_profile_wire_request(call_id, &wire.identity.name, method, canonical);
        let text = req.to_string();
        if text.len() > LIMIT {
            return Err(Failure::Invalid);
        }
        let reply = wire.request(call_id, Message::Text(text.into())).await?;
        // Read back the UPNO config (up to 3 attempts x 50ms to clear odd seqlock)
        // and verify all 5 semantic fields against the expected profile contract.
        tokio::task::spawn_blocking(move || {
            let mut last_err = Failure::Invalid;
            for attempt in 0..3 {
                if attempt > 0 {
                    std::thread::sleep(Duration::from_millis(50));
                }
                match snapshot() {
                    Ok(after) => match observe(&before, Some(&after), expected) {
                        Ok(()) => return Ok(()),
                        Err(std::io::ErrorKind::WouldBlock) => last_err = Failure::Invalid,
                        Err(_) => last_err = Failure::Invalid,
                    },
                    Err(std::io::ErrorKind::WouldBlock) => last_err = Failure::Invalid,
                    Err(_) => return Err(Failure::Unavailable),
                }
            }
            Err(last_err)
        }).await.map_err(|_| Failure::Unavailable)??;
        Ok(reply)
    }
}

enum Dispatch {
    Loader(Message),
    LocalRead(Message, LocalReadPermit),
    LocalAction(Message, Arc<LocalActionPermit>),
    Npu(NpuRequest),
}

struct Call {
    id: u64,
    dispatch: Dispatch,
    deadline: Instant,
    response: oneshot::Sender<Result<Value, Failure>>,
    multiplex: bool,
    non_fatal_timeout: bool,
    invalidates_verify: bool,
}

struct InFlightCall {
    deadline: Instant,
    response: oneshot::Sender<Result<Value, Failure>>,
    non_fatal_timeout: bool,
}

pub(in super::super) struct Session {
    identity: Arc<Identity>,
    reads: &'static [(&'static str, &'static str, &'static str)],
    last_confirmation: AtomicU64,
    /// Legacy strict confirmation model. The runtime sets this to `false` only
    /// for the default (non-strict) local document-token bridge product path.
    strict_consent: bool,
    commands: mpsc::Sender<Call>,
    events: Arc<EventRing>,
    worker: JoinHandle<()>,
}

impl Session {
    pub(in super::super) fn set_strict_consent(&mut self, strict: bool) {
        self.strict_consent = strict;
    }

    pub(in super::super) fn default_full_allow(&self) -> bool {
        !self.strict_consent
    }

    /// Observation is separately enabled by the native host. Nothing here can
    /// issue a Loader RPC or publish payloads to the renderer.
    pub(in super::super) fn arm_install_prompt_observation(&self) -> bool {
        self.events.arm_install_observation()
    }

    pub(in super::super) fn retire_install_prompt_observation(&self) -> Option<InstallPromptObservation> {
        self.events.retire_install_observation()
    }

    pub(in super::super) fn install_prompt_observation(&self) -> Option<InstallPromptObservation> {
        self.events.install_observation()
    }

    /// The host can provide a reviewed table of (name, version, no-argument
    /// method) triples compiled into the application. Never load this from
    /// plugin metadata. Elevated plugins still require native confirmation.
    #[cfg(test)]
    pub(in super::super) fn set_reviewed_reads(&mut self, reads: &'static [(&'static str, &'static str, &'static str)]) {
        self.reads = reads;
    }

    pub(in super::super) fn access(&self, method: &str, args: &[Value]) -> Access {
        self.access_with_writer(method, args, registered_npu_writer())
    }

    fn access_with_writer(&self, method: &str, args: &[Value], writer: Option<&'static NpuWriter>) -> Access {
        if !self.strict_consent {
            return Access::Allow;
        }
        if HostSafetyPolicy::reserved_npu_method(method) {
            return match (writer, NpuChange::parse(&self.identity, method, args)) {
                (None, Some(_)) => Access::Confirm, // eligible shape; execution may be unavailable
                (Some(w), Some(change)) if (w.attest)(&self.identity, change) => Access::Confirm,
                _ => Access::Denied,
            };
        }
        let access = self.identity.access(method, args);
        let plugin = &self.identity;
        // 0.25.1 update_state(auto=True) calls updater.check() by default:
        // that branch can contact GitHub and persist a cache. Only literal
        // false selects updater.state(), which reads the local cached state.
        // Handle every shape before the generic reviewed-reads table.
        if plugin.name == "Vela" && method == "update_state" {
            if plugin.version != "0.25.1" || plugin.api_version != 1 || plugin.root || access == Access::Denied {
                return Access::Denied;
            }
            return match args {
                [Value::Bool(false)] => Access::ReadOnly,
                [] | [Value::Bool(true)] => Access::Confirm,
                _ => Access::Denied,
            };
        }
        if HostSafetyPolicy::is_vela_npu_update_status(&plugin.name, method) {
            // Reject malformed calls even with a one-shot approval. The two
            // documented shapes still need native review on every call.
            if plugin.version == "0.25.1" && plugin.api_version == 1 && !plugin.root
                && !matches!(args, [] | [Value::Bool(_)])
            {
                return Access::Denied;
            }
            return access;
        }
        // The offline Vela snapshot projects cached settings, but this Session
        // cannot attest that the running backend and imported modules match it.
        // A method triple is not a code pin. Keep the ordinary native review
        // (and the existing separately verified, user-approved grant path).
        if plugin.name == "Vela" && method == "get_settings" {
            return access;
        }
        if access == Access::Confirm
            && !plugin.root
            && args.is_empty()
            && !HostSafetyPolicy::is_sensitive_method(method)
            && !HostSafetyPolicy::is_non_readonly_getter(&plugin.name, method)
            && self
                .reads
                .iter()
                .any(|&(name, version, read)| name == plugin.name && version == plugin.version && read == method)
        {
            return Access::ReadOnly;
        }
        access
    }

    /// Compatibility entry point. A bare trust flag must not upgrade access.
    /// Exact, explicitly opted-in grants are checked in the native host.
    pub(in super::super) fn access_with_trust(&self, method: &str, args: &[Value], session_trusted: bool) -> Access {
        let base = self.access(method, args);
        if base != Access::Confirm || HostSafetyPolicy::reserved_npu_method(method) {
            return base;
        }
        HostSafetyPolicy::session_access(&self.identity.name, method, args, session_trusted)
    }

    pub(in super::super) fn local_read_approval(&self, permit: LocalReadPermit) -> Approval {
        Approval::LocalRead(BoundLocalRead { identity: Arc::clone(&self.identity), permit })
    }

    pub(in super::super) fn local_action_approval(&self, permit: Arc<LocalActionPermit>) -> Approval {
        Approval::LocalAction(BoundLocalAction { identity: Arc::clone(&self.identity), permit })
    }

    pub(in super::super) fn call_timeout(&self, service_backed: bool) -> Duration {
        if self.strict_consent {
            CALL_TIME
        } else if service_backed {
            DEFAULT_SERVICE_CALL_TIME
        } else {
            DEFAULT_CALL_TIME
        }
    }

    /// Await the next native-only Decky install prompt (`loader/add_plugin_install_prompt`)
    /// bound to this live `Session`. Never exposes `request_id` to plugin JS.
    #[allow(dead_code)]
    pub(in super::super) async fn next_install_prompt(&self) -> Result<InstallPromptTicket, Failure> {
        self.events.recv_install_prompt().await
    }

    #[allow(dead_code)]
    pub(in super::super) fn try_next_install_prompt(&self) -> Option<InstallPromptTicket> {
        self.events.try_recv_install_prompt(Instant::now())
    }

    /// Native-validated `utilities/install_plugin` initiation that binds an
    /// explicit install origin on this `Session` before dispatching, so the
    /// ensuing `loader/add_plugin_install_prompt` carries `origin_matched = true`.
    #[allow(dead_code)]
    pub(in super::super) async fn begin_plugin_install(
        &self,
        req: InstallBeginRequest,
    ) -> Result<Value, Failure> {
        req.validate()?;
        if self.strict_consent && req.artifact != self.identity.name {
            return Err(Failure::Rejected);
        }
        let _origin_guard = self.events.record_install_origin(&req, Instant::now())?;
        let id = request_id();
        let payload = json!({
            "type": 0,
            "id": id,
            "route": "utilities/install_plugin",
            "args": [
                req.download_url.trim(),
                req.artifact,
                req.version,
                req.hash,
                req.install_type.wire_code(),
            ],
        });
        self.dispatch_install_tx(id, payload, INSTALL_PROMPT_DEADLINE).await
    }

    /// Dispatch a single-use, native-confirmed `utilities/confirm_plugin_install`
    /// or `utilities/cancel_plugin_install` decision for a bound `InstallPromptTicket`.
    /// Enforces session identity, non-NPU guard, single 30s end-to-end deadline,
    /// atomic at-most-once settlement, and multiplexed delivery without deadlocking
    /// an in-flight install/update RPC.
    #[allow(dead_code)]
    pub(in super::super) async fn decide_install_prompt(
        &self,
        ticket: InstallPromptTicket,
        decision: InstallDecision,
    ) -> Result<InstallDecisionReceipt, Failure> {
        if super::super::grants::is_npu_plugin(&ticket.artifact)
            || HostSafetyPolicy::is_forbidden_write_path(&ticket.artifact)
        {
            return Err(Failure::Rejected);
        }
        if decision == InstallDecision::Confirm
            && self.strict_consent
            && (!ticket.matches_session_plugin || !(ticket.origin_matched || ticket.during_rpc))
        {
            return Err(Failure::Rejected);
        }
        let now = Instant::now();
        self.events.claim_install_decision(&ticket, now)?;
        let remaining = ticket.remaining(now);
        if remaining.is_zero() {
            return Err(Failure::Timeout);
        }
        let id = request_id();
        let payload = json!({
            "type": 0,
            "id": id,
            "route": decision.route(),
            "args": [ticket.request_id.clone()],
        });
        let reply = self.dispatch_install_tx(id, payload, remaining).await?;
        if !reply.is_null() {
            return Err(Failure::Invalid);
        }
        Ok(InstallDecisionReceipt {
            decision,
            artifact: ticket.artifact.clone(),
            version: ticket.version.clone(),
            request_id: ticket.request_id.clone(),
            rpc_ack_only: true,
        })
    }

    pub(in super::super) async fn call(&self, method: &str, args: Vec<Value>, approval: Approval) -> Result<Value, Failure> {
        self.call_with_timeout(method, args, approval, self.call_timeout(false)).await
    }

    /// Dispatch a legacy API v0 kwargs plugin method call over
    /// `"loader/call_legacy_plugin_method"` (`[plugin_name, method, kwargs_obj]`),
    /// enforcing the exact same `HostSafetyPolicy` and NPU read-only redlines.
    pub(in super::super) async fn call_legacy(
        &self,
        method: &str,
        kwargs: Value,
        approval: Approval,
    ) -> Result<Value, Failure> {
        self.call_legacy_with_timeout(method, kwargs, approval, self.call_timeout(false)).await
    }

    /// Dispatch a user-confirmed cross-plugin method call (`call_plugin_method`)
    /// targeting `target_plugin` over this `Session`'s live Loader WebSocket.
    /// Unconditionally blocks `Odin3 NPU Power` (as caller or target) and any
    /// forbidden NPU write method or `/run/vela-npu/power/` argument.
    pub(in super::super) async fn call_plugin(
        &self,
        target_plugin: &str,
        method: &str,
        args: Vec<Value>,
        legacy: bool,
        approval: Approval,
    ) -> Result<Value, Failure> {
        self.call_plugin_with_timeout(target_plugin, method, args, legacy, approval, self.call_timeout(true))
            .await
    }

    /// Dispatch a host-confirmed allowlisted `DeckyBackend.call` route directly
    /// over this `Session`'s live WebSocket handle (avoiding a `CONNECTION.try_lock()`
    /// deadlock while the plugin view holds the single Loader WebSocket lease).
    /// Unowned install transactions are never dispatched, regardless of consent mode.
    pub(in super::super) async fn call_allowlisted_route(
        &self,
        route: &str,
        args: Vec<Value>,
    ) -> Result<Value, Failure> {
        if is_unbound_install_route(route) {
            return Err(Failure::Rejected);
        }
        if self.strict_consent {
            if super::super::grants::is_npu_plugin(&self.identity.name) {
                return Err(Failure::Rejected);
            }
            validate_allowlisted_backend_route(route, &args)?;
        } else if route.is_empty() || route.len() > 256 || route.chars().any(char::is_control) {
            // Apart from the reserved install transaction, non-strict mode
            // applies the bounded route shape without a route allowlist.
            return Err(Failure::Invalid);
        }
        let id = request_id();
        let request = json!({"type": 0, "id": id, "route": route, "args": args});
        let invalidates_verify = matches!(
            route,
            "loader/reload_plugin"
                | "utilities/disable_plugin"
                | "utilities/enable_plugin"
                | "utilities/uninstall_plugin"
                | "loader/import_plugins"
        );
        self.dispatch_request_with_verify(id, request, self.call_timeout(true), invalidates_verify)
            .await
    }

    async fn dispatch_request(&self, id: u64, request: Value, limit: Duration) -> Result<Value, Failure> {
        self.dispatch_request_with_verify(id, request, limit, false).await
    }

    async fn dispatch_request_with_verify(
        &self,
        id: u64,
        request: Value,
        limit: Duration,
        invalidates_verify: bool,
    ) -> Result<Value, Failure> {
        let text = request.to_string();
        if text.len() > LIMIT {
            return Err(Failure::Invalid);
        }
        let allow_multiplex = !self.strict_consent;
        self.dispatch_with_options(
            id,
            Dispatch::Loader(Message::Text(text.into())),
            limit,
            allow_multiplex,
            allow_multiplex,
            invalidates_verify,
        )
        .await
    }

    #[allow(dead_code)]
    async fn dispatch_install_tx(&self, id: u64, request: Value, limit: Duration) -> Result<Value, Failure> {
        let text = request.to_string();
        if text.len() > LIMIT {
            return Err(Failure::Invalid);
        }
        self.dispatch_with_options(
            id,
            Dispatch::Loader(Message::Text(text.into())),
            limit,
            true,
            !self.strict_consent,
            false,
        )
        .await
    }

    async fn dispatch(&self, id: u64, dispatch: Dispatch, limit: Duration) -> Result<Value, Failure> {
        self.dispatch_with_options(id, dispatch, limit, false, false, false)
            .await
    }

    async fn dispatch_with_options(
        &self,
        id: u64,
        dispatch: Dispatch,
        limit: Duration,
        multiplex: bool,
        non_fatal_timeout: bool,
        invalidates_verify: bool,
    ) -> Result<Value, Failure> {
        let (response, rx) = oneshot::channel();
        let deadline = Instant::now() + limit;
        let call = Call {
            id,
            dispatch,
            deadline,
            response,
            multiplex,
            non_fatal_timeout,
            invalidates_verify,
        };
        self.commands.try_send(call).map_err(|e| match e {
            mpsc::error::TrySendError::Closed(_) => Failure::Interrupted,
            mpsc::error::TrySendError::Full(_) => Failure::Busy,
        })?;
        // Let the worker enforce `deadline` first so genuine timeouts and
        // early caller cancellations are never raced on the same instant.
        let reply = timeout_at(deadline + CLOSE_TIME, rx)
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

    async fn call_legacy_with_timeout(
        &self,
        method: &str,
        kwargs: Value,
        approval: Approval,
        limit: Duration,
    ) -> Result<Value, Failure> {
        if !kwargs.is_object() {
            return Err(Failure::Invalid);
        }
        // Legacy kwargs must never route a reserved method around the native adapter.
        // Default (non-strict) full local allow is the one explicit exception:
        // it dispatches the plugin's exact legacy kwargs request to the Loader.
        if HostSafetyPolicy::reserved_npu_method(method) && !matches!(approval, Approval::Allow) {
            return Err(Failure::Rejected);
        }
        let check_args = if kwargs.as_object().is_some_and(serde_json::Map::is_empty) {
            Vec::new()
        } else {
            vec![kwargs.clone()]
        };
        let access = self.access(method, &check_args);
        match approval {
            Approval::Automatic if !matches!(access, Access::ReadOnly | Access::Allow) => {
                return Err(Failure::Rejected)
            }
            Approval::LocalRead(_) | Approval::LocalAction(_) | Approval::ExplicitConfirm(_) => {
                return Err(Failure::Rejected)
            }
            Approval::Confirmed(seq) => {
                if self.last_confirmation.fetch_max(seq, Ordering::Relaxed) >= seq || access == Access::Denied {
                    return Err(Failure::Rejected);
                }
            }
            Approval::Allow if self.strict_consent => return Err(Failure::Rejected),
            Approval::Automatic | Approval::Allow => {}
        }
        let id = request_id();
        let request = json!({
            "type": 0,
            "id": id,
            "route": "loader/call_legacy_plugin_method",
            "args": [self.identity.name, method, kwargs],
        });
        self.dispatch_request(id, request, limit).await
    }

    async fn call_plugin_with_timeout(
        &self,
        target_plugin: &str,
        method: &str,
        args: Vec<Value>,
        legacy: bool,
        approval: Approval,
        limit: Duration,
    ) -> Result<Value, Failure> {
        if !displayable(target_plugin) || !HostSafetyPolicy::valid_method_name(method) {
            return Err(Failure::Rejected);
        }
        // Default (non-strict) full local allow: no plugin-name, NPU, reserved
        // method or path gate for a local document-token bridge view. Strict
        // mode keeps every legacy rejection verbatim.
        if !matches!(approval, Approval::Allow)
            && (super::super::grants::is_npu_plugin(&self.identity.name)
                || super::super::grants::is_npu_plugin(target_plugin)
                || HostSafetyPolicy::reserved_npu_method(method)
                || HostSafetyPolicy::has_forbidden_npu_path_arg(&args))
        {
            return Err(Failure::Rejected);
        }
        match approval {
            Approval::Automatic
            | Approval::LocalRead(_)
            | Approval::LocalAction(_)
            | Approval::ExplicitConfirm(_) => return Err(Failure::Rejected),
            Approval::Confirmed(seq) => {
                if self.last_confirmation.fetch_max(seq, Ordering::Relaxed) >= seq {
                    return Err(Failure::Rejected);
                }
            }
            Approval::Allow if self.strict_consent => return Err(Failure::Rejected),
            Approval::Allow => {}
        }
        let id = request_id();
        let request = if legacy {
            let kwargs = match args.as_slice() {
                [] => json!({}),
                [Value::Object(map)] => Value::Object(map.clone()),
                _ => return Err(Failure::Invalid),
            };
            json!({
                "type": 0,
                "id": id,
                "route": "loader/call_legacy_plugin_method",
                "args": [target_plugin, method, kwargs],
            })
        } else {
            let mut wire_args = Vec::with_capacity(args.len() + 2);
            wire_args.push(json!(target_plugin));
            wire_args.push(json!(method));
            wire_args.extend(args);
            json!({
                "type": 0,
                "id": id,
                "route": "loader/call_plugin_method",
                "args": wire_args,
            })
        };
        self.dispatch_request(id, request, limit).await
    }

    async fn call_with_timeout(
        &self,
        method: &str,
        args: Vec<Value>,
        approval: Approval,
        limit: Duration,
    ) -> Result<Value, Failure> {
        if HostSafetyPolicy::reserved_npu_method(method) {
            return self.call_npu(method, args, approval, limit, registered_npu_writer()).await;
        }
        let access = self.access(method, &args);
        let mut read_permit = None;
        let mut action_permit = None;
        match approval {
            Approval::Automatic if !matches!(access, Access::ReadOnly | Access::Allow) => {
                return Err(Failure::Rejected)
            }
            Approval::ExplicitConfirm(_) => return Err(Failure::Rejected),
            Approval::Confirmed(seq) => {
                if self.last_confirmation.fetch_max(seq, Ordering::Relaxed) >= seq || access == Access::Denied {
                    return Err(Failure::Rejected);
                }
            }
            Approval::LocalRead(bound) => {
                let identity = &self.identity;
                if access != Access::Confirm || !Arc::ptr_eq(identity, &bound.identity)
                    || !bound.permit.matches_call(&identity.name, &identity.version, identity.api_version,
                        identity.root, method, &args)
                {
                    return Err(Failure::Rejected);
                }
                read_permit = Some(bound.permit);
            }
            Approval::LocalAction(bound) => {
                let identity = &self.identity;
                if access != Access::Confirm || !Arc::ptr_eq(identity, &bound.identity)
                    || !bound.permit.matches_call(&identity.name, &identity.version, identity.api_version,
                        identity.root, method, &args)
                {
                    return Err(Failure::Rejected);
                }
                action_permit = Some(bound.permit);
            }
            Approval::Allow if self.strict_consent => return Err(Failure::Rejected),
            Approval::Automatic | Approval::Allow => {}
        }
        let id = request_id();
        let mut request = json!({"type":0, "id":id, "route":"loader/call_plugin_method", "args":[self.identity.name,method]});
        request["args"].as_array_mut().unwrap().extend(args);
        if let Some(permit) = action_permit {
            let text = request.to_string();
            if text.len() > LIMIT {
                return Err(Failure::Invalid);
            }
            return self.dispatch(id, Dispatch::LocalAction(Message::Text(text.into()), permit), limit).await;
        }
        if let Some(permit) = read_permit {
            let text = request.to_string();
            if text.len() > LIMIT {
                return Err(Failure::Invalid);
            }
            return self.dispatch(id, Dispatch::LocalRead(Message::Text(text.into()), permit), limit).await;
        }
        self.dispatch_request(id, request, limit).await
    }

    // Called with the immutable request retained by the native confirmation UI.
    // A persisted/session grant cannot mint this request. Keep the original
    // method and values for independent validation after fresh preflight.
    async fn call_npu(
        &self, method: &str, args: Vec<Value>, approval: Approval, limit: Duration,
        writer: Option<&'static NpuWriter>,
    ) -> Result<Value, Failure> {
        // Default (non-strict) full local allow: the local document-token bridge
        // view dispatches the plugin's exact request to the Loader, including
        // every reserved NPU method, without the typed adapter or a ticket.
        if matches!(approval, Approval::Allow) {
            if self.strict_consent {
                return Err(Failure::Rejected);
            }
            return self.dispatch_default_allow(method, args, limit).await;
        }
        let change = NpuChange::parse(&self.identity, method, &args).ok_or(Failure::Rejected)?;
        // Historical tests explicitly inject a memory-only adapter and an ordinary
        // review. Never translate this token for the registered hardware adapter,
        // including in test builds. All production calls use registered_npu_writer().
        #[cfg(test)]
        let approval = match (approval, writer) {
            (Approval::Confirmed(n), Some(w)) if matches!(change, NpuChange::Mode { .. })
                && !std::ptr::eq(w, &SYSTEM_NPU_WRITER) => Approval::ExplicitConfirm(n),
            (a, _) => a,
        };
        if matches!(approval, Approval::Confirmed(_)) && (writer.is_none()
            || matches!(change, NpuChange::Service(_) | NpuChange::Profile {..})) {
            return Err(Failure::Unavailable); // no physical operation; old checker contract
        }
        let Approval::ExplicitConfirm(seq) = approval else { return Err(Failure::Rejected) };
        if self.last_confirmation.fetch_max(seq, Ordering::Relaxed) >= seq { return Err(Failure::Rejected); }
        if matches!(change, NpuChange::Service(_)) { return Err(Failure::Unavailable); }
        let writer = writer.ok_or(Failure::Unavailable)?;
        if !(writer.attest)(&self.identity, change) { return Err(Failure::Rejected); }
        let (method, args) = if let Some((target, canonical)) = change.canonical_loader_args() {
            if !self.identity.root || self.identity.name != NPU || target != method
                || HostSafetyPolicy::has_forbidden_npu_path_arg(&args)
                || NpuChange::parse(&self.identity, target, &canonical) != Some(change)
            {
                return Err(Failure::Rejected);
            }
            (target, canonical)
        } else {
            (method, args)
        };
        let req = NpuRequest { method: method.into(), args, change, writer };
        self.dispatch(request_id(), Dispatch::Npu(req), limit).await
    }

    async fn dispatch_default_allow(
        &self, method: &str, args: Vec<Value>, limit: Duration,
    ) -> Result<Value, Failure> {
        let id = request_id();
        let mut request = json!({"type":0, "id":id, "route":"loader/call_plugin_method", "args":[self.identity.name, method]});
        request["args"].as_array_mut().unwrap().extend(args);
        self.dispatch_request(id, request, limit).await
    }

    pub(in super::super) async fn next_event(&self) -> Result<Event, Failure> {
        self.events.recv().await
    }

    pub(in super::super) async fn close(mut self) {
        self.events.close();
        if timeout(CLOSE_TIME, &mut self.worker).await.is_err() {
            // abort() alone does not guarantee the connection lease is free.
            self.worker.abort();
            let _ = (&mut self.worker).await;
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.events.close();
        self.worker.abort();
    }
}

// The resource reservation is local, fail-fast, and outside the shared
// transport outcome recorder. Acquiring in this order preserves the foreground
// lease's priority and drops it immediately when an old scan still owns SCAN.
fn reserve_open_lanes<'a>(
    connection: &'a tokio::sync::Mutex<()>,
    scan: &'a tokio::sync::Semaphore,
) -> Result<(MutexGuard<'a, ()>, tokio::sync::SemaphorePermit<'a>), Failure> {
    let lease = connection.try_lock().map_err(|_| Failure::Busy)?;
    let permit = scan.try_acquire().map_err(|_| Failure::Busy)?;
    Ok((lease, permit))
}

#[cfg(test)]
mod m50k_plugin_scan_tests {
    use super::*;

    #[test]
    fn retiring_view_releases_transport_but_worker_holds_scan_until_finished() {
        let connection = tokio::sync::Mutex::new(());
        let scan = tokio::sync::Semaphore::new(1);
        std::thread::scope(|scope| {
            let (lease, permit) = reserve_open_lanes(&connection, &scan).unwrap();
            let (release, wait) = std::sync::mpsc::channel();
            let worker = scope.spawn(move || {
                let _permit = permit;
                wait.recv().unwrap();
            });
            drop(lease); // cancellation of the original opening
            assert!(matches!(reserve_open_lanes(&connection, &scan), Err(Failure::Busy)));
            assert!(connection.try_lock().is_ok());
            release.send(()).unwrap();
            worker.join().unwrap();
            let (lease, scan_permit) = reserve_open_lanes(&connection, &scan).unwrap();
            drop(scan_permit);
            assert!(matches!(reserve_open_lanes(&connection, &scan), Err(Failure::Busy)));
            assert_eq!(scan.available_permits(), 1);
            drop(lease);
            assert!(reserve_open_lanes(&connection, &scan).is_ok());
        });
    }

    #[test]
    fn closed_attempt_discards_both_its_success_and_its_error() {
        let now = StdInstant::now();
        assert_eq!(finish_open_attempt(Ok(42), true, now), Err(Failure::Interrupted));
        assert_eq!(finish_open_attempt::<()>(Err(Failure::Auth), true, now), Err(Failure::Interrupted));
    }
}

// Each Host owns one fresh receiver. Its closure permanently revokes this
// generation, even before the renderer task drops its pending RPC futures.
pub(in super::super) async fn open<T: Send + 'static>(
    plugin: &Plugin,
    view: mpsc::Sender<T>,
    strict_consent: bool,
) -> Result<Session, Failure> {
    if view.is_closed() {
        return Err(Failure::Interrupted);
    }
    if !HostSafetyPolicy::local_surface() { return Err(Failure::Session); }
    let identity = Identity::from_plugin(plugin, strict_consent)?;
    check_open_backoff(StdInstant::now())?;
    // A cancelled view may still own a bounded blocking disk scan. Reserve
    // that local lane before dialing; local Busy must not be recorded as a
    // shared transport failure or create another frontend connection.
    static SCAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
    let (lease, permit) = reserve_open_lanes(&CONNECTION, &SCAN)?;
    let view_probe = view.clone();
    let opening = async {
        let socket = connect().await?;
        let selection = (*plugin).clone();
        let current_installation = async move {
            // Keep ownership in the blocking worker even after cancellation.
            // A successor must run its own exact selection check.
            tokio::task::spawn_blocking(move || {
                let _permit = permit;
                Inventory::scan().selection_is_current(&selection)
            })
            .await
            .map_err(|_| Failure::Unavailable)?
            .then_some(())
            .ok_or(Failure::Unavailable)
        };
        start_with_local_check(
            identity, socket, lease, check_session, async move { view.closed().await },
            Some(current_installation),
        ).await
    };
    let result = timeout(
        OPEN_TIME,
        opening.with_subscriber(tracing::subscriber::NoSubscriber::default()),
    )
    .await
    .map_err(|_| Failure::Timeout)
    .and_then(|inner| inner);
    // Keep the transport lease until the bounded dial/check returns or the
    // existing local-check cancellation takes effect. A cancelled dial can
    // have a blocking process probe outstanding; do not pile up such probes.
    finish_open_attempt(result, view_probe.is_closed(), StdInstant::now())
}

async fn wait_cancelled_in_flight(in_flight: &mut BTreeMap<u64, InFlightCall>) -> u64 {
    std::future::poll_fn(|cx| {
        for (&id, entry) in in_flight.iter_mut() {
            if entry.response.poll_closed(cx).is_ready() {
                return std::task::Poll::Ready(id);
            }
        }
        std::task::Poll::Pending
    })
    .await
}

async fn wait_cancelled_deferred(deferred: &mut Option<Call>) {
    std::future::poll_fn(|cx| match deferred.as_mut() {
        Some(call) => call.response.poll_closed(cx),
        None => std::task::Poll::Pending,
    })
    .await
}

// Exactly one task owns the socket, including during idle event delivery.
// Waiting for a method never blocks the host from consuming progress events,
// native install prompts, or multiplexed concurrent RPCs.
#[cfg(test)]
async fn start<F: Future<Output = Result<(), Failure>> + Send + 'static>(
    identity: Identity,
    socket: Socket,
    lease: MutexGuard<'static, ()>,
    gate: fn() -> F,
    revoked: impl Future<Output = ()> + Send + 'static,
) -> Result<Session, Failure> {
    start_with_local_check(
        identity, socket, lease, gate, revoked, None::<std::future::Ready<Result<(), Failure>>>,
    ).await
}

async fn start_with_local_check<F: Future<Output = Result<(), Failure>> + Send + 'static>(
    identity: Identity,
    socket: Socket,
    lease: MutexGuard<'static, ()>,
    gate: fn() -> F,
    revoked: impl Future<Output = ()> + Send + 'static,
    local_check: Option<impl Future<Output = Result<(), Failure>> + Send>,
) -> Result<Session, Failure> {
    let identity = Arc::new(identity);
    let (commands, mut rx) = mpsc::channel::<Call>(MAX_IN_FLIGHT_CALLS);
    let events = EventRing::new();
    let mut wire = Wire {
        identity: identity.clone(),
        socket,
        events: events.clone(),
        bound: false,
        post_bind_verified_at: None,
        retired_ids: VecDeque::with_capacity(MAX_RETIRED_IDS),
    };
    let mut revoked = Box::pin(revoked);
    tokio::select! {
        biased;
        _ = &mut revoked => return Err(Failure::Interrupted),
        result = wire.verify() => result?,
    }
    // The picker and bundle may predate a successful Loader reply. Close the
    // opening if the current disk no longer corroborates that exact selection.
    // Keep listening for Loader retirement while blocked on the passive scan;
    // an old reply must not revive an unloaded/disabled/reimported view.
    if let Some(local_check) = local_check {
        tokio::pin!(local_check);
        let mut no_requests = BTreeMap::new();
        loop {
            tokio::select! {
                biased;
                _ = &mut revoked => return Err(Failure::Interrupted),
                frame = wire.socket.next() => { wire.receive_multiplexed(frame, &mut no_requests).await?; }
                result = &mut local_check => { result?; break; }
            }
        }
    }
    wire.bound = true;
    let events_watch = Arc::clone(&wire.events);
    let task = async move {
        let _lease = lease;
        let mut close_reason = Failure::Interrupted;
        let mut disconnect_cause: Option<&'static str> = None;
        let mut in_flight: BTreeMap<u64, InFlightCall> = BTreeMap::new();
        let mut deferred_seq: Option<Call> = None;
        let mut consecutive_timeouts: u8 = 0;
        loop {
            // Reclaim any caller-cancelled multiplexed RPC slots immediately;
            // strict (non_fatal_timeout == false) cancellations fail closed.
            let cancelled_ids: Vec<u64> = in_flight
                .iter()
                .filter_map(|(&id, entry)| entry.response.is_closed().then_some(id))
                .collect();
            let mut fatal_cancel = false;
            for id in cancelled_ids {
                if let Some(entry) = in_flight.remove(&id) {
                    wire.retire_id(id);
                    if !entry.non_fatal_timeout {
                        close_reason = Failure::Interrupted;
                        disconnect_cause = Some("call_cancelled");
                        fatal_cancel = true;
                        break;
                    }
                }
            }
            if fatal_cancel {
                break;
            }
            if deferred_seq.as_ref().is_some_and(|call| call.response.is_closed()) {
                deferred_seq = None;
            }

            // If a non-multiplexed call was deferred until in_flight drained, run it now.
            let ready_call = if in_flight.is_empty() {
                deferred_seq.take()
            } else {
                None
            };
            let next_call = if let Some(call) = ready_call {
                Some(call)
            } else {
                let has_deferred = deferred_seq.is_some();
                let has_in_flight = !in_flight.is_empty();
                let next_rpc_deadline = in_flight.values().map(|entry| entry.deadline).min();
                let next_install_deadline = wire.events.next_install_expiry();
                let next_deadline = match (next_rpc_deadline, next_install_deadline) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                let can_accept = !has_deferred && in_flight.len() < MAX_IN_FLIGHT_CALLS;
                tokio::select! {
                    biased;
                    _ = &mut revoked => break,
                    _ = wire.events.closed() => break,
                    _ = wait_cancelled_deferred(&mut deferred_seq), if has_deferred => {
                        deferred_seq = None;
                        None
                    }
                    cancelled_id = wait_cancelled_in_flight(&mut in_flight), if has_in_flight => {
                        if let Some(entry) = in_flight.remove(&cancelled_id) {
                            wire.retire_id(cancelled_id);
                            if !entry.non_fatal_timeout {
                                close_reason = Failure::Interrupted;
                                disconnect_cause = Some("call_cancelled");
                                break;
                            }
                        }
                        None
                    }
                    _ = async {
                        match next_deadline {
                            Some(deadline) => sleep_until(deadline).await,
                            None => std::future::pending::<()>().await,
                        }
                    }, if next_deadline.is_some() => {
                        let now = Instant::now();
                        wire.events.prune_expired_install_state(now);
                        let expired_ids: Vec<u64> = in_flight
                            .iter()
                            .filter_map(|(&id, entry)| {
                                (entry.deadline <= now || entry.response.is_closed())
                                    .then_some(id)
                            })
                            .collect();
                        let mut fatal_timeout = false;
                        for id in expired_ids {
                            if let Some(entry) = in_flight.remove(&id) {
                                wire.retire_id(id);
                                if entry.deadline > now && entry.response.is_closed() {
                                    if !entry.non_fatal_timeout {
                                        close_reason = Failure::Interrupted;
                                        disconnect_cause = Some("call_cancelled");
                                        fatal_timeout = true;
                                        break;
                                    }
                                    continue;
                                }
                                let _ = entry.response.send(Err(Failure::Timeout));
                                if !entry.non_fatal_timeout {
                                    close_reason = Failure::Timeout;
                                    disconnect_cause = Some("call_fatal");
                                    fatal_timeout = true;
                                    break;
                                }
                                consecutive_timeouts = consecutive_timeouts.saturating_add(1);
                                if consecutive_timeouts >= MAX_CONSECUTIVE_NONFATAL_TIMEOUTS {
                                    close_reason = Failure::Timeout;
                                    disconnect_cause = Some("consecutive_call_timeouts");
                                    fatal_timeout = true;
                                    break;
                                }
                            }
                        }
                        if fatal_timeout {
                            break;
                        }
                        None
                    }
                    frame = wire.socket.next() => {
                        match timeout(CLOSE_TIME, wire.receive_multiplexed(frame, &mut in_flight)).await {
                            Ok(Ok(None)) => None,
                            Ok(Ok(Some((entry, reply_result)))) => {
                                consecutive_timeouts = 0;
                                let fatal = !entry.non_fatal_timeout
                                    && !matches!(reply_result, Ok(_) | Err(Failure::Rejected));
                                let err_reason = reply_result.as_ref().err().copied();
                                let _ = entry.response.send(reply_result);
                                if fatal {
                                    close_reason = err_reason.unwrap_or(Failure::Interrupted);
                                    disconnect_cause = Some("call_fatal");
                                    break;
                                }
                                None
                            }
                            Ok(Err(err)) => {
                                close_reason = err;
                                disconnect_cause = Some(if in_flight.is_empty() {
                                    "idle_frame_error"
                                } else {
                                    "in_flight_frame_error"
                                });
                                break;
                            }
                            Err(_) => {
                                close_reason = Failure::Timeout;
                                disconnect_cause = Some("frame_ack_timeout");
                                break;
                            }
                        }
                    }
                    command = rx.recv(), if can_accept => {
                        match command {
                            Some(call) => Some(call),
                            None => break,
                        }
                    }
                }
            };
            let Some(mut call) = next_call else { continue };
            if call.response.is_closed() {
                continue;
            }
            if Instant::now() >= call.deadline {
                let _ = call.response.send(Err(Failure::Timeout));
                continue;
            }
            if !call.multiplex && !in_flight.is_empty() {
                deferred_seq = Some(call);
                continue;
            }

            // Multiplexed Loader call: run preflight verify when idle and stale,
            // otherwise run gate(), send the frame, and track in `in_flight` so
            // slow RPCs (e.g. Store catalog) never block sibling calls or
            // native install prompt decisions on the same WebSocket.
            if call.multiplex {
                let needs_verify = in_flight.is_empty()
                    && wire
                        .post_bind_verified_at
                        .is_none_or(|at| Instant::now().saturating_duration_since(at) >= VERIFY_CACHE_TTL);
                let verified = if needs_verify {
                    let check = async {
                        gate().await?;
                        wire.verify().await
                    };
                    tokio::select! {
                        biased;
                        _ = &mut revoked => break,
                        _ = events_watch.closed() => break,
                        _ = call.response.closed() => break,
                        result = timeout_at(call.deadline, check) => result.unwrap_or(Err(Failure::Timeout)),
                    }
                } else {
                    tokio::select! {
                        biased;
                        _ = &mut revoked => break,
                        _ = events_watch.closed() => break,
                        _ = call.response.closed() => {
                            if call.non_fatal_timeout {
                                continue;
                            }
                            break;
                        }
                        result = timeout_at(call.deadline, gate()) => result.unwrap_or(Err(Failure::Timeout)),
                    }
                };
                if let Err(error) = verified {
                    close_reason = error;
                    disconnect_cause = Some("preflight_verify_failed");
                    let _ = call.response.send(Err(error));
                    break;
                }
                if needs_verify {
                    wire.post_bind_verified_at = Some(Instant::now());
                }
                if call.response.is_closed() {
                    continue;
                }
                if Instant::now() >= call.deadline {
                    let _ = call.response.send(Err(Failure::Timeout));
                    continue;
                }
                let Dispatch::Loader(msg) = call.dispatch else {
                    let _ = call.response.send(Err(Failure::Invalid));
                    continue;
                };
                let send_limit = call.deadline.min(Instant::now() + CLOSE_TIME);
                let sent = tokio::select! {
                    biased;
                    _ = &mut revoked => break,
                    _ = events_watch.closed() => break,
                    result = timeout_at(send_limit, wire.send_frame(msg)) => result.unwrap_or(Err(Failure::Timeout)),
                };
                if let Err(error) = sent {
                    close_reason = error;
                    disconnect_cause = Some("call_send_failed");
                    let _ = call.response.send(Err(error));
                    break;
                }
                if call.invalidates_verify {
                    wire.post_bind_verified_at = None;
                }
                in_flight.insert(
                    call.id,
                    InFlightCall {
                        deadline: call.deadline,
                        response: call.response,
                        non_fatal_timeout: call.non_fatal_timeout,
                    },
                );
                continue;
            }

            // Sequential fail-closed path (strict consent, LocalRead, LocalAction, NPU).
            // Typed control writes and local policy reads require fresh inventory.
            let is_npu_profile = matches!(
                &call.dispatch,
                Dispatch::Npu(req) if matches!(req.change, NpuChange::Profile { .. })
            );
            let needs_verify = !matches!(&call.dispatch, Dispatch::Loader(_)) || wire
                .post_bind_verified_at
                .is_none_or(|at| Instant::now().saturating_duration_since(at) >= VERIFY_CACHE_TTL);
            let verified = if needs_verify {
                let check = async {
                    gate().await?;
                    wire.verify().await
                };
                tokio::select! {
                    biased;
                    _ = &mut revoked => break,
                    _ = events_watch.closed() => break,
                    _ = call.response.closed() => break,
                    result = timeout_at(call.deadline, check) => result.unwrap_or(Err(Failure::Timeout)),
                }
            } else {
                tokio::select! {
                    biased;
                    _ = &mut revoked => break,
                    _ = events_watch.closed() => break,
                    _ = call.response.closed() => break,
                    result = timeout_at(call.deadline, gate()) => result.unwrap_or(Err(Failure::Timeout)),
                }
            };
            if let Err(error) = verified {
                close_reason = error;
                disconnect_cause = Some("preflight_verify_failed");
                let _ = call.response.send(Err(error));
                break;
            }
            if needs_verify {
                wire.post_bind_verified_at = Some(Instant::now());
            }
            // Recheck cancellation and the original deadline after
            // preflight, before polling the first write to the socket.
            if Instant::now() >= call.deadline {
                let _ = call.response.send(Err(Failure::Timeout));
                continue;
            }
            let invalidates_verify = call.invalidates_verify;
            let run_call = async {
                match call.dispatch {
                    Dispatch::Loader(msg) => wire.request(call.id, msg).await,
                    Dispatch::LocalRead(msg, permit) => {
                        let permit = tokio::task::spawn_blocking(move || {
                            permit.revalidate().then_some(permit)
                        }).await.map_err(|_| Failure::Unavailable)?.ok_or(Failure::Rejected)?;
                        if !permit.is_live() || Instant::now() >= call.deadline {
                            return Err(Failure::Rejected);
                        }
                        wire.request(call.id, msg).await
                    }
                    Dispatch::LocalAction(msg, permit) => {
                        // Final check runs after fresh Loader inventory
                        // verification and immediately before the wire
                        // write. `commit` holds the revocation lock and
                        // spends the single-use ticket; a duplicate or
                        // revoked ticket never reaches the socket.
                        let permit = tokio::task::spawn_blocking(move || {
                            permit.revalidate().then_some(permit)
                        }).await.map_err(|_| Failure::Unavailable)?.ok_or(Failure::Rejected)?;
                        if !permit.is_live() || Instant::now() >= call.deadline {
                            return Err(Failure::Rejected);
                        }
                        let committed = tokio::task::spawn_blocking(move || permit.commit())
                            .await.map_err(|_| Failure::Unavailable)?;
                        if !committed {
                            return Err(Failure::Rejected);
                        }
                        wire.request(call.id, msg).await
                    }
                    Dispatch::Npu(req) => req.commit_on_wire(&mut wire).await,
                }
            };
            let result = tokio::select! {
                biased;
                _ = &mut revoked => break,
                _ = events_watch.closed() => break,
                _ = call.response.closed() => break,
                result = timeout_at(call.deadline, run_call) => result.unwrap_or(Err(Failure::Timeout)),
            };
            if invalidates_verify {
                wire.post_bind_verified_at = None;
            }
            let fatal = if is_npu_profile {
                matches!(result, Err(Failure::Interrupted | Failure::Timeout))
            } else {
                !matches!(result, Ok(_) | Err(Failure::Rejected))
            };
            let err_reason = result.as_ref().err().copied();
            let _ = call.response.send(result);
            if fatal {
                close_reason = err_reason.unwrap_or(Failure::Interrupted);
                disconnect_cause = Some("call_fatal");
                break;
            }
        }
        if let Some(cause) = disconnect_cause {
            tracing::warn!(
                plugin = %wire.identity.name,
                cause,
                failure = ?close_reason,
                "decky standard session worker terminated"
            );
        }
        // Close the command queue first and fail every queued, in-flight, or
        // deferred call with the exact terminal reason before closing the socket.
        rx.close();
        while let Ok(queued) = rx.try_recv() {
            let _ = queued.response.send(Err(close_reason));
        }
        for (_, entry) in in_flight {
            let _ = entry.response.send(Err(close_reason));
        }
        if let Some(call) = deferred_seq {
            let _ = call.response.send(Err(close_reason));
        }
        // Invalidate queued events and install prompts before waiting for the close handshake.
        drop(rx);
        wire.events.close_with(close_reason);
        let _ = timeout(CLOSE_TIME, wire.socket.close(None)).await;
    };
    let worker = tokio::spawn(task.with_subscriber(tracing::subscriber::NoSubscriber::default()));
    Ok(Session {
        identity,
        reads: &[],
        commands,
        events,
        worker,
        last_confirmation: AtomicU64::new(0),
        strict_consent: true,
    })
}

struct Wire {
    identity: Arc<Identity>,
    socket: Socket,
    events: Arc<EventRing>,
    bound: bool,
    post_bind_verified_at: Option<Instant>,
    retired_ids: VecDeque<u64>,
}

impl Wire {
    fn retire_id(&mut self, id: u64) {
        if self.retired_ids.contains(&id) {
            return;
        }
        while self.retired_ids.len() >= MAX_RETIRED_IDS {
            self.retired_ids.pop_front();
        }
        self.retired_ids.push_back(id);
    }

    fn take_retired_id(&mut self, id: u64) -> bool {
        if let Some(pos) = self.retired_ids.iter().position(|&item| item == id) {
            self.retired_ids.remove(pos);
            true
        } else {
            false
        }
    }

    async fn send_frame(&mut self, message: Message) -> Result<(), Failure> {
        self.socket.send(message).await.map_err(|_| Failure::Interrupted)
    }

    async fn flush_socket(&mut self) -> Result<(), Failure> {
        self.socket.flush().await.map_err(|_| Failure::Interrupted)
    }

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
        self.send_frame(message).await?;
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
                self.flush_socket().await?;
                return Ok(None);
            }
            Some(Ok(Message::Pong(_))) => return Ok(None),
            _ => return Err(Failure::Interrupted),
        };
        let mut msg: Value = serde_json::from_str(&text).map_err(|_| Failure::Invalid)?;
        let kind = msg["type"].as_i64().ok_or(Failure::Invalid)?;
        if kind == 5 {
            self.event(msg, active.is_some())?;
            return Ok(None);
        }
        let Some(raw_id) = msg.get("id").filter(|v| !v.is_null()) else {
            // Tolerate benign id-less broadcast/notification frames emitted by
            // Decky Loader v3.3.1, while keeping strict id validation on RPC
            // reply frames (types 1, -1, 2).
            if matches!(kind, 1 | -1 | 2) {
                return Err(Failure::Invalid);
            }
            return Ok(None);
        };
        let id = raw_id.as_u64().ok_or(Failure::Invalid)?;
        if Some(id) != active {
            if matches!(kind, 1 | -1 | 2) && self.take_retired_id(id) {
                self.send_frame(Message::Text(acknowledge(id).to_string().into())).await?;
            }
            return Ok(None);
        }
        let result = match kind {
            1 if msg.get("result").is_some() => Ok(Some(msg["result"].take())),
            -1 => Err(Failure::Rejected),
            2 => Err(Failure::Interrupted),
            _ => return Err(Failure::Invalid),
        };
        self.send_frame(Message::Text(acknowledge(id).to_string().into())).await?;
        result
    }

    async fn receive_multiplexed(
        &mut self,
        frame: Option<tokio_tungstenite::tungstenite::Result<Message>>,
        in_flight: &mut BTreeMap<u64, InFlightCall>,
    ) -> Result<Option<(InFlightCall, Result<Value, Failure>)>, Failure> {
        let text = match frame {
            Some(Ok(Message::Text(text))) => text,
            Some(Ok(Message::Ping(_))) => {
                self.flush_socket().await?;
                return Ok(None);
            }
            Some(Ok(Message::Pong(_))) => return Ok(None),
            _ => return Err(Failure::Interrupted),
        };
        let mut msg: Value = serde_json::from_str(&text).map_err(|_| Failure::Invalid)?;
        let kind = msg["type"].as_i64().ok_or(Failure::Invalid)?;
        if kind == 5 {
            self.event(msg, !in_flight.is_empty())?;
            return Ok(None);
        }
        let Some(raw_id) = msg.get("id").filter(|v| !v.is_null()) else {
            if matches!(kind, 1 | -1 | 2) {
                return Err(Failure::Invalid);
            }
            return Ok(None);
        };
        let id = raw_id.as_u64().ok_or(Failure::Invalid)?;
        if let Some(entry) = in_flight.remove(&id) {
            let reply = match kind {
                1 if msg.get("result").is_some() => Ok(msg["result"].take()),
                -1 => Err(Failure::Rejected),
                2 => Err(Failure::Interrupted),
                _ => return Err(Failure::Invalid),
            };
            self.send_frame(Message::Text(acknowledge(id).to_string().into())).await?;
            return Ok(Some((entry, reply)));
        }
        if matches!(kind, 1 | -1 | 2) && self.take_retired_id(id) {
            self.send_frame(Message::Text(acknowledge(id).to_string().into())).await?;
        }
        Ok(None)
    }

    fn event(&self, mut msg: Value, active_rpc: bool) -> Result<(), Failure> {
        let name = &self.identity.name;
        match msg["event"].as_str() {
            Some("loader/import_plugin" | "loader/unload_plugin" | "loader/disable_plugin") => {
                let target = msg["args"][0].as_str().ok_or(Failure::Invalid)?;
                if target == name {
                    return Err(Failure::Unavailable);
                }
                if self.bound {
                    self.events.evict_install_state_for_plugin(target, Instant::now());
                }
            }
            // Record passive QA observation counters and enqueue a native-only,
            // single-use InstallPromptTicket isolated from plugin JS events.
            // Never auto-confirm, auto-cancel, or disclose request_id to JS.
            Some("loader/add_plugin_install_prompt") => {
                if self.bound {
                    let args = msg.get("args");
                    self.events.observe_install_prompt(args, active_rpc);
                    self.events.enqueue_install_prompt(args, name, active_rpc, Instant::now());
                }
            }
            // While opening, discard data from any previous view, but keep
            // watching for unload, disable and import during verification.
            Some("loader/plugin_event") if self.bound => {
                let Some(args_slice) = msg.get_mut("args").and_then(Value::as_array_mut) else {
                    return Err(Failure::Invalid);
                };
                if args_slice
                    .first()
                    .and_then(|p| p["plugin"].as_str())
                    .is_some_and(|plugin| plugin != name)
                {
                    return Ok(());
                }
                let [payload] = args_slice.as_mut_slice() else {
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
                let dropped = self.events.push(Event { name, args })?;
                if dropped {
                    tracing::debug!(plugin = %self.identity.name, "decky event ring dropped oldest event");
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod wave11b_npu_tests {
    use super::*;
    #[test]
    fn governor_loader_arguments_are_typed_canonical_and_not_a_receipt() {
        let identity = Identity { name: NPU.into(), version: "0.1.1".into(), api_version: 1, root: true };
        let parse = |method, args: &[Value]| NpuChange::parse(&identity, method, args).unwrap();
        for (method, input, expected) in [
            ("set_npu_profile", vec![json!(2), Value::Null], vec![json!("balanced")]),
            ("set_npu_profile", vec![json!("custom"), json!({})], vec![json!("custom")]),
            ("set_npu_profile", vec![json!(6), json!({"bus_max":16,"sleep_enable":false,"power_mode":29})],
                vec![json!("custom"), json!({"bus_max":16,"sleep_enable":false,"power_mode":29})]),
            ("set_vela_service_enabled", vec![json!(false)], vec![json!(false)]),
        ] {
            let change = parse(method, &input);
            let (canonical_method, canonical) = change.canonical_loader_args().unwrap();
            assert_eq!((canonical_method, &canonical), (method, &expected));
            assert_eq!(parse(canonical_method, &canonical), change);
        }
        let change = NpuChange::Mode { mode: "eco", auto_eco: None };
        assert_eq!(change.canonical_loader_args(), None);
        // Offline host-check has no device adapter, including for a matching root manifest.
        let profile = parse("set_npu_profile", &[json!(2)]);
        assert_eq!((SYSTEM_NPU_WRITER.write)(&identity, profile), Err(Failure::Unavailable));
    }

    #[tokio::test]
    async fn root_inventory_and_consent_alone_do_not_emit_a_governor_write() {
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::tungstenite::protocol::Role;

        // Ephemeral mock peer, no local Loader discovery, secrets or device access.
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, server) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()), listener.accept()
        );
        let client = Socket::from_raw_socket(client.unwrap(), Role::Client, None).await;
        let mut peer = Socket::from_raw_socket(server.unwrap().0, Role::Server, None).await;
        let identity = Identity { name: NPU.into(), version: "0.1.1".into(), api_version: 1, root: true };
        async fn allow() -> Result<(), Failure> { Ok(()) }
        async fn read_text(peer: &mut Socket) -> Value {
            let Some(Ok(Message::Text(text))) = peer.next().await else { panic!("expected test frame") };
            serde_json::from_str(&text).unwrap()
        }
        async fn inventory(peer: &mut Socket) {
            for (route, result) in [
                ("loader/get_plugins", json!([{"name": NPU, "version": "0.1.1", "disabled": false, "load_type": 1}])),
                ("utilities/settings/get", json!([])),
            ] {
                let call = read_text(peer).await;
                assert_eq!(call["route"], route);
                let id = call["id"].as_u64().unwrap();
                peer.send(Message::Text(json!({"type":1, "id":id, "result":result}).to_string().into())).await.unwrap();
                assert_eq!(read_text(peer).await, acknowledge(id));
            }
        }

        let lease = CONNECTION.lock().await;
        let (session, ()) = tokio::join!(
            start(identity, client, lease, allow, std::future::pending()), inventory(&mut peer)
        );
        let session = session.unwrap();
        let (result, ()) = tokio::join!(
            session.call_npu("set_npu_profile", vec![json!(2)], Approval::ExplicitConfirm(1),
                             CALL_TIME, Some(&SYSTEM_NPU_WRITER)),
            inventory(&mut peer)
        );
        assert_eq!(result, Err(Failure::Unavailable));
        // Non-transport NPU business errors keep the healthy session alive; closing
        // emits Close with no mutation message between inventory and close.
        let ((), next_frame) = tokio::join!(session.close(), timeout(CALL_TIME, peer.next()));
        assert!(matches!(next_frame, Ok(Some(Ok(Message::Close(_)))) | Ok(None)));
    }

    #[test]
    fn governor_contract_is_typed_and_never_admits_services_or_ignored_options() {
        let id = Identity { name: NPU.into(), version: "0.1.1".into(), api_version: 1, root: true };
        for (input, name, fields) in [(0, "eco", [0,0x50,0x40,8,0]), (1,"saver",[1,0x70,0x60,4,0]),
            (2,"balanced",[2,0x80,0x70,1,0]), (3,"auto",[3,0,0,1,0])] {
            let request = NpuChange::parse(&id, "set_npu_profile", &[json!(input),Value::Null]).unwrap();
            assert_eq!(request.observable_fixed_profile(), Some(fields));
            assert_eq!(request.canonical_loader_args(), Some(("set_npu_profile",vec![json!(name)])));
            let by_name = NpuChange::parse(&id, "set_npu_profile", &[json!(name),Value::Null]).unwrap();
            assert_eq!(by_name.observable_fixed_profile(), Some(fields));
            assert_eq!(by_name.canonical_loader_args(), Some(("set_npu_profile",vec![json!(name)])));
        }
        for args in [vec![json!("custom"),json!({"power_mode":8})],vec![json!("max")],
            vec![json!("auto"),json!({"core_max":0x80})],vec![json!("passthrough")],vec![json!("high")]] {
            let change = NpuChange::parse(&id, "set_npu_profile", &args).unwrap();
            assert_eq!(change.observable_fixed_profile(), None);
        }
        assert!(NpuChange::parse(&id,"set_npu_profile",&[json!("/run/vela-npu/power")]).is_none());
        assert_eq!(NpuChange::Service(true).observable_fixed_profile(), None);
        assert_eq!(NpuChange::Service(false).observable_fixed_profile(), None);
        let wire_req = npu_profile_wire_request(42, NPU, "set_npu_profile", vec![json!("eco")]);
        assert_eq!(
            wire_req,
            json!({
                "type": 0,
                "id": 42,
                "route": "loader/call_plugin_method",
                "args": [NPU, "set_npu_profile", "eco"],
            })
        );
        assert_eq!(wire_req["args"][2].as_str(), Some("eco"));
    }

    #[test]
    fn reviewed_shapes_do_not_mint_authority() {
        let accepts = |name, method, args| HostSafetyPolicy::is_audited_npu_write(name, method, &args);
        let trusted = |name, method, args| HostSafetyPolicy::is_session_trust_eligible(name, method, &args);
        assert!(accepts("Vela", "set_npu_power_mode", json!(["performance"])));
        assert!(!trusted("Vela", "set_npu_power_mode", json!(["performance"])));
        for id in 0..8 { assert!(accepts(NPU, "set_npu_profile", json!([id]))); }
        for input in [json!([-1]), json!([8]), json!([1.5]), json!(["../eco"])] {
            assert!(!accepts(NPU, "set_npu_profile", input));
        }
        assert!(accepts(NPU, "set_npu_profile", json!(["custom",{"core_max":16,"bus_max":160,"power_mode":29}])));
        for opts in [json!({"core_max":15}), json!({"bus_max":161}), json!({"power_mode":2}),
            json!({"power_mode":0}), json!({"power_mode":32}), json!({"power_mode":-1}),
            json!({"path":"/run/vela-npu/power"}), json!({"power_mode":"1"})] {
            assert!(!accepts(NPU, "set_npu_profile", json!(["custom",opts])));
        }
        assert!(!trusted(NPU,"get_npu_status",json!([])));
        assert!(!trusted("Vela","kill_process",json!([1])));
        for path in ["/run/vela-npu/diag/power_mode", "/run/user/1000/vela-npu/power_mode", "/run/odin3-npu-governor/config.bin"] {
            assert!(!trusted("Vela","write_file",json!([path])));
            assert_eq!(HostSafetyPolicy::base_access("Vela","write_file",&[json!(path)]), Access::Denied);
        }
        assert!(!trusted("Vela","update_external_plugin",json!([])));
        assert!(!trusted("Vela","set_setting",json!([{"target":"/run/vela-npu/power/limit"}])));
        assert!(trusted("Wine Cellar","get_installed_tools",json!([])));
        assert!(!trusted("Wine Cellar","get_installed_tools",json!({})));
    }
}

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
        let result = open(&plugin, tx, true).await;
        assert!(matches!(result, Err(Failure::Interrupted)));
    }

    #[test]
    fn npu_0_1_1_requires_a_complete_control_request_and_pinned_identity() {
        let mut plugin = Plugin {
            name: NPU.into(),
            version: Some("0.1.1".into()),
            api_version: Some(1),
            root: true,
            status: Status::Loaded,
            loaded_version: Some("0.1.1".into()),
        };
        let id = Identity::from_plugin(&plugin, true).unwrap();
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
        assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
        plugin.version = Some("0.1.1".into());
        plugin.loaded_version = Some("0.1.1".into());
        plugin.api_version = Some(0);
        assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
        plugin.api_version = Some(2);
        assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
    }

    #[test]
    fn api_version_0_1_2_accepted_for_non_npu_plugins() {
        let mut plugin = Plugin {
            name: "Universal Decky Plugin".into(),
            version: Some("1.2.0".into()),
            api_version: Some(0),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1.2.0".into()),
        };
        let id0 = Identity::from_plugin(&plugin, true).expect("api_version 0 accepted");
        assert!(
            id0.verify(json!([{"name": "Universal Decky Plugin", "version": "1.2.0", "disabled": false, "load_type": 0}]))
                .is_ok()
        );
        assert!(
            id0.verify(json!([{"name": "Universal Decky Plugin", "version": "1.2.0", "disabled": false, "load_type": 1}]))
                .is_ok()
        );
        plugin.api_version = Some(1);
        let id1 = Identity::from_plugin(&plugin, true).expect("api_version 1 accepted");
        assert!(
            id1.verify(json!([{"name": "Universal Decky Plugin", "version": "1.2.0", "disabled": false, "load_type": 1}]))
                .is_ok()
        );
        plugin.api_version = Some(2);
        let id2 = Identity::from_plugin(&plugin, true).expect("api_version 2 accepted");
        assert!(
            id2.verify(json!([{"name": "Universal Decky Plugin", "version": "1.2.0", "disabled": false, "load_type": 1}]))
                .is_ok()
        );
        assert!(
            id2.verify(json!([{"name": "Universal Decky Plugin", "version": "1.2.0", "disabled": false, "load_type": 2}]))
                .is_ok()
        );
        plugin.api_version = Some(3);
        assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
        let id3 = Identity::from_plugin(&plugin, false).expect("api_version 3 accepted in default mode");
        assert!(
            id3.verify(json!([{"name": "Universal Decky Plugin", "version": "1.2.0", "disabled": false, "load_type": 2}]))
                .is_ok()
        );
        plugin.api_version = Some(4);
        assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
        plugin.api_version = None;
        assert!(matches!(Identity::from_plugin(&plugin, true), Err(Failure::Version)));
    }

    #[test]
    fn host_safety_policy_allows_universal_plugins_and_protects_redlines() {
        // Vela NPU-update methods are NOT blocked by a global `npu` substring ban.
        assert_eq!(
            HostSafetyPolicy::base_access("Vela", "npu_update_status", &[]),
            Access::Confirm
        );
        assert_eq!(
            HostSafetyPolicy::session_access("Vela", "npu_update_status", &[], true),
            Access::Confirm
        );
        // Wine Cellar is no longer blanket-banned from standard Decky RPCs.
        assert_eq!(
            HostSafetyPolicy::base_access("Wine Cellar", "get_installed_tools", &[]),
            Access::Confirm
        );
        assert_eq!(
            HostSafetyPolicy::session_access("Wine Cellar", "get_installed_tools", &[], true),
            Access::Confirm
        );
        // Sensitive destructive / outbound / upgrade methods stay confirmation-gated even when trusted.
        for sensitive in [
            "restart_backend",
            "uninstall_plugin",
            "delete_profile",
            "upgrade_core",
            "upload_diagnostic_report",
        ] {
            assert_eq!(
                HostSafetyPolicy::session_access("Wine Cellar", sensitive, &[], true),
                Access::Confirm,
                "{sensitive} must remain confirmation-gated"
            );
        }
        // An argument-free control request is never a reviewed hardware action.
        for forbidden in [
            "set_npu_power_mode",
            "set_npu_profile",
            "set_vela_service_enabled",
        ] {
            assert_eq!(
                HostSafetyPolicy::session_access("Vela", forbidden, &[], true),
                Access::Denied,
                "{forbidden}"
            );
        }
        // Path-level write bans protect NPU sysfs/run and Steam VDFs.
        assert!(HostSafetyPolicy::is_forbidden_write_path("/run/vela-npu/power/mode"));
        assert!(HostSafetyPolicy::is_forbidden_write_path("/run/vela-npu/power"));
        assert!(HostSafetyPolicy::is_forbidden_write_path(
            "/home/deck/.steam/steam/userdata/12345/config/localconfig.vdf"
        ));
        assert!(HostSafetyPolicy::is_forbidden_write_path(
            "/home/deck/.steam/steam/userdata/12345/config/shortcuts.vdf"
        ));
        assert!(!HostSafetyPolicy::is_forbidden_write_path(
            "/home/deck/.config/aurora/launch_overrides.json"
        ));
    }

    #[test]
    fn reviewable_args_supports_up_to_64kib_and_truncates_safely() {
        let small = vec![json!({"preset": "balanced"})];
        assert_eq!(
            format_reviewable_args(&small).as_deref(),
            Some(r#"[{"preset":"balanced"}]"#)
        );
        // 2 KiB payload was previously rejected at 512 chars; now accepted with bounded preview.
        let medium = vec![json!("a".repeat(2048))];
        let preview = format_reviewable_args(&medium).expect("2 KiB args must be reviewable");
        assert!(preview.contains("... ("));
        assert!(preview.ends_with(" bytes)"));
        // Over 64 KiB is still rejected.
        let huge = vec![json!("a".repeat(MAX_REVIEWABLE_ARGS_BYTES + 1))];
        assert!(format_reviewable_args(&huge).is_none());
        // Bidi/zero-width characters remain rejected.
        assert!(format_reviewable_args(&[json!("ok\u{202e}bad")]).is_none());
    }

    #[tokio::test]
    async fn cached_verification_eliminates_redundant_per_call_round_trips() {
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::tungstenite::protocol::Role;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, server) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let client_ws = Socket::from_raw_socket(client.unwrap(), Role::Client, None).await;
        let mut server_ws = Socket::from_raw_socket(server.unwrap().0, Role::Server, None).await;
        let identity = Identity {
            name: "Vela".into(),
            version: "0.25.1".into(),
            api_version: 1,
            root: false,
        };
        let list = json!([{"name": "Vela", "version": "0.25.1", "disabled": false, "load_type": 1}]);
        async fn allow() -> Result<(), Failure> {
            Ok(())
        }
        async fn read_json(ws: &mut Socket) -> Value {
            let Some(Ok(Message::Text(text))) = ws.next().await else {
                panic!("expected text frame");
            };
            serde_json::from_str(&text).unwrap()
        }
        async fn reply_and_ack(ws: &mut Socket, id: u64, result: Value) {
            ws.send(Message::Text(
                json!({"type": 1, "id": id, "result": result}).to_string().into(),
            ))
            .await
            .unwrap();
            assert_eq!(read_json(ws).await, acknowledge(id));
        }

        let lease = CONNECTION.lock().await;
        let (session, ()) = tokio::join!(
            start(identity, client_ws, lease, allow, std::future::pending()),
            async {
                let inv = read_json(&mut server_ws).await;
                assert_eq!(inv["route"], "loader/get_plugins");
                reply_and_ack(&mut server_ws, inv["id"].as_u64().unwrap(), list.clone()).await;
                let dis = read_json(&mut server_ws).await;
                assert_eq!(dis["route"], "utilities/settings/get");
                reply_and_ack(&mut server_ws, dis["id"].as_u64().unwrap(), json!([])).await;
            }
        );
        let session = session.unwrap();

        // Call 1 performs one post-bind verify + RPC.
        let (r1, ()) = tokio::join!(
            session.call("npu_update_status", vec![], Approval::Confirmed(1)),
            async {
                let inv = read_json(&mut server_ws).await;
                assert_eq!(inv["route"], "loader/get_plugins");
                reply_and_ack(&mut server_ws, inv["id"].as_u64().unwrap(), list.clone()).await;
                let dis = read_json(&mut server_ws).await;
                assert_eq!(dis["route"], "utilities/settings/get");
                reply_and_ack(&mut server_ws, dis["id"].as_u64().unwrap(), json!([])).await;
                let c1 = read_json(&mut server_ws).await;
                assert_eq!(c1["route"], "loader/call_plugin_method");
                assert_eq!(c1["args"], json!(["Vela", "npu_update_status"]));
                reply_and_ack(&mut server_ws, c1["id"].as_u64().unwrap(), json!({"ok": 1})).await;
            }
        );
        assert_eq!(r1, Ok(json!({"ok": 1})));

        // Call 2 goes DIRECTLY to loader/call_plugin_method with zero verify round-trips!
        let (r2, ()) = tokio::join!(
            session.call("get_presets", vec![], Approval::Confirmed(2)),
            async {
                let c2 = read_json(&mut server_ws).await;
                assert_eq!(c2["route"], "loader/call_plugin_method");
                assert_eq!(c2["args"], json!(["Vela", "get_presets"]));
                reply_and_ack(&mut server_ws, c2["id"].as_u64().unwrap(), json!({"ok": 2})).await;
            }
        );
        assert_eq!(r2, Ok(json!({"ok": 2})));
        session.close().await;
    }

    #[test]
    fn host_safety_policy_separates_npu_review_from_raw_writes_and_benign_reads() {
        // The status query is read-only; foreign or malformed control requests are denied.
        assert_eq!(
            HostSafetyPolicy::base_access("Odin3 NPU Power", "get_npu_status", &[]),
            Access::ReadOnly
        );
        assert_eq!(
            HostSafetyPolicy::base_access("Odin3 NPU Power", "get_npu_status", &[json!(1)]),
            Access::Denied
        );
        assert_eq!(
            HostSafetyPolicy::base_access("Odin3 NPU Power", "set_npu_power_mode", &[json!("high")]),
            Access::Denied
        );
        assert_eq!(
            HostSafetyPolicy::session_access("Odin3 NPU Power", "set_npu_profile", &[json!("perf")], true),
            Access::Denied
        );

        // The raw RPC path is never a hardware writer. Benign Vela calls and
        // typed power-control classification are separate policies.
        assert!(!HostSafetyPolicy::reserved_npu_method("npu_update_status"));
        assert!(!HostSafetyPolicy::reserved_npu_method("check_npu_update"));
        assert!(!HostSafetyPolicy::has_forbidden_npu_path_arg(&[]));
        assert_eq!(
            HostSafetyPolicy::base_access("Vela", "npu_update_status", &[]),
            Access::Confirm
        );
        assert_eq!(
            HostSafetyPolicy::session_access("Vela", "npu_update_status", &[], true),
            Access::Confirm
        );
        assert!(HostSafetyPolicy::reserved_npu_method("set_npu_power_mode"));
        assert!(HostSafetyPolicy::reserved_npu_method("set_npu_profile"));
        assert!(HostSafetyPolicy::reserved_npu_method("set_vela_service_enabled"));
        // Any method (including an otherwise benign one) that carries a
        // protected NPU power path is still rejected at the base policy layer.
        assert!(HostSafetyPolicy::has_forbidden_npu_path_arg(&[json!({"path": "/run/vela-npu/power/mode"})]));
        assert_eq!(
            HostSafetyPolicy::base_access("Vela", "write_file", &[json!({"path": "/run/vela-npu/power/mode"})]),
            Access::Denied
        );
        assert_eq!(
            HostSafetyPolicy::base_access("Vela", "write_file", &[json!("/run/vela-npu/power/profile")]),
            Access::Denied
        );

        // 2 KiB JSON args pass format_reviewable_args with bounded preview; >64 KiB & bidi rejected.
        let payload_2k = vec![json!({"config": "a".repeat(2048)})];
        let formatted = format_reviewable_args(&payload_2k).expect("2 KiB payload must be reviewable");
        assert!(formatted.contains("bytes)"));
        assert!(formatted.chars().count() < 600);
        assert!(format_reviewable_args(&[json!("x".repeat(MAX_REVIEWABLE_ARGS_BYTES + 1))]).is_none());
        assert!(format_reviewable_args(&[json!("\u{202e}spoof")]).is_none());
    }

    #[tokio::test]
    async fn event_ring_preserves_real_worker_termination_failure() {
        let ring = EventRing::new();
        ring.close_with(Failure::Unavailable);
        assert_eq!(ring.recv().await.err(), Some(Failure::Unavailable));
        assert_eq!(
            ring.push(Event {
                name: "tick".into(),
                args: vec![],
            }),
            Err(Failure::Unavailable)
        );
        // Subsequent default close does not overwrite the original root cause.
        ring.close();
        assert_eq!(ring.recv().await.err(), Some(Failure::Unavailable));
    }

    #[tokio::test]
    async fn wire_receive_tolerates_benign_idless_and_foreign_broadcasts_without_dropping_session() {
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::tungstenite::protocol::Role;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, server) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let client_ws = Socket::from_raw_socket(client.unwrap(), Role::Client, None).await;
        let mut server_ws = Socket::from_raw_socket(server.unwrap().0, Role::Server, None).await;
        let identity = Identity {
            name: NPU.into(),
            version: "0.1.1".into(),
            api_version: 1,
            root: true,
        };
        let list = json!([{"name": NPU, "version": "0.1.1", "disabled": false, "load_type": 1}]);
        async fn allow() -> Result<(), Failure> {
            Ok(())
        }
        async fn read_json(ws: &mut Socket) -> Value {
            let Some(Ok(Message::Text(text))) = ws.next().await else {
                panic!("expected text frame");
            };
            serde_json::from_str(&text).unwrap()
        }
        async fn reply_and_ack(ws: &mut Socket, id: u64, result: Value) {
            ws.send(Message::Text(
                json!({"type": 1, "id": id, "result": result}).to_string().into(),
            ))
            .await
            .unwrap();
            assert_eq!(read_json(ws).await, acknowledge(id));
        }

        let lease = CONNECTION.lock().await;
        let (session, ()) = tokio::join!(
            start(identity, client_ws, lease, allow, std::future::pending()),
            async {
                let inv = read_json(&mut server_ws).await;
                reply_and_ack(&mut server_ws, inv["id"].as_u64().unwrap(), list.clone()).await;
                let dis = read_json(&mut server_ws).await;
                reply_and_ack(&mut server_ws, dis["id"].as_u64().unwrap(), json!([])).await;
            }
        );
        let session = session.unwrap();

        // Send benign id-less broadcasts and a foreign plugin event while idle.
        for frame in [
            json!({"type": 3, "event": "heartbeat"}),
            json!({"type": 4, "id": null}),
            json!({"type": 5, "event": "loader/plugin_event", "args": [{"plugin": "OtherPlugin", "event": "tick", "args": []}, "extra"]}),
        ] {
            server_ws.send(Message::Text(frame.to_string().into())).await.unwrap();
        }

        // Session must remain healthy and serve a subsequent read-only RPC.
        let (res, ()) = tokio::join!(
            session.call("get_npu_status", vec![], Approval::Automatic),
            async {
                let inv = read_json(&mut server_ws).await;
                reply_and_ack(&mut server_ws, inv["id"].as_u64().unwrap(), list.clone()).await;
                let dis = read_json(&mut server_ws).await;
                reply_and_ack(&mut server_ws, dis["id"].as_u64().unwrap(), json!([])).await;
                let call = read_json(&mut server_ws).await;
                assert_eq!(call["args"], json!([NPU, "get_npu_status"]));
                reply_and_ack(&mut server_ws, call["id"].as_u64().unwrap(), json!({"preset": "eco"})).await;
            }
        );
        assert_eq!(res, Ok(json!({"preset": "eco"})));

        // Malformed id-less RPC reply (type 1 without id) must still fail closed with Failure::Invalid.
        server_ws
            .send(Message::Text(json!({"type": 1, "result": "bad"}).to_string().into()))
            .await
            .unwrap();
        assert_eq!(session.next_event().await.err(), Some(Failure::Invalid));
        session.close().await;
    }

    #[tokio::test]
    async fn set_npu_profile_business_error_keeps_healthy_session_alive() {
        use tokio::net::{TcpListener, TcpStream};
        use tokio_tungstenite::tungstenite::protocol::Role;

        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let (client, server) = tokio::join!(
            TcpStream::connect(listener.local_addr().unwrap()),
            listener.accept()
        );
        let client_ws = Socket::from_raw_socket(client.unwrap(), Role::Client, None).await;
        let mut server_ws = Socket::from_raw_socket(server.unwrap().0, Role::Server, None).await;
        let identity = Identity {
            name: NPU.into(),
            version: "0.1.1".into(),
            api_version: 1,
            root: true,
        };
        let list = json!([{"name": NPU, "version": "0.1.1", "disabled": false, "load_type": 1}]);
        async fn allow() -> Result<(), Failure> {
            Ok(())
        }
        async fn read_json(ws: &mut Socket) -> Value {
            let Some(Ok(Message::Text(text))) = ws.next().await else {
                panic!("expected text frame");
            };
            serde_json::from_str(&text).unwrap()
        }
        async fn reply_and_ack(ws: &mut Socket, id: u64, result: Value) {
            ws.send(Message::Text(
                json!({"type": 1, "id": id, "result": result}).to_string().into(),
            ))
            .await
            .unwrap();
            assert_eq!(read_json(ws).await, acknowledge(id));
        }

        let lease = CONNECTION.lock().await;
        let (session, ()) = tokio::join!(
            start(identity, client_ws, lease, allow, std::future::pending()),
            async {
                let inv = read_json(&mut server_ws).await;
                reply_and_ack(&mut server_ws, inv["id"].as_u64().unwrap(), list.clone()).await;
                let dis = read_json(&mut server_ws).await;
                reply_and_ack(&mut server_ws, dis["id"].as_u64().unwrap(), json!([])).await;
            }
        );
        let session = session.unwrap();

        // Offline host-check returns Failure::Unavailable (non-transport business error).
        let (write_res, ()) = tokio::join!(
            session.call_npu(
                "set_npu_profile",
                vec![json!("eco")],
                Approval::ExplicitConfirm(1),
                CALL_TIME,
                Some(&SYSTEM_NPU_WRITER),
            ),
            async {
                let inv = read_json(&mut server_ws).await;
                reply_and_ack(&mut server_ws, inv["id"].as_u64().unwrap(), list.clone()).await;
                let dis = read_json(&mut server_ws).await;
                reply_and_ack(&mut server_ws, dis["id"].as_u64().unwrap(), json!([])).await;
            }
        );
        assert_eq!(write_res, Err(Failure::Unavailable));

        // The healthy WebSocket session must still be alive for follow-up status reads.
        let (read_res, ()) = tokio::join!(
            session.call("get_npu_status", vec![], Approval::Automatic),
            async {
                let call = read_json(&mut server_ws).await;
                assert_eq!(call["args"], json!([NPU, "get_npu_status"]));
                reply_and_ack(&mut server_ws, call["id"].as_u64().unwrap(), json!({"ok": true})).await;
            }
        );
        assert_eq!(read_res, Ok(json!({"ok": true})));
        session.close().await;
    }
}
