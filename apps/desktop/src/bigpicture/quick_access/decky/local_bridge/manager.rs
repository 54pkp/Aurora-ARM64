//! K09 runtime: one local bridge manager per plugin view.
//!
//! The manager owns authorization, handle roles, backend verification, the
//! single real WebSocket to the declared loopback endpoint, protocol
//! projection and lifecycle cleanup. It never accepts a destination from the
//! page, never forwards raw frames, and only sends rebuilt task frames after
//! the write gate validates them. It exits when the plugin view closes (the
//! command channel closes and connection tasks are aborted).

use super::declaration::{self, CAPABILITY_METHOD, Declaration, REVIEW_ID};
use super::protocol::{self, BackendFrame, ClientError, ClientFrame, ProtocolError, RateGate, RequestGate};
use super::procfs::{self, BackendIdentity, ProcView, VerifyError};
use super::wine_cellar::{self, TaskParseError, TaskValidationError};
use super::super::bundle::Bundle;
use super::super::grants;
use super::super::host::{Notice, Review};
use super::super::inventory::Plugin;
use super::super::services;
use client::compat::{
    CompatWriteAction, CompatWriteContext, CompatWriteError, WriteApproval, WritePolicy,
    apply_local_selection, ensure_local_selection_scope, execute_confined_remove, refresh_local_selection_context,
};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{broadcast, mpsc};
use tokio::task::JoinSet;
use tokio_tungstenite::client_async_with_config;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;

/// Maximum simultaneous page sockets for one view (notification + management,
/// plus room for one reconnect while the old object is closing).
const MAX_HANDLES: usize = 4;
/// Consecutive malformed/unknown page or backend frames before the connection closes.
const MAX_INVALID: u8 = 3;
const REVIEW: Duration = Duration::from_secs(30);
const CONNECT_TIME: Duration = Duration::from_secs(2);
const SEND_TIME: Duration = Duration::from_secs(2);
const MAX_ID: u64 = (1 << 53) - 1;
// A normal page opens 1-2 sockets and retries the notification socket every
// 5 s while the backend is down. Bound open attempts so a page cannot turn
// repeated open/close into unbounded proc scans and review prompts.
const OPEN_LIMIT: u32 = 16;
const OPEN_WINDOW: Duration = Duration::from_secs(30);
/// Brief bounded retry delay when the FEX Wine Cellar backend is still binding
/// `127.0.0.1:8887` during startup or plugin restart.
// Backoff is driven by the manager select loop; never sleep inside an open request.
const FRAME_LIMIT_FRAMES: u32 = 32;
const FRAME_LIMIT_BYTES: usize = 8 * 1024 * 1024;
const NOTIFY_LIMIT_FRAMES: u32 = 10;
const NOTIFY_LIMIT_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum BridgeStatus {
    AuthorizedOnce,
    AuthorizedSaved,
    Denied,
    Revoked,
    Unavailable,
    BackendUnavailable,
    BackendChanged,
    ReadOnlyRejected,
    ToolsUnavailable,
    Disconnected,
    MessageRejected,
    TooManyConnections,
    ProtocolError,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Auth {
    Unknown,
    Once,
    Saved,
    Denied,
    Revoked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Observer,
    Manager,
}

pub(in super::super) enum BridgeCommand {
    Open { id: u64, url: String },
    Send { id: u64, data: String },
    Close { id: u64 },
    Decide { allow: bool },
    Remember,
    UpdateRuntime { runtime: Option<Value>, game: Option<Value> },
}

pub(in super::super) enum BridgeOutput {
    Page(Value),
    Status(BridgeStatus),
    Ask(Review),
    Expired(u64),
    SaveFailed,
}

#[derive(Clone)]
struct BridgeGrant {
    scope: grants::Scope,
    owner: u64,
    method: &'static str,
    args: Vec<Value>,
}

impl BridgeGrant {
    fn allowed(&self) -> bool {
        self.scope.allowed(self.method, &self.args)
    }
    fn epoch(&self) -> Option<u64> {
        self.scope.epoch()
    }
    fn grant_id(&self) -> Option<String> {
        self.scope.grant_id(self.method, &self.args)
    }
    fn remember(&self, basis: u64, valid: impl Fn() -> bool) -> Result<grants::Saved, grants::RememberError> {
        self.scope.remember(self.method, &self.args, basis, valid)
    }
    fn rollback_created(&self) -> grants::RevokeOutcome {
        self.scope.rollback_created(self.method, &self.args)
    }
}

const MAX_GENERAL_CLIENT_FRAME_BYTES: usize = 256 * 1024;

#[derive(Clone)]
enum BridgeMode {
    Declared(&'static Declaration),
    GeneralizedLoopback { plugin_name: String },
}

pub(in super::super) struct ManagerConfig {
    mode: BridgeMode,
    owner: Option<u64>,
    plugin_dir: PathBuf,
    backend_path: PathBuf,
    backend_sha256: Option<String>,
    bundle: Option<Arc<Bundle>>,
    steam_root: Option<PathBuf>,
    tools: Option<Value>,
    grant: Option<BridgeGrant>,
    persistent: bool,
    root: bool,
    write_policy: WritePolicy,
    write_context: Option<CompatWriteContext>,
    /// Latest host-verified `{runtime, game}` snapshot for recomputing live
    /// active-tool protection as games launch/exit while the panel stays open.
    runtime_snapshot: Option<Value>,
    /// True in production (`prepare_for`) so each write validation refreshes
    /// live `client::app_protons()`, `client::proton_override()`, and on-disk
    /// compatibility tools before planning; false in isolated fixture tests.
    live_host_context: bool,
    /// Default (non-strict) product mode: the host issues a fresh plan-bound
    /// `ReviewedWrite` for each validated Wine Cellar `Task`. Strict consent
    /// leaves this false and keeps the legacy read-only gate.
    default_write_consent: bool,
}

pub(in super::super) enum Prepared {
    /// Kill-switch active, non-Odin/fixture/demo/preview session, or not a declared plugin.
    Off,
    /// A declared plugin name matched but its identity/content did not; show a
    /// native unverified status and do not advertise the bridge.
    Unavailable,
    Ready(ManagerConfig),
}

#[derive(Clone, Copy)]
struct Gate {
    dedicated_session: bool,
    fixture: bool,
    bridge_ok: bool,
    preview_profile: bool,
    isolated_probe: bool,
    synthetic_only: bool,
}

// Default-on on real Odin 3 sessions (`AURORA_DECKY_LOCAL_BRIDGE=0` is the
// explicit kill-switch; `=1` stays accepted for compatibility, and any other
// value or non-UTF-8 override fails closed). Never enabled outside a real
// Odin 3 session or for fixtures, demos, preview profiles, collection
// previews, isolated probes, or synthetic-only snapshots.
fn env_allows(env: Option<&OsStr>) -> bool {
    env.is_none_or(|value| value == OsStr::new("1"))
}

fn enabled(gate: Gate, env: Option<&OsStr>) -> bool {
    gate.dedicated_session && !gate.fixture && gate.bridge_ok && !gate.preview_profile
        && !gate.isolated_probe && !gate.synthetic_only && env_allows(env)
}

impl ManagerConfig {
    /// Non-secret capability advertisement for the isolated page. Declared
    /// plugins advertise their single fixed URL; generalized non-NPU plugins
    /// advertise `allowLoopbackProxy: true` so `transport.js` forwards strict
    /// loopback WS URLs (`1024..=65535`, `!= 1337`) for procfs verification
    /// and native user confirmation.
    pub(in super::super) fn advertisement(&self) -> Value {
        match &self.mode {
            BridgeMode::Declared(declaration) => json!({
                "url": declaration.url,
                "readOnly": self.write_policy == WritePolicy::ReadOnly,
            }),
            BridgeMode::GeneralizedLoopback { .. } => json!({
                "allowLoopbackProxy": true,
                "readOnly": false,
            }),
        }
    }

    /// Local bridge read-only policy (`WritePolicy::ReadOnly` + `localBridge.readOnly`)
    /// is enforced on the WS `Task` channel independently and does not lock down
    /// the plugin page's host services (`standard.rs` per-call confirmation and
    /// isolated `decky-storage/`). NPU plugins remain governed by their own lock.
    pub(in super::super) fn forces_read_only(&self) -> bool {
        false
    }
}

fn snapshot_tools(info: &Value) -> Option<Value> {
    services::answer(info, "get_compat_tools", &json!({}))
}

// A supplied live root wins even when its check fails. Never represent
// missing/corrupt tools as a verified empty or previously cached inventory.
fn catalog_readback<T:Clone>(has_root:bool,live:Option<T>,snapshot:Option<&T>)->Option<T>{
    if has_root {live} else {snapshot.cloned()}
}

fn request_state_payload(tools: Option<&Value>) -> Option<String> {
    protocol::build_request_state(tools?)
}

fn prepare_for(
    gate: Gate,
    env: Option<&OsStr>,
    strict_consent: bool,
    declaration: Option<&'static Declaration>,
    plugin: &Plugin,
    bundle: &Arc<Bundle>,
    info: &Value,
    grant: Option<(u64, &grants::Scope)>,
) -> Prepared {
    if !enabled(gate, env) || grants::is_npu_plugin(&plugin.name) {
        if let Some(d) = declaration {
            tracing::info!(target: "aurora-decky-bridge", stage = "prepare", outcome = "off",
                declaration = d.id, dedicated_session = gate.dedicated_session,
                fixture = gate.fixture, bridge_ok = gate.bridge_ok, preview_profile = gate.preview_profile,
                isolated_probe = gate.isolated_probe, synthetic_only = gate.synthetic_only,
                env_allowed = env_allows(env), "declared bridge not enabled");
        }
        return Prepared::Off;
    }
    let Some(declaration) = declaration else {
        if plugin.status != super::super::inventory::Status::Loaded {
            return Prepared::Off;
        }
        return Prepared::Ready(ManagerConfig {
            mode: BridgeMode::GeneralizedLoopback {
                plugin_name: plugin.name.clone(),
            },
            owner: grant.map(|(owner, _)| owner).filter(|&owner| owner != 0),
            plugin_dir: bundle.plugin_dir(),
            backend_path: PathBuf::new(),
            backend_sha256: None,
            bundle: Some(Arc::clone(bundle)),
            steam_root: None,
            tools: None,
            grant: None,
            persistent: false,
            root: plugin.root,
            write_policy: WritePolicy::ReadOnly,
            write_context: None,
            runtime_snapshot: None,
            live_host_context: false,
            default_write_consent: false,
        });
    };
    let launcher = bundle.file_sha256(&["main.py"]);
    let backend = bundle.file_sha256(declaration.backend_path);
    if let Err(kind) = declaration::match_static(declaration, plugin, &bundle.sha256, launcher.as_deref(), backend.as_deref()) {
        // Mismatch is a closed enum of unit variants. No digests or identity fields.
        tracing::warn!(target: "aurora-decky-bridge", stage = "prepare", outcome = "unavailable",
            declaration = declaration.id, mismatch = ?kind, "declared local bridge identity did not match");
        return Prepared::Unavailable;
    }
    let plugin_dir = bundle.plugin_dir();
    let mut backend_path = plugin_dir.clone();
    for part in declaration.backend_path {
        backend_path.push(part);
    }
    let grant = grant.filter(|(owner, _)| *owner != 0).map(|(owner, scope)| BridgeGrant {
        scope: scope.clone(),
        owner,
        method: CAPABILITY_METHOD,
        args: vec![declaration::capability_args(declaration)],
    });
    let persistent = declaration::persistent_allowed(declaration, backend.as_deref()) && grant.is_some();
    let steam_root = local::find_steam_root();
    let raw_tools = snapshot_tools(info);
    let tools=steam_root.as_deref().and_then(|root|wine_cellar::compat_tools_snapshot(raw_tools.as_ref(),Some(root)));
    // Default product mode (`strict_consent == false`): a verified, real
    // non-fixture Wine Cellar view gets the permission-gated write path. The
    // host supplies the per-task receipt after validating the exact plan.
    // Strict consent keeps the complete legacy read-only policy and its
    // explicit planning-only opt-in.
    let (write_policy, planning_policy) = if strict_consent {
        (
            WritePolicy::ReadOnly,
            wine_cellar::write_policy(
                gate.fixture,
                gate.bridge_ok,
                std::env::var(wine_cellar::WRITE_ENV).ok().as_deref(),
            ),
        )
    } else {
        let policy = wine_cellar::default_write_policy(gate.fixture, gate.bridge_ok);
        (policy, policy)
    };
    let runtime_snapshot = build_runtime_snapshot(info.get("runtime").cloned(), info.get("game").cloned());
    let write_context = (planning_policy == WritePolicy::PermissionGated).then(|| {
        let mut ctx = CompatWriteContext {
            policy: planning_policy,
            steam_root: steam_root.clone(),
            installed: wine_cellar::installed_tools(tools.as_ref(), steam_root.as_deref()),
            global_default: None,
            per_app: BTreeMap::new(),
            active: client::compat::ActiveSession::idle(),
        };
        refresh_local_selection_context(&mut ctx, wine_cellar::selection_context_app(&runtime_snapshot));
        ctx.active = wine_cellar::active_session_from_snapshot(
            &runtime_snapshot,
            &ctx.installed,
            ctx.global_default.as_deref(),
            &ctx.per_app,
        );
        ctx
    });
    tracing::info!(target: "aurora-decky-bridge", stage = "prepare", outcome = "ready",
        declaration = declaration.id, "declared local bridge prepared");
    Prepared::Ready(ManagerConfig {
        mode: BridgeMode::Declared(declaration),
        owner: grant.as_ref().map(|g| g.owner),
        plugin_dir,
        backend_path,
        backend_sha256: backend,
        bundle: Some(Arc::clone(bundle)),
        steam_root,
        tools,
        grant,
        persistent,
        root: plugin.root,
        write_policy,
        write_context,
        runtime_snapshot: Some(runtime_snapshot),
        live_host_context: true,
        default_write_consent: !strict_consent && write_policy == WritePolicy::PermissionGated,
    })
}

fn build_runtime_snapshot(runtime: Option<Value>, game: Option<Value>) -> Value {
    let mut map = serde_json::Map::new();
    if let Some(rt) = runtime {
        map.insert("runtime".into(), rt);
    }
    if let Some(g) = game {
        map.insert("game".into(), g);
    }
    Value::Object(map)
}

fn merge_installed_tools(
    existing: &mut Vec<client::compat::CompatToolEntry>,
    live: Vec<client::compat::CompatToolEntry>,
) {
    for entry in live {
        if let Some(slot) = existing
            .iter_mut()
            .find(|old| old.name.eq_ignore_ascii_case(&entry.name))
        {
            if slot.dir.is_none() && entry.dir.is_some() {
                *slot = entry;
            }
        } else {
            existing.push(entry);
        }
    }
}

/// Decide whether this plugin gets a local bridge. On real Odin 3 sessions the
/// verified bridge is enabled by default and can be disabled with
/// `AURORA_DECKY_LOCAL_BRIDGE=0`; the target and identities are compiled
/// declarations, never page input. Default consent (`strict_consent == false`)
/// opens validated Wine Cellar writes; `AURORA_DECKY_STRICT_CONSENT=1` keeps
/// the legacy read-only gate.
pub(in super::super) fn prepare(
    plugin: &Plugin,
    bundle: &Arc<Bundle>,
    info: &Value,
    owner: Option<u64>,
    grant: Option<&grants::Scope>,
    fixture: bool,
    bridge_ok: bool,
) -> Prepared {
    let gate = Gate {
        dedicated_session: super::super::dedicated_session(),
        fixture,
        bridge_ok,
        preview_profile: client::store::preview_root().is_some(),
        isolated_probe: std::env::var_os("AURORA_ISOLATED_PROBE").as_deref() == Some(OsStr::new("1")),
        synthetic_only: info["syntheticOnly"] == true,
    };
    let env = std::env::var_os("AURORA_DECKY_LOCAL_BRIDGE");
    let strict_consent = grants::ConsentMode::native().strict_consent();
    let mut prepared = prepare_for(
        gate,
        env.as_deref(),
        strict_consent,
        declaration::candidate(plugin),
        plugin,
        bundle,
        info,
        owner.zip(grant),
    );
    if let Prepared::Ready(config) = &mut prepared {
        config.owner = owner.filter(|&id| id != 0);
    }
    prepared
}

#[derive(Clone)]
struct PendingWsTarget {
    url: String,
    port: u16,
    expected_pid: u32,
    verify_peer_pid: bool,
}

type SelectionProjection = fn(Option<&Value>, Option<&std::path::Path>)
    -> Option<(Value, wine_cellar::ShownRegistrations)>;

struct Handle {
    state: HandleState,
}

enum HandleState {
    AwaitingReview {
        general_target: Option<PendingWsTarget>,
    },
    Connecting,
    Open {
        role: Role,
        gate: RateGate,
        notify: RateGate,
        requests: RequestGate,
        invalid: u8,
        /// Latest validated projected `UpdateState` snapshot deferred when a
        /// rapid backend progress burst exceeds `gate`'s per-second cap.
        /// Strictly O(1) (at most one `<= MAX_PROJECTED_STATE` snapshot per
        /// handle) and flushed when the 1-second `RateGate` window rolls over.
        pending_state: Option<(String, u64)>,
        // A same-version reinstall can replace the directory/command without
        // changing any backend metadata. Detect task completion on this socket.
        install_activity: Option<String>,
    },
}

struct PendingReview {
    until: Instant,
    basis: Option<u64>,
}

enum ConnCommand {
    Send(String),
    Close,
}
// Not Clone or persisted. A future native consent callback must supply a fresh
// trusted activity/path snapshot and the very same identity and arguments
// shown to the user. No page frame or saved K07 grant constructs a receipt.
struct ReviewedWrite {
    handle_id: u64,
    /// Install-only witness of the exact verified catalog delivered to the
    /// initiating manager handle. Native/plan receipts do not override this.
    install_catalog_epoch: Option<u64>,
    /// Exact host registration observed at review; not a capability or page argument.
    named_registration: Option<client::runtime_config::WineCellarRegistration>,
    identity: BackendIdentity,
    until: Instant,
    key: (&'static str, Vec<Value>),
    fresh: CompatWriteContext,
    /// True only for the host's automatic default-mode consent, whose key is
    /// the canonical key of the already validated `CompatWritePlan`. A native
    /// (future) review leaves this false and must also match the request-only
    /// key before host validation, so validation cannot be used as an oracle.
    plan_bound: bool,
}

impl ReviewedWrite {
    fn matches_subject(&self, id: u64, identity: Option<&BackendIdentity>) -> bool {
        self.handle_id == id && identity == Some(&self.identity) && Instant::now() < self.until
    }

    fn matches(&self, id: u64, identity: Option<&BackendIdentity>, key: &(&'static str, Vec<Value>)) -> bool {
        self.matches_subject(id, identity) && &self.key == key
    }
}


enum ConnEvent {
    Opened(u64),
    Frame(u64, String),
    Binary(u64),
    PeerChanged(u64),
    Closed(u64),
}

/// Host-observed catalog generation, not page-provided permission. Progress
/// snapshots with unchanged catalog and check timestamp do not invalidate
/// valid confirmations. A check in progress, failed/coarse check receipt,
/// changed catalog, or lost connection cannot lend an old release.
#[derive(Default)]
struct InstallCatalogEpoch {
    epoch: u64,
    ready: bool,
    awaiting_success: bool,
    last_completed_check: Option<u64>,
    delivered: BTreeMap<u64,u64>,
}

impl InstallCatalogEpoch {
    fn advance(&mut self) {
        self.epoch = self.epoch.saturating_add(1);
        self.delivered.clear();
        if self.epoch == u64::MAX { self.ready = false; }
    }

    fn invalidate(&mut self) {
        self.ready = false;
        self.awaiting_success = true;
        self.advance();
    }

    fn observe(&mut self, checking: bool, checked: Option<u64>, changed: bool) {
        let old_ready = self.ready;
        let old_wait = self.awaiting_success;
        let old_check = self.last_completed_check;
        let newer = checked.is_some_and(|now| old_check.is_none_or(|old| now > old));
        let monotonic = old_check.is_none_or(|old| checked.is_some_and(|now| now >= old));
        if checking || !monotonic {
            self.ready = false;
            self.awaiting_success = true;
        } else if self.awaiting_success {
            // An Idle snapshot with the old/absent check result does not
            // confirm completion of the new refresh.
            self.ready = newer;
            if newer { self.awaiting_success = false; }
        } else {
            self.ready = true; // first verified Idle catalog, or unchanged live catalog
        }
        if self.ready && newer { self.last_completed_check = checked; }
        if changed || old_ready != self.ready || old_wait != self.awaiting_success
            || old_check != self.last_completed_check || self.epoch == 0 {
            self.advance();
        }
        if self.epoch == u64::MAX { self.ready = false; }
    }

    fn publish(&mut self,id:u64,epoch:u64) {
        if self.ready && self.epoch == epoch && epoch != 0 { self.delivered.insert(id,epoch); }
    }

    fn current(&self,id:u64) -> Option<u64> {
        (self.ready && self.epoch != 0 && self.delivered.get(&id) == Some(&self.epoch))
            .then_some(self.epoch)
    }

    fn retire_handle(&mut self,id:u64) { self.delivered.remove(&id); }
}

struct SelectionVisitGuard {
    visit: wine_cellar::SelectionVisit,
}

impl SelectionVisitGuard {
    fn for_config(config: &ManagerConfig) -> Option<Self> {
        matches!(
            &config.mode,
            BridgeMode::Declared(declaration)
                if declaration.protocol == declaration::Protocol::WineCellarV1
        )
        .then(|| Self {
            visit: wine_cellar::begin_selection_visit(config.owner),
        })
    }
}

impl Drop for SelectionVisitGuard {
    fn drop(&mut self) {
        wine_cellar::close_selection_visit(self.visit);
    }
}

struct Manager {
    config: ManagerConfig,
    selection_visit: Option<SelectionVisitGuard>,
    selection_attempt: u64,
    handles: BTreeMap<u64, Handle>,
    senders: BTreeMap<u64, mpsc::Sender<ConnCommand>>,
    // Closing a single socket must not wait for its command queue, handshake,
    // or the next peer check. JoinSet still owns/reaps every child.
    by_handle: BTreeMap<u64, tokio::task::AbortHandle>,
    tasks: JoinSet<()>,
    auth: Auth,
    review: Option<PendingReview>,
    last_identity: Option<BackendIdentity>,
    #[cfg(test)]
    readonly_verifier_fixture: Option<fn(Option<&BackendIdentity>) -> Result<BackendIdentity, VerifyError>>,
    health: wine_cellar::BackendHealthTracker,
    known_releases: BTreeMap<(String, String), Value>,
    install_catalog: InstallCatalogEpoch,
    shown_registrations: BTreeMap<u64, wine_cellar::ShownRegistrations>,
    #[cfg(test)]
    selection_projection_fixture: Option<SelectionProjection>,
    known_installed_tools: Vec<protocol::BackendToolRef>,
    pending_open: BTreeMap<u64,String>,
    view_id_high_water:u64,
    conn_tx: mpsc::Sender<ConnEvent>,
    output: mpsc::Sender<BridgeOutput>,
    events: mpsc::Sender<Notice>,
    open_window: Instant,
    opens: u32,
    last_write_rejected: bool,
}

pub(in super::super) fn start(
    config: ManagerConfig,
    events: mpsc::Sender<Notice>,
    commands: mpsc::Receiver<BridgeCommand>,
    output: mpsc::Sender<BridgeOutput>,
) -> tokio::task::JoinHandle<()> {
    let (conn_tx, conn_rx) = mpsc::channel(128);
    let revocations = grants::watch_revocations();
    let selection_visit = SelectionVisitGuard::for_config(&config);
    let manager = Manager {
        config,
        selection_visit,
        selection_attempt: 0,
        handles: BTreeMap::new(),
        senders: BTreeMap::new(),
        by_handle: BTreeMap::new(),
        tasks: JoinSet::new(),
        auth: Auth::Unknown,
        review: None,
        last_identity: None,
        #[cfg(test)]
        readonly_verifier_fixture: None,
        health: wine_cellar::BackendHealthTracker::new(),
        known_releases: BTreeMap::new(),
        install_catalog: InstallCatalogEpoch::default(),
        shown_registrations: BTreeMap::new(),
        #[cfg(test)]
        selection_projection_fixture: None,
        known_installed_tools: Vec::new(),
        pending_open:BTreeMap::new(), view_id_high_water:0,
        conn_tx,
        output,
        events,
        open_window: Instant::now(),
        opens: 0,
        last_write_rejected: false,
    };
    tokio::spawn(async move { manager.run(commands, conn_rx, revocations).await })
}

impl Manager {
    async fn run(
        mut self,
        mut commands: mpsc::Receiver<BridgeCommand>,
        mut conn_events: mpsc::Receiver<ConnEvent>,
        mut revocations: broadcast::Receiver<grants::Revocation>,
    ) {
        // A saved grant is honored only while the current declaration still
        // permits persistence (audited backend hash present and matching).
        if self.config.persistent && self.config.grant.as_ref().is_some_and(|grant| grant.allowed()) {
            self.auth = Auth::Saved;
        }
        loop {
            let deadline = self.review.as_ref().map_or_else(|| Instant::now() + Duration::from_secs(3600), |review| review.until);
            let retry=self.next_open_deadline();
            let retry_at=retry.unwrap_or(deadline);
            let state_flush = self.next_pending_state_deadline();
            let state_flush_at = state_flush.unwrap_or(deadline);
            tokio::select! {
                command = commands.recv() => match command {
                    None => break,
                    Some(command) => self.command(command).await,
                },
                event = conn_events.recv() => match event {
                    None => break,
                    Some(event) => self.event(event).await,
                },
                _ = tokio::time::sleep_until(deadline.into()), if self.review.is_some() => self.timeout().await,
                event = revocations.recv() => self.revocation(event).await,
                _ = tokio::time::sleep_until(retry_at.into()), if retry.is_some() =>{
                    if let Some((id,url))=self.pending_open.pop_first(){self.open_attempt(id,url,true).await;}
                }
                _ = tokio::time::sleep_until(state_flush_at.into()), if state_flush.is_some() => {
                    self.flush_pending_states(Instant::now()).await;
                }
                task = self.tasks.join_next(), if !self.tasks.is_empty()=>{
                    if task.is_some_and(|r|r.is_err_and(|e|e.is_panic())){
                        self.abort_view(BridgeStatus::ProtocolError,Auth::Denied).await;
                    }
                }
            }
        }
        // No more operations on this view after its command channel is gone.
        self.tasks.shutdown().await;
    }

    async fn command(&mut self, command: BridgeCommand) {
        match command {
            BridgeCommand::Open { id, url } => self.open(id, url).await,
            BridgeCommand::Send { id, data } => self.send(id, data).await,
            BridgeCommand::Close { id } => self.close_handle(id, false).await,
            BridgeCommand::Decide { allow } => self.decide(allow).await,
            BridgeCommand::Remember => self.remember().await,
            BridgeCommand::UpdateRuntime { runtime, game } => {
                self.update_runtime(runtime, game);
            }
        }
    }

    fn update_runtime(&mut self, runtime: Option<Value>, game: Option<Value>) {
        let snapshot = build_runtime_snapshot(runtime, game);
        if let Some(ctx) = self.config.write_context.as_mut() {
            if self.config.live_host_context {
                refresh_local_selection_context(ctx, wine_cellar::selection_context_app(&snapshot));
            }
            ctx.active = wine_cellar::active_session_from_snapshot(
                &snapshot,
                &ctx.installed,
                ctx.global_default.as_deref(),
                &ctx.per_app,
            );
        }
        self.config.runtime_snapshot = Some(snapshot);
    }

    async fn event(&mut self, event: ConnEvent) {
        match event {
            ConnEvent::Opened(id) => {
                if matches!(self.config.mode,BridgeMode::Declared(_)) && self.handles.contains_key(&id)
                    && (!matches!(self.auth,Auth::Once|Auth::Saved) || self.auth==Auth::Saved
                        && !self.config.grant.as_ref().is_some_and(BridgeGrant::allowed)){
                    self.abort_view(BridgeStatus::Revoked,Auth::Revoked).await;return;
                }
                let mut opened = false;
                if let Some(handle) = self.handles.get_mut(&id)
                    && matches!(&handle.state, HandleState::Connecting)
                {
                    handle.state = HandleState::Open {
                        role: Role::Observer,
                        gate: RateGate::new(Instant::now(), FRAME_LIMIT_FRAMES, FRAME_LIMIT_BYTES),
                        notify: RateGate::new(Instant::now(), NOTIFY_LIMIT_FRAMES, NOTIFY_LIMIT_BYTES),
                        requests: RequestGate::default(),
                        invalid: 0,
                        pending_state: None,
                        install_activity: None,
                    };
                    opened = true;
                }
                if opened {
                    let status = if self.auth == Auth::Saved {
                        BridgeStatus::AuthorizedSaved
                    } else {
                        BridgeStatus::AuthorizedOnce
                    };
                    if !self.health.on_connected(Instant::now()){
                        self.close_handle(id,true).await;return;
                    }
                    self.last_write_rejected = false;
                    let _ = self.output.send(BridgeOutput::Page(page_open(id))).await;
                    let _ = self.output.send(BridgeOutput::Status(status)).await;
                } else if let Some(tx) = self.senders.remove(&id) {
                    let _ = tx.try_send(ConnCommand::Close);
                }
            }
            ConnEvent::Frame(id, text) => self.frame(id, text).await,
            ConnEvent::Binary(id) => {
                // Late events from a retired connection cannot change the current view's status.
                if self.handles.contains_key(&id) {
                    self.fail_handle(id, BridgeStatus::ProtocolError).await;
                }
            }
            ConnEvent::PeerChanged(id) => {
                self.by_handle.remove(&id);
                self.senders.remove(&id);
                if self.handles.contains_key(&id) {
                    self.abort_view(BridgeStatus::BackendChanged, Auth::Denied).await;
                }
            }
            ConnEvent::Closed(id) => {
                if let Some(visit) = self.selection_visit() {
                    wine_cellar::retire_selection_handle(visit, id);
                }
                self.install_catalog.retire_handle(id);
                self.shown_registrations.remove(&id);
                self.by_handle.remove(&id);
                self.senders.remove(&id);
                if let Some(handle) = self.handles.remove(&id) {
                    if let BridgeMode::Declared(d)=self.config.mode {
                        if self.handles.is_empty(){
                            self.last_identity=None;
                        }
                        if matches!(handle.state,HandleState::Connecting){
                            // This page socket never opened. Retain only its
                            // id/declared URL, never frames, roles or reviews.
                            self.retry_unavailable(id,d.url.to_owned()).await;return;
                        }
                    }
                    // A late close from an old observer is per-transport when
                    // a newer verified connection is already serving this view.
                    // The last connection and manager-role loss remain visible.
                    if self.health.is_connected()
                        && matches!(&handle.state, HandleState::Open { role: Role::Observer, .. })
                        && self.handles.iter().any(|(&other_id, other)| {
                            other_id > id && matches!(&other.state, HandleState::Open { .. })
                        })
                    {
                        let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
                        return;
                    }
                    let status = match handle.state {
                        HandleState::Connecting => BridgeStatus::BackendUnavailable,
                        HandleState::Open { .. } | HandleState::AwaitingReview { .. } => BridgeStatus::Disconnected,
                    };
                    self.health.on_bridge_status(status, Instant::now());
                    if matches!(self.health.state(),wine_cellar::BackendConnectionState::RetryExhausted{..}){
                        self.finish_pending().await;
                    }
                    if self.handles.is_empty() {
                        // Allow a legitimately restarted Loader-owned FEX backend
                        // (new PID/inode, same verified on-disk hashes) to reconnect
                        // cleanly instead of failing closed as BackendChanged.
                        self.last_identity = None;
                        self.known_releases.clear();
                        self.install_catalog = InstallCatalogEpoch::default();
                        self.known_installed_tools.clear();
                    }
                    let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
                    let _ = self.output.send(BridgeOutput::Status(status)).await;
                }
            }
        }
    }

    fn next_open_deadline(&self)->Option<Instant>{
        if self.pending_open.is_empty() || matches!(self.auth,Auth::Denied|Auth::Revoked)
            || self.handles.values().any(|h|!matches!(h.state,HandleState::Open{..})){return None;}
        use wine_cellar::BackendConnectionState::*;
        match self.health.state(){
            RecoverableOffline{..}=>self.health.retry_deadline(),
            Connected|Disconnected=>Some(Instant::now()),
            RetryExhausted{..}|HaltedUnrecoverable{..}=>None,
        }
    }

    fn next_pending_state_deadline(&self) -> Option<Instant> {
        self.handles
            .values()
            .filter_map(|handle| match &handle.state {
                HandleState::Open {
                    role: Role::Manager,
                    gate,
                    pending_state: Some(_),
                    ..
                } => Some(gate.next_window_at()),
                _ => None,
            })
            .min()
    }

    async fn flush_pending_states(&mut self, now: Instant) {
        let mut ready: Vec<(u64, String, u64)> = Vec::new();
        for (&id, handle) in &mut self.handles {
            let HandleState::Open {
                role: Role::Manager,
                gate,
                pending_state,
                ..
            } = &mut handle.state
            else {
                continue;
            };
            let Some(body_len) = pending_state.as_ref().map(|(body,_)|body.len()) else {
                continue;
            };
            if gate.allow(now, body_len)
                && let Some((body,epoch)) = pending_state.take()
            {
                ready.push((id, body,epoch));
            }
        }
        for (id, body,epoch) in ready {
            // Never publish an older coalesced catalog after another handle
            // has delivered a newer verified catalog epoch.
            if epoch != self.install_catalog.epoch { continue; }
            if self.output.send(BridgeOutput::Page(page_message(id, &body))).await.is_ok() {
                self.install_catalog.publish(id,epoch);
            }
        }
    }

    async fn finish_pending(&mut self){
        for (id,_) in std::mem::take(&mut self.pending_open){
            let _=self.output.send(BridgeOutput::Page(page_close(id))).await;
        }
    }

    async fn retry_unavailable(&mut self,id:u64,url:String){
        self.health.on_bridge_status(BridgeStatus::BackendUnavailable,Instant::now());
        if self.health.is_retryable(){
            self.pending_open.insert(id,url);
            let _=self.output.send(BridgeOutput::Status(BridgeStatus::BackendUnavailable)).await;
        }else{
            let _=self.output.send(BridgeOutput::Page(page_close(id))).await;
            self.finish_pending().await;
            // Existing localized banner explicitly tells the user to reopen.
            let _=self.output.send(BridgeOutput::Status(BridgeStatus::Disconnected)).await;
        }
    }

    async fn open(&mut self,id:u64,url:String){self.open_attempt(id,url,false).await;}

    async fn open_attempt(&mut self, id: u64, url: String, timer:bool) {
        if id == 0 || id > MAX_ID || self.handles.contains_key(&id) {
            return;
        }
        let general_plugin = match &self.config.mode {
            BridgeMode::Declared(declaration) => {
                if !declaration::matches_url(declaration, &url)
                    || super::parse_loopback_target(&url).is_err()
                {
                    let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ProtocolError)).await;
                    return;
                }
                None
            }
            BridgeMode::GeneralizedLoopback { plugin_name } => {
                if grants::is_npu_plugin(plugin_name)
                    || declaration::validate_loopback_ws_url(&url).is_none()
                {
                    let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ProtocolError)).await;
                    return;
                }
                Some(plugin_name.clone())
            }
        };
        if matches!(self.auth, Auth::Denied | Auth::Revoked)
            || matches!(
                self.health.state(),
                wine_cellar::BackendConnectionState::HaltedUnrecoverable { .. }
            )
        {
            let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
            return;
        }
        // transport.js assigns increasing ids in a view, including general
        // sockets. Late events may never bind to a replacement transport.
        if !timer {
            if id <= self.view_id_high_water { return; }
            self.view_id_high_water = id;
        }
        if general_plugin.is_none() {
            if matches!(self.health.state(),wine_cellar::BackendConnectionState::RetryExhausted{..}) {
                let _=self.output.send(BridgeOutput::Page(page_close(id))).await;
                let _=self.output.send(BridgeOutput::Status(BridgeStatus::Disconnected)).await;
                return; // A page timer is never a user-initiated reopen.
            }
        }
        if self.auth == Auth::Saved && !self.config.grant.as_ref().is_some_and(BridgeGrant::allowed) {
            let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
            self.abort_view(BridgeStatus::Revoked, Auth::Revoked).await;
            return;
        }
        if self.handles.len()+self.pending_open.len() >= MAX_HANDLES {
            let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::TooManyConnections)).await;
            return;
        }
        let now = Instant::now();
        if now.saturating_duration_since(self.open_window) >= OPEN_WINDOW {
            self.open_window = now;
            self.opens = 0;
        }
        if self.opens >= OPEN_LIMIT {
            let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::TooManyConnections)).await;
            return;
        }
        self.opens += 1;
        if general_plugin.is_none() && !timer && self.health.is_retryable(){
            self.pending_open.insert(id,url);return;
        }
        if let BridgeMode::Declared(d) = &self.config.mode {
            tracing::info!(target: "aurora-decky-bridge", stage = "open", declaration = d.id,
                "declared local connection requested");
        }
        if let Some(plugin_name) = general_plugin {
            let url_check = url.clone();
            let verified = tokio::task::spawn_blocking(move || {
                super::verify_loopback_ws_for_plugin(&plugin_name, &url_check)
            })
            .await
            .unwrap_or(Err(super::LoopbackVerifyError::UnreadableProcfs));
            let (target, listener, allow_root) = match verified {
                Ok(v) => v,
                Err(_) => {
                    let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::BackendUnavailable)).await;
                    return;
                }
            };
            let pending_target = PendingWsTarget {
                url,
                port: target.port,
                expected_pid: listener.pid,
                verify_peer_pid: !allow_root,
            };
            self.handles.insert(
                id,
                Handle {
                    state: HandleState::AwaitingReview {
                        general_target: Some(pending_target.clone()),
                    },
                },
            );
            match self.auth {
                Auth::Once | Auth::Saved => {
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::AuthorizedOnce)).await;
                    self.spawn_general_connection(id, pending_target);
                }
                Auth::Unknown => {
                    if self.review.is_none() {
                        let until = Instant::now() + REVIEW;
                        self.review = Some(PendingReview { until, basis: None });
                        let review = Review::bridge(
                            REVIEW_ID,
                            until,
                            false,
                            declaration::GENERAL_LOOPBACK_WS_DISCLOSURE,
                            self.config.root,
                        );
                        if self.output.send(BridgeOutput::Ask(review)).await.is_err() {
                            self.abort_view(BridgeStatus::Denied, Auth::Denied).await;
                        }
                    }
                }
                Auth::Denied | Auth::Revoked => {}
            }
            return;
        }
        let expected_identity = if self.handles.is_empty() {
            None
        } else {
            self.last_identity.as_ref()
        };
        let verified=verify_backend(&self.config,expected_identity).await;
        let identity = match verified {
            Ok(identity) => {
                self.last_identity = Some(identity.clone());
                identity
            }
            Err(VerifyError::NotRunning) => {
                if self.handles.is_empty(){self.last_identity=None;}
                self.retry_unavailable(id,url).await;
                return;
            }
            Err(_) => {
                let _=self.output.send(BridgeOutput::Page(page_close(id))).await;
                self.abort_view(BridgeStatus::BackendChanged,Auth::Denied).await;
                return;
            }
        };
        self.handles.insert(
            id,
            Handle {
                state: HandleState::AwaitingReview { general_target: None },
            },
        );
        let disclosure = match &self.config.mode {
            BridgeMode::Declared(declaration) => declaration.disclosure,
            BridgeMode::GeneralizedLoopback { .. } => declaration::GENERAL_LOOPBACK_WS_DISCLOSURE,
        };
        match self.auth {
            Auth::Once | Auth::Saved => {
                let status = if self.auth == Auth::Saved {
                    BridgeStatus::AuthorizedSaved
                } else {
                    BridgeStatus::AuthorizedOnce
                };
                let _ = self.output.send(BridgeOutput::Status(status)).await;
                self.spawn_connection(id, identity.pid);
            }
            Auth::Unknown => {
                if self.review.is_none() {
                    let basis = if self.config.persistent {
                        match self.config.grant.clone() {
                            Some(grant) => tokio::task::spawn_blocking(move || grant.epoch()).await.ok().flatten(),
                            None => None,
                        }
                    } else {
                        None
                    };
                    let persistent = self.config.persistent && basis.is_some();
                    let until = Instant::now() + REVIEW;
                    self.review = Some(PendingReview { until, basis });
                    let review = Review::bridge(
                        REVIEW_ID,
                        until,
                        persistent,
                        disclosure,
                        self.config.root,
                    );
                    if self.output.send(BridgeOutput::Ask(review)).await.is_err() {
                        self.abort_view(BridgeStatus::Denied, Auth::Denied).await;
                    }
                }
            }
            Auth::Denied | Auth::Revoked => {}
        }
    }

    async fn send(&mut self, id: u64, data: String) {
        let Some(handle) = self.handles.get(&id) else {
            return;
        };
        if !matches!(&handle.state, HandleState::Open { .. }) {
            return;
        }
        if matches!(&self.config.mode, BridgeMode::GeneralizedLoopback { .. }) {
            if data.len() > MAX_GENERAL_CLIENT_FRAME_BYTES
                || data.replace('\\', "/").to_ascii_lowercase().contains("/run/vela-npu/power")
            {
                self.fail_handle(id, BridgeStatus::ProtocolError).await;
                return;
            }
            let Some(sender) = self.senders.get(&id).cloned() else {
                self.close_handle(id, true).await;
                return;
            };
            if sender.try_send(ConnCommand::Send(data)).is_err() {
                self.close_handle(id, true).await;
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::Disconnected)).await;
            }
            return;
        }
        let frame = match protocol::client_frame(&data) {
            Ok(frame) => frame,
            Err(ClientError::Oversize) => {
                self.fail_handle(id, BridgeStatus::ProtocolError).await;
                return;
            }
            Err(_) => {
                let mut close = false;
                if let Some(HandleState::Open { invalid, .. }) = self.handles.get_mut(&id).map(|handle| &mut handle.state) {
                    *invalid = invalid.saturating_add(1);
                    close = *invalid >= MAX_INVALID;
                }
                if close {
                    self.fail_handle(id, BridgeStatus::ProtocolError).await;
                }
                return;
            }
        };
        match frame {
            ClientFrame::Task => {
                let _ = self.begin_selection_attempt_before_task(&data);
                if self.config.write_policy == WritePolicy::ReadOnly {
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
                } else if self.config.default_write_consent {
                    // Default (non-strict) product mode: the host itself is the
                    // permission authority. After the same validation it issues
                    // a fresh receipt bound to this handle, the verified backend
                    // identity and the exact validated CompatWritePlan.
                    let resolved = self.resolve_default_write_task(data);
                    if let Ok(action @ CompatWriteAction::InstallTool { .. }) = wine_cellar::parse_task(&resolved)
                        && self.current_install_release(id,&action,&resolved).is_none()
                    {
                        self.reject_install_catalog(id).await;
                        return;
                    }
                    match self.default_write_receipt(id, &resolved).await {
                        Ok(Some(reviewed)) => self.handle_write_task(id, resolved, Some(reviewed)).await,
                        Ok(None) => {
                            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
                        }
                        Err(err) => self.report_write_validation_error(id, err).await,
                    }
                } else {
                    // Strict consent: the host's read-only connection review is
                    // never consent for a write and no write receipt exists.
                    self.handle_write_task(id, data, None).await;
                }
            }
            ClientFrame::RequestState => {
                let allowed = match self.handles.get_mut(&id).map(|handle| &mut handle.state) {
                    Some(HandleState::Open { requests, .. }) => requests.allow(Instant::now()),
                    _ => false,
                };
                if !allowed { return; }
                self.shown_registrations.remove(&id);
                let has_root=self.config.steam_root.is_some();
                let read = self.selection_projection();
                let live = if let Some(root) = self.config.steam_root.clone() {
                    tokio::task::spawn_blocking(move || {
                        read(None, Some(&root))
                    })
                    .await
                    .ok()
                    .flatten()
                } else {None};
                let (live, shown) = live.unzip();
                let tools=catalog_readback(has_root,live,self.config.tools.as_ref());
                let Some(text) = request_state_payload(tools.as_ref()) else {
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ToolsUnavailable)).await;
                    return;
                };
                if !self.verify_state_backend(id).await { return; }
                let Some(sender) = self.senders.get(&id).cloned() else {
                    self.close_handle(id, true).await;
                    return;
                };
                if sender.try_send(ConnCommand::Send(text)).is_err() {
                    self.close_handle(id, true).await;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::Disconnected)).await;
                    return;
                }
                if let Some(shown) = shown { self.shown_registrations.insert(id, shown); }
                if let Some(HandleState::Open { role, .. }) = self.handles.get_mut(&id).map(|handle| &mut handle.state) {
                    *role = Role::Manager;
                }
                // A state query authorizes backend status, not disclosure
                // of host preference diagnostics from the planning snapshot.
            }
        }
    }

    fn matches_shown_registration(
        &self, id: u64, action: &CompatWriteAction,
        registration: Option<&client::runtime_config::WineCellarRegistration>,
    ) -> bool {
        self.matches_shown_registration_for(id, action, registration, client::compat::WINE_CELLAR_NEEDS_ARM64)
    }

    fn matches_shown_registration_for(
        &self, id: u64, action: &CompatWriteAction,
        registration: Option<&client::runtime_config::WineCellarRegistration>, needs_registration: bool,
    ) -> bool {
        match action.named_selection() {
            Some(name) if needs_registration => registration.is_some_and(|witness|
                self.shown_registrations.get(&id).and_then(|rows| rows.get(name)) == Some(witness)),
            _ => registration.is_none(),
        }
    }

    async fn verify_state_backend(&mut self, id: u64) -> bool {
        let Some(bound) = self.last_identity.as_ref() else {
            self.abort_view(BridgeStatus::BackendChanged, Auth::Denied).await;
            return false;
        };
        #[cfg(not(test))]
        let verified = verify_backend(&self.config, Some(bound)).await;
        #[cfg(test)]
        let verified = match self.readonly_verifier_fixture {
            Some(verify) => verify(Some(bound)),
            None => verify_backend(&self.config, Some(bound)).await,
        };
        match verified {
            Ok(identity) => self.last_identity = Some(identity),
            Err(err) if err!=VerifyError::NotRunning => {
                self.abort_view(BridgeStatus::BackendChanged, Auth::Denied).await;
                return false;
            }
            Err(_) => {
                self.close_handle(id, true).await;
                self.health.on_bridge_status(BridgeStatus::BackendUnavailable,Instant::now());
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::BackendUnavailable)).await;
                return false;
            }
        }
        true
    }

    /// Invalidate every handle first. One root scan supplies only open manager
    /// sockets; a missing root, failed scan or undelivered request grants none.
    async fn refresh_manager_selections(&mut self, source: u64) -> bool {
        self.shown_registrations.clear();
        if !self.config.live_host_context { return true; }
        let read = self.selection_projection();
        let live = if let Some(root) = self.config.steam_root.clone() {
            tokio::task::spawn_blocking(move || read(None, Some(&root))).await.ok().flatten()
        } else { None };
        let Some((text, shown)) = live.and_then(|(rows, shown)|
            request_state_payload(Some(&rows)).map(|text| (text, shown))) else {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ToolsUnavailable)).await;
            return true;
        };
        // Refresh is another RequestState, not a new permission. Reuse the
        // explicit query's bound endpoint verification before sending any rows.
        if !self.verify_state_backend(source).await { return false; }
        for (&id, handle) in &self.handles {
            if matches!(&handle.state, HandleState::Open { role: Role::Manager, .. })
                && let Some(sender) = self.senders.get(&id)
                && sender.try_send(ConnCommand::Send(text.clone())).is_ok()
            {
                self.shown_registrations.insert(id, shown.clone());
            }
        }
        true
    }

    fn selection_projection(&self) -> SelectionProjection {
        #[cfg(test)]
        if let Some(read) = self.selection_projection_fixture { return read; }
        wine_cellar::selection_tools_snapshot
    }

    async fn send_page_notice(&self, id: u64, message: &str) {
        if let Some(envelope) = wine_cellar::notification_envelope(message) {
            let _ = self.output.send(BridgeOutput::Page(page_message(id, &envelope))).await;
        }
    }

    /// Default-mode only: resolve Wine Cellar 0.1.7's `steam_compatibility_tool`
    /// uninstall payload to a validated `(tool_name, directory_name)` using the
    /// verified backend's own `UpdateState` tool map or on-disk `compatibilitytools.d`
    /// metadata. Strict `compatibilitytools.d` confinement and active-tool guards
    /// still run unconditionally on the resolved target.
    fn resolve_default_write_task(&self, data: String) -> String {
        let Some((flavor, display_name, release_url, tag_name)) =
            wine_cellar::parse_uninstall_tool_descriptor(&data)
        else {
            return data;
        };
        let from_backend = self.known_installed_tools.iter().find(|entry| {
            entry.directory_name.is_some()
                && entry.display_name.eq_ignore_ascii_case(&display_name)
                && flavor
                    .as_deref()
                    .is_none_or(|f| f == "Unknown" || entry.flavor.eq_ignore_ascii_case(f))
                && release_url
                    .as_deref()
                    .is_none_or(|url| entry.release_url.as_deref() == Some(url))
                && tag_name
                    .as_deref()
                    .is_none_or(|tag| entry.tag_name.as_deref().is_none_or(|t| t == tag))
        });
        if let Some(entry) = from_backend
            && let Some(dir_name) = entry.directory_name.as_deref()
        {
            let tool_name = entry
                .internal_name
                .as_deref()
                .filter(|name| client::compat::is_valid_tool_name(name))
                .or_else(|| client::compat::is_valid_tool_name(dir_name).then_some(dir_name))
                .unwrap_or(dir_name);
            return json!({
                "type": "Task",
                "task": {
                    "type": "UninstallCompatibilityTool",
                    "uninstall": {
                        "tool_name": tool_name,
                        "directory_name": dir_name,
                    }
                }
            })
            .to_string();
        }
        let Some(ctx) = self.config.write_context.as_ref() else {
            return data;
        };
        let mut candidates = ctx.installed.clone();
        if let Some(root) = ctx.steam_root.as_deref() {
            merge_installed_tools(&mut candidates, wine_cellar::installed_tools(None, Some(root)));
        }
        let matched = candidates.iter().find(|entry| {
            !entry.valve_managed
                && (entry.display.eq_ignore_ascii_case(&display_name)
                    || entry.name.eq_ignore_ascii_case(&display_name)
                    || tag_name
                        .as_deref()
                        .is_some_and(|tag| entry.name.eq_ignore_ascii_case(tag)))
        });
        if let Some(entry) = matched
            && let Some(leaf) = entry
                .dir
                .as_deref()
                .and_then(|dir| dir.file_name())
                .and_then(|leaf| leaf.to_str())
                .filter(|leaf| client::compat::is_valid_dir_name(leaf))
        {
            return json!({
                "type": "Task",
                "task": {
                    "type": "UninstallCompatibilityTool",
                    "uninstall": {
                        "tool_name": entry.name,
                        "directory_name": leaf,
                    }
                }
            })
            .to_string();
        }
        if let Some(root) = ctx.steam_root.as_deref()
            && let Some((tool_name, leaf)) = wine_cellar::find_compat_vdf_tool_dir(
                root,
                &display_name,
                flavor.as_deref(),
                tag_name.as_deref(),
            )
        {
            return json!({
                "type": "Task",
                "task": {
                    "type": "UninstallCompatibilityTool",
                    "uninstall": {
                        "tool_name": tool_name,
                        "directory_name": leaf,
                    }
                }
            })
            .to_string();
        }
        data
    }

    /// Default (non-strict) product mode: validate the exact request first and
    /// let the host issue a fresh one-shot receipt bound to this handle, the
    /// currently verified backend identity and the validated plan's canonical
    /// key. No page-supplied permission claim is consulted.
    /// Compare the exact canonical page-visible release against the host's
    /// current verified catalog. The page cannot furnish an alternative
    /// asset, stale URL/tag, or a substitute release after a refresh.
    fn current_install_release(&self,id:u64,action:&CompatWriteAction,request:&str) -> Option<(u64,&Value)> {
        let epoch = self.install_catalog.current(id)?;
        let CompatWriteAction::InstallTool { flavor,tag,release_url,.. } = action else { return None; };
        let release = self.known_releases.get(&(flavor.clone(),release_url.clone()))?;
        if release.get("tag_name").and_then(Value::as_str) != Some(tag.as_str()) { return None; }
        let shown = wine_cellar::extract_install_release(request)?;
        let expected = protocol::project_release(release).ok()?;
        (shown == expected).then_some((epoch,release))
    }

    async fn reject_install_catalog(&mut self,id:u64) {
        // No replay/implicit retry: a new catalog delivery and explicit page
        // selection/confirmation are required by the existing product flow.
        self.install_catalog.retire_handle(id);
        self.last_write_rejected = true;
        self.send_page_notice(id,"The release list changed or is not confirmed. Refresh and review the release again.").await;
        let _ = self.output.send(BridgeOutput::Status(BridgeStatus::MessageRejected)).await;
    }

    async fn default_write_receipt(
        &mut self,
        id: u64,
        data: &str,
    ) -> Result<Option<ReviewedWrite>, TaskValidationError> {
        let declaration = match &self.config.mode {
            BridgeMode::Declared(declaration) => *declaration,
            BridgeMode::GeneralizedLoopback { .. } => return Ok(None),
        };
        let Some(identity) = self.last_identity.clone() else {
            return Ok(None);
        };
        let Some(mut ctx) = self.config.write_context.clone() else {
            return Ok(None);
        };
        let live_host_context = self.config.live_host_context;
        let runtime_snapshot = self.config.runtime_snapshot.clone();
        let request = data.to_owned();
        let Ok((ctx, planned)) = tokio::task::spawn_blocking(move || {
            if let Some(root) = ctx.steam_root.as_deref() {
                let live = wine_cellar::installed_tools(None, Some(root));
                if live_host_context {
                    ctx.installed = live;
                } else {
                    merge_installed_tools(&mut ctx.installed, live);
                }
            }
            if live_host_context {
                let app_id = match wine_cellar::parse_task(&request) {
                    Ok(CompatWriteAction::SelectAppTool { app_id, .. }) => Some(app_id),
                    _ => runtime_snapshot.as_ref().and_then(wine_cellar::selection_context_app),
                };
                refresh_local_selection_context(&mut ctx, app_id);
            }
            if let Some(snap) = runtime_snapshot.as_ref() {
                ctx.active = wine_cellar::active_session_from_snapshot(
                    snap,
                    &ctx.installed,
                    ctx.global_default.as_deref(),
                    &ctx.per_app,
                );
            }
            let planned = wine_cellar::validate_reviewed_task(&ctx, &request);
            (ctx, planned)
        })
        .await
        else {
            return Err(TaskValidationError::Policy(
                CompatWriteError::UnverifiedCompatRoot,
            ));
        };
        self.config.write_context = Some(ctx.clone());
        let (plan, named_registration) = planned?;
        if !self.matches_shown_registration(id, &plan.action, named_registration.as_ref()) {
            return Err(TaskValidationError::Policy(CompatWriteError::SelectionRegistrationChanged));
        }
        let install_catalog_epoch = if matches!(&plan.action,CompatWriteAction::InstallTool { .. }) {
            let Some((epoch,_)) = self.current_install_release(id,&plan.action,data) else { return Ok(None); };
            Some(epoch)
        } else { None };
        let key = wine_cellar::grant_key(declaration, &plan);
        Ok(Some(ReviewedWrite {
            handle_id: id,
            install_catalog_epoch,
            named_registration,
            identity,
            until: Instant::now() + REVIEW,
            key,
            fresh: ctx,
            plan_bound: true,
        }))
    }

    async fn clear_stale_write_rejection(&mut self) {
        if !self.last_write_rejected {
            return;
        }
        self.last_write_rejected = false;
        let status = if self.auth == Auth::Saved {
            BridgeStatus::AuthorizedSaved
        } else {
            BridgeStatus::AuthorizedOnce
        };
        let _ = self.output.send(BridgeOutput::Status(status)).await;
    }

    /// Same page-visible classification as the write handler's validation.
    async fn report_write_validation_error(&mut self, id: u64, err: TaskValidationError) {
        let reason: &'static str = match &err {
            TaskValidationError::Parse(TaskParseError::Oversize) => "parse_oversize",
            TaskValidationError::Parse(TaskParseError::Malformed) => "parse_malformed",
            TaskValidationError::Parse(TaskParseError::UnsupportedTask) => "parse_unsupported",
            TaskValidationError::Policy(CompatWriteError::ReadOnlyRejected) => "read_only",
            TaskValidationError::Policy(CompatWriteError::MissingTool(_)) => "missing_tool",
            TaskValidationError::Policy(CompatWriteError::ActiveToolInUse { .. }) => "active_tool_in_use",
            TaskValidationError::Policy(CompatWriteError::SymlinkRejected) => "symlink_rejected",
            TaskValidationError::Policy(CompatWriteError::PathOutsideCompatDir) => "path_outside_compat_dir",
            TaskValidationError::Policy(CompatWriteError::ProtectedSystemTool(_)) => "protected_system_tool",
            TaskValidationError::Policy(CompatWriteError::UnverifiedCompatRoot) => "unverified_compat_root",
            TaskValidationError::Policy(CompatWriteError::ToolAlreadyExists(_)) => "tool_already_exists",
            TaskValidationError::Policy(CompatWriteError::IoFailed(_)) => "io_failed",
            TaskValidationError::Policy(_) => "policy_rejected",
        };
        tracing::warn!(
            target: "aurora-decky-bridge",
            stage = "write_validate",
            handle = id,
            reason,
            "rejected Wine Cellar write task"
        );
        match err {
            TaskValidationError::Parse(TaskParseError::Oversize) => {
                self.fail_handle(id, BridgeStatus::ProtocolError).await;
            }
            TaskValidationError::Parse(_) => {
                self.last_write_rejected = true;
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::MessageRejected)).await;
            }
            TaskValidationError::Policy(CompatWriteError::ReadOnlyRejected) => {
                self.last_write_rejected = true;
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            }
            TaskValidationError::Policy(CompatWriteError::SelectionRegistrationChanged) => {
                self.last_write_rejected = true;
                self.send_page_notice(id, &CompatWriteError::SelectionRegistrationChanged.to_string()).await;
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ToolsUnavailable)).await;
            }
            TaskValidationError::Policy(CompatWriteError::MissingTool(_)) => {
                // Do not return fallback settings to a plugin from a failed plan.
                self.last_write_rejected = true;
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ToolsUnavailable)).await;
            }
            TaskValidationError::Policy(_) => {
                self.last_write_rejected = true;
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::MessageRejected)).await;
            }
        }
    }

    fn selection_visit(&self) -> Option<wine_cellar::SelectionVisit> {
        self.selection_visit.as_ref().map(|guard| guard.visit)
    }

    fn begin_selection_attempt_before_task(&mut self, data: &str) -> Option<u64> {
        let visit = self.selection_visit()?;
        let attempt = wine_cellar::begin_selection_attempt_before_task(visit, data)?;
        self.selection_attempt = attempt;
        Some(attempt)
    }

    fn selection_still_current(
        &self,
        id: u64,
        reviewed: &ReviewedWrite,
        visit: wine_cellar::SelectionVisit,
        attempt: u64,
    ) -> bool {
        self.config.write_policy != WritePolicy::ReadOnly
            && matches!(self.auth, Auth::Once | Auth::Saved)
            && !self.events.is_closed()
            && self.selection_visit() == Some(visit)
            && visit.owner == self.config.owner.filter(|&owner| owner != 0)
            && attempt != 0
            && self.selection_attempt == attempt
            && matches!(
                self.handles.get(&id).map(|handle| &handle.state),
                Some(HandleState::Open { .. })
            )
            && reviewed.matches_subject(id, self.last_identity.as_ref())
    }

    fn publish_selection_outcome(
        &self,
        id: u64,
        reviewed: &ReviewedWrite,
        ticket: &wine_cellar::SelectionTicket,
        action: &CompatWriteAction,
        succeeded: bool,
    ) -> bool {
        if !succeeded || !self.selection_still_current(id, reviewed, ticket.visit, ticket.attempt) {
            wine_cellar::clear_selection_for_visit(ticket.visit);
            return false;
        }
        wine_cellar::remember_applied_selection(ticket, action)
    }

    async fn handle_write_task(&mut self, id: u64, data: String, reviewed: Option<ReviewedWrite>) {
        let selection_attempt = self.begin_selection_attempt_before_task(&data);
        // A receipt may narrow a write-enabled connection, never elevate a
        // read-only declaration. Keep this gate here as well as in send(Task):
        // a future native approval callback must not be able to skip it.
        if self.config.write_policy == WritePolicy::ReadOnly {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            return;
        }
        // A page Task cannot use the host's planning snapshot as an oracle
        // about other games, installed tools or local paths. First require a
        // fresh native receipt and exact request-only arguments. Parsing does
        // not validate the local target or authorize a mutation.
        let Some(reviewed) = reviewed.filter(|r| r.matches_subject(id, self.last_identity.as_ref())) else {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            return;
        };
        let BridgeMode::Declared(declaration) = self.config.mode else {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            return;
        };
        let Ok(action) = wine_cellar::parse_task(&data) else {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            return;
        };
        if matches!(&action,CompatWriteAction::InstallTool { .. })
            && !reviewed.install_catalog_epoch.is_some_and(|epoch|
                self.current_install_release(id,&action,&data).is_some_and(|(current,_)|current == epoch))
        {
            self.reject_install_catalog(id).await;
            return;
        }
        // This object supplies the request key only; never execute it. A
        // native review must match this request key before host validation.
        // The host's default-mode receipt is plan-bound: it is checked against
        // the validated plan's canonical key below instead.
        let request_only = client::compat::CompatWritePlan {
            action, confined_path: None, fallback_notice: None,
        };
        let raw_key = wine_cellar::grant_key(declaration, &request_only);
        if !reviewed.plan_bound
            && !reviewed.matches(id, self.last_identity.as_ref(), &raw_key)
        {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            return;
        }
        let raw_request = data.clone();
        let ctx = reviewed.fresh.clone();
        let planned = tokio::task::spawn_blocking(move || wine_cellar::validate_reviewed_task(&ctx, &data))
            .await
            .unwrap_or(Err(TaskValidationError::Policy(
                CompatWriteError::UnverifiedCompatRoot,
            )));
        // Planning is blocking I/O; do not classify its result against an
        // expired receipt or a closed view.
        let still_bound = if reviewed.plan_bound {
            reviewed.matches_subject(id, self.last_identity.as_ref())
        } else {
            reviewed.matches(id, self.last_identity.as_ref(), &raw_key)
        };
        if !still_bound || self.events.is_closed() {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            return;
        }
        let (plan, named_registration) = match planned {
            Ok(planned) => planned,
            Err(err) => {
                self.report_write_validation_error(id, err).await;
                return;
            }
        };

        let key = wine_cellar::grant_key(declaration, &plan);
        if !reviewed.matches(id, self.last_identity.as_ref(), &key) {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            return;
        }
        if reviewed.named_registration != named_registration
            || !self.matches_shown_registration(id, &plan.action, named_registration.as_ref())
        {
            self.report_write_validation_error(id, TaskValidationError::Policy(
                CompatWriteError::SelectionRegistrationChanged,
            )).await;
            return;
        }

        // Re-verify backend identity before executing any approved mutation.
        #[cfg(not(test))]
        let verified = verify_backend(&self.config, Some(&reviewed.identity)).await;
        #[cfg(test)]
        let verified = match self.readonly_verifier_fixture {
            Some(verify) => verify(Some(&reviewed.identity)),
            None => verify_backend(&self.config, Some(&reviewed.identity)).await,
        };
        match verified {
            Ok(identity) => self.last_identity = Some(identity),
            Err(VerifyError::Changed) => {
                self.abort_view(BridgeStatus::BackendChanged, Auth::Denied).await;
                return;
            }
            Err(_) => {
                self.close_handle(id, true).await;
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::BackendUnavailable)).await;
                return;
            }
        }

        if Instant::now() >= reviewed.until || self.events.is_closed() {
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
            return;
        }
        let approval = WriteApproval::for_plan(&plan);
        // Recheck immediately before any local mutation or backend install
        // task, even when the prior receipt and verified endpoint still match.
        if let Err(err) = ensure_local_selection_scope(&plan.action) {
            self.last_write_rejected = true;
            self.send_page_notice(id, &err.to_string()).await;
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::MessageRejected)).await;
            return;
        }
        match &plan.action {
            CompatWriteAction::SelectAppTool { .. } | CompatWriteAction::SetGlobalDefault { .. } => {
                let Some(visit) = self.selection_visit() else {
                    self.last_write_rejected = true;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
                    return;
                };
                let Some(attempt) = selection_attempt else {
                    self.last_write_rejected = true;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
                    return;
                };
                let Some(identity) = self.last_identity.clone().filter(|current| *current == reviewed.identity) else {
                    self.last_write_rejected = true;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
                    return;
                };
                let backend = wine_cellar::SelectionBackend { handle_id: id, identity };
                let Some(ticket) = wine_cellar::arm_selection_ticket(visit, backend, attempt) else {
                    self.last_write_rejected = true;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected)).await;
                    return;
                };
                let active = reviewed.fresh.active.clone();
                let plan_copy = plan.clone();
                let root = reviewed.fresh.steam_root.clone();
                let reviewed_registration = reviewed.named_registration.clone();
                let result = tokio::task::spawn_blocking(move || {
                    apply_local_selection(&plan_copy, &approval, &active, root.as_deref(),
                        reviewed_registration.as_ref())
                })
                .await
                .unwrap_or(Err(CompatWriteError::IoFailed("selection task cancelled".into())));
                match result {
                    Ok(()) => {
                        // This is only a local execution result, not durable
                        // persistence. Never publish a selection diagnostic
                        // merely because a page request was validated, or after
                        // the handle/view/backend/attempt stopped being current.
                        if !self.selection_still_current(id, &reviewed, visit, attempt) {
                            wine_cellar::clear_selection_for_visit(visit);
                            return;
                        }
                        let _ = self.publish_selection_outcome(id, &reviewed, &ticket, &plan.action, true);
                        if let Some(ctx) = self.config.write_context.as_mut() {
                            let app_id = match &plan.action {
                                CompatWriteAction::SelectAppTool { app_id, .. } => Some(*app_id),
                                _ => None,
                            };
                            refresh_local_selection_context(ctx, app_id);
                        }
                        self.clear_stale_write_rejection().await;
                        self.send_page_notice(id, &plan.disclosure()).await;
                    }
                    Err(err) => {
                        wine_cellar::clear_selection_for_visit(visit);
                        if !self.selection_still_current(id, &reviewed, visit, attempt) {
                            return;
                        }
                        self.last_write_rejected = true;
                        self.send_page_notice(id, &err.to_string()).await;
                        let _ = self.output.send(BridgeOutput::Status(BridgeStatus::MessageRejected)).await;
                    }
                }
            }
            CompatWriteAction::RemoveTool {
                tool_name,
                dir_name,
            } => {
                let Some(steam_root) = reviewed.fresh.steam_root.clone() else {
                    self.last_write_rejected = true;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ToolsUnavailable)).await;
                    return;
                };
                let active = reviewed.fresh.active.clone();
                let removed_name = tool_name.clone();
                let removed_dir = dir_name.clone();
                let plan_copy = plan.clone();
                let result = tokio::task::spawn_blocking(move || {
                    execute_confined_remove(&plan_copy, &approval, &active, &steam_root)
                })
                .await
                .unwrap_or(Err(CompatWriteError::IoFailed("remove task cancelled".into())));
                match result {
                    Ok(notice) => {
                        if let Some(ctx) = self.config.write_context.as_mut() {
                            // A manifest may expose more than one key for this
                            // directory. Keep unrelated same-name registrations.
                            ctx.installed.retain(|entry| match (plan.confined_path.as_deref(), entry.dir.as_deref()) {
                                (Some(removed), Some(dir)) => dir != removed,
                                _ => !entry.name.eq_ignore_ascii_case(&removed_name),
                            });
                        }
                        self.known_installed_tools.retain(|t| match t.directory_name.as_deref() {
                            Some(dir) => !dir.eq_ignore_ascii_case(&removed_dir),
                            None => !t.internal_name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(&removed_name)),
                        });
                        self.clear_stale_write_rejection().await;
                        if let Some(fallback) = notice {
                            self.send_page_notice(id, &fallback.message).await;
                        } else {
                            self.send_page_notice(id, &plan.disclosure()).await;
                        }
                        self.refresh_manager_selections(id).await;
                    }
                    Err(CompatWriteError::MissingTool(notice)) => {
                        self.last_write_rejected = true;
                        self.send_page_notice(id, &notice.message).await;
                        let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ToolsUnavailable)).await;
                    }
                    Err(err) => {
                        self.last_write_rejected = true;
                        self.send_page_notice(id, &err.to_string()).await;
                        let _ = self.output.send(BridgeOutput::Status(BridgeStatus::MessageRejected)).await;
                    }
                }
            }
            CompatWriteAction::InstallTool { .. } => {
                // Recheck the same catalog epoch and exact visible release
                // after the existing plan/approval/backend/scope checks.
                // A missing release never falls back to untrusted page text
                // or to a minimal url/tag-only install task.
                let Some(validated_release) = self.current_install_release(id,&plan.action,&raw_request)
                    .filter(|(epoch,_)|reviewed.install_catalog_epoch == Some(*epoch))
                    .map(|(_,release)|release.clone()) else {
                    self.reject_install_catalog(id).await;
                    return;
                };
                let Some(rebuilt) = wine_cellar::build_backend_install_task_with_release(
                    &plan, Some(&validated_release),
                ) else {
                    self.reject_install_catalog(id).await;
                    return;
                };
                let Some(sender) = self.senders.get(&id).cloned() else {
                    self.close_handle(id, true).await;
                    return;
                };
                if sender.try_send(ConnCommand::Send(rebuilt)).is_err() {
                    self.close_handle(id, true).await;
                    let _ = self.output.send(BridgeOutput::Status(BridgeStatus::Disconnected)).await;
                } else {
                    self.clear_stale_write_rejection().await;
                }
            }
        }
    }

    async fn frame(&mut self, id: u64, text: String) {
        self.frame_at(id, text, Instant::now()).await;
    }

    async fn frame_at(&mut self, id: u64, text: String, now: Instant) {
        let Some(handle) = self.handles.get(&id) else {
            return;
        };
        let HandleState::Open { role, .. } = &handle.state else {
            return;
        };
        let role = *role;
        if matches!(&self.config.mode, BridgeMode::GeneralizedLoopback { .. }) {
            let allowed = match self.handles.get_mut(&id).map(|handle| &mut handle.state) {
                Some(HandleState::Open { gate, .. }) => gate.allow(now, text.len()),
                _ => false,
            };
            if allowed {
                let _ = self.output.send(BridgeOutput::Page(page_message(id, &text))).await;
            } else {
                self.close_handle(id, true).await;
                let _ = self.output.send(BridgeOutput::Status(BridgeStatus::ProtocolError)).await;
            }
            return;
        }
        let mut page = None;
        let mut published_epoch = None;
        let mut status = None;
        match protocol::backend_frame(&text) {
            Ok(BackendFrame::UpdateState(value)) => {
                if role == Role::Manager {
                    if let Some(mut catalog) = protocol::extract_backend_catalog(&text) {
                        let state = &value["app_state"];
                        // A duplicated page key cannot authorize either of its
                        // potentially different host-only release records.
                        let mut shown = BTreeMap::new();
                        if let Some(flavors) = state["available_flavors"].as_array() {
                            for flavor in flavors {
                                if let (Some(name), Some(items)) =
                                    (flavor["flavor"].as_str(), flavor["releases"].as_array())
                                {
                                    for release in items {
                                        if let Some(url) = release["url"].as_str() {
                                            shown.entry((name.to_owned(), url.to_owned()))
                                                .and_modify(|item| *item = None)
                                                .or_insert(Some(release));
                                        }
                                    }
                                }
                            }
                        }
                        catalog.releases.retain(|key, host| {
                            shown.get(key).and_then(|item| *item).is_some_and(|page| {
                                protocol::project_release(host).as_ref().ok() == Some(page)
                            })
                        });
                        let checking = state["updater_state"].as_str() == Some("Checking");
                        let checked = state["updater_last_check"].as_u64();
                        let changed = self.known_releases != catalog.releases;
                        self.install_catalog.observe(checking,checked,changed);
                        self.known_releases = catalog.releases;
                        // A new inventory or a finished/replaced install task
                        // invalidates the native selection witnesses, not just
                        // the backend's uninstall descriptors. Repeated progress
                        // and RequestState echoes must not start a refresh loop.
                        let activity = state["in_progress"]["url"].as_str()
                            .or_else(|| state["in_progress"]["name"].as_str())
                            .or_else(|| state["task_queue"].get(0)?["install"]["release"]["url"].as_str());
                        let mut completed = false;
                        if let Some(HandleState::Open { install_activity, .. }) =
                            self.handles.get_mut(&id).map(|h| &mut h.state)
                            && install_activity.as_deref() != activity
                        {
                            completed = install_activity.is_some();
                            *install_activity = activity.map(str::to_owned);
                        }
                        let inventory_changed = self.known_installed_tools != catalog.installed_tools;
                        self.known_installed_tools = catalog.installed_tools;
                        if (inventory_changed || completed) && !self.refresh_manager_selections(id).await {
                            return;
                        }
                    } else {
                        self.install_catalog.invalidate();
                        self.known_releases.clear();
                        self.known_installed_tools.clear();
                        self.shown_registrations.clear();
                    }
                    let epoch = self.install_catalog.epoch;
                    let body = value.to_string();
                    let body_len = body.len();
                    match self.handles.get_mut(&id).map(|handle| &mut handle.state) {
                        Some(HandleState::Open {
                            gate,
                            pending_state,
                            ..
                        }) => {
                            if gate.allow(now, body_len) {
                                *pending_state = None;
                                page = Some(page_message(id, &body));
                                published_epoch = Some(epoch);
                            } else if body_len <= gate.limit_bytes() {
                                // Validated full-state snapshots are idempotent: coalesce
                                // high-frequency download progress bursts instead of
                                // closing the verified manager socket with ProtocolError.
                                *pending_state = Some((body,epoch));
                                tracing::debug!(
                                    target: "aurora-decky-bridge",
                                    stage = "frame",
                                    handle = id,
                                    bytes = body_len,
                                    "coalesced validated UpdateState burst within rate gate"
                                );
                            } else {
                                status = Some(BridgeStatus::ProtocolError);
                            }
                        }
                        _ => {
                            status = Some(BridgeStatus::ProtocolError);
                        }
                    }
                }
            }
            Ok(BackendFrame::Notification(notification)) => {
                if role == Role::Observer {
                    let envelope = json!({"type": "Notification", "notification": notification}).to_string();
                    let allowed = match self.handles.get_mut(&id).map(|handle| &mut handle.state) {
                        Some(HandleState::Open { notify, .. }) => notify.allow(now, envelope.len()),
                        _ => false,
                    };
                    if allowed {
                        page = Some(page_message(id, &envelope));
                    } else {
                        status = Some(BridgeStatus::ProtocolError);
                    }
                }
            }
            Ok(BackendFrame::Ignore) => {}
            Err(ProtocolError::UnknownType) => {
                let mut close = false;
                if let Some(HandleState::Open { invalid, .. }) = self.handles.get_mut(&id).map(|handle| &mut handle.state) {
                    *invalid = invalid.saturating_add(1);
                    close = *invalid >= MAX_INVALID;
                }
                if close {
                    status = Some(BridgeStatus::ProtocolError);
                }
            }
            Err(_) => status = Some(BridgeStatus::MessageRejected),
        }
        if let Some(value) = page {
            if self.output.send(BridgeOutput::Page(value)).await.is_ok()
                && let Some(epoch) = published_epoch {
                self.install_catalog.publish(id,epoch);
            }
        }
        if let Some(status) = status {
            if role == Role::Manager { self.install_catalog.invalidate(); }
            tracing::warn!(
                target: "aurora-decky-bridge",
                stage = "frame",
                handle = id,
                status = ?status,
                "closing local bridge handle after backend frame fault"
            );
            self.close_handle(id, true).await;
            let _ = self.output.send(BridgeOutput::Status(status)).await;
        }
    }

    async fn decide(&mut self, allow: bool) {
        let Some(pending) = self.review.take() else {
            return;
        };
        if allow && Instant::now() < pending.until {
            if self.auth == Auth::Unknown {
                self.auth = Auth::Once;
            }
            let status = if self.auth == Auth::Saved {
                BridgeStatus::AuthorizedSaved
            } else {
                BridgeStatus::AuthorizedOnce
            };
            let _ = self.output.send(BridgeOutput::Status(status)).await;
            self.connect_awaiting().await;
        } else {
            self.auth = Auth::Denied;
            self.close_awaiting().await;
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::Denied)).await;
        }
    }

    async fn remember(&mut self) {
        let Some(pending) = self.review.take() else {
            return;
        };
        let now = Instant::now();
        let Some(grant) = self.config.grant.clone() else {
            self.fail_save().await;
            return;
        };
        if !self.config.persistent || now >= pending.until {
            self.auth = Auth::Denied;
            self.close_awaiting().await;
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::Denied)).await;
            return;
        }
        let Some(basis) = pending.basis else {
            self.fail_save().await;
            return;
        };
        let until = pending.until;
        let events = self.events.clone();
        let stored = grant.clone();
        let result = tokio::task::spawn_blocking(move || {
            if Instant::now() >= until || events.is_closed() {
                return Err(grants::RememberError::Failed);
            }
            let saved = stored.remember(basis, || Instant::now() < until && !events.is_closed())?;
            if Instant::now() >= until || events.is_closed() {
                if matches!(saved, grants::Saved::Added) {
                    let _ = stored.rollback_created();
                }
                return Err(grants::RememberError::Failed);
            }
            Ok(saved)
        })
        .await;
        if matches!(result, Ok(Ok(_))) {
            self.auth = Auth::Saved;
            let _ = self.output.send(BridgeOutput::Status(BridgeStatus::AuthorizedSaved)).await;
            self.connect_awaiting().await;
        } else {
            self.fail_save().await;
        }
    }

    async fn fail_save(&mut self) {
        self.auth = Auth::Denied;
        self.close_awaiting().await;
        let _ = self.output.send(BridgeOutput::SaveFailed).await;
        let _ = self.output.send(BridgeOutput::Status(BridgeStatus::Denied)).await;
    }

    async fn timeout(&mut self) {
        if self.review.take().is_none() {
            return;
        }
        self.auth = Auth::Denied;
        let _ = self.output.send(BridgeOutput::Expired(REVIEW_ID)).await;
        self.close_awaiting().await;
        let _ = self.output.send(BridgeOutput::Status(BridgeStatus::Denied)).await;
    }

    async fn revocation(&mut self, event: Result<grants::Revocation, broadcast::error::RecvError>) {
        match event {
            Ok(event) => {
                let matched = self.config.grant.as_ref().is_some_and(|grant| {
                    grant.owner == event.owner && grant.grant_id().as_deref() == Some(event.id.as_str())
                });
                if matched {
                    self.abort_view(BridgeStatus::Revoked, Auth::Revoked).await;
                }
            }
            Err(broadcast::error::RecvError::Lagged(_)) => {
                if self.auth == Auth::Saved && self.config.grant.as_ref().is_some_and(|grant| !grant.allowed()) {
                    self.abort_view(BridgeStatus::Revoked, Auth::Revoked).await;
                }
            }
            Err(broadcast::error::RecvError::Closed) => {}
        }
    }

    async fn connect_awaiting(&mut self) {
        let ids: Vec<u64> = self
            .handles
            .iter()
            .filter(|(_, handle)| matches!(&handle.state, HandleState::AwaitingReview { .. }))
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            self.connect_after_auth(id).await;
        }
    }

    async fn connect_after_auth(&mut self, id: u64) {
        let Some(handle) = self.handles.get(&id) else {
            return;
        };
        if let HandleState::AwaitingReview {
            general_target: Some(target),
        } = &handle.state
        {
            let target = target.clone();
            if let BridgeMode::GeneralizedLoopback { plugin_name } = &self.config.mode {
                let plugin_name = plugin_name.clone();
                let url_check = target.url.clone();
                let recheck = tokio::task::spawn_blocking(move || {
                    super::verify_loopback_ws_for_plugin(&plugin_name, &url_check)
                })
                .await
                .unwrap_or(Err(super::LoopbackVerifyError::UnreadableProcfs));
                match recheck {
                    Ok((_, listener, allow_root)) => {
                        let refreshed = PendingWsTarget {
                            url: target.url,
                            port: target.port,
                            expected_pid: listener.pid,
                            verify_peer_pid: !allow_root,
                        };
                        self.spawn_general_connection(id, refreshed);
                    }
                    Err(_) => {
                        self.close_handle(id, true).await;
                        let _ = self.output.send(BridgeOutput::Status(BridgeStatus::BackendUnavailable)).await;
                    }
                }
            }
            return;
        }
        let identity = match verify_backend(&self.config, self.last_identity.as_ref()).await {
            Ok(identity) => {
                self.last_identity = Some(identity.clone());
                identity
            }
            Err(err) if err!=VerifyError::NotRunning => {
                let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
                self.abort_view(BridgeStatus::BackendChanged, Auth::Denied).await;
                return;
            }
            Err(_) => {
                self.close_handle(id,false).await;
                if self.handles.is_empty(){self.last_identity=None;}
                let BridgeMode::Declared(d)=self.config.mode else{return;};
                self.retry_unavailable(id,d.url.to_owned()).await;return;
            }
        };
        if self.handles.contains_key(&id) {
            self.spawn_connection(id, identity.pid);
        }
    }

    fn spawn_connection(&mut self, id: u64, expected_pid: u32) {
        let BridgeMode::Declared(declaration) = self.config.mode else {
            return;
        };
        let (tx, rx) = mpsc::channel(8);
        self.senders.insert(id, tx);
        if let Some(handle) = self.handles.get_mut(&id) {
            handle.state = HandleState::Connecting;
        }
        let target = declaration.target;
        let url = declaration.url.to_owned();
        let events = self.conn_tx.clone();
        let abort = self.tasks.spawn(async move {
            connection(id, target, url, expected_pid, PeerChecks::EveryRequest, rx, events).await;
        });
        self.by_handle.insert(id, abort);
    }

    fn spawn_general_connection(&mut self, id: u64, target: PendingWsTarget) {
        let (tx, rx) = mpsc::channel(8);
        self.senders.insert(id, tx);
        if let Some(handle) = self.handles.get_mut(&id) {
            handle.state = HandleState::Connecting;
        }
        let events = self.conn_tx.clone();
        let abort = self.tasks.spawn(async move {
            connection(
                id,
                ("127.0.0.1", target.port),
                target.url,
                target.expected_pid,
                PeerChecks::General { on_open: target.verify_peer_pid },
                rx,
                events,
            )
            .await;
        });
        self.by_handle.insert(id, abort);
    }

    async fn close_awaiting(&mut self) {
        let ids: Vec<u64> = self
            .handles
            .iter()
            .filter(|(_, handle)| matches!(&handle.state, HandleState::AwaitingReview { .. }))
            .map(|(&id, _)| id)
            .collect();
        for id in ids {
            self.close_handle(id, true).await;
        }
    }

    async fn close_handle(&mut self, id: u64, notify_page: bool) {
        if let Some(visit) = self.selection_visit() {
            wine_cellar::retire_selection_handle(visit, id);
        }
        self.install_catalog.retire_handle(id);
        self.shown_registrations.remove(&id);
        self.pending_open.remove(&id);
        let state = self.handles.remove(&id).map(|handle| handle.state);
        if let Some(task) = self.by_handle.remove(&id) { task.abort(); }
        if state.is_some() && self.handles.is_empty() {
            self.last_identity = None;
            self.known_releases.clear();
            self.install_catalog = InstallCatalogEpoch::default();
            self.known_installed_tools.clear();
        }
        if let Some(tx) = self.senders.remove(&id) {
            let _ = tx.try_send(ConnCommand::Close);
        }
        if notify_page && state.is_some() {
            let _ = self.output.send(BridgeOutput::Page(page_close(id))).await;
        }
        if matches!(state, Some(HandleState::AwaitingReview { .. }))
            && self.review.is_some()
            && !self.handles.values().any(|handle| matches!(&handle.state, HandleState::AwaitingReview { .. }))
            && self.review.take().is_some()
        {
            let _ = self.output.send(BridgeOutput::Expired(REVIEW_ID)).await;
        }
    }

    async fn fail_handle(&mut self, id: u64, status: BridgeStatus) {
        self.close_handle(id, true).await;
        let _ = self.output.send(BridgeOutput::Status(status)).await;
    }

    async fn abort_view(&mut self, status: BridgeStatus, auth: Auth) {
        if let Some(visit) = self.selection_visit() {
            wine_cellar::retire_selection_visit(visit);
        }
        self.auth = auth;
        // Revoke live IO before yielding to a potentially full page output queue.
        self.tasks.abort_all();
        self.by_handle.clear();
        self.shown_registrations.clear();
        self.last_identity = None;
        self.known_releases.clear();
        self.install_catalog = InstallCatalogEpoch::default();
        self.known_installed_tools.clear();
        self.finish_pending().await;
        self.config.write_context=None;
        self.health.on_bridge_status(status, Instant::now());
        if self.review.take().is_some() {
            let _ = self.output.send(BridgeOutput::Expired(REVIEW_ID)).await;
        }
        let ids: Vec<u64> = self.handles.keys().copied().collect();
        for id in ids {
            self.close_handle(id, true).await;
        }
        let _ = self.output.send(BridgeOutput::Status(status)).await;
    }
}

fn page_open(id: u64) -> Value {
    json!({"id": id, "event": "open"})
}

fn page_close(id: u64) -> Value {
    json!({"id": id, "event": "close", "code": 1006, "clean": false})
}

fn page_message(id: u64, data: &str) -> Value {
    json!({"id": id, "event": "message", "data": data})
}

// Recompute the verified content hashes from disk and re-verify the listener,
// process tree and process image. Used before every connect and every
// RequestState; a changed content hash, pid or inode fails closed.
async fn verify_backend(config: &ManagerConfig, expected: Option<&BackendIdentity>) -> Result<BackendIdentity, VerifyError> {
    let result = verify_backend_inner(config, expected).await;
    if let BridgeMode::Declared(d) = &config.mode {
        match &result {
            Err(failure) => tracing::warn!(target: "aurora-decky-bridge", stage = "verify_backend",
                declaration = d.id, step = failure.step, reason = ?failure.reason,
                "declared local backend verification failed"),
            Ok(_) if expected.is_none() => tracing::info!(target: "aurora-decky-bridge", stage = "verify_backend",
                declaration = d.id, outcome = "verified", "declared local backend verified"),
            Ok(_) => {}, // Do not print a success record on every state poll.
        }
    }
    result.map_err(|failure| failure.reason)
}

async fn verify_backend_inner(config: &ManagerConfig, expected: Option<&BackendIdentity>) -> Result<BackendIdentity, procfs::VerifyFailure> {
    let BridgeMode::Declared(declaration) = config.mode else {
        return Err(VerifyError::Unreadable.at("declaration"));
    };
    let Some(bundle) = config.bundle.as_ref().map(Arc::clone) else {
        return Err(VerifyError::Unreadable.at("declaration"));
    };
    let plugin_dir = config.plugin_dir.clone();
    let backend_path = config.backend_path.clone();
    let backend_sha256 = config.backend_sha256.clone();
    let expected = expected.cloned();
    tokio::task::spawn_blocking(move || {
        let Some(expected_sha) = backend_sha256 else {
            return Err(VerifyError::Unreadable.at("bundle_hashes"));
        };
        let frontend = bundle.file_sha256(&["dist", "index.js"]).ok_or(VerifyError::Unreadable.at("bundle_hashes"))?;
        let launcher = bundle.file_sha256(&["main.py"]).ok_or(VerifyError::Unreadable.at("bundle_hashes"))?;
        let backend = bundle.file_sha256(declaration.backend_path).ok_or(VerifyError::Unreadable.at("bundle_hashes"))?;
        if frontend != declaration.frontend_sha256 || launcher != declaration.launcher_sha256 || backend != expected_sha {
            return Err(VerifyError::Changed.at("bundle_hashes"));
        }
        if let Some(declared) = declaration.backend_sha256
            && declared != backend
        {
            return Err(VerifyError::Changed.at("bundle_hashes"));
        }
        procfs::verify(&ProcView::real(), declaration, &plugin_dir, &backend_path, expected.as_ref())
    })
    .await
    .map_err(|_| VerifyError::Unreadable.at("verify_worker"))?
}

// One real WebSocket to the fixed loopback backend. Only text frames cross the
// boundary; binary/unknown frames are reported and closed by the manager. The
// page can only send RequestState through the manager; raw frames never pass.
#[derive(Clone, Copy)]
enum PeerChecks {
    EveryRequest,
    General { on_open: bool },
}

async fn live_peer(local: u16, target: u16, pid: u32) -> Result<(), VerifyError> {
    tokio::task::spawn_blocking(move || procfs::verify_connected_peer(local, target, pid))
        .await.unwrap_or(Err(VerifyError::Unreadable))
}

async fn connection(
    id: u64,
    target: (&'static str, u16),
    url: String,
    expected_pid: u32,
    checks: PeerChecks,
    mut commands: mpsc::Receiver<ConnCommand>,
    events: mpsc::Sender<ConnEvent>,
) {
    let address = format!("{}:{}", target.0, target.1);
    let stream = match tokio::time::timeout(CONNECT_TIME, tokio::net::TcpStream::connect(address)).await {
        Ok(Ok(stream)) => stream,
        _ => {
            let _ = events.send(ConnEvent::Closed(id)).await;
            return;
        }
    };
    let local_port = match stream.local_addr() {
        Ok(addr) if addr.ip() == std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST) => addr.port(),
        _ => {
            let _ = events.send(ConnEvent::Closed(id)).await;
            return;
        }
    };
    let _ = stream.set_nodelay(true);
    let config = WebSocketConfig::default()
        .max_frame_size(Some(protocol::MAX_BACKEND_FRAME))
        .max_message_size(Some(protocol::MAX_BACKEND_FRAME));
    let handshake = tokio::time::timeout(CONNECT_TIME, client_async_with_config(url, stream, Some(config))).await;
    let (mut ws, response) = match handshake {
        Ok(Ok(pair)) => pair,
        _ => {
            let _ = events.send(ConnEvent::Closed(id)).await;
            return;
        }
    };
    // Prove after handshake (when the server has accept()ed the connection)
    // that the established loopback server socket still belongs to the
    // verified backend process before sending RequestState or accepting frames.
    if !matches!(checks, PeerChecks::General { on_open: false }) {
        match live_peer(local_port, target.1, expected_pid).await {
            Ok(()) => {}
            Err(VerifyError::WrongOwner | VerifyError::Changed | VerifyError::Ambiguous) => {
                drop(ws);
                let _ = events.send(ConnEvent::PeerChanged(id)).await;
                return;
            }
            Err(_) => {
                drop(ws);
                let _ = events.send(ConnEvent::Closed(id)).await;
                return;
            }
        }
    }
    // We did not request a subprotocol or any extension; reject a server that
    // supplies one rather than accepting an unknown framing.
    if response.headers().contains_key("sec-websocket-protocol") || response.headers().contains_key("sec-websocket-extensions") {
        let _ = events.send(ConnEvent::Closed(id)).await;
        return;
    }
    if events.send(ConnEvent::Opened(id)).await.is_err() {
        return;
    }
    loop {
        tokio::select! {
            command = commands.recv() => match command {
                None => break,
                Some(ConnCommand::Close) => {
                    let _ = tokio::time::timeout(SEND_TIME, ws.close(None)).await;
                    break;
                }
                Some(ConnCommand::Send(text)) => {
                    if matches!(checks, PeerChecks::EveryRequest) && live_peer(local_port, target.1, expected_pid).await.is_err() {
                        let _ = events.send(ConnEvent::PeerChanged(id)).await;
                        return;
                    }
                    if !matches!(tokio::time::timeout(SEND_TIME, ws.send(Message::Text(text.into()))).await, Ok(Ok(()))) {
                        break;
                    }
                }
            },
            message = ws.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    if events.send(ConnEvent::Frame(id, text.to_string())).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Binary(_))) => {
                    let _ = events.send(ConnEvent::Binary(id)).await;
                    break;
                }
                Some(Ok(Message::Ping(payload))) => {
                    if tokio::time::timeout(SEND_TIME, ws.send(Message::Pong(payload))).await.is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Pong(_))) => {}
                Some(Ok(Message::Close(_))) => break,
                Some(Ok(Message::Frame(_))) => {
                    let _ = events.send(ConnEvent::Binary(id)).await;
                    break;
                }
                Some(Err(_)) | None => break,
            }
        }
    }
    let _ = events.send(ConnEvent::Closed(id)).await;
}

#[cfg(test)]
mod tests {
    use super::super::super::bundle;
    use super::super::super::inventory::{Plugin, Status};
    use super::super::declaration::{self, Declaration, Protocol};
    use super::{
        Auth, BridgeOutput, BridgeStatus, Gate, Handle, HandleState, InstallCatalogEpoch, Manager, ManagerConfig,
        Prepared, Role, enabled, prepare_for, protocol, request_state_payload, snapshot_tools,
        wine_cellar,
    };
    use client::compat::{ActiveSession, CompatToolEntry, CompatWriteContext, WritePolicy};
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};
    use std::collections::BTreeMap;
    use std::ffi::OsStr;
    use std::fs;
    use std::os::unix::ffi::OsStrExt;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Instant;
    use tokio::sync::mpsc;
    use tokio::task::JoinSet;

    const REAL_ODIN: Gate = Gate {
        dedicated_session: true,
        fixture: false,
        bridge_ok: true,
        preview_profile: false,
        isolated_probe: false,
        synthetic_only: false,
    };

    fn sha256_hex(bytes: &[u8]) -> &'static str {
        Box::leak(format!("{:x}", Sha256::digest(bytes)).into_boxed_str())
    }

    #[test]
    fn bridge_is_default_on_for_real_odin_sessions_with_kill_switch_and_strict_fail_closed() {
        // Real Odin 3 session: default ON when unset, and explicit "=1" stays accepted.
        assert!(enabled(REAL_ODIN, None), "default on for real Odin 3 session");
        assert!(enabled(REAL_ODIN, Some(OsStr::new("1"))), "explicit =1");

        // Explicit kill-switch and any unrecognized or non-UTF-8 override fail closed.
        for disabled in [
            OsStr::new("0"),
            OsStr::new(""),
            OsStr::new("false"),
            OsStr::new("off"),
            OsStr::new("true"),
            OsStr::new("2"),
            OsStr::new("1 "),
            OsStr::from_bytes(b"\xff"),
        ] {
            assert!(!enabled(REAL_ODIN, Some(disabled)), "{disabled:?}");
        }

        // Non-Odin sessions, fixtures, demos, previews, isolated probes and
        // synthetic-only snapshots always fail closed, even with "=1".
        for (label, gate) in [
            ("non-odin session", Gate { dedicated_session: false, ..REAL_ODIN }),
            ("fixture", Gate { fixture: true, ..REAL_ODIN }),
            ("demo/collection preview", Gate { bridge_ok: false, ..REAL_ODIN }),
            ("preview profile", Gate { preview_profile: true, ..REAL_ODIN }),
            ("isolated probe", Gate { isolated_probe: true, ..REAL_ODIN }),
            ("syntheticOnly info", Gate { synthetic_only: true, ..REAL_ODIN }),
        ] {
            assert!(!enabled(gate, None), "{label} with default env");
            assert!(!enabled(gate, Some(OsStr::new("1"))), "{label} with explicit =1");
            assert!(!enabled(gate, Some(OsStr::new("0"))), "{label} with kill-switch =0");
        }
    }

    #[tokio::test]
    async fn w124_failed_selection_task_invalidates_old_native_readback() {
        // The native hint is process-global. Isolate the test from every
        // unrelated manager and avoid accessing any live preference file.
        const CHILD: &str = "AURORA_TEST_W124_SELECTION_HINT";
        const FILTER: &str = "w124_failed_selection_task_invalidates_old_native_readback";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([FILTER, "--test-threads=1", "--nocapture"])
                .env_clear().env(CHILD, "1").output().unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert!(String::from_utf8_lossy(&out.stdout).contains("W124_SELECTION_HINT_OK"));
            return;
        }
        let previous = client::compat::CompatWriteAction::SelectAppTool { app_id: 42, choice: client::compat::ToolChoice::Default };
        let (mut manager, mut out) = test_manager(WritePolicy::ReadOnly, None);
        let first_ticket = test_seed_selection(&mut manager, 1, &previous);
        assert!(wine_cellar::test_has_selection_readback_for(None));
        // A known unrelated task does not clear the last selection.
        let install = json!({"type":"Task","task":{"type":"InstallCompatibilityTool"}}).to_string();
        manager.send(1, install).await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
        assert!(wine_cellar::test_has_selection_readback_for(None));
        // A new selection with invalid arguments still supersedes the hint,
        // even when the connection rejects it before planning or applying.
        let failed = json!({"type":"Task","task":{"type":"SelectAppCompatibilityTool","appid":0}}).to_string();
        manager.send(1, failed).await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
        assert!(!wine_cellar::test_has_selection_readback_for(None));
        // A delayed completion from before the rejected attempt cannot repopulate.
        assert!(!wine_cellar::remember_applied_selection(&first_ticket, &previous));
        assert!(!wine_cellar::test_has_selection_readback_for(None));
        // The reviewed-handler entry point cannot leave the old hint either.
        let second_ticket = test_seed_selection(&mut manager, 1, &previous);
        assert!(wine_cellar::test_has_selection_readback_for(None));
        let global = json!({"type":"Task","task":{"type":"SetGlobalDefaultCompatibilityTool","tool":null}}).to_string();
        manager.handle_write_task(1, global, None).await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
        assert!(!wine_cellar::test_has_selection_readback_for(None));
        assert!(!wine_cellar::remember_applied_selection(&second_ticket, &previous));
        println!("W124_SELECTION_HINT_OK");
    }

    #[tokio::test]
    async fn m29c_wine_readback_visit_blocks_delayed_result_after_rejected_attempt_close_reopen_and_owner_change() {
        const CHILD: &str = "AURORA_TEST_M29C_WINE_READBACK_VISIT";
        const FILTER: &str =
            "m29c_wine_readback_visit_blocks_delayed_result_after_rejected_attempt_close_reopen_and_owner_change";
        if std::env::var_os(CHILD).is_none() {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args([FILTER, "--test-threads=1", "--nocapture"])
                .env_clear()
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
            assert!(String::from_utf8_lossy(&out.stdout).contains("M29C_WINE_READBACK_VISIT_OK"));
            return;
        }

        let wine_plugin = Plugin {
            name: "Wine Cellar".into(),
            version: Some("0.1.7".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("0.1.7".into()),
        };
        let action_42 = client::compat::CompatWriteAction::SelectAppTool {
            app_id: 42,
            choice: client::compat::ToolChoice::Default,
        };
        let action_99 = client::compat::CompatWriteAction::SelectAppTool {
            app_id: 99,
            choice: client::compat::ToolChoice::Default,
        };
        let identity_a = super::procfs::BackendIdentity::fixture(3100, 9100);
        let identity_b = super::procfs::BackendIdentity::fixture(3101, 9101);

        let reviewed_for = |handle_id: u64, identity: super::procfs::BackendIdentity, until: Instant| super::ReviewedWrite {
            handle_id,
            install_catalog_epoch: None,
            named_registration: None,
            identity,
            until,
            key: ("wine_cellar.local.write.select_app_tool", vec![]),
            fresh: CompatWriteContext {
                policy: WritePolicy::PermissionGated,
                steam_root: None,
                installed: Vec::new(),
                global_default: None,
                per_app: BTreeMap::new(),
                active: ActiveSession::idle(),
            },
            plan_bound: true,
        };

        let arm_for = |mgr: &mut Manager, handle_id: u64, identity: &super::procfs::BackendIdentity| {
            let visit = mgr.selection_visit().expect("wine cellar visit");
            let task = json!({"type":"Task","task":{"type":"SelectAppCompatibilityTool","appid":42,"tool":null}}).to_string();
            let attempt = mgr.begin_selection_attempt_before_task(&task).expect("attempt");
            wine_cellar::arm_selection_ticket(
                visit,
                wine_cellar::SelectionBackend {
                    handle_id,
                    identity: identity.clone(),
                },
                attempt,
            )
            .expect("armed ticket")
        };

        // 1. Valid reviewed owner/view/backend+attempt publishes and keeps explicit not-saved wording;
        //    foreign owner never sees it.
        let (mut v1, mut out1, events_rx1) =
            test_manager_with_owner(Some(101), WritePolicy::PermissionGated, None);
        v1.last_identity = Some(identity_a.clone());
        let r1 = reviewed_for(1, identity_a.clone(), Instant::now() + std::time::Duration::from_secs(30));
        let t1 = arm_for(&mut v1, 1, &identity_a);
        assert!(v1.publish_selection_outcome(1, &r1, &t1, &action_42, true));
        let own_hint = wine_plugin.wine_cellar_retry_hint_for(Some(101)).unwrap();
        assert!(own_hint.contains("App 42"), "{own_hint}");
        assert!(
            own_hint.contains("This does not verify a new save.")
                || own_hint.contains("Session selection differs from the request."),
            "must preserve explicit not-saved diagnostic wording: {own_hint}"
        );
        let foreign_hint = wine_plugin.wine_cellar_retry_hint_for(Some(202)).unwrap();
        assert!(!foreign_hint.contains("App 42"), "foreign owner must not see v1 readback: {foreign_hint}");
        let anon_hint = wine_plugin.wine_cellar_retry_hint_for(None).unwrap();
        assert!(!anon_hint.contains("App 42"), "unowned caller must not see owned readback: {anon_hint}");

        // 2. Synthetic old delayed result after a new rejected attempt cannot repopulate.
        let t_old = arm_for(&mut v1, 1, &identity_a);
        let rejected = json!({"type":"Task","task":{"type":"SelectAppCompatibilityTool","appid":0}}).to_string();
        v1.send(1, rejected).await;
        let _ = out1.try_recv();
        assert!(!v1.publish_selection_outcome(1, &r1, &t_old, &action_42, true));
        assert!(!wine_cellar::test_has_selection_readback_for(Some(101)));

        // 3. Post-await handle close / backend change / view close refuse publication.
        let t_handle = arm_for(&mut v1, 1, &identity_a);
        v1.close_handle(1, false).await;
        assert!(!v1.publish_selection_outcome(1, &r1, &t_handle, &action_42, true));
        assert!(!wine_cellar::test_has_selection_readback_for(Some(101)));

        v1.handles.insert(
            1,
            Handle {
                state: HandleState::Open {
                    role: Role::Manager,
                    gate: protocol::RateGate::new(Instant::now(), 32, 1024 * 1024),
                    notify: protocol::RateGate::new(Instant::now(), 10, 16 * 1024),
                    requests: protocol::RequestGate::default(),
                    invalid: 0,
                    pending_state: None,
                    install_activity: None,
                },
            },
        );
        v1.last_identity = Some(identity_a.clone());
        let t_backend = arm_for(&mut v1, 1, &identity_a);
        v1.last_identity = Some(identity_b.clone());
        assert!(!v1.publish_selection_outcome(1, &r1, &t_backend, &action_42, true));
        assert!(!wine_cellar::test_has_selection_readback_for(Some(101)));

        v1.last_identity = Some(identity_a.clone());
        let t_closed_view = arm_for(&mut v1, 1, &identity_a);
        drop(events_rx1);
        assert!(v1.events.is_closed());
        assert!(!v1.publish_selection_outcome(1, &r1, &t_closed_view, &action_42, true));
        assert!(!wine_cellar::test_has_selection_readback_for(Some(101)));

        // 4. Close-reopen clears old visit readback, blocks old delayed completion,
        //    and retiring exact old visit preserves the newer visit's readback.
        let (mut v1_open, _out1b, _rx1b) =
            test_manager_with_owner(Some(101), WritePolicy::PermissionGated, None);
        v1_open.last_identity = Some(identity_a.clone());
        let v1_visit = v1_open.selection_visit().unwrap();
        let t_v1 = arm_for(&mut v1_open, 1, &identity_a);
        assert!(v1_open.publish_selection_outcome(1, &r1, &t_v1, &action_42, true));
        assert!(wine_cellar::test_has_selection_readback_for(Some(101)));
        drop(v1_open);
        // Reopen Wine Cellar (v2) for same owner: v1 diagnostic is cleared and t_v1 cannot repopulate.
        let (mut v2, _out2, _rx2) =
            test_manager_with_owner(Some(101), WritePolicy::PermissionGated, None);
        v2.last_identity = Some(identity_b.clone());
        assert!(!wine_cellar::test_has_selection_readback_for(Some(101)));
        assert!(!wine_cellar::remember_applied_selection(&t_v1, &action_42));
        assert!(!wine_cellar::test_has_selection_readback_for(Some(101)));

        let r2 = reviewed_for(1, identity_b.clone(), Instant::now() + std::time::Duration::from_secs(30));
        let t_v2 = arm_for(&mut v2, 1, &identity_b);
        assert!(v2.publish_selection_outcome(1, &r2, &t_v2, &action_99, true));
        // Late clear/retire of exact retired v1 must NOT wipe v2's valid readback.
        wine_cellar::clear_selection_for_visit(v1_visit);
        wine_cellar::retire_selection_visit(v1_visit);
        let v2_hint = wine_plugin.wine_cellar_retry_hint_for(Some(101)).unwrap();
        assert!(v2_hint.contains("App 99"), "retiring v1 must preserve v2 diagnostic: {v2_hint}");

        // 5. Owner change clears old owner's diagnostic and rejects delayed completion.
        Plugin::sync_wine_cellar_selection_owner(Some(202));
        assert!(!wine_cellar::test_has_selection_readback_for(Some(202)));
        assert!(!wine_cellar::test_has_selection_readback_for(Some(101)));
        assert!(!v2.publish_selection_outcome(1, &r2, &t_v2, &action_99, true));
        assert!(!wine_cellar::test_has_selection_readback_for(Some(101)));

        println!("M29C_WINE_READBACK_VISIT_OK");
    }

    fn test_seed_selection(
        manager: &mut Manager,
        handle_id: u64,
        action: &client::compat::CompatWriteAction,
    ) -> wine_cellar::SelectionTicket {
        let visit = manager.selection_visit().expect("wine cellar visit");
        let seed_task = json!({"type":"Task","task":{"type":"SelectAppCompatibilityTool","appid":42,"tool":null}}).to_string();
        let attempt = manager
            .begin_selection_attempt_before_task(&seed_task)
            .expect("selection attempt");
        let identity = manager
            .last_identity
            .clone()
            .unwrap_or_else(|| super::procfs::BackendIdentity::fixture(4242, 9001));
        let ticket = wine_cellar::arm_selection_ticket(
            visit,
            wine_cellar::SelectionBackend { handle_id, identity },
            attempt,
        )
        .expect("selection ticket");
        assert!(wine_cellar::remember_applied_selection(&ticket, action));
        ticket
    }

    fn test_manager_with_owner(
        owner: Option<u64>,
        write_policy: WritePolicy,
        write_context: Option<CompatWriteContext>,
    ) -> (Manager, mpsc::Receiver<BridgeOutput>, mpsc::Receiver<super::super::super::host::Notice>) {
        let (conn_tx, _conn_rx) = mpsc::channel(8);
        let (out_tx, out_rx) = mpsc::channel(16);
        let (events_tx, events_rx) = mpsc::channel(8);
        let config = ManagerConfig {
            mode: super::BridgeMode::Declared(declaration::wine_cellar()),
            owner: owner.filter(|&id| id != 0),
            plugin_dir: PathBuf::from("/tmp/wine-cellar-test"),
            backend_path: PathBuf::from("/tmp/wine-cellar-test/bin/backend"),
            backend_sha256: None,
            bundle: None,
            steam_root: None,
            tools: Some(json!([{"strToolName": "GE-Proton10-34", "strDisplayName": "GE-Proton 10-34"}])),
            grant: None,
            persistent: false,
            root: false,
            write_policy,
            write_context,
            runtime_snapshot: None,
            live_host_context: false,
            default_write_consent: false,
        };
        let mut handles = BTreeMap::new();
        handles.insert(
            1,
            Handle {
                state: HandleState::Open {
                    role: Role::Manager,
                    gate: protocol::RateGate::new(Instant::now(), 32, 1024 * 1024),
                    notify: protocol::RateGate::new(Instant::now(), 10, 16 * 1024),
                    requests: protocol::RequestGate::default(),
                    invalid: 0,
                    pending_state: None,
                    install_activity: None,
                },
            },
        );
        let selection_visit = super::SelectionVisitGuard::for_config(&config);
        let manager = Manager {
            config,
            selection_visit,
            selection_attempt: 0,
            handles,
            senders: BTreeMap::new(),
            by_handle: BTreeMap::new(),
            tasks: JoinSet::new(),
            auth: Auth::Once,
            review: None,
            last_identity: None,
            readonly_verifier_fixture: None,
            health: wine_cellar::BackendHealthTracker::new(),
            known_releases: BTreeMap::new(),
            install_catalog: InstallCatalogEpoch::default(),
            shown_registrations: BTreeMap::new(),
            selection_projection_fixture: None,
            known_installed_tools: Vec::new(),
            pending_open: BTreeMap::new(),
            view_id_high_water: 0,
            conn_tx,
            output: out_tx,
            events: events_tx,
            open_window: Instant::now(),
            opens: 0,
            last_write_rejected: false,
        };
        (manager, out_rx, events_rx)
    }

    fn test_manager(
        write_policy: WritePolicy,
        write_context: Option<CompatWriteContext>,
    ) -> (Manager, mpsc::Receiver<BridgeOutput>) {
        let (manager, out_rx, _events_rx) = test_manager_with_owner(None, write_policy, write_context);
        (manager, out_rx)
    }

    #[test]
    fn prepare_enables_verified_plugin_by_default_and_fails_closed_on_kill_switch_or_mismatch() {
        let frontend = b"export default function() { return null; }\n";
        let launcher = b"class Plugin:\n    pass\n";
        let backend = b"synthetic-backend-elf";

        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join("homebrew/plugins/Fixture Local");
        fs::create_dir_all(folder.join("dist")).unwrap();
        fs::create_dir_all(folder.join("bin")).unwrap();
        fs::write(
            folder.join("plugin.json"),
            br#"{"name":"Fixture Local","api_version":1,"flags":[]}"#,
        )
        .unwrap();
        fs::write(folder.join("package.json"), br#"{"version":"1.0.0"}"#).unwrap();
        fs::write(folder.join("dist/index.js"), frontend).unwrap();
        fs::write(folder.join("main.py"), launcher).unwrap();
        fs::write(folder.join("bin/backend"), backend).unwrap();

        let plugin = Plugin {
            name: "Fixture Local".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        let loaded = Arc::new(bundle::load_in(home.path(), &plugin).unwrap());
        let info = json!({"readOnly": true, "game": null, "compatTools": []});

        let decl: &'static Declaration = Box::leak(Box::new(Declaration {
            id: "synthetic-local-read",
            plugin_name: "Fixture Local",
            plugin_version: "1.0.0",
            frontend_sha256: sha256_hex(frontend),
            launcher_sha256: sha256_hex(launcher),
            backend_sha256: Some(sha256_hex(backend)),
            backend_path: &["bin", "backend"],
            url: "ws://localhost:8887/",
            target: ("127.0.0.1", 8887),
            protocol: Protocol::WineCellarV1,
            capability: "fixture.local.read",
            disclosure: "synthetic",
        }));

        // Default-on on real Odin 3 session with verified hashes -> Ready.
        let Prepared::Ready(config) = prepare_for(REAL_ODIN, None, true, Some(decl), &plugin, &loaded, &info, None) else {
            panic!("expected Ready for verified plugin on real Odin 3 session");
        };
        assert_eq!(config.advertisement(), json!({"url": "ws://localhost:8887/", "readOnly": true}));
        assert_eq!(config.write_policy, WritePolicy::ReadOnly);
        assert!(!config.default_write_consent);

        // Default product mode (strict_consent == false): a verified real
        // non-fixture session opens the permission-gated Wine Cellar write
        // path and advertises that the local bridge is no longer read-only.
        let Prepared::Ready(default_cfg) =
            prepare_for(REAL_ODIN, None, false, Some(decl), &plugin, &loaded, &info, None)
        else {
            panic!("expected Ready in default consent mode");
        };
        assert_eq!(default_cfg.advertisement(), json!({"url": "ws://localhost:8887/", "readOnly": false}));
        assert_eq!(default_cfg.write_policy, WritePolicy::PermissionGated);
        assert!(default_cfg.default_write_consent);
        assert_eq!(
            default_cfg.write_context.as_ref().map(|ctx| ctx.policy),
            Some(WritePolicy::PermissionGated)
        );

        // Strict consent keeps the legacy read-only execution policy even when
        // the old planning opt-in is present.
        let Prepared::Ready(strict_opt_in) =
            prepare_for(REAL_ODIN, Some(OsStr::new("1")), true, Some(decl), &plugin, &loaded, &info, None)
        else {
            panic!("expected Ready in strict consent mode");
        };
        assert_eq!(strict_opt_in.write_policy, WritePolicy::ReadOnly);
        assert_eq!(strict_opt_in.advertisement()["readOnly"], json!(true));
        assert!(!strict_opt_in.default_write_consent);

        // Explicit "=1" also returns Ready.
        assert!(matches!(
            prepare_for(REAL_ODIN, Some(OsStr::new("1")), true, Some(decl), &plugin, &loaded, &info, None),
            Prepared::Ready(_)
        ));

        // Capture the real structured event. Only the seven gate booleans are recorded;
        // the raw environment value is never logged.
        use tracing_subscriber::prelude::*;
        type Bits = Arc<std::sync::Mutex<BTreeMap<&'static str, bool>>>;
        struct Capture(Bits);
        impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Capture {
            fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
                if event.metadata().target() != "aurora-decky-bridge" { return; }
                struct GateFields<'a>(&'a mut BTreeMap<&'static str, bool>);
                impl tracing::field::Visit for GateFields<'_> {
                    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
                        self.0.insert(field.name(), value);
                    }
                    fn record_debug(&mut self, _: &tracing::field::Field, _: &dyn std::fmt::Debug) {}
                }
                event.record(&mut GateFields(&mut self.0.lock().unwrap()));
            }
        }
        let bits = Bits::default();
        let off = tracing::subscriber::with_default(tracing_subscriber::registry().with(Capture(bits.clone())), || {
            prepare_for(REAL_ODIN, Some(OsStr::new("0")), true, Some(decl), &plugin, &loaded, &info, None)
        });
        assert!(matches!(off, Prepared::Off));
        assert_eq!(*bits.lock().unwrap(), BTreeMap::from([
            ("dedicated_session", true), ("fixture", false), ("bridge_ok", true),
            ("preview_profile", false), ("isolated_probe", false), ("synthetic_only", false),
            ("env_allowed", false),
        ]));

        // Fixtures, demos/previews, non-Odin sessions and isolated probes return Off.
        for gate in [
            Gate { dedicated_session: false, ..REAL_ODIN },
            Gate { fixture: true, ..REAL_ODIN },
            Gate { bridge_ok: false, ..REAL_ODIN },
            Gate { preview_profile: true, ..REAL_ODIN },
            Gate { isolated_probe: true, ..REAL_ODIN },
            Gate { synthetic_only: true, ..REAL_ODIN },
        ] {
            assert!(matches!(
                prepare_for(gate, None, true, Some(decl), &plugin, &loaded, &info, None),
                Prepared::Off
            ));
        }

        // Non-declared, non-NPU loaded plugins receive the generalized procfs-verified
        // loopback WS proxy advertisement without forcing read-only mode.
        let Prepared::Ready(gen_cfg) = prepare_for(
            REAL_ODIN,
            None,
            true,
            declaration::candidate(&plugin),
            &plugin,
            &loaded,
            &info,
            None,
        ) else {
            panic!("expected Ready generalized loopback WS config for non-NPU loaded plugin");
        };
        assert_eq!(
            gen_cfg.advertisement(),
            json!({"allowLoopbackProxy": true, "readOnly": false})
        );
        assert!(!gen_cfg.forces_read_only());

        // Odin3 NPU Power is unconditionally denied any local bridge.
        let mut npu_plugin = plugin.clone();
        npu_plugin.name = "Odin3 NPU Power".into();
        assert!(matches!(
            prepare_for(REAL_ODIN, None, true, None, &npu_plugin, &loaded, &info, None),
            Prepared::Off
        ));

        // Unverified candidate (version mismatch, disabled status, or tampered backend) -> Unavailable.
        let mut wrong_version = plugin.clone();
        wrong_version.version = Some("1.0.1".into());
        wrong_version.loaded_version = Some("1.0.1".into());
        assert!(matches!(
            prepare_for(REAL_ODIN, None, true, Some(decl), &wrong_version, &loaded, &info, None),
            Prepared::Unavailable
        ));

        let mut disabled_plugin = plugin.clone();
        disabled_plugin.status = Status::Disabled;
        assert!(matches!(
            prepare_for(REAL_ODIN, None, true, Some(decl), &disabled_plugin, &loaded, &info, None),
            Prepared::Unavailable
        ));

        fs::write(folder.join("bin/backend"), b"tampered-backend-elf").unwrap();
        assert!(matches!(
            prepare_for(REAL_ODIN, None, true, Some(decl), &plugin, &loaded, &info, None),
            Prepared::Unavailable
        ));
        // Kill-switch still returns Off even for a tampered candidate.
        assert!(matches!(
            prepare_for(REAL_ODIN, Some(OsStr::new("0")), true, Some(decl), &plugin, &loaded, &info, None),
            Prepared::Off
        ));

        // Real Wine Cellar declaration rejects unverified content as Unavailable on real Odin 3,
        // and Off for fixtures or when the kill-switch is active.
        let wc_home = tempfile::tempdir().unwrap();
        let wc_folder = wc_home.path().join("homebrew/plugins/Wine Cellar");
        fs::create_dir_all(wc_folder.join("dist")).unwrap();
        fs::create_dir_all(wc_folder.join("bin")).unwrap();
        fs::write(
            wc_folder.join("plugin.json"),
            br#"{"name":"Wine Cellar","api_version":1,"flags":[]}"#,
        )
        .unwrap();
        fs::write(wc_folder.join("package.json"), br#"{"version":"0.1.7"}"#).unwrap();
        fs::write(wc_folder.join("dist/index.js"), b"export default 1;\n").unwrap();
        fs::write(wc_folder.join("main.py"), b"class Plugin: pass\n").unwrap();
        fs::write(wc_folder.join("bin/backend"), b"not-the-audited-binary").unwrap();
        let wc = Plugin {
            name: "Wine Cellar".into(),
            version: Some("0.1.7".into()),
            api_version: Some(1),
            root: false,
            status: Status::Loaded,
            loaded_version: Some("0.1.7".into()),
        };
        let wc_bundle = Arc::new(bundle::load_in(wc_home.path(), &wc).unwrap());
        let wc_decl = declaration::candidate(&wc);
        assert!(wc_decl.is_some());
        assert!(matches!(
            prepare_for(REAL_ODIN, None, true, wc_decl, &wc, &wc_bundle, &info, None),
            Prepared::Unavailable
        ));
        assert!(matches!(
            prepare_for(Gate { fixture: true, ..REAL_ODIN }, None, true, wc_decl, &wc, &wc_bundle, &info, None),
            Prepared::Off
        ));
        assert!(matches!(
            prepare_for(REAL_ODIN, Some(OsStr::new("0")), true, wc_decl, &wc, &wc_bundle, &info, None),
            Prepared::Off
        ));
    }

    #[test]
    fn verified_empty_compat_tools_builds_request_state_while_unavailable_fails_closed() {
        // Verified empty array from a real Steam root with 0 custom tools.
        let empty_verified = json!({"readOnly": true, "game": null, "compatTools": []});
        let tools = snapshot_tools(&empty_verified);
        assert_eq!(tools, Some(json!([])));
        let text = request_state_payload(tools.as_ref()).expect("empty verified compatTools must be accepted");
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed["type"], "RequestState");
        assert_eq!(parsed["available_compat_tools"], json!([]));

        // Non-empty valid tools also rebuild cleanly.
        let populated = json!({
            "readOnly": true,
            "compatTools": [{"strToolName": "GE-Proton10-34", "strDisplayName": "GE Proton 10", "path": "/private"}]
        });
        let tools = snapshot_tools(&populated);
        let text = request_state_payload(tools.as_ref()).unwrap();
        let parsed: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            parsed["available_compat_tools"],
            json!([{"strToolName": "GE-Proton10-34", "strDisplayName": "GE Proton 10"}])
        );

        // Missing, invalid, or oversized compatTools still fail closed (ToolsUnavailable).
        for bad in [
            json!({"readOnly": true, "game": null}),
            json!({"compatTools": null}),
            json!({"compatTools": "not-an-array"}),
            json!({"compatTools": [{"strToolName": "bad name", "strDisplayName": "x"}]}),
            json!({"compatTools": [{"strToolName": "ProtonGE", "strDisplayName": "bad\u{00ad}name"}]}),
            json!({"compatTools": (0..=protocol::MAX_TOOLS).map(|i| json!({"strToolName": format!("Tool{i}"), "strDisplayName": "Tool"})).collect::<Vec<_>>()}),
        ] {
            let tools = snapshot_tools(&bad);
            assert!(request_state_payload(tools.as_ref()).is_none(), "{bad}");
        }
    }

    #[test]
    fn write_receipt_binds_current_handle_arguments_backend_and_expiry() {
        let id = super::BackendIdentity::fixture(3, 42);
        let key = ("wine_cellar_remove_tool", vec![json!({"directory_name":"GE-A"})]);
        let receipt = super::ReviewedWrite {
            handle_id: 1,
            install_catalog_epoch: None,
            named_registration: None,
            identity: id.clone(),
            until: Instant::now() + super::REVIEW,
            key: key.clone(),
            fresh: CompatWriteContext {
                policy: WritePolicy::PermissionGated, steam_root: None, installed: vec![],
                global_default: None, per_app: BTreeMap::new(), active: ActiveSession::ambiguous(),
            },
            plan_bound: false,
        };
        assert!(receipt.matches(1, Some(&id), &key));
        assert!(!receipt.matches(2, Some(&id), &key));
        assert!(!receipt.matches(1, None, &key));
        assert!(!receipt.matches(1, Some(&super::BackendIdentity::fixture(3, 43)), &key));
        assert!(!receipt.matches(1, Some(&id), &(key.0, vec![json!({"directory_name":"GE-B"})])));
        let expired = super::ReviewedWrite { until: Instant::now(), ..receipt };
        assert!(!expired.matches(1, Some(&id), &key));
    }

    #[tokio::test]
    async fn read_only_default_still_emits_read_only_rejected_for_tasks() {
        assert_eq!(wine_cellar::write_policy(false, true, None), WritePolicy::ReadOnly);
        let (mut manager, mut out) = test_manager(WritePolicy::ReadOnly, None);
        assert_eq!(manager.config.advertisement()["readOnly"], json!(true));
        manager
            .send(1, r#"{"type":"Task","task":{"type":"InstallCompatibilityTool"}}"#.into())
            .await;
        assert!(matches!(
            out.recv().await,
            Some(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))
        ));
        assert!(out.try_recv().is_err());

        // A future native callback could call the inner handler directly.
        // Even a write-shaped context/receipt cannot elevate this config.
        // Deliberately use an invalid receipt binding so the old path cannot
        // reach any real peer verification or configuration write in this test.
        let (peer, mut forwarded) = mpsc::channel(1);
        manager.senders.insert(1, peer);
        let identity = super::BackendIdentity::fixture(3, 42);
        let receipt = super::ReviewedWrite {
            handle_id: 1,
            install_catalog_epoch: None,
            named_registration: None,
            identity,
            until: Instant::now(),
            key: ("unrelated", vec![]),
            fresh: CompatWriteContext {
                policy: WritePolicy::PermissionGated, steam_root: None,
                installed: vec![], global_default: None, per_app: BTreeMap::new(),
                active: ActiveSession::idle(),
            },
            plan_bound: false,
        };
        let task = json!({"type": "Task", "task": {
            "type": "SelectAppCompatibilityTool", "appid": 42, "tool": null,
        }}).to_string();
        manager.handle_write_task(1, task, Some(receipt)).await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
        assert!(matches!(out.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        assert!(matches!(forwarded.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
    }

    #[tokio::test]
    async fn wine_cellar_connection_review_never_forwards_a_valid_install_task() {
        let tmp = tempfile::tempdir().unwrap();
        let steam_root = tmp.path().join("steam");
        let compat = steam_root.join("compatibilitytools.d");
        fs::create_dir_all(&compat).unwrap();
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(steam_root),
            installed: vec![],
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };
        let request = json!({
            "type": "Task",
            "task": {
                "type": "InstallCompatibilityTool",
                "install": {
                    "flavor": "ProtonGE",
                    "release": {
                        "url": "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35",
                        "tag_name": "GE-Proton10-35"
                    }
                }
            }
        })
        .to_string();

        // Control: the static release and confined target are valid for planning.
        // Neither passing this check nor having a verified connection binds the
        // archive bytes which the backend would actually use.
        let plan = wine_cellar::validate_task(&ctx, &request).expect("valid install plan");
        assert!(matches!(plan.action, client::compat::CompatWriteAction::InstallTool { .. }));

        for policy in [WritePolicy::ReadOnly, WritePolicy::PermissionGated] {
            let (mut manager, mut out) = test_manager(policy, Some(ctx.clone()));
            manager.last_identity = Some(super::BackendIdentity::fixture(2000, 4242));
            let (peer, mut forwarded) = mpsc::channel(1);
            manager.senders.insert(1, peer);

            manager.command(super::BridgeCommand::Send { id: 1, data: request.clone() }).await;

            assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
            assert!(matches!(out.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            assert!(matches!(forwarded.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            assert!(fs::read_dir(&compat).unwrap().next().is_none());
        }
    }

    #[tokio::test]
    async fn mismatched_write_receipts_do_not_disclose_host_validation() {
        let identity = super::BackendIdentity::fixture(2000, 4242);
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: None,
            installed: vec![],
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };
        let request = json!({"type": "Task", "task": {
            "type": "SelectAppCompatibilityTool", "appid": 42, "tool": "Missing-Tool",
        }}).to_string();
        // Missing tool would reveal host validation in the former handler.
        // Every receipt is deliberately invalid; no peer or mutation is reached.
        for (handle_id, peer_identity, until) in [
            (2, identity.clone(), Instant::now() + super::REVIEW),
            (1, super::BackendIdentity::fixture(2000, 4243), Instant::now() + super::REVIEW),
            (1, identity.clone(), Instant::now()),
            (1, identity.clone(), Instant::now() + super::REVIEW),
        ] {
            let (mut manager, mut out) =
                test_manager(WritePolicy::PermissionGated, Some(ctx.clone()));
            manager.last_identity = Some(identity.clone());
            let (peer, mut forwarded) = mpsc::channel(1);
            manager.senders.insert(1, peer);
            let receipt = super::ReviewedWrite {
                handle_id, install_catalog_epoch: None, named_registration: None, identity: peer_identity, until,
                key: ("unrelated", vec![]), fresh: ctx.clone(), plan_bound: false,
            };
            manager.handle_write_task(1, request.clone(), Some(receipt)).await;
            assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
            assert!(matches!(out.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
            assert!(matches!(forwarded.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        }
    }

    #[tokio::test]
    async fn permission_gated_without_receipt_does_not_disclose_host_validation() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        let valve_dir = root.join("steamapps/common/Proton - Experimental");
        fs::create_dir_all(&valve_dir).unwrap();
        fs::write(valve_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        let tool_dir = compat.join("GE-Proton10-34");
        fs::create_dir_all(&tool_dir).unwrap();
        fs::write(tool_dir.join("proton"), b"#!/bin/sh\n").unwrap();

        let installed = vec![
            CompatToolEntry {
                name: "proton-experimental-arm64".into(),
                display: "Proton Experimental (ARM64)".into(),
                dir: Some(valve_dir),
                valve_managed: true,
            },
            CompatToolEntry {
                name: "GE-Proton10-34".into(),
                display: "GE-Proton 10-34".into(),
                dir: Some(tool_dir.clone()),
                valve_managed: false,
            },
        ];

        // 1. No native write receipt: even a missing-tool probe gets only denial.
        let idle_ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: installed.clone(),
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };
        let (mut manager, mut out) = test_manager(WritePolicy::PermissionGated, Some(idle_ctx.clone()));
        manager
            .send(
                1,
                json!({
                    "type": "Task",
                    "task": {"type": "SelectAppCompatibilityTool", "appid": 42, "tool": "Missing-Tool"}
                })
                .to_string(),
            )
            .await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
        assert!(matches!(out.try_recv(), Err(mpsc::error::TryRecvError::Empty)));

        // 2. Valid operation without an explicit per-operation grant hits ReadOnlyRejected.
        manager
            .send(
                1,
                json!({
                    "type": "Task",
                    "task": {
                        "type": "UninstallCompatibilityTool",
                        "uninstall": {"tool_name": "GE-Proton10-34", "directory_name": "GE-Proton10-34"}
                    }
                })
                .to_string(),
            )
            .await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
        assert!(matches!(out.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        assert!(tool_dir.is_dir(), "ungranted remove must not delete tool");

        // 3. Active-tool probes also get the same denial, no activity disclosure.
        let mut active = ActiveSession::idle();
        active.add_active_tool_name("GE-Proton10-34");
        let active_ctx = CompatWriteContext { active, ..idle_ctx };
        let (mut active_mgr, mut active_out) =
            test_manager(WritePolicy::PermissionGated, Some(active_ctx));
        active_mgr
            .send(
                1,
                json!({
                    "type": "Task",
                    "task": {
                        "type": "UninstallCompatibilityTool",
                        "uninstall": {"tool_name": "GE-Proton10-34", "directory_name": "GE-Proton10-34"}
                    }
                })
                .to_string(),
            )
            .await;
        assert!(matches!(active_out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))));
        assert!(matches!(active_out.try_recv(), Err(mpsc::error::TryRecvError::Empty)));
        assert!(tool_dir.is_dir(), "active tool must remain intact");
    }


    // This fixture begins only after what the connection task would report as
    // opened. It does not create a socket, run a plugin, or provide a real
    // verification receipt. Per-handle channels stand in for connection tasks.
    fn manager_with_inert_verified_endpoints(
        verification: fn(Option<&super::BackendIdentity>) -> Result<super::BackendIdentity, super::VerifyError>,
    ) -> (Manager, mpsc::Receiver<BridgeOutput>, mpsc::Receiver<super::ConnCommand>, mpsc::Receiver<super::ConnCommand>) {
        let (mut manager, out) = test_manager(WritePolicy::ReadOnly, None);
        manager.last_identity = Some(super::BackendIdentity::fixture(2000, 4242));
        manager.readonly_verifier_fixture = Some(verification);
        manager.handles.clear(); // do not start with an already promoted Manager role
        let (request_tx, request_rx) = mpsc::channel(8);
        let (observer_tx, observer_rx) = mpsc::channel(8);
        for (id, tx) in [(1, request_tx), (2, observer_tx)] {
            manager.handles.insert(id, Handle { state: HandleState::Connecting });
            manager.senders.insert(id, tx);
        }
        (manager, out, request_rx, observer_rx)
    }

    fn confirmed_fixture_result(
        expected: Option<&super::BackendIdentity>,
    ) -> Result<super::BackendIdentity, super::VerifyError> {
        let identity = super::BackendIdentity::fixture(2000, 4242);
        assert_eq!(expected, Some(&identity), "verify again against the same configured test identity");
        Ok(identity)
    }

    async fn manager_deliver_fixture_opened(
        manager: &mut Manager, out: &mut mpsc::Receiver<BridgeOutput>, id: u64,
    ) {
        manager.event(super::ConnEvent::Opened(id)).await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Page(page)) if page["id"] == id && page["event"] == "open"));
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::AuthorizedOnce))));
        assert!(matches!(&manager.handles[&id].state, HandleState::Open { role: Role::Observer, .. }));
    }

    async fn manager_request_read_only_status(manager: &mut Manager, id: u64) {
        manager.command(super::BridgeCommand::Send {
            id,
            data: json!({"type": "RequestState", "available_compat_tools": []}).to_string(),
        }).await;
    }

    fn fixture_backend_state() -> Value {
        json!({"type": "UpdateState", "app_state": {
            "available_flavors": [],
            "installed_compatibility_tools": [],
            "task_queue": [],
            "in_progress": null,
            "updater_state": "Idle",
            "updater_last_check": 1_700_000_123_u64,
        }})
    }

    fn assert_one_read_only_request(
        endpoint: &mut mpsc::Receiver<super::ConnCommand>,
    ) {
        let Ok(super::ConnCommand::Send(text)) = endpoint.try_recv() else {
            panic!("the requesting endpoint did not receive the manager's state query");
        };
        let frame: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(frame["type"], "RequestState");
        // The host's prepared snapshot, not the page's empty fixture, was sent.
        assert_eq!(frame["available_compat_tools"][0]["strToolName"], "GE-Proton10-34");
        assert!(endpoint.try_recv().is_err(), "no additional requests or writes");
    }

    #[tokio::test]
    async fn injected_verification_read_only_manager_state_roundtrip_stays_on_requesting_handle() {
        let (mut manager, mut out, mut requesting, mut observing) =
            manager_with_inert_verified_endpoints(confirmed_fixture_result);
        assert_eq!(manager.config.advertisement()["readOnly"], json!(true));
        // A planning opt-in can populate this snapshot without a write review.
        let planning = CompatWriteContext {
            policy: WritePolicy::PermissionGated, steam_root: None, installed: vec![],
            global_default: None, per_app: BTreeMap::from([(42, "Fixture-Removed".into())]),
            active: ActiveSession::idle(),
        };
        assert!(!wine_cellar::startup_fallback_notices(
            &planning.installed, planning.global_default.as_deref(), &planning.per_app,
        ).is_empty());
        manager.config.write_context = Some(planning);
        manager_deliver_fixture_opened(&mut manager, &mut out, 1).await;
        manager_deliver_fixture_opened(&mut manager, &mut out, 2).await;
        assert!(out.try_recv().is_err());

        manager_request_read_only_status(&mut manager, 1).await;
        assert_one_read_only_request(&mut requesting);
        assert!(observing.try_recv().is_err());
        assert!(out.try_recv().is_err(), "no host preference diagnostic or synthetic state");
        assert!(matches!(&manager.handles[&1].state, HandleState::Open { role: Role::Manager, .. }));

        let state = fixture_backend_state();
        manager.event(super::ConnEvent::Frame(2, state.to_string())).await;
        assert!(out.try_recv().is_err(), "observer handle must not relay manager state");
        manager.event(super::ConnEvent::Frame(1, state.to_string())).await;
        let Ok(BridgeOutput::Page(page)) = out.try_recv() else { panic!("expected projected state for the asking page") };
        assert_eq!(page["id"], 1);
        assert_eq!(page["event"], "message");
        assert_eq!(serde_json::from_str::<Value>(page["data"].as_str().unwrap()).unwrap(), state);
        assert!(out.try_recv().is_err());
        assert!(observing.try_recv().is_err());
        assert!(requesting.try_recv().is_err());

        manager.command(super::BridgeCommand::Close { id: 1 }).await;
        assert!(matches!(requesting.try_recv(), Ok(super::ConnCommand::Close)));
        manager.event(super::ConnEvent::Frame(1, state.to_string())).await;
        assert!(out.try_recv().is_err(), "a retired handle cannot deliver its state");
        assert!(observing.try_recv().is_err(), "late frame cannot cross to another handle");
    }

    #[tokio::test]
    async fn injected_changed_identity_denies_manager_state_before_any_transport_query() {
        fn changed(_: Option<&super::BackendIdentity>) -> Result<super::BackendIdentity, super::VerifyError> {
            Err(super::VerifyError::Changed)
        }
        let (mut manager, mut out, mut requesting, mut observing) =
            manager_with_inert_verified_endpoints(changed);
        manager_deliver_fixture_opened(&mut manager, &mut out, 1).await;
        manager_deliver_fixture_opened(&mut manager, &mut out, 2).await;
        manager_request_read_only_status(&mut manager, 1).await;
        assert_eq!(manager.auth, Auth::Denied);
        assert!(matches!(requesting.try_recv(), Ok(super::ConnCommand::Close)));
        assert!(matches!(observing.try_recv(), Ok(super::ConnCommand::Close)));
        assert!(requesting.try_recv().is_err() && observing.try_recv().is_err());
        for id in [1, 2] {
            assert!(matches!(out.try_recv(), Ok(BridgeOutput::Page(page)) if page["id"] == id && page["event"] == "close"));
        }
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::BackendChanged))));
        assert!(out.try_recv().is_err());
    }

    #[tokio::test]
    async fn injected_verification_read_only_manager_rejects_incomplete_state_without_page_delivery() {
        let (mut manager, mut out, mut requesting, mut observing) =
            manager_with_inert_verified_endpoints(confirmed_fixture_result);
        manager_deliver_fixture_opened(&mut manager, &mut out, 1).await;
        manager_deliver_fixture_opened(&mut manager, &mut out, 2).await;
        manager_request_read_only_status(&mut manager, 1).await;
        assert_one_read_only_request(&mut requesting);

        let mut incomplete = fixture_backend_state();
        incomplete["app_state"].as_object_mut().unwrap().remove("updater_last_check");
        manager.event(super::ConnEvent::Frame(1, incomplete.to_string())).await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Page(page)) if page["id"] == 1 && page["event"] == "close"));
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::MessageRejected))));
        assert!(matches!(requesting.try_recv(), Ok(super::ConnCommand::Close)));
        assert!(out.try_recv().is_err());
        assert!(observing.try_recv().is_err());
        assert!(requesting.try_recv().is_err());
        assert!(manager.handles.contains_key(&2));
    }

    #[tokio::test]
    async fn offline_recovery_delivers_backend_releases_and_ignores_retired_events() {
        use super::ConnEvent;

        let (mut manager, mut out, mut old, mut fresh) =
            manager_with_inert_verified_endpoints(confirmed_fixture_result);
        manager.event(ConnEvent::Closed(1)).await;
        // Wave 25 defers page_close while a Connecting declared handle is queued
        // in pending_open for non-blocking backoff retry.
        assert!(manager.pending_open.contains_key(&1));
        assert!(!manager.handles.contains_key(&1));
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::BackendUnavailable))));
        assert!(manager.health.is_retryable());
        assert!(out.try_recv().is_err());

        manager_deliver_fixture_opened(&mut manager, &mut out, 2).await;
        manager_request_read_only_status(&mut manager, 2).await;
        assert_one_read_only_request(&mut fresh);
        assert!(out.try_recv().is_err(), "no version list before the backend response");

        let mut state = fixture_backend_state();
        state["app_state"]["available_flavors"] = json!([{"flavor": "ProtonGE", "releases": [{
            "url": "https://github.com/fixture/example/releases/tag/GE-Proton10-42",
            "tag_name": "GE-Proton10-42", "name": "Recovered fixture release", "body": null
        }]}]);
        manager.event(ConnEvent::Binary(1)).await;
        manager.event(ConnEvent::Frame(1, state.to_string())).await;
        assert!(out.try_recv().is_err(), "retired events must not disturb the recovered view");
        assert!(manager.health.is_connected());

        manager.event(ConnEvent::Frame(2, state.to_string())).await;
        let Ok(BridgeOutput::Page(page)) = out.try_recv() else { panic!("missing recovered state") };
        assert_eq!(page["id"], 2);
        assert_eq!(page["event"], "message");
        let recovered: Value = serde_json::from_str(page["data"].as_str().unwrap()).unwrap();
        // The bridge projects a nullable release body to an empty string.
        state["app_state"]["available_flavors"][0]["releases"][0]["body"] = json!("");
        assert_eq!(recovered, state);
        assert!(out.try_recv().is_err());
        assert!(old.try_recv().is_err());
        assert!(fresh.try_recv().is_err());
    }

    #[tokio::test]
    async fn close_aborts_only_its_transport_even_when_command_queue_is_full() {
        let (mut manager, _out) = test_manager(WritePolicy::ReadOnly, None);
        let (tx, mut rx) = mpsc::channel(1);
        assert!(tx.try_send(super::ConnCommand::Send("queued".into())).is_ok());
        manager.senders.insert(1, tx);
        let closing = manager.tasks.spawn(std::future::pending::<()>());
        let sibling = manager.tasks.spawn(std::future::pending::<()>());
        manager.by_handle.insert(1, closing.clone());
        manager.by_handle.insert(2, sibling.clone());
        manager.close_handle(1, false).await;
        let finished = tokio::time::timeout(std::time::Duration::from_secs(2), manager.tasks.join_next())
            .await.expect("closed handle must be reaped without draining its command queue");
        assert!(finished.unwrap().unwrap_err().is_cancelled());
        assert!(closing.is_finished());
        assert!(!sibling.is_finished());
        assert!(matches!(rx.try_recv(), Ok(super::ConnCommand::Send(_))));
        assert!(!manager.by_handle.contains_key(&1));
        assert!(manager.by_handle.contains_key(&2));
    }


    #[tokio::test]
    async fn m47f_older_observer_close_preserves_open_replacement_and_last_close_reports_offline() {
        let (mut manager, mut out, _old, mut sibling) =
            manager_with_inert_verified_endpoints(confirmed_fixture_result);
        manager_deliver_fixture_opened(&mut manager, &mut out, 1).await;
        manager_deliver_fixture_opened(&mut manager, &mut out, 2).await;

        manager.event(super::ConnEvent::Closed(1)).await;
        assert!(matches!(
            out.try_recv(),
            Ok(BridgeOutput::Page(page)) if page["id"] == 1 && page["event"] == "close"
        ));
        assert!(out.try_recv().is_err(), "old transport cannot report the live view offline");
        assert!(manager.health.is_connected());
        assert!(manager.handles.contains_key(&2));
        assert!(!sibling.is_closed());
        assert!(sibling.try_recv().is_err());

        manager.command(super::BridgeCommand::Close { id: 1 }).await;
        manager.event(super::ConnEvent::Closed(1)).await;
        assert!(out.try_recv().is_err(), "duplicate retired events have no visible effect");
        assert!(manager.health.is_connected());

        manager.event(super::ConnEvent::Closed(2)).await;
        assert!(matches!(
            out.try_recv(),
            Ok(BridgeOutput::Page(page)) if page["id"] == 2 && page["event"] == "close"
        ));
        assert!(matches!(
            out.try_recv(),
            Ok(BridgeOutput::Status(BridgeStatus::Disconnected))
        ));
        assert!(manager.health.is_retryable());
        assert!(manager.handles.is_empty());
        assert!(out.try_recv().is_err());
    }

    #[tokio::test]
    async fn m47f_cancel_old_before_opening_replacement_has_no_view_notice() {
        let (mut manager, mut out, mut closing, mut sibling) =
            manager_with_inert_verified_endpoints(confirmed_fixture_result);
        manager.command(super::BridgeCommand::Close { id: 1 }).await;
        assert!(matches!(closing.try_recv(), Ok(super::ConnCommand::Close)));
        assert!(out.try_recv().is_err());

        manager_deliver_fixture_opened(&mut manager, &mut out, 2).await;
        manager.event(super::ConnEvent::Closed(1)).await;
        assert!(out.try_recv().is_err());
        assert!(manager.health.is_connected());
        assert!(manager.handles.contains_key(&2));
        assert!(sibling.try_recv().is_err());
    }

    #[tokio::test]
    async fn m47f_manager_role_loss_still_reports_disconnected_with_open_observer() {
        let (mut manager, mut out, _manager_peer, _observer_peer) =
            manager_with_inert_verified_endpoints(confirmed_fixture_result);
        manager_deliver_fixture_opened(&mut manager, &mut out, 1).await;
        manager_deliver_fixture_opened(&mut manager, &mut out, 2).await;
        let HandleState::Open { role, .. } = &mut manager.handles.get_mut(&1).unwrap().state else {
            panic!("expected opened manager fixture");
        };
        *role = Role::Manager;

        manager.event(super::ConnEvent::Closed(1)).await;
        assert!(matches!(
            out.try_recv(),
            Ok(BridgeOutput::Page(page)) if page["id"] == 1 && page["event"] == "close"
        ));
        assert!(matches!(
            out.try_recv(),
            Ok(BridgeOutput::Status(BridgeStatus::Disconnected))
        ));
        assert!(out.try_recv().is_err());
        assert!(manager.health.is_retryable());
        assert!(manager.handles.contains_key(&2));
    }

    #[tokio::test]
    async fn disconnect_clears_last_identity_for_backend_restart_and_reconnect_restores_status() {
        use super::{BackendIdentity, ConnEvent};

        let (mut manager, mut out) = test_manager(WritePolicy::ReadOnly, None);
        manager.last_identity = Some(BackendIdentity::fixture(2000, 4242));

        // Last open handle closes (e.g. FEX Wine Cellar backend restarted).
        manager.event(ConnEvent::Closed(1)).await;
        assert!(manager.handles.is_empty());
        assert!(
            manager.last_identity.is_none(),
            "last_identity must clear when all handles close so a restarted backend can reconnect"
        );
        assert!(manager.health.is_retryable());
        assert!(matches!(out.recv().await, Some(BridgeOutput::Page(p)) if p["event"] == "close"));
        assert!(matches!(
            out.recv().await,
            Some(BridgeOutput::Status(BridgeStatus::Disconnected))
        ));

        // Reconnect succeeds on a new handle -> health transitions to Connected and emits AuthorizedOnce.
        manager.handles.insert(2, Handle { state: HandleState::Connecting });
        manager.event(ConnEvent::Opened(2)).await;
        assert!(manager.health.is_connected());
        assert!(matches!(out.recv().await, Some(BridgeOutput::Page(p)) if p["event"] == "open" && p["id"] == 2));
        assert!(matches!(
            out.recv().await,
            Some(BridgeOutput::Status(BridgeStatus::AuthorizedOnce))
        ));

        // Security fault (PeerChanged) still fails closed and halts unrecoverably.
        manager.event(ConnEvent::PeerChanged(2)).await;
        assert_eq!(manager.auth, Auth::Denied);
        assert!(matches!(
            manager.health.state(),
            wine_cellar::BackendConnectionState::HaltedUnrecoverable {
                reason: wine_cellar::BackendDisconnectReason::BackendChanged
            }
        ));
    }

    #[tokio::test]
    async fn default_consent_validated_write_receipt_executes_case_canonicalized_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        let tool_dir = compat.join("GE-Proton10-34");
        let sibling_dir = compat.join("GE-Proton10-35");
        fs::create_dir_all(&tool_dir).unwrap();
        fs::create_dir_all(&sibling_dir).unwrap();
        fs::write(tool_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        fs::write(sibling_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        let installed = vec![
            CompatToolEntry {
                name: "GE-Proton10-34".into(),
                display: "GE-Proton 10-34".into(),
                dir: Some(tool_dir.clone()),
                valve_managed: false,
            },
            CompatToolEntry {
                name: "GE-Proton10-35".into(),
                display: "GE-Proton 10-35".into(),
                dir: Some(sibling_dir.clone()),
                valve_managed: false,
            },
        ];
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed,
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };
        let (mut manager, mut out) = test_manager(WritePolicy::PermissionGated, Some(ctx));
        manager.config.default_write_consent = true;
        manager.last_identity = Some(super::BackendIdentity::fixture(2000, 4242));
        manager.readonly_verifier_fixture = Some(confirmed_fixture_result);
        // Keep the host event receiver alive: production holds it for the view,
        // while test_manager's unused receiver is dropped on return.
        let (events_tx, _events_rx_keepalive) = mpsc::channel(8);
        manager.events = events_tx;
        let (peer, mut forwarded) = mpsc::channel(1);
        manager.senders.insert(1, peer);

        // Non-canonical request spelling: the request-only key differs from the
        // validated plan's canonical key, so only a plan-bound receipt works.
        let request = json!({"type": "Task", "task": {
            "type": "UninstallCompatibilityTool",
            "uninstall": {"tool_name": "ge-proton10-34", "directory_name": "GE-Proton10-34"},
        }})
        .to_string();
        let request_only = client::compat::CompatWritePlan {
            action: wine_cellar::parse_task(&request).unwrap(),
            confined_path: None,
            fallback_notice: None,
        };
        let validated = wine_cellar::validate_task(manager.config.write_context.as_ref().unwrap(), &request).unwrap();
        let request_key = wine_cellar::grant_key(declaration::wine_cellar(), &request_only);
        let plan_key = wine_cellar::grant_key(declaration::wine_cellar(), &validated);
        assert_ne!(request_key, plan_key, "case normalization must change the canonical key");

        manager.send(1, request).await;
        assert!(!tool_dir.exists(), "the validated default-consent remove executes");
        assert!(sibling_dir.is_dir(), "an unrelated sibling tool is unchanged");
        assert!(forwarded.try_recv().is_err(), "a local remove is not forwarded to the backend");
        let Ok(BridgeOutput::Page(page)) = out.try_recv() else {
            panic!("expected the removal result notification");
        };
        assert_eq!(page["id"], json!(1));
        let envelope: Value = serde_json::from_str(page["data"].as_str().unwrap()).unwrap();
        assert_eq!(envelope["type"], json!("Notification"));
        assert!(envelope["notification"].as_str().unwrap().contains("GE-Proton10-34"));
        assert!(out.try_recv().is_err());
        let after = manager.config.write_context.as_ref().unwrap();
        assert!(after.installed.iter().all(|tool| tool.name != "GE-Proton10-34"));
        assert!(after.installed.iter().any(|tool| tool.name == "GE-Proton10-35"));
    }

    #[tokio::test]
    async fn default_consent_keeps_active_tool_protection_and_compat_dir_confinement() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        let tool_dir = compat.join("GE-Proton10-34");
        let outside = root.join("steamapps");
        fs::create_dir_all(&tool_dir).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(tool_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        let installed = vec![CompatToolEntry {
            name: "GE-Proton10-34".into(),
            display: "GE-Proton 10-34".into(),
            dir: Some(tool_dir.clone()),
            valve_managed: false,
        }];
        let mut active = ActiveSession::idle();
        active.add_active_tool_name("GE-Proton10-34");
        let active_ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: installed.clone(),
            global_default: None,
            per_app: BTreeMap::new(),
            active,
        };
        let (mut manager, mut out) = test_manager(WritePolicy::PermissionGated, Some(active_ctx));
        manager.config.default_write_consent = true;
        manager.last_identity = Some(super::BackendIdentity::fixture(2000, 4242));
        manager.readonly_verifier_fixture = Some(confirmed_fixture_result);
        let (peer, mut forwarded) = mpsc::channel(1);
        manager.senders.insert(1, peer);
        let remove = json!({"type": "Task", "task": {
            "type": "UninstallCompatibilityTool",
            "uninstall": {"tool_name": "GE-Proton10-34", "directory_name": "GE-Proton10-34"},
        }})
        .to_string();

        // An in-use tool stays protected even under automatic default consent.
        manager.send(1, remove.clone()).await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::MessageRejected))));
        assert!(out.try_recv().is_err());
        assert!(forwarded.try_recv().is_err());
        assert!(tool_dir.is_dir(), "an active tool must remain intact");

        // A traversal-shaped directory name is rejected by the existing
        // compatibilitytools.d confinement before any filesystem mutation.
        manager.config.write_context.as_mut().unwrap().active = ActiveSession::idle();
        manager
            .send(
                1,
                json!({"type": "Task", "task": {
                    "type": "UninstallCompatibilityTool",
                    "uninstall": {"tool_name": "GE-Proton10-34", "directory_name": "../steamapps"},
                }})
                .to_string(),
            )
            .await;
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::MessageRejected))));
        assert!(out.try_recv().is_err());
        assert!(forwarded.try_recv().is_err());
        assert!(tool_dir.is_dir(), "the confined tool must remain intact");
        assert!(outside.is_dir(), "a path outside compatibilitytools.d must be untouched");

        // A read-only declaration always wins, even if a consent flag were set.
        let (mut read_only, mut read_only_out) = test_manager(WritePolicy::ReadOnly, None);
        read_only.config.default_write_consent = true;
        read_only.send(1, remove).await;
        assert!(matches!(
            read_only_out.try_recv(),
            Ok(BridgeOutput::Status(BridgeStatus::ReadOnlyRejected))
        ));
        assert!(read_only_out.try_recv().is_err());
        assert!(tool_dir.is_dir());
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn w53_wine_cellar_global_default_requires_arm64_registration_and_post_install_refreshes_shown() {
        use client::compat::{CompatWriteAction, CompatWriteError};
        use std::os::unix::fs::PermissionsExt;
        use std::path::Path;

        const KEY: &str = "fixture-proton";
        fn fixture(dir: &Path, machine: u16) {
            fs::create_dir_all(dir).unwrap();
            fs::write(dir.join("compatibilitytool.vdf"), format!(
                r#""compatibilitytools" {{ "compat_tools" {{ "{KEY}" {{ "display_name" "Fixture" }} }} }}"#
            )).unwrap();
            // Only identity/architecture is read. No installed tool is executed.
            let mut elf = [0u8; 120];
            elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            elf[16..18].copy_from_slice(&3u16.to_le_bytes());
            elf[18..20].copy_from_slice(&machine.to_le_bytes());
            elf[20] = 1; elf[32] = 64; elf[52] = 64; elf[54] = 56; elf[56] = 1;
            let file = dir.join("proton");
            fs::write(&file, elf).unwrap();
            fs::set_permissions(file, fs::Permissions::from_mode(0o700)).unwrap();
        }
        fn catalog(root: Option<&Path>) -> Option<client::runtime_config::GlobalCompatCatalog> {
            let root = root?;
            Some(client::runtime_config::global_compat_catalog_from_root(root, [root.join("compatibilitytools.d")]))
        }
        fn state(installed: bool, busy: bool) -> String {
            let rows = if installed { json!([{"flavor":"Unknown","display_name":"Fixture",
                "directory_name":"A","requires_restart":false,"used_by_games":[]}]) } else { json!([]) };
            let progress = if busy { json!({"name":"Fixture","state":"Extracting","progress":null}) }
                else { Value::Null };
            json!({"type":"UpdateState", "app_state":{"available_flavors":[],
                "installed_compatibility_tools":rows,"task_queue":[],"in_progress":progress,
                "updater_state":"Idle","updater_last_check":null}}).to_string()
        }
        fn expect_rows(rx: &mut mpsc::Receiver<super::ConnCommand>, expected: &[&str]) {
            let super::ConnCommand::Send(text) = rx.try_recv().expect("rebuilt RequestState") else {
                panic!("refresh must not close a live manager")
            };
            let frame: Value = serde_json::from_str(&text).unwrap();
            assert_eq!(frame["type"], "RequestState");
            let names: Vec<_> = frame["available_compat_tools"].as_array().unwrap().iter()
                .map(|row| row["strToolName"].as_str().unwrap()).collect();
            assert_eq!(names.as_slice(), expected);
        }

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("synthetic-steam");
        let dirs = root.join("compatibilitytools.d");
        fs::create_dir_all(root.join("steamapps")).unwrap();
        fs::create_dir_all(&dirs).unwrap();
        let a = dirs.join("A");
        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated, steam_root: Some(root.clone()),
            // Deliberately model the collapsed management inventory, never proof
            // of the unique architecture or physical identity for the name.
            installed: vec![CompatToolEntry { name:KEY.into(), display:"Fixture".into(),
                dir:Some(a.clone()), valve_managed:false }],
            global_default:None, per_app:BTreeMap::new(), active:ActiveSession::idle(),
        };
        let request = json!({"type":"Task","task":{"type":"SetGlobalDefaultCompatibilityTool","tool":KEY}}).to_string();
        let review = || wine_cellar::validate_reviewed_task_with(&ctx, &request, true, catalog);
        let (mut manager, _out) = test_manager(WritePolicy::PermissionGated, Some(ctx.clone()));
        manager.config.steam_root = Some(root.clone());
        manager.config.live_host_context = true;
        manager.selection_projection_fixture = Some(|snapshot, root|
            wine_cellar::selection_tools_with(snapshot, root, true, catalog));
        manager.last_identity = Some(super::BackendIdentity::fixture(2000, 4242));
        manager.readonly_verifier_fixture = Some(confirmed_fixture_result);
        for (id, role) in [(2, Role::Manager), (3, Role::Observer)] {
            manager.handles.insert(id, Handle { state:HandleState::Open {
                role, gate:protocol::RateGate::new(Instant::now(), 32, 1024*1024),
                notify:protocol::RateGate::new(Instant::now(), 10, 16*1024),
                requests:protocol::RequestGate::default(), invalid:0, pending_state:None, install_activity:None,
            }});
        }
        let (one, mut rx1) = mpsc::channel(8);
        let (two, mut rx2) = mpsc::channel(8);
        let (observer, mut rx3) = mpsc::channel(8);
        manager.senders.extend([(1,one),(2,two),(3,observer)]);

        fixture(&a, 62); // visible non-ARM tool cannot become the global default
        manager.frame(1, state(true,false)).await;
        expect_rows(&mut rx1,&[]); expect_rows(&mut rx2,&[]);
        assert!(matches!(review(), Err(wine_cellar::TaskValidationError::Policy(CompatWriteError::SelectionRegistrationChanged))));

        manager.frame(1, state(true,true)).await;
        fs::rename(&a, tmp.path().join("old-x64")).unwrap();
        fixture(&a, 183);
        manager.frame(1, state(true,false)).await; // same backend row; task completed
        expect_rows(&mut rx1,&[KEY]); expect_rows(&mut rx2,&[KEY]);
        let (plan, original) = review().unwrap();
        assert_eq!(plan.action, CompatWriteAction::SetGlobalDefault{tool:Some(KEY.into())});
        for id in [1,2] {
            assert!(manager.matches_shown_registration_for(id, &plan.action, original.as_ref(), true));
        }
        assert!(!manager.matches_shown_registration_for(3, &plan.action, original.as_ref(), true));
        manager.frame(1, state(true,false)).await;
        assert!(rx1.try_recv().is_err() && rx2.try_recv().is_err(), "state echo must not trigger another request");

        manager.frame(1, state(true,true)).await;
        fs::rename(&a, tmp.path().join("prior-arm")).unwrap(); // keep original inode alive
        fixture(&a, 183);
        let (_, replacement) = review().unwrap();
        assert!(!original.as_ref().unwrap().is_current(KEY, &catalog(Some(&root)).unwrap()));
        assert!(!manager.matches_shown_registration_for(1,&plan.action,replacement.as_ref(),true));
        manager.frame(1, state(true,false)).await;
        expect_rows(&mut rx1,&[KEY]); expect_rows(&mut rx2,&[KEY]);
        assert!(!manager.matches_shown_registration_for(1,&plan.action,original.as_ref(),true));
        assert!(manager.matches_shown_registration_for(2,&plan.action,replacement.as_ref(),true));

        manager.frame(1, state(true,true)).await;
        fixture(&dirs.join("B"), 183); // identical key and label, second physical registration
        manager.frame(1, state(true,false)).await;
        expect_rows(&mut rx1,&[]); expect_rows(&mut rx2,&[]);
        assert!(matches!(review(), Err(wine_cellar::TaskValidationError::Policy(CompatWriteError::SelectionRegistrationChanged))));
        assert!(rx3.try_recv().is_err(), "observer must not receive a tool list");

        fs::rename(dirs.join("B"), tmp.path().join("retired-B")).unwrap();
        manager.frame(1, state(false,false)).await; // use real host scan, not backend row names
        expect_rows(&mut rx1,&[KEY]); expect_rows(&mut rx2,&[KEY]);
        for stale_root in [Some(root.join("absent")), None] {
            manager.config.steam_root = Some(root.clone());
            assert!(manager.refresh_manager_selections(1).await);
            expect_rows(&mut rx1,&[KEY]); expect_rows(&mut rx2,&[KEY]);
            manager.config.steam_root = stale_root;
            // Even if a display snapshot still exists, failed refresh grants nothing.
            assert!(manager.refresh_manager_selections(1).await);
            assert!(manager.shown_registrations.is_empty());
            assert!(rx1.try_recv().is_err() && rx2.try_recv().is_err());
        }
    }

    fn synthetic_install_catalog(release: Value, checking: bool, checked: Option<u64>) -> Value {
        json!({"type":"UpdateState","app_state":{
            "available_flavors":[{"flavor":"Luxtorpeda","releases":[release]}],
            "installed_compatibility_tools":[],"task_queue":[],"in_progress":null,
            "updater_state":if checking { "Checking" } else { "Idle" },
            "updater_last_check":checked
        }})
    }

    fn synthetic_release(number: u64) -> Value {
        json!({"url":format!("https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/{number}"),
            "tag_name":"v73","name":"v73","body":"synthetic fixture","id":number})
    }

    fn synthetic_install_request(release: &Value) -> String {
        json!({"type":"Task","task":{"type":"InstallCompatibilityTool",
            "install":{"flavor":"Luxtorpeda","release":release}}}).to_string()
    }

    #[tokio::test]
    async fn w52_catalog_refresh_failure_and_changed_origin_cannot_reuse_old_confirmed_release() {
        let (mut manager, mut out) = test_manager(WritePolicy::PermissionGated,None);
        manager.config.default_write_consent = true;
        let (peer,mut forwarded) = mpsc::channel(4);
        manager.senders.insert(1,peer);
        let first=synthetic_release(101);
        let replacement=synthetic_release(102); // same flavor/name/tag, different exact release origin
        manager.event(super::ConnEvent::Frame(1,synthetic_install_catalog(first.clone(),false,Some(100)).to_string())).await;
        let Ok(BridgeOutput::Page(page))=out.try_recv() else { panic!("verified catalog"); };
        let page:Value=serde_json::from_str(page["data"].as_str().unwrap()).unwrap();
        let request=synthetic_install_request(&page["app_state"]["available_flavors"][0]["releases"][0]);
        let action=wine_cellar::parse_task(&request).unwrap();
        let epoch=manager.current_install_release(1,&action,&request).unwrap().0;
        assert!(manager.current_install_release(2,&action,&request).is_none());
        // Checking retires the old evidence even though the backend still
        // sends the same release list. An Idle echo with the old check fails.
        manager.event(super::ConnEvent::Frame(1,synthetic_install_catalog(first.clone(),true,Some(100)).to_string())).await;
        assert!(matches!(out.try_recv(),Ok(BridgeOutput::Page(_))));
        assert!(manager.current_install_release(1,&action,&request).is_none());
        manager.send(1,request.clone()).await; // rejection before any planner/real I/O
        assert!(matches!(out.try_recv(),Ok(BridgeOutput::Page(_))));
        assert!(matches!(out.try_recv(),Ok(BridgeOutput::Status(BridgeStatus::MessageRejected))));
        assert!(forwarded.try_recv().is_err());
        manager.event(super::ConnEvent::Frame(1,synthetic_install_catalog(first.clone(),false,Some(100)).to_string())).await;
        assert!(matches!(out.try_recv(),Ok(BridgeOutput::Page(_))));
        assert!(manager.current_install_release(1,&action,&request).is_none());

        // A fresh confirmed catalog contains a same-name, different origin.
        manager.event(super::ConnEvent::Frame(1,synthetic_install_catalog(replacement,false,Some(101)).to_string())).await;
        let Ok(BridgeOutput::Page(page))=out.try_recv() else { panic!("fresh catalog"); };
        let page:Value=serde_json::from_str(page["data"].as_str().unwrap()).unwrap();
        let fresh=synthetic_install_request(&page["app_state"]["available_flavors"][0]["releases"][0]);
        let fresh_action=wine_cellar::parse_task(&fresh).unwrap();
        assert!(manager.current_install_release(1,&action,&request).is_none());
        assert_ne!(manager.current_install_release(1,&fresh_action,&fresh).unwrap().0,epoch);
        assert!(forwarded.try_recv().is_err()); // no valid install was executed
        // Same identity/tag with contradictory page-visible content is stale too.
        let mut contradictory=page["app_state"]["available_flavors"][0]["releases"][0].clone();
        contradictory["body"]=json!("stale fixture metadata");
        let old=synthetic_install_request(&contradictory);
        assert!(manager.current_install_release(1,&fresh_action,&old).is_none());
        let mut duplicate = synthetic_install_catalog(synthetic_release(102),false,Some(102));
        duplicate["app_state"]["available_flavors"][0]["releases"]
            .as_array_mut().unwrap().push(contradictory);
        manager.event(super::ConnEvent::Frame(1,duplicate.to_string())).await;
        assert!(matches!(out.try_recv(),Ok(BridgeOutput::Page(_))));
        assert!(manager.current_install_release(1,&fresh_action,&fresh).is_none());
        assert!(manager.current_install_release(1,&fresh_action,&old).is_none());
        manager.close_handle(1,false).await;
        assert!(manager.current_install_release(1,&fresh_action,&fresh).is_none());
    }

    #[test]
    fn w52_install_catalog_check_epoch_retains_only_fresh_complete_receipt() {
        let mut catalog=InstallCatalogEpoch::default();
        catalog.observe(false,Some(100),true);
        let first=catalog.epoch;
        catalog.publish(1,first);
        catalog.observe(false,Some(100),false); // unchanged progress
        assert_eq!(catalog.current(1),Some(first));
        catalog.observe(true,Some(100),false);
        assert!(catalog.current(1).is_none());
        catalog.observe(false,Some(100),false); // failed or unconfirmed refresh
        catalog.publish(1,catalog.epoch);
        assert!(catalog.current(1).is_none());
        catalog.observe(false,Some(99),false); // rollback cannot resurrect
        catalog.observe(false,Some(100),false);
        catalog.publish(1,catalog.epoch);
        assert!(catalog.current(1).is_none());
        catalog.observe(false,Some(101),false);
        catalog.publish(1,first);
        assert!(catalog.current(1).is_none());
        catalog.publish(1,catalog.epoch);
        assert!(catalog.current(1).is_some());
        catalog.retire_handle(1);
        assert!(catalog.current(1).is_none());
    }

    #[tokio::test]
    async fn w52_catalog_epoch_only_accepts_delivered_current_coalesced_snapshot() {
        let t0=Instant::now();
        let (mut manager,mut out)=test_manager(WritePolicy::ReadOnly,None);
        manager.handles.insert(1,Handle { state:HandleState::Open {
            role:Role::Manager,gate:protocol::RateGate::new(t0,1,1024*1024),
            notify:protocol::RateGate::new(t0,10,16*1024),requests:protocol::RequestGate::default(),
            invalid:0,pending_state:None,install_activity:None,
        }});
        let first=synthetic_release(201);
        let second=synthetic_release(202);
        manager.frame_at(1,synthetic_install_catalog(first.clone(),false,Some(200)).to_string(),t0).await;
        assert!(matches!(out.try_recv(),Ok(BridgeOutput::Page(_))));
        let request=synthetic_install_request(&protocol::project_release(&first).unwrap());
        let action=wine_cellar::parse_task(&request).unwrap();
        let first_epoch=manager.current_install_release(1,&action,&request).unwrap().0;
        manager.frame_at(1,synthetic_install_catalog(second.clone(),false,Some(201)).to_string(),t0).await;
        let fresh=synthetic_install_request(&protocol::project_release(&second).unwrap());
        let new_action=wine_cellar::parse_task(&fresh).unwrap();
        assert!(out.try_recv().is_err());
        assert!(manager.current_install_release(1,&action,&request).is_none());
        assert!(manager.current_install_release(1,&new_action,&fresh).is_none());
        let flush=manager.next_pending_state_deadline().unwrap();
        manager.flush_pending_states(flush).await;
        assert!(matches!(out.try_recv(),Ok(BridgeOutput::Page(_))));
        assert_ne!(manager.current_install_release(1,&new_action,&fresh).unwrap().0,first_epoch);
    }

    #[tokio::test]
    async fn p05b_03_04_default_consent_preserves_release_assets_for_wine_cask_and_resolves_steam_compat_tool_uninstall() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        fs::create_dir_all(&compat).unwrap();

        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: vec![],
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };
        let (mut manager, mut out) = test_manager(WritePolicy::PermissionGated, Some(ctx));
        manager.config.default_write_consent = true;
        manager.last_identity = Some(super::BackendIdentity::fixture(2000, 4242));
        manager.readonly_verifier_fixture = Some(confirmed_fixture_result);
        let (events_tx, _events_rx_keepalive) = mpsc::channel(8);
        manager.events = events_tx;
        let (peer, mut forwarded) = mpsc::channel(4);
        manager.senders.insert(1, peer);

        // 1. Verified backend sends UpdateState with real GitHub release assets
        //    plus an unsafe non-GitHub asset that must be filtered out.
        let backend_state = json!({
            "type": "UpdateState",
            "app_state": {
                "available_flavors": [{
                    "flavor": "Luxtorpeda",
                    "releases": [{
                        "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/290704256",
                        "assets_url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/290704256/assets",
                        "upload_url": "https://uploads.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/290704256/assets{?name,label}",
                        "html_url": "https://github.com/luxtorpeda-dev/luxtorpeda/releases/tag/v73",
                        "id": 290704256_u64,
                        "node_id": "RE_kwDOC123",
                        "tag_name": "v73",
                        "target_commitish": "master",
                        "name": "v73",
                        "draft": false,
                        "prerelease": false,
                        "created_at": "2026-02-01T12:00:00Z",
                        "published_at": "2026-02-01T12:05:00Z",
                        "tarball_url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/tarball/v73",
                        "zipball_url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/zipball/v73",
                        "body": "Luxtorpeda v73",
                        "assets": [
                            {
                                "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/assets/991",
                                "id": 991_u64,
                                "node_id": "RA_991",
                                "name": "luxtorpeda-v73.tar.xz",
                                "label": null,
                                "content_type": "application/x-xz",
                                "state": "uploaded",
                                "size": 1_234_567_u64,
                                "download_count": 42_u64,
                                "created_at": "2026-02-01T12:01:00Z",
                                "updated_at": "2026-02-01T12:02:00Z",
                                "browser_download_url": "https://github.com/luxtorpeda-dev/luxtorpeda/releases/download/v73/luxtorpeda-v73.tar.xz"
                            },
                            {
                                "name": "evil.tar.xz",
                                "browser_download_url": "https://evil.example/evil.tar.xz"
                            }
                        ]
                    }]
                }],
                "installed_compatibility_tools": [],
                "task_queue": [],
                "in_progress": null,
                "updater_state": "Idle",
                "updater_last_check": 1_700_000_123_u64
            }
        });
        manager.event(super::ConnEvent::Frame(1, backend_state.to_string())).await;
        let Ok(BridgeOutput::Page(page)) = out.try_recv() else {
            panic!("expected projected UpdateState for page");
        };
        let page_state: Value = serde_json::from_str(page["data"].as_str().unwrap()).unwrap();
        let page_release = &page_state["app_state"]["available_flavors"][0]["releases"][0];
        assert_eq!(page_release["assets"].as_array().unwrap().len(), 1);
        assert_eq!(page_release["assets"][0]["name"], "luxtorpeda-v73.tar.xz");

        // 2. Page clicks Install using the projected GitHubRelease object.
        let install_task = json!({
            "type": "Task",
            "task": {
                "type": "InstallCompatibilityTool",
                "install": {
                    "flavor": "Luxtorpeda",
                    "release": page_release
                }
            }
        })
        .to_string();
        manager.send(1, install_task).await;

        let Ok(super::ConnCommand::Send(sent_json)) = forwarded.try_recv() else {
            panic!("expected Wine Cask install Task frame to be forwarded");
        };
        let sent: Value = serde_json::from_str(&sent_json).unwrap();
        assert_eq!(sent["type"], "Task");
        assert_eq!(sent["task"]["type"], "InstallCompatibilityTool");
        assert_eq!(sent["task"]["install"]["flavor"], "Luxtorpeda");
        assert!(sent["task"]["install"].get("directory_name").is_none());
        let sent_release = &sent["task"]["install"]["release"];
        assert_eq!(sent_release["tag_name"], "v73");
        assert_eq!(sent_release["id"], 290704256_u64);
        assert_eq!(sent_release["html_url"], "https://github.com/luxtorpeda-dev/luxtorpeda/releases/tag/v73");
        let sent_assets = sent_release["assets"].as_array().expect("Wine Cask install frame MUST carry release.assets");
        assert_eq!(sent_assets.len(), 1);
        assert_eq!(sent_assets[0]["name"], "luxtorpeda-v73.tar.xz");
        assert_eq!(
            sent_assets[0]["browser_download_url"],
            "https://github.com/luxtorpeda-dev/luxtorpeda/releases/download/v73/luxtorpeda-v73.tar.xz"
        );
        assert_eq!(sent_assets[0]["size"], 1_234_567_u64);
        assert!(out.try_recv().is_err());

        // 3. Simulate Wine Cask extracting Luxtorpeda into compatibilitytools.d/luxtorpeda
        //    and sending an updated UpdateState listing the installed tool.
        let lux_dir = compat.join("luxtorpeda");
        fs::create_dir_all(&lux_dir).unwrap();
        fs::write(lux_dir.join("luxtorpeda"), b"bin").unwrap();
        let after_install_state = json!({
            "type": "UpdateState",
            "app_state": {
                "available_flavors": backend_state["app_state"]["available_flavors"],
                "installed_compatibility_tools": [{
                    "flavor": "Luxtorpeda",
                    "display_name": "Luxtorpeda",
                    "internal_name": "luxtorpeda",
                    "directory_name": "luxtorpeda",
                    "path": lux_dir.to_string_lossy(),
                    "requires_restart": true,
                    "used_by_games": [],
                    "github_release": page_release
                }],
                "task_queue": [],
                "in_progress": null,
                "updater_state": "Idle",
                "updater_last_check": 1_700_000_200_u64
            }
        });
        manager.event(super::ConnEvent::Frame(1, after_install_state.to_string())).await;
        let Ok(BridgeOutput::Page(updated_page)) = out.try_recv() else {
            panic!("expected post-install UpdateState");
        };
        let updated_state: Value = serde_json::from_str(updated_page["data"].as_str().unwrap()).unwrap();
        let page_tool = &updated_state["app_state"]["installed_compatibility_tools"][0];
        // Host path and directory_name remain stripped from the page-facing UpdateState.
        assert!(page_tool.get("path").is_none());
        assert!(page_tool.get("directory_name").is_none());

        // 4. Page clicks Uninstall using real Wine Cellar 0.1.7's steam_compatibility_tool payload.
        let uninstall_task = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "flavor": "Luxtorpeda",
                    "steam_compatibility_tool": page_tool
                }
            }
        })
        .to_string();
        manager.send(1, uninstall_task).await;
        assert!(!lux_dir.exists(), "confined luxtorpeda directory must be removed");
        assert!(forwarded.try_recv().is_err(), "local uninstall must not forward raw task");
        let Ok(BridgeOutput::Page(notice_page)) = out.try_recv() else {
            panic!("expected uninstall confirmation notification");
        };
        let notice: Value = serde_json::from_str(notice_page["data"].as_str().unwrap()).unwrap();
        assert_eq!(notice["type"], "Notification");
    }

    #[tokio::test]
    async fn p05b_04_update_state_download_burst_coalesces_instead_of_protocol_error_and_flushes_completion() {
        let t0 = Instant::now();
        let (mut manager, mut out) = test_manager(WritePolicy::ReadOnly, None);
        // Use a realistic 1-second rate gate (4 frames / 40 KiB) and a burst of
        // 40 validated ~12 KiB UpdateState frames mimicking Wine Cask's 1%..100%
        // download progress + Extracting + completed install burst within 1 s.
        manager.handles.insert(
            1,
            Handle {
                state: HandleState::Open {
                    role: Role::Manager,
                    gate: protocol::RateGate::new(t0, 4, 40 * 1024),
                    notify: protocol::RateGate::new(t0, 10, 16 * 1024),
                    requests: protocol::RequestGate::default(),
                    invalid: 0,
                    pending_state: None,
                    install_activity: None,
                },
            },
        );
        // Keep an Observer handle too to verify Notification rate limit still
        // fails closed with ProtocolError when flooded.
        manager.handles.insert(
            2,
            Handle {
                state: HandleState::Open {
                    role: Role::Observer,
                    gate: protocol::RateGate::new(t0, 4, 40 * 1024),
                    notify: protocol::RateGate::new(t0, 2, 16 * 1024),
                    requests: protocol::RequestGate::default(),
                    invalid: 0,
                    pending_state: None,
                    install_activity: None,
                },
            },
        );

        let body_pad = "x".repeat(10 * 1024);
        let mk_state = |in_progress: Value, installed: Value| -> String {
            json!({
                "type": "UpdateState",
                "app_state": {
                    "available_flavors": [{
                        "flavor": "Luxtorpeda",
                        "releases": [{
                            "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/7620",
                            "tag_name": "v76.2.0",
                            "name": "v76.2.0",
                            "body": body_pad,
                            "assets": [{
                                "name": "luxtorpeda-v76.2.0.tar.xz",
                                "browser_download_url": "https://github.com/luxtorpeda-dev/luxtorpeda/releases/download/v76.2.0/luxtorpeda-v76.2.0.tar.xz",
                                "size": 2_000_000_u64
                            }]
                        }]
                    }],
                    "installed_compatibility_tools": installed,
                    "task_queue": [],
                    "in_progress": in_progress,
                    "updater_state": "Idle",
                    "updater_last_check": 1_700_000_500_u64
                }
            })
            .to_string()
        };

        // 1..=38 Downloading frames + Extracting + final completed UpdateState in < 1 s.
        for pct in 1_u64..=38 {
            let frame = mk_state(
                json!({"flavor": "Luxtorpeda", "name": "v76.2.0", "state": "Downloading", "progress": pct}),
                json!([]),
            );
            manager.frame_at(1, frame, t0 + std::time::Duration::from_millis(pct * 5)).await;
        }
        manager
            .frame_at(
                1,
                mk_state(
                    json!({"flavor": "Luxtorpeda", "name": "v76.2.0", "state": "Extracting", "progress": null}),
                    json!([]),
                ),
                t0 + std::time::Duration::from_millis(250),
            )
            .await;
        let final_frame = mk_state(
            Value::Null,
            json!([{
                "flavor": "Luxtorpeda",
                "display_name": "Luxtorpeda (v76.2.0)",
                "path": "/home/armada/.local/share/Steam/compatibilitytools.d/Luxtorpedav76.2.0",
                "requires_restart": true,
                "used_by_games": [],
                "github_release": {
                    "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/7620",
                    "tag_name": "v76.2.0",
                    "name": "v76.2.0",
                    "body": ""
                }
            }]),
        );
        manager
            .frame_at(1, final_frame, t0 + std::time::Duration::from_millis(300))
            .await;

        // Manager handle MUST remain open with ZERO ProtocolError / close events.
        assert!(manager.handles.contains_key(&1), "burst must not close verified manager handle");
        let mut immediate_pages = 0usize;
        while let Ok(msg) = out.try_recv() {
            match msg {
                BridgeOutput::Page(p) => {
                    assert_eq!(p["id"], json!(1));
                    assert_eq!(p["event"], json!("message"));
                    immediate_pages += 1;
                }
                BridgeOutput::Status(other) => {
                    panic!("unexpected status during valid UpdateState burst: {other:?}");
                }
                _ => panic!("unexpected non-page output"),
            }
        }
        assert!(
            immediate_pages >= 1 && immediate_pages <= 4,
            "outbound page rate limit must still bound immediate frames, got {immediate_pages}"
        );
        // Host catalog is already updated even before the coalesced frame flushes.
        assert_eq!(manager.known_installed_tools.len(), 1);
        assert_eq!(
            manager.known_installed_tools[0].directory_name.as_deref(),
            Some("Luxtorpedav76.2.0")
        );

        // Flush deadline is armed; calling flush before window rollover leaves it queued.
        let flush_at = manager
            .next_pending_state_deadline()
            .expect("coalesced final UpdateState must schedule a flush deadline");
        manager
            .flush_pending_states(t0 + std::time::Duration::from_millis(500))
            .await;
        assert!(out.try_recv().is_err(), "must not flush before window rollover");
        assert!(manager.next_pending_state_deadline().is_some());

        // Flushing at rollover delivers the exact FINAL completed UpdateState.
        manager.flush_pending_states(flush_at).await;
        assert!(manager.next_pending_state_deadline().is_none());
        let Ok(BridgeOutput::Page(flushed)) = out.try_recv() else {
            panic!("expected coalesced final UpdateState on window rollover");
        };
        assert_eq!(flushed["id"], json!(1));
        let parsed: Value = serde_json::from_str(flushed["data"].as_str().unwrap()).unwrap();
        assert!(parsed["app_state"]["in_progress"].is_null());
        assert_eq!(
            parsed["app_state"]["installed_compatibility_tools"][0]["display_name"],
            json!("Luxtorpeda (v76.2.0)")
        );
        assert!(out.try_recv().is_err());

        // If a newer UpdateState arrives after rollover before a pending one flushes,
        // it clears the stale pending_state and delivers only the newest snapshot.
        let t1 = flush_at + std::time::Duration::from_secs(2);
        for pct in 1_u64..=6 {
            let frame = mk_state(
                json!({"flavor": "Luxtorpeda", "name": "v76.2.0", "state": "Downloading", "progress": pct}),
                json!([]),
            );
            manager.frame_at(1, frame, t1).await;
        }
        while out.try_recv().is_ok() {}
        assert!(manager.next_pending_state_deadline().is_some());
        let t2 = t1 + std::time::Duration::from_secs(2);
        manager
            .frame_at(1, mk_state(Value::Null, json!([])), t2)
            .await;
        assert!(manager.next_pending_state_deadline().is_none());
        let Ok(BridgeOutput::Page(newer)) = out.try_recv() else {
            panic!("expected newer post-rollover UpdateState");
        };
        let parsed_newer: Value = serde_json::from_str(newer["data"].as_str().unwrap()).unwrap();
        assert!(parsed_newer["app_state"]["in_progress"].is_null());
        assert!(out.try_recv().is_err());

        // Security boundary 1: Observer Notification flood still fails closed with ProtocolError.
        for i in 0..3 {
            let notif = json!({"type": "Notification", "notification": format!("msg {i}")}).to_string();
            manager.frame_at(2, notif, t2).await;
        }
        let mut saw_notif_protocol_err = false;
        while let Ok(msg) = out.try_recv() {
            if matches!(msg, BridgeOutput::Status(BridgeStatus::ProtocolError)) {
                saw_notif_protocol_err = true;
            }
        }
        assert!(saw_notif_protocol_err, "Notification burst must still fail closed with ProtocolError");
        assert!(!manager.handles.contains_key(&2));

        // Security boundary 2: malformed UpdateState while a coalesced frame is queued
        // still closes the handle with MessageRejected and drops pending_state.
        for pct in 1_u64..=6 {
            let frame = mk_state(
                json!({"flavor": "Luxtorpeda", "name": "v76.2.0", "state": "Downloading", "progress": pct}),
                json!([]),
            );
            manager.frame_at(1, frame, t2 + std::time::Duration::from_secs(2)).await;
        }
        while out.try_recv().is_ok() {}
        assert!(manager.next_pending_state_deadline().is_some());
        manager
            .frame_at(
                1,
                r#"{"type":"UpdateState","app_state":{"bad":true}}"#.to_owned(),
                t2 + std::time::Duration::from_secs(2),
            )
            .await;
        assert!(!manager.handles.contains_key(&1));
        assert!(manager.next_pending_state_deadline().is_none());
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Page(p)) if p["event"] == "close"));
        assert!(matches!(out.try_recv(), Ok(BridgeOutput::Status(BridgeStatus::MessageRejected))));
    }

    #[tokio::test]
    async fn p05b_04_uninstalls_non_proton_luxtorpeda_vdf_tool_even_without_backend_path() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        let lux_dir = compat.join("Luxtorpedav76.2.0");
        fs::create_dir_all(&lux_dir).unwrap();
        fs::write(
            lux_dir.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n  \"compat_tools\"\n  {\n    \"luxtorpeda\"\n    {\n      \"install_path\" \".\"\n      \"display_name\" \"Luxtorpeda (v76.2.0)\"\n    }\n  }\n}\n",
        )
        .unwrap();
        fs::write(lux_dir.join("luxtorpeda"), b"bin").unwrap();

        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: vec![],
            global_default: None,
            per_app: BTreeMap::new(),
            active: ActiveSession::idle(),
        };
        let (mut manager, mut out) = test_manager(WritePolicy::PermissionGated, Some(ctx));
        manager.config.default_write_consent = true;
        manager.last_identity = Some(super::BackendIdentity::fixture(2000, 4242));
        manager.readonly_verifier_fixture = Some(confirmed_fixture_result);
        let (events_tx, _events_rx_keepalive) = mpsc::channel(8);
        manager.events = events_tx;
        let (peer, mut forwarded) = mpsc::channel(4);
        manager.senders.insert(1, peer);

        // Even if Wine Cask omitted path/directory_name from known_installed_tools,
        // the strictly confined compatibilitytool.vdf lookup resolves Luxtorpedav76.2.0.
        let uninstall_task = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "flavor": "Luxtorpeda",
                    "steam_compatibility_tool": {
                        "flavor": "Luxtorpeda",
                        "display_name": "Luxtorpeda (v76.2.0)",
                        "requires_restart": true,
                        "used_by_games": [],
                        "github_release": {
                            "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/7620",
                            "tag_name": "v76.2.0",
                            "name": "v76.2.0",
                            "body": ""
                        }
                    }
                }
            }
        })
        .to_string();
        manager.send(1, uninstall_task).await;

        assert!(!lux_dir.exists(), "confined non-Proton Luxtorpedav76.2.0 directory must be removed");
        assert!(forwarded.try_recv().is_err(), "local uninstall must not forward raw task");
        let Ok(BridgeOutput::Page(notice_page)) = out.try_recv() else {
            panic!("expected uninstall confirmation notification");
        };
        let notice: Value = serde_json::from_str(notice_page["data"].as_str().unwrap()).unwrap();
        assert_eq!(notice["type"], "Notification");
    }

    #[tokio::test]
    async fn qa_agy066_p05b01_real_proton_uninstall_refreshes_pins_and_handles_internal_symlinks() {
        const KATANA_ZERO_APPID: u32 = 460950;
        struct ProtonStateGuard {
            prev_app_entry: Option<String>,
            prev_global: Option<String>,
        }
        impl Drop for ProtonStateGuard {
            fn drop(&mut self) {
                let mut map = client::app_protons();
                match &self.prev_app_entry {
                    Some(v) => {
                        map.insert(KATANA_ZERO_APPID, v.clone());
                    }
                    None => {
                        map.remove(&KATANA_ZERO_APPID);
                    }
                }
                client::set_app_protons(map);
                client::set_proton_override(self.prev_global.clone());
            }
        }
        static PROTON_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _lock = PROTON_TEST_LOCK.lock().await;
        let _guard = ProtonStateGuard {
            prev_app_entry: client::app_protons().get(&KATANA_ZERO_APPID).cloned(),
            prev_global: client::proton_override(),
        };

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        let sibling = compat.join("GE-Proton10-34");
        let ge_dir = compat.join("GE-Proton11-19-aarch64");
        let lib_dir = ge_dir.join("files/lib");
        let share_dir = ge_dir.join("files/share/wine/nls");
        fs::create_dir_all(&sibling).unwrap();
        fs::create_dir_all(&lib_dir).unwrap();
        fs::create_dir_all(&share_dir).unwrap();
        fs::write(sibling.join("proton"), b"#!/bin/sh\n").unwrap();
        fs::write(
            sibling.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton10-34" { "install_path" "." "display_name" "GE-Proton10-34" } } }"#,
        )
        .unwrap();
        fs::write(ge_dir.join("proton"), b"#!/usr/bin/env python3\n").unwrap();
        fs::write(
            ge_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton11-19-aarch64" { "install_path" "." "display_name" "GE-Proton11-19-aarch64" } } }"#,
        )
        .unwrap();
        fs::write(lib_dir.join("libvkd3d.so.1"), b"elf").unwrap();

        let outside = tmp.path().join("outside_sentinel");
        fs::create_dir_all(&outside).unwrap();
        let sentinel = outside.join("keep.txt");
        fs::write(&sentinel, b"must-survive").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("libvkd3d.so.1", lib_dir.join("libvkd3d.so")).unwrap();
            symlink(&outside, ge_dir.join("files/share/external_link")).unwrap();
        }
        // Exceed MAX_WALK_ENTRIES (8192) to match real GE-Proton installations.
        for bucket in 0..84 {
            let sub = share_dir.join(format!("b{bucket:02}"));
            fs::create_dir_all(&sub).unwrap();
            for item in 0..100 {
                fs::write(sub.join(format!("f{item:02}")), b"").unwrap();
            }
        }

        // Start with Katana ZERO (460950) pinned to GE-Proton11-19-aarch64.
        if client::proton_override()
            .as_deref()
            .is_some_and(|g| g.eq_ignore_ascii_case("GE-Proton11-19-aarch64"))
        {
            client::set_proton_override(None);
        }
        let mut pinned_map = client::app_protons();
        pinned_map.insert(KATANA_ZERO_APPID, "GE-Proton11-19-aarch64".to_owned());
        client::set_app_protons(pinned_map);

        let ctx = CompatWriteContext {
            policy: WritePolicy::PermissionGated,
            steam_root: Some(root.clone()),
            installed: wine_cellar::installed_tools(None, Some(&root)),
            global_default: client::proton_override(),
            per_app: client::app_protons(),
            active: ActiveSession::idle(),
        };
        let (mut manager, mut out) = test_manager(WritePolicy::PermissionGated, Some(ctx));
        manager.config.steam_root = Some(root.clone());
        manager.config.live_host_context = true;
        #[cfg(target_os = "linux")]
        {
            // An isolated on-disk ARM registration for the real selection
            // projection. Never change HOME or consult process-global Steam.
            let bin = sibling.join("files/bin-arm64");
            fs::create_dir_all(&bin).unwrap();
            let mut elf = [0u8;120];
            elf[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            elf[16..18].copy_from_slice(&2u16.to_le_bytes());
            elf[18..20].copy_from_slice(&183u16.to_le_bytes());
            elf[20] = 1; elf[32] = 64; elf[52] = 64; elf[54] = 56; elf[56] = 1;
            fs::write(bin.join("wine"), elf).unwrap();
            manager.selection_projection_fixture = Some(|snapshot, root| {
                wine_cellar::selection_tools_with(snapshot, root, true, |r| {
                    let r = r?;
                    let candidates = local::compat::compat_tools_in(r, [r.join("compatibilitytools.d")]);
                    Some(client::runtime_config::wine_cellar_catalog_from_candidates(candidates))
                })
            });
        }
        manager.config.runtime_snapshot = Some(json!({
            "runtime": {"running": false},
            "game": null
        }));
        manager.config.default_write_consent = true;
        manager.last_identity = Some(super::BackendIdentity::fixture(2000, 4242));
        manager.readonly_verifier_fixture = Some(confirmed_fixture_result);
        let (events_tx, _events_rx_keepalive) = mpsc::channel(8);
        manager.events = events_tx;
        let (peer, mut forwarded) = mpsc::channel(4);
        manager.senders.insert(1, peer);

        // Real Wine Cellar 0.1.7 Dashboard UninstallCompatibilityTool frame for GE-Proton11-19-aarch64.
        let wc_uninstall = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "flavor": "Unknown",
                    "steam_compatibility_tool": {
                        "flavor": "Unknown",
                        "display_name": "GE-Proton11-19-aarch64",
                        "requires_restart": false,
                        "used_by_games": [],
                        "github_release": null
                    }
                }
            }
        })
        .to_string();

        // 1. While Katana ZERO (460950) is pinned -> MUST fail closed!
        manager.send(1, wc_uninstall.clone()).await;
        assert!(ge_dir.is_dir(), "pinned tool must NOT be removed");
        assert!(matches!(
            out.try_recv(),
            Ok(BridgeOutput::Status(BridgeStatus::MessageRejected))
        ));
        assert!(forwarded.try_recv().is_err());

        // 2. While Katana ZERO (460950) is actively running (even after unpinning) -> MUST fail closed!
        manager
            .command(super::BridgeCommand::UpdateRuntime {
                runtime: Some(json!({"running": true})),
                game: Some(json!({
                    "appid": KATANA_ZERO_APPID,
                    "display_name": "Katana ZERO",
                    "compat_tool": "GE-Proton11-19-aarch64"
                })),
            })
            .await;
        let mut reset_map = client::app_protons();
        reset_map.remove(&KATANA_ZERO_APPID);
        client::set_app_protons(reset_map);
        manager.send(1, wc_uninstall.clone()).await;
        assert!(ge_dir.is_dir(), "actively running tool must NOT be removed");
        assert!(matches!(
            out.try_recv(),
            Ok(BridgeOutput::Status(BridgeStatus::MessageRejected))
        ));
        assert!(forwarded.try_recv().is_err());

        // 3. Game exits & app 460950 stays reset -> uninstall MUST succeed with ZERO MessageRejected!
        manager
            .command(super::BridgeCommand::UpdateRuntime {
                runtime: Some(json!({"running": false})),
                game: Some(Value::Null),
            })
            .await;
        manager.send(1, wc_uninstall).await;

        assert!(!ge_dir.exists(), "confined GE-Proton11-19-aarch64 directory must be removed");
        assert!(sibling.is_dir(), "unrelated sibling tool GE-Proton10-34 must remain intact");
        assert_eq!(
            fs::read(&sentinel).unwrap(),
            b"must-survive",
            "symlink targets outside compatibilitytools.d must never be touched"
        );

        // Stale MessageRejected banner is cleared with AuthorizedOnce, followed by the host notice.
        let mut saw_authorized = false;
        let mut saw_notice = false;
        while let Ok(msg) = out.try_recv() {
            match msg {
                BridgeOutput::Status(BridgeStatus::AuthorizedOnce) => saw_authorized = true,
                BridgeOutput::Status(BridgeStatus::MessageRejected) => {
                    panic!("successful uninstall must not emit MessageRejected")
                }
                BridgeOutput::Page(page) => {
                    let envelope: Value = serde_json::from_str(page["data"].as_str().unwrap()).unwrap();
                    assert_eq!(envelope["type"], json!("Notification"));
                    assert!(envelope["notification"].as_str().unwrap().contains("GE-Proton11-19-aarch64"));
                    saw_notice = true;
                }
                BridgeOutput::Status(other) => {
                    panic!("unexpected status after uninstall: {other:?}")
                }
                _ => panic!("unexpected non-page output after uninstall"),
            }
        }
        assert!(saw_authorized, "stale write rejection status must clear upon success");
        assert!(saw_notice, "uninstall confirmation notification must be sent");

        // Backend NEVER receives the raw UninstallCompatibilityTool task — only a
        // host-rebuilt read-only RequestState reflecting the updated tool catalog.
        let Ok(super::ConnCommand::Send(refresh_json)) = forwarded.try_recv() else {
            panic!("expected host-rebuilt RequestState to refresh wine-cask Dashboard UI");
        };
        let refresh: Value = serde_json::from_str(&refresh_json).unwrap();
        assert_eq!(refresh["type"], json!("RequestState"));
        let tools = refresh["available_compat_tools"].as_array().unwrap();
        assert!(tools.iter().all(|t| t["strToolName"] != json!("GE-Proton11-19-aarch64")));
        assert!(tools.iter().any(|t| t["strToolName"] == json!("GE-Proton10-34")));
        assert!(forwarded.try_recv().is_err());
    }
}

#[cfg(test)]
mod wave25_tool_readback {
    use super::catalog_readback;
    #[test]
    fn root_read_error_is_not_a_cached_success(){
        let old=vec!["old"];let empty=Vec::<&str>::new();
        assert_eq!(catalog_readback(true,None,Some(&old)),None);
        assert_eq!(catalog_readback(true,Some(empty.clone()),Some(&old)),Some(empty));
        assert_eq!(catalog_readback(true,Some(vec!["new"]),Some(&old)),Some(vec!["new"]));
        assert_eq!(catalog_readback(false,None,Some(&old)),Some(old));
    }
}
