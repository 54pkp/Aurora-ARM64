//! Permission-gated Wine Cellar write planner and validator for K09/P05b.
//!
//! The default product mode (`AURORA_DECKY_STRICT_CONSENT` unset) uses
//! `WritePolicy::PermissionGated` for a verified real non-fixture session; the
//! host issues a fresh `ReviewedWrite` bound to the validated plan.
//! `AURORA_DECKY_STRICT_CONSENT=1` keeps `WritePolicy::ReadOnly` and the old
//! explicit planning opt-in (`AURORA_DECKY_WINE_CELLAR_WRITE=1`, planning
//! only, never execution). Every incoming `Task` frame is:
//! 1. parsed into one of the four typed compatibility-tool operations
//!    (`SelectAppTool`, `SetGlobalDefault`, `InstallTool`, `RemoveTool`);
//! 2. validated against active-tool protection, missing/invalid tool fallback
//!    detection, and strict `compatibilitytools.d` path confinement;
//! 3. checked against an exact per-operation K07 permission grant (never
//!    reusing `local_bridge_read` or wildcarding arguments);
//! 4. rebuilt from validated host types before touching local config,
//!    `compatibilitytools.d`, or the verified loopback backend.

use super::BridgeStatus;
use super::declaration::{self, Declaration};
use super::procfs::BackendIdentity;
use super::protocol;
use crate::bigpicture::system::accessibility::fixed_label;
use client::compat::{
    ActiveSession, CompatToolEntry, CompatWriteAction, CompatWriteContext, CompatWriteError,
    CompatWritePlan, LocalSelectionReadback, ToolChoice, ToolHealth, WritePolicy, confine_compat_tool_dir_shallow,
    find_installed_tool,
    inspect_tool_selection, is_valid_dir_name, is_valid_tool_name, pick_fallback_tool,
    plan_compat_write, verified_compat_tools_dir,
};
#[cfg(test)]
use client::compat::detect_missing_configured_tools;
use i18n::t;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

/// Explicit opt-in switch for Wine Cellar write planning. Absent or anything
/// other than `"1"` keeps the local bridge strictly read-only.
pub(super) const WRITE_ENV: &str = "AURORA_DECKY_WINE_CELLAR_WRITE";

/// Fixed loopback endpoint for the verified Wine Cellar FEX backend (`P05a`).
pub(super) const BACKEND_ADDR: &str = "127.0.0.1:8887";
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
fn diagnostic_tool_label(raw: &str) -> Option<String> {
    let mut visible = raw.trim().chars().filter(|c| {
        !c.is_control() && protocol::inert_text(&c.to_string(), 1, false)
    });
    let mut label: String = visible.by_ref().take(protocol::MAX_DISPLAY_CHARS).collect();
    if visible.next().is_some() {
        label.push('…');
    }
    (!label.trim().is_empty()).then_some(label)
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
type DefaultInputFile = (u64, u64, u64, i64, i64, i64, i64);

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
#[derive(PartialEq, Eq)]
struct DefaultDiagnosticSource {
    root: PathBuf,
    library_ids: Vec<local::odin_storage::LibraryId>,
    steam_inputs: [Option<DefaultInputFile>; 2],
}

#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
fn default_diagnostic_source(
    root: &Path, libraries: &[local::odin_storage::LibraryId],
) -> Option<DefaultDiagnosticSource> {
    use std::os::unix::fs::MetadataExt;

    if !root.is_absolute() || !libraries.iter().any(|id| id.root() == root) {
        return None;
    }
    let canonical_root = fs::canonicalize(root).ok()?;
    if fs::canonicalize(local::find_steam_root()?).ok()? != canonical_root {
        return None; // No substitution for the original native library snapshot.
    }
    // The shared resolver enumerates the current Steam libraries. It must not
    // discover a new root that was not in the caller's original catalog.
    if local::library_folders(root).ok()?.iter()
        .any(|p| !libraries.iter().any(|id| id.root() == p.as_path()))
    {
        return None;
    }

    let library_ids = libraries.iter().map(|original| {
        let path = original.root();
        // for_launch here only compares read-only mount/directory identities.
        // It does not start a game, grant access, or use installer probes.
        let live = local::odin_storage::LibraryId::for_launch(path).ok()?;
        original.check(path, &live).ok()?;
        Some(live)
    }).collect::<Option<Vec<_>>>()?;

    let stamp = |path: PathBuf| match fs::metadata(path) {
        Ok(m) if m.is_file() => Some(Some((
            m.dev(), m.ino(), m.len(), m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec(),
        ))),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Some(None),
        _ => None,
    };
    let steam_inputs = [
        stamp(canonical_root.join("steamapps/libraryfolders.vdf"))?,
        stamp(canonical_root.join("config/config.vdf"))?,
    ];
    Some(DefaultDiagnosticSource { root: canonical_root, library_ids, steam_inputs })
}

impl super::super::inventory::Plugin {
    /// Native diagnostic worker only. Reuse the native default resolver (AppID
    /// 0 is the global scope); the write planner's recommended fallback is not
    /// evidence of the actual default. Never call this from a render pass.
    pub(in super::super) fn wine_cellar_default_diagnostic(
        &self,
        root: &Path,
        libraries: &[local::odin_storage::LibraryId],
        still_current: impl Fn() -> bool,
    ) -> Option<String> {
        declaration::candidate(self)?;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            if !still_current() || !client::odin_sway_direct_resolution() {
                return None;
            }
            let source = default_diagnostic_source(root, libraries)?;
            if !still_current() {
                return None;
            }
            let tool = client::runtime_config::inspect_default_compat_tool(0)?;
            if !still_current() || default_diagnostic_source(root, libraries)? != source {
                return None;
            }
            diagnostic_tool_label(&tool.display)
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            let _ = (root, libraries, still_current);
            None
        }
    }

    /// Navigation help only; seeing this hint never proves a live connection
    /// or grants access to the endpoint.
    #[allow(dead_code)]
    pub(in super::super) fn wine_cellar_retry_hint(&self) -> Option<String> {
        self.wine_cellar_retry_hint_for(None)
    }

    /// Owner-scoped navigation help; never displays a native selection
    /// diagnostic recorded under another native owner or a retired visit.
    pub(in super::super) fn wine_cellar_retry_hint_for(&self, owner: Option<u64>) -> Option<String> {
        declaration::candidate(self)?;
        let recovery = t!("If the verified backend at {endpoint} is offline, close this panel normally. Reopen Wine Cellar after it restarts to retry.", endpoint = BACKEND_ADDR);
        match native_selection_readback_for(owner, Instant::now()) {
            Some((scope, matches)) => {
                let state = if matches {
                    t!("Session selection matches the request. This does not verify a new save.")
                } else {
                    t!("Session selection differs from the request. Reopen Wine Cellar and check before retrying.")
                };
                Some(format!("{scope}: {state} {recovery}"))
            }
            None => Some(recovery),
        }
    }

    /// Retire any selection diagnostic belonging to a different native owner
    /// without touching the selected compatibility preference.
    pub(in super::super) fn sync_wine_cellar_selection_owner(owner: Option<u64>) {
        sync_selection_owner(owner);
    }
}

#[cfg(test)]
#[test]
fn w52_default_proton_diagnostic_label_is_inert_complete_and_bounded() {
    let legal = "更长的运行时".repeat(28);
    assert_eq!(diagnostic_tool_label(&legal).as_deref(), Some(legal.as_str()));
    let over = "更".repeat(protocol::MAX_DISPLAY_CHARS + 25);
    let clipped = diagnostic_tool_label(&over).unwrap();
    assert_eq!(clipped.chars().count(), protocol::MAX_DISPLAY_CHARS + 1);
    assert!(clipped.ends_with('…'));
    assert_eq!(diagnostic_tool_label(" \u{202e}\u{0007} ").as_deref(), None);
}

/// A validated request is not evidence of permission, application, or persistence.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SelectionTarget {
    App(u32, Option<String>),
    Global(Option<String>),
}

impl SelectionTarget {
    fn from_action(action: &CompatWriteAction) -> Option<Self> {
        match action {
            CompatWriteAction::SelectAppTool { app_id, choice } => {
                let expected = match choice {
                    ToolChoice::Default => None,
                    ToolChoice::Native => Some(client::NATIVE.to_owned()),
                    ToolChoice::DefaultProton => Some(client::DEFAULT_PROTON.to_owned()),
                    ToolChoice::Named(name) => Some(name.clone()),
                };
                Some(Self::App(*app_id, expected))
            }
            CompatWriteAction::SetGlobalDefault { tool } => Some(Self::Global(tool.clone())),
            _ => None,
        }
    }

    fn matches(&self, observed: Option<&str>) -> bool {
        match self {
            Self::App(_, expected) | Self::Global(expected) => observed == expected.as_deref(),
        }
    }
}

/// Native owner + monotonic view generation of one Wine Cellar bridge visit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SelectionVisit {
    pub owner: Option<u64>,
    pub view: u64,
}

/// Verified handle + backend identity for one reviewed selection attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectionBackend {
    pub handle_id: u64,
    pub identity: BackendIdentity,
}

/// One-shot publication token bound to the original reviewed native owner,
/// view visit, verified backend/handle, and monotonic selection attempt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SelectionTicket {
    pub visit: SelectionVisit,
    pub backend: SelectionBackend,
    pub attempt: u64,
}

struct RecentSelection {
    ticket: SelectionTicket,
    target: SelectionTarget,
    source: LocalSelectionReadback,
    requested: Instant,
    last: Option<(Instant, bool)>,
}

struct SelectionReadbackBook {
    next_view: u64,
    next_attempt: u64,
    active_visit: Option<SelectionVisit>,
    active_backend: Option<SelectionBackend>,
    latest_view: u64,
    latest_attempt: u64,
    latest: Option<RecentSelection>,
}

impl SelectionReadbackBook {
    const fn new() -> Self {
        Self {
            next_view: 0,
            next_attempt: 0,
            active_visit: None,
            active_backend: None,
            latest_view: 0,
            latest_attempt: 0,
            latest: None,
        }
    }

    fn normalize_owner(owner: Option<u64>) -> Option<u64> {
        owner.filter(|&id| id != 0)
    }

    /// Open a new Wine Cellar view visit. Reopening supersedes any older view
    /// and clears its diagnostic without touching any compatibility preference.
    fn begin_visit(&mut self, owner: Option<u64>) -> SelectionVisit {
        let owner = Self::normalize_owner(owner);
        self.next_view = self.next_view.saturating_add(1).max(1);
        let visit = SelectionVisit { owner, view: self.next_view };
        self.latest_view = visit.view;
        self.active_visit = Some(visit);
        self.active_backend = None;
        self.latest = None;
        visit
    }

    /// Mark this view visit closed for future result publication. Does not
    /// disturb a newer view or clear a completed readback until reopen, abort,
    /// owner change, new attempt, or expiry.
    fn close_visit(&mut self, visit: SelectionVisit) {
        if self.active_visit == Some(visit) {
            self.active_visit = None;
            self.active_backend = None;
        }
    }

    /// Retire a specific visit (e.g. backend change, revocation, denial) and
    /// clear readback ONLY if it belongs to this exact retired visit.
    fn retire_visit(&mut self, visit: SelectionVisit) {
        if self.active_visit == Some(visit) {
            self.active_visit = None;
            self.active_backend = None;
        }
        if self.latest.as_ref().is_some_and(|entry| entry.ticket.visit == visit) {
            self.latest = None;
        }
    }

    /// Retire a closed handle on this visit so a delayed completion bound to
    /// that handle/backend cannot publish after the handle closes.
    fn retire_handle(&mut self, visit: SelectionVisit, handle_id: u64) {
        if self.active_visit == Some(visit)
            && self.active_backend.as_ref().is_some_and(|backend| backend.handle_id == handle_id)
        {
            self.active_backend = None;
        }
    }

    /// Clear readback ONLY for the exact visit, never a newer visit and never
    /// the selected compatibility preference.
    fn clear_for_visit(&mut self, visit: SelectionVisit) {
        if self.latest.as_ref().is_some_and(|entry| entry.ticket.visit == visit) {
            self.latest = None;
        }
    }

    /// Retire any active visit and clear any readback belonging to a different
    /// native owner without touching the selected compatibility preference.
    fn sync_owner(&mut self, owner: Option<u64>) {
        let owner = Self::normalize_owner(owner);
        if self.active_visit.is_some_and(|visit| visit.owner != owner) {
            self.next_view = self.next_view.saturating_add(1).max(1);
            self.latest_view = self.next_view;
            self.active_visit = None;
            self.active_backend = None;
        }
        if self.latest.as_ref().is_some_and(|entry| entry.ticket.visit.owner != owner) {
            self.latest = None;
        }
    }

    /// Advance the selection attempt generation for a new selection task
    /// (including rejected attempts) and clear only this visit's prior readback.
    fn begin_attempt(&mut self, visit: SelectionVisit) -> Option<u64> {
        if visit.view == 0 || self.active_visit != Some(visit) || self.latest_view != visit.view {
            return None;
        }
        self.next_attempt = self.next_attempt.saturating_add(1).max(1);
        self.latest_attempt = self.next_attempt;
        self.active_backend = None;
        if self.latest.as_ref().is_some_and(|entry| entry.ticket.visit == visit) {
            self.latest = None;
        }
        Some(self.latest_attempt)
    }

    /// Bind the reviewed handle + verified backend identity to this active
    /// visit and attempt generation immediately before local execution.
    fn arm_ticket(
        &mut self,
        visit: SelectionVisit,
        backend: SelectionBackend,
        attempt: u64,
    ) -> Option<SelectionTicket> {
        if visit.view == 0
            || attempt == 0
            || self.active_visit != Some(visit)
            || self.latest_view != visit.view
            || self.latest_attempt != attempt
        {
            return None;
        }
        self.active_backend = Some(backend.clone());
        Some(SelectionTicket { visit, backend, attempt })
    }

    fn accepts_ticket(&self, ticket: &SelectionTicket) -> bool {
        ticket.visit.view != 0
            && ticket.attempt != 0
            && self.active_visit == Some(ticket.visit)
            && self.latest_view == ticket.visit.view
            && self.latest_attempt == ticket.attempt
            && self.active_backend.as_ref() == Some(&ticket.backend)
    }

    fn publish_with(
        &mut self,
        ticket: &SelectionTicket,
        action: &CompatWriteAction,
        now: Instant,
        bind: impl FnOnce(&CompatWriteAction) -> std::io::Result<LocalSelectionReadback>,
    ) -> bool {
        if !self.accepts_ticket(ticket) {
            return false;
        }
        let next = SelectionTarget::from_action(action).and_then(|target| {
            let source = bind(action).ok()?;
            Some(RecentSelection {
                ticket: ticket.clone(),
                target,
                source,
                requested: now,
                last: None,
            })
        });
        let published = next.is_some();
        // If binding the private generation failed for this current ticket,
        // do not retain an older matching diagnostic.
        self.latest = next;
        published
    }

    fn readback_with(
        &mut self,
        owner: Option<u64>,
        now: Instant,
        mut read_source: impl FnMut(&LocalSelectionReadback) -> std::io::Result<Option<String>>,
        mut allows_cache: impl FnMut(&LocalSelectionReadback) -> bool,
    ) -> Option<(String, bool)> {
        let owner = Self::normalize_owner(owner);
        let latest = self.latest.as_mut()?;
        if latest.ticket.visit.owner != owner {
            return None;
        }
        if !selection_is_fresh(latest.requested, now) {
            self.latest = None;
            return None;
        }
        let cacheable = allows_cache(&latest.source);
        let matched = match selection_match(
            &latest.target,
            &mut latest.last,
            now,
            cacheable,
            || read_source(&latest.source),
        ) {
            Ok(value) => value,
            Err(_) => {
                self.latest = None;
                return None;
            }
        };
        if cacheable && !allows_cache(&latest.source) {
            self.latest = None;
            return None;
        }
        let scope = match &latest.target {
            SelectionTarget::Global(_) => t!("Global default").to_owned(),
            SelectionTarget::App(id, _) => t!("App {id}", id = id),
        };
        Some((scope, matched))
    }
}

// Native panel only. Never put host setting comparisons into pre-approval
// plugin notifications. Retain only the latest bounded local execution result
// bound to its original native owner/view/backend+attempt generation, not a
// page-supplied or merely validated request. This is not a save receipt.
static LAST_SELECTION: std::sync::Mutex<SelectionReadbackBook> =
    std::sync::Mutex::new(SelectionReadbackBook::new());

pub(super) fn begin_selection_visit(owner: Option<u64>) -> SelectionVisit {
    match LAST_SELECTION.lock() {
        Ok(mut book) => book.begin_visit(owner),
        Err(_) => SelectionVisit { owner: SelectionReadbackBook::normalize_owner(owner), view: 0 },
    }
}

pub(super) fn close_selection_visit(visit: SelectionVisit) {
    if let Ok(mut book) = LAST_SELECTION.lock() {
        book.close_visit(visit);
    }
}

pub(super) fn retire_selection_visit(visit: SelectionVisit) {
    if let Ok(mut book) = LAST_SELECTION.lock() {
        book.retire_visit(visit);
    }
}

pub(super) fn retire_selection_handle(visit: SelectionVisit, handle_id: u64) {
    if let Ok(mut book) = LAST_SELECTION.lock() {
        book.retire_handle(visit, handle_id);
    }
}

/// Clear only the native diagnostic for the exact retired visit, never a newer
/// visit and never the selected compatibility preference.
pub(super) fn clear_selection_for_visit(visit: SelectionVisit) {
    if let Ok(mut book) = LAST_SELECTION.lock() {
        book.clear_for_visit(visit);
    }
}

pub(super) fn sync_selection_owner(owner: Option<u64>) {
    if let Ok(mut book) = LAST_SELECTION.lock() {
        book.sync_owner(owner);
    }
}

pub(super) fn arm_selection_ticket(
    visit: SelectionVisit,
    backend: SelectionBackend,
    attempt: u64,
) -> Option<SelectionTicket> {
    LAST_SELECTION.lock().ok()?.arm_ticket(visit, backend, attempt)
}

/// Record only after an explicitly reviewed local selection has returned Ok
/// and its original owner/view/backend+attempt ticket is still current.
/// The existing write policy and approval gate are unchanged.
pub(super) fn remember_applied_selection(ticket: &SelectionTicket, action: &CompatWriteAction) -> bool {
    LAST_SELECTION.lock().ok().is_some_and(|mut book| {
        book.publish_with(ticket, action, Instant::now(), LocalSelectionReadback::bind)
    })
}

/// Classify whether a client Task frame is a compatibility-tool selection
/// attempt. Input is only classified by task kind here; it grants no
/// permission and reads no settings.
pub(super) fn is_selection_task(data: &str) -> bool {
    if data.len() > protocol::MAX_CLIENT_FRAME {
        return false;
    }
    serde_json::from_str::<Value>(data).ok().is_some_and(|value| {
        value.get("type").and_then(Value::as_str) == Some("Task")
            && matches!(
                value.get("task").and_then(|task| task.get("type")).and_then(Value::as_str),
                Some("SelectAppCompatibilityTool" | "SetGlobalDefaultCompatibilityTool")
            )
    })
}

/// A new selection attempt supersedes the visit's old native diagnostic,
/// including invalid arguments or a rejected permission/backend receipt.
pub(super) fn begin_selection_attempt_before_task(visit: SelectionVisit, data: &str) -> Option<u64> {
    if !is_selection_task(data) {
        return None;
    }
    LAST_SELECTION.lock().ok()?.begin_attempt(visit)
}

/// AppID from the trusted host runtime snapshot, not the tool from page data.
pub(super) fn selection_context_app(info: &Value) -> Option<u32> {
    info.get("game")?.get("appid").and_then(app_id)
}

fn selection_match(
    target: &SelectionTarget,
    last: &mut Option<(Instant, bool)>,
    now: Instant,
    cacheable: bool,
    read: impl FnOnce() -> std::io::Result<Option<String>>,
) -> std::io::Result<bool> {
    if cacheable
        && let Some((at, value)) = *last
        && now.checked_duration_since(at).is_some_and(|age| age < Duration::from_millis(500))
    {
        return Ok(value);
    }
    // Even within the ordinary throttle window, private generation checks
    // cannot reuse a previous match. An unknown observation is not None/reset.
    *last = None;
    let value = target.matches(read()?.as_deref());
    if cacheable {
        *last = Some((now, value));
    }
    Ok(value)
}

fn selection_is_fresh(requested: Instant, now: Instant) -> bool {
    now.checked_duration_since(requested)
        .is_some_and(|age| age <= Duration::from_secs(60))
}

fn native_selection_readback_for(owner: Option<u64>, now: Instant) -> Option<(String, bool)> {
    let mut book = LAST_SELECTION.lock().ok()?;
    book.readback_with(
        owner,
        now,
        LocalSelectionReadback::read,
        LocalSelectionReadback::allows_ordinary_cache,
    )
}

#[cfg(test)]
pub(super) fn test_has_selection_readback_for(owner: Option<u64>) -> bool {
    native_selection_readback_for(owner, Instant::now()).is_some()
}

/// Initial reconnect backoff when the local Wine Cellar FEX backend is restarting.
pub(super) const INITIAL_RETRY_BACKOFF: Duration = Duration::from_secs(2);
/// Upper bound on automatic reconnect backoff so retries stay responsive without spinning.
pub(super) const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(30);
/// Hard cap on consecutive automatic reconnect attempts so offline backends never loop infinitely.
pub(super) const MAX_AUTO_RETRIES: u8 = 4;

/// Cause of a Wine Cellar local bridge disconnection or failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum BackendDisconnectReason {
    /// Loopback listener on `127.0.0.1:8887` is unreachable or FEX backend is restarting.
    BackendUnavailable,
    /// Established loopback WebSocket dropped mid-session.
    Disconnected,
    /// Transient connection cap reached while the page retried opening sockets.
    TooManyConnections,
    /// Verified backend binary or process identity changed (fail closed, never auto-retry).
    BackendChanged,
    /// User denied or revoked authorization (fail closed, never auto-retry).
    PermissionRevoked,
    /// Invalid protocol framing or unverified plugin declaration (fail closed, never auto-retry).
    ProtocolError,
}

impl BackendDisconnectReason {
    /// Classify a `BridgeStatus` into a disconnect reason when it indicates a
    /// transport/session failure. Non-disconnect notices (e.g. `ReadOnlyRejected`)
    /// return `None`.
    pub(super) fn from_bridge_status(status: BridgeStatus) -> Option<Self> {
        match status {
            BridgeStatus::BackendUnavailable => Some(Self::BackendUnavailable),
            BridgeStatus::Disconnected => Some(Self::Disconnected),
            BridgeStatus::TooManyConnections => Some(Self::TooManyConnections),
            BridgeStatus::BackendChanged => Some(Self::BackendChanged),
            BridgeStatus::Denied | BridgeStatus::Revoked => Some(Self::PermissionRevoked),
            BridgeStatus::ProtocolError | BridgeStatus::Unavailable => Some(Self::ProtocolError),
            BridgeStatus::AuthorizedOnce
            | BridgeStatus::AuthorizedSaved
            | BridgeStatus::ReadOnlyRejected
            | BridgeStatus::ToolsUnavailable
            | BridgeStatus::MessageRejected => None,
        }
    }

    /// True when the disconnect is a recoverable offline/restarting condition
    /// eligible for bounded backoff retries.
    pub(super) fn is_recoverable(self) -> bool {
        matches!(
            self,
            Self::BackendUnavailable | Self::Disconnected | Self::TooManyConnections
        )
    }
}

/// Non-blocking, bounded lifecycle state for the Wine Cellar FEX backend (`127.0.0.1:8887`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum BackendConnectionState {
    #[default]
    Disconnected,
    Connected,
    /// Recoverable offline/restarting state with bounded exponential backoff.
    RecoverableOffline {
        reason: BackendDisconnectReason,
        attempts: u8,
        next_retry_after: Duration,
    },
    /// Automatic retry cap reached; stays offline until explicit user reopen/refresh
    /// so QAM never loops infinitely or traps controller focus.
    RetryExhausted {
        reason: BackendDisconnectReason,
        attempts: u8,
    },
    /// Security/identity fault or revoked permission; fails closed without retrying.
    HaltedUnrecoverable {
        reason: BackendDisconnectReason,
    },
}

/// Deterministic tracker for Wine Cellar backend disconnect/recovery transitions.
#[derive(Clone, Debug, Default)]
pub(super) struct BackendHealthTracker {
    state: BackendConnectionState,
    last_transition: Option<Instant>,
    consecutive_outage_failures:u8,
}

impl BackendHealthTracker {
    pub(super) fn new() -> Self {
        Self::default()
    }

    pub(super) fn state(&self) -> BackendConnectionState {
        self.state
    }

    pub(super) fn is_connected(&self) -> bool {
        matches!(self.state, BackendConnectionState::Connected)
    }

    /// True only while a recoverable offline state still has retry budget remaining.
    pub(super) fn is_retryable(&self) -> bool {
        matches!(self.state, BackendConnectionState::RecoverableOffline { .. })
    }

    /// Wine Cellar backend status/reconnect tracking is strictly non-modal and
    /// never locks QAM controller focus.
    pub(super) fn locks_qam_focus(&self) -> bool {
        false
    }

    /// Record a verified backend connection. Refuses to clear a fail-closed
    /// `HaltedUnrecoverable` state without reopening the plugin view.
    pub(super) fn on_connected(&mut self, now: Instant) -> bool {
        // A delayed open from before the latest outage is not a recovery.
        if self.last_transition.is_some_and(|at| now < at) { return false; }
        if matches!(
            self.state,
            BackendConnectionState::HaltedUnrecoverable { .. }|BackendConnectionState::RetryExhausted{..}
        ) {
            return false;
        }
        if !self.is_connected() {
            self.state = BackendConnectionState::Connected;
            self.last_transition = Some(now);
            tracing::debug!(state = ?self.state, "Verified local backend connection opened");
        }
        true
    }

    /// Record a backend disconnect or unavailable transition, applying bounded
    /// exponential backoff for recoverable failures and failing closed for
    /// identity/permission faults.
    pub(super) fn on_disconnect(
        &mut self,
        reason: BackendDisconnectReason,
        now: Instant,
    ) -> BackendConnectionState {
        if matches!(
            self.state,
            BackendConnectionState::HaltedUnrecoverable { .. }
        ) {
            return self.state;
        }
        // The manager may receive several notifications for one outage. Don't
        // charge each notification as a retry or slide an existing deadline.
        // Security faults always take precedence, even during backoff.
        if reason.is_recoverable() && ((self.is_retryable() && !self.can_auto_retry(now))
            || matches!(self.state, BackendConnectionState::RetryExhausted { .. }))
        {
            return self.state;
        }
        // A handshake immediately followed by another drop is still the
        // same outage. An actually stable session earns a new budget.
        let stable=self.is_connected() && self.last_transition.is_some_and(|t|now.saturating_duration_since(t)>=MAX_RETRY_BACKOFF);
        self.last_transition = Some(now);
        if !reason.is_recoverable() {
            self.state = BackendConnectionState::HaltedUnrecoverable { reason };
            tracing::debug!(state = ?self.state, "Local backend verification or permission failed");
            return self.state;
        }
        let prev_attempts = match self.state {
            BackendConnectionState::RecoverableOffline { attempts, .. }
            | BackendConnectionState::RetryExhausted { attempts, .. } => attempts,
            BackendConnectionState::Connected if !stable=>self.consecutive_outage_failures,
            _=>0,
        };
        let next_attempts = prev_attempts.saturating_add(1).min(MAX_AUTO_RETRIES);
        self.consecutive_outage_failures=next_attempts;
        if next_attempts >= MAX_AUTO_RETRIES {
            self.state = BackendConnectionState::RetryExhausted {
                reason,
                attempts: MAX_AUTO_RETRIES,
            };
        } else {
            let shift = u32::from(next_attempts.saturating_sub(1)).min(4);
            let backoff = INITIAL_RETRY_BACKOFF
                .saturating_mul(1u32 << shift)
                .min(MAX_RETRY_BACKOFF);
            self.state = BackendConnectionState::RecoverableOffline {
                reason,
                attempts: next_attempts,
                next_retry_after: backoff,
            };
        }
        // Only the transition and a host-authored message are logged, never
        // the page's URL, payload, grant, or a user-supplied error.
        tracing::debug!(state = ?self.state, detail = self.status_message(), "Local backend retry state changed");
        self.state
    }

    /// Fold a `BridgeStatus` event into the tracker without disturbing state on
    /// non-disconnect operational notices.
    pub(super) fn on_bridge_status(
        &mut self,
        status: BridgeStatus,
        now: Instant,
    ) -> BackendConnectionState {
        match status {
            // Authorization is permission to try, not evidence of a completed
            // handshake. Only the manager's verified ConnEvent::Opened sets Connected.
            BridgeStatus::AuthorizedOnce | BridgeStatus::AuthorizedSaved => self.state,
            other => match BackendDisconnectReason::from_bridge_status(other) {
                Some(reason) => self.on_disconnect(reason, now),
                None => self.state,
            },
        }
    }

    /// True only when an automatic retry is allowed and its backoff window has elapsed.
    pub(super) fn can_auto_retry(&self, now: Instant) -> bool {
        if self.locks_qam_focus() {
            return false;
        }
        let BackendConnectionState::RecoverableOffline {
            next_retry_after, ..
        } = self.state
        else {
            return false;
        };
        self.last_transition
            .is_none_or(|t| now.saturating_duration_since(t) >= next_retry_after)
    }

    /// Only the owner of a pending page socket can schedule a real retry.
    /// Repeated opens must not renew the deadline or replenish the budget.
    pub(super) fn retry_deadline(&self)->Option<Instant>{
        match self.state {
            BackendConnectionState::RecoverableOffline{next_retry_after,..} =>
                self.last_transition?.checked_add(next_retry_after),
            _=>None
        }
    }

    /// Allow an explicit user-initiated refresh/reopen to reset retry budget after
    /// `RecoverableOffline` or `RetryExhausted`. Never bypasses `HaltedUnrecoverable`.
    #[cfg(test)] // A real native reopen creates a new Manager, not an in-page reset.
    pub(super) fn reset_for_manual_retry(&mut self) -> bool {
        if matches!(
            self.state,
            BackendConnectionState::HaltedUnrecoverable { .. }
        ) {
            return false;
        }
        self.state = BackendConnectionState::Disconnected;
        self.consecutive_outage_failures=0;
        self.last_transition = None;
        true
    }

    /// Localized, non-blocking status message suitable for QAM / Decky host banners.
    pub(super) fn status_message(&self) -> &'static str {
        match self.state {
            BackendConnectionState::Connected => {
                t!("Local connection authorized for this view.")
            }
            BackendConnectionState::Disconnected => {
                t!("The local backend is not running or could not be verified. The local connection is unavailable.")
            }
            BackendConnectionState::RecoverableOffline { .. } => {
                t!("Local backend is offline or restarting. Retry shortly or reopen the plugin.")
            }
            BackendConnectionState::RetryExhausted { .. } => {
                t!("Local backend did not recover after retries. Reopen the plugin to try again.")
            }
            BackendConnectionState::HaltedUnrecoverable {
                reason: BackendDisconnectReason::BackendChanged,
            } => t!("The verified local backend changed. The local connection was closed."),
            BackendConnectionState::HaltedUnrecoverable {
                reason: BackendDisconnectReason::PermissionRevoked,
            } => t!("The local connection was revoked. Reopen the plugin to ask again."),
            BackendConnectionState::HaltedUnrecoverable { .. } => {
                t!("The local connection received an invalid message and was closed.")
            }
        }
    }
}

/// Separation between strictly read-only status checks (`RequestState`) and
/// mutating compatibility-tool actions (`Task`).
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum BridgeRequest {
    ReadOnlyStatus,
    Mutating(CompatWriteAction),
}

#[cfg(test)]
impl BridgeRequest {
    pub(super) fn is_read_only(&self) -> bool {
        matches!(self, Self::ReadOnlyStatus)
    }

    pub(super) fn is_mutating(&self) -> bool {
        matches!(self, Self::Mutating(_))
    }
}

/// Policy decision separating read-only status queries from validated writes.
#[cfg(test)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RequestDecision {
    AllowReadOnlyStatus,
    ValidatedMutation(CompatWritePlan),
}

/// Result of auditing `<steam_root>/compatibilitytools.d` entries strictly read-only.
#[allow(dead_code)]
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct CompatDirScan {
    pub tools: Vec<CompatToolEntry>,
    pub rejected_entries: Vec<String>,
}

/// Verified approval metadata for removing an unused, unpinned custom tool.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CompatToolRemovalApproval {
    pub tool_name: String,
    pub dir_name: String,
    pub confined_path: PathBuf,
}

/// Reason a compatibility tool removal was blocked by the active-tool guard.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RemovalBlockReason {
    /// Tool is currently used by a running or launching game.
    InUseByRunningGame,
    /// Active session state is ambiguous (e.g. multiple active games) — fail closed.
    AmbiguousActiveSession,
    /// Tool is pinned as the active global default (Aurora or Steam config.vdf) or per-game choice.
    PinnedAsActive {
        affects_global_default: bool,
        pinned_apps: Vec<u32>,
    },
    /// Tool is Valve- or system-managed and cannot be removed through Wine Cellar.
    ProtectedSystemTool,
    /// Tool name, directory entry, path confinement, or installed copy is invalid or missing.
    InvalidOrMissing,
}

/// Structured rejection from `can_remove_compat_tool` with a localized user-facing message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CompatToolRemovalBlocked {
    pub tool: String,
    pub reason: RemovalBlockReason,
    pub message: String,
}

/// Localized error for an invalid or missing compatibility tool selection that
/// leaves original Steam VDF configs completely untouched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LocalizedToolError {
    pub requested: String,
    pub fallback_tool: Option<String>,
    pub message: String,
}

// Explicit-language rendering must not change the process locale. Only scan the
// catalog template, never text inserted for a tool name (which may contain braces).
fn fill_tool_notice(template: &str, args: &[(&str, &str)]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some((prefix, tail)) = rest.split_once('{') {
        out.push_str(prefix);
        let Some((name, next)) = tail.split_once('}') else {
            out.push('{');
            out.push_str(tail);
            return out;
        };
        if let Some((_, value)) = args.iter().find(|(key, _)| *key == name) {
            out.push_str(value);
        } else {
            out.push('{');
            out.push_str(name);
            out.push('}');
        }
        rest = next;
    }
    out.push_str(rest);
    out
}

macro_rules! tool_notice {
    ($lang:expr, t!($key:literal, $($arg:ident = $value:expr),+)) => {{
        let lang = $lang;
        if lang == i18n::language() {
            t!($key, $($arg = $value),+)
        } else {
            fill_tool_notice(fixed_label(lang, $key), &[$((stringify!($arg), $value)),+])
        }
    }};
}

impl LocalizedToolError {
    /// Explicit actionable warning guiding the user to switch to a detected
    /// fallback tool or reinstall in Wine Cellar, without mutating Steam VDF.
    pub(super) fn actionable_warning_for(&self, lang: i18n::Lang) -> String {
        let safe_tool = sanitize_tool_label(&self.requested);
        let safe_fallback = self.fallback_tool.as_deref().map(sanitize_tool_label);
        match safe_fallback.as_deref() {
            Some(fallback) => tool_notice!(lang, t!("Compatibility tool '{tool}' is missing or was removed. Switch to '{fallback}' or reinstall it in Wine Cellar. Original Steam settings were not changed.", tool = safe_tool.as_str(), fallback = fallback)),
            None => tool_notice!(lang, t!("Compatibility tool '{tool}' is missing or was removed and no fallback tool is installed. Install a Proton/Wine tool in Wine Cellar. Original Steam settings were not changed.", tool = safe_tool.as_str())),
        }
    }

    pub(super) fn actionable_warning(&self) -> String {
        self.actionable_warning_for(i18n::language())
    }
}

/// Source from which the global default compatibility tool was detected read-only (`P05b.06`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GlobalDefaultSource {
    /// Explicit Aurora global override (`client::proton_override()`).
    AuroraOverride,
    /// Steam `config/config.vdf` `CompatToolMapping["0"]`, read strictly read-only.
    SteamConfigVdf,
    /// Automatic fallback chosen from installed tools when no explicit default is set.
    AutomaticFallback,
    /// No global default is configured and no installed compatibility tool was found.
    None,
}

/// Result of read-only global default compatibility tool detection (`P05b.06`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GlobalDefaultDetection {
    pub source: GlobalDefaultSource,
    pub configured_name: Option<String>,
    pub effective_tool: Option<String>,
    pub display_name: Option<String>,
    pub is_missing: bool,
    pub warning: Option<LocalizedToolError>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum TaskParseError {
    Oversize,
    Malformed,
    UnsupportedTask,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum TaskValidationError {
    Parse(TaskParseError),
    Policy(CompatWriteError),
}

/// Legacy strict-consent policy (`AURORA_DECKY_STRICT_CONSENT=1`): read-only
/// is the default and the explicit planning opt-in cannot execute a write.
/// Fixtures, demos and preview sessions can never enable Wine Cellar writes.
pub(super) fn write_policy(fixture: bool, bridge_ok: bool, env: Option<&str>) -> WritePolicy {
    if !fixture && bridge_ok && env == Some("1") {
        WritePolicy::PermissionGated
    } else {
        WritePolicy::ReadOnly
    }
}

/// Default product policy (`strict_consent == false`): a verified real
/// non-fixture session may validate and execute compatibility-tool writes.
/// The host supplies a fresh plan-bound `ReviewedWrite` for each validated
/// task. Fixtures, demos and unverified bridge sessions stay read-only.
pub(super) fn default_write_policy(fixture: bool, bridge_ok: bool) -> WritePolicy {
    if !fixture && bridge_ok {
        WritePolicy::PermissionGated
    } else {
        WritePolicy::ReadOnly
    }
}

fn app_id(value: &Value) -> Option<u32> {
    u32::try_from(value.as_u64()?).ok().filter(|id| *id != 0)
}

fn parse_select_app(task: &Map<String, Value>) -> Result<CompatWriteAction, TaskParseError> {
    if task.keys().any(|k| !matches!(k.as_str(), "type" | "appid" | "tool")) {
        return Err(TaskParseError::Malformed);
    }
    let app_id = task
        .get("appid")
        .and_then(app_id)
        .ok_or(TaskParseError::Malformed)?;
    let choice = match task.get("tool") {
        None | Some(Value::Null) => ToolChoice::Default,
        Some(Value::String(s)) if s.is_empty() => ToolChoice::Default,
        Some(Value::String(s)) if s == client::NATIVE => ToolChoice::Native,
        Some(Value::String(s)) if s == client::DEFAULT_PROTON => ToolChoice::DefaultProton,
        Some(Value::String(s)) => ToolChoice::Named(s.clone()),
        _ => return Err(TaskParseError::Malformed),
    };
    Ok(CompatWriteAction::SelectAppTool { app_id, choice })
}

fn parse_set_global_default(task: &Map<String, Value>) -> Result<CompatWriteAction, TaskParseError> {
    if task.keys().any(|k| !matches!(k.as_str(), "type" | "tool")) {
        return Err(TaskParseError::Malformed);
    }
    let tool = match task.get("tool") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.is_empty() => None,
        Some(Value::String(s)) => Some(s.clone()),
        _ => return Err(TaskParseError::Malformed),
    };
    Ok(CompatWriteAction::SetGlobalDefault { tool })
}

fn parse_install(task: &Map<String, Value>) -> Result<CompatWriteAction, TaskParseError> {
    if task.keys().any(|k| !matches!(k.as_str(), "type" | "install")) {
        return Err(TaskParseError::Malformed);
    }
    let install = task
        .get("install")
        .and_then(Value::as_object)
        .ok_or(TaskParseError::Malformed)?;
    if install.keys().any(|k| {
        !matches!(
            k.as_str(),
            "flavor" | "release" | "directory_name" | "overwrite"
        )
    }) {
        return Err(TaskParseError::Malformed);
    }
    let flavor = install
        .get("flavor")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?
        .to_owned();
    let release = install
        .get("release")
        .and_then(Value::as_object)
        .ok_or(TaskParseError::Malformed)?;
    let release_url = release
        .get("url")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?
        .to_owned();
    let tag = release
        .get("tag_name")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?
        .to_owned();
    let dir_name = match install.get("directory_name") {
        None | Some(Value::Null) => tag.clone(),
        Some(Value::String(s)) => s.clone(),
        _ => return Err(TaskParseError::Malformed),
    };
    let overwrite = match install.get("overwrite") {
        None => false,
        Some(Value::Bool(flag)) => *flag,
        _ => return Err(TaskParseError::Malformed),
    };
    Ok(CompatWriteAction::InstallTool {
        flavor,
        tag,
        dir_name,
        release_url,
        overwrite,
    })
}

fn parse_remove(task: &Map<String, Value>) -> Result<CompatWriteAction, TaskParseError> {
    if task
        .keys()
        .any(|k| !matches!(k.as_str(), "type" | "uninstall" | "tool"))
    {
        return Err(TaskParseError::Malformed);
    }
    let body = match (task.get("uninstall"), task.get("tool")) {
        (Some(Value::Object(obj)), None) | (None, Some(Value::Object(obj))) => obj,
        _ => return Err(TaskParseError::Malformed),
    };
    if let Some(steam_tool_val) = body.get("steam_compatibility_tool") {
        // Real Wine Cellar 0.1.7 frontend payload:
        // { "flavor": "Luxtorpeda", "steam_compatibility_tool": { ... } }
        if body
            .keys()
            .any(|k| !matches!(k.as_str(), "flavor" | "steam_compatibility_tool"))
        {
            return Err(TaskParseError::Malformed);
        }
        match body.get("flavor") {
            None | Some(Value::Null) => {}
            Some(Value::String(flavor_str)) if protocol::FLAVORS.contains(&flavor_str.as_str()) => {}
            Some(_) => return Err(TaskParseError::Malformed),
        }
        let tool = steam_tool_val
            .as_object()
            .ok_or(TaskParseError::Malformed)?;
        if tool.keys().any(|k| {
            !matches!(
                k.as_str(),
                "flavor"
                    | "display_name"
                    | "requires_restart"
                    | "used_by_games"
                    | "github_release"
                    | "directory_name"
                    | "internal_name"
            )
        }) {
            return Err(TaskParseError::Malformed);
        }
        let display_name = tool
            .get("display_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty() && protocol::inert_text(s, protocol::MAX_DISPLAY_CHARS, false))
            .ok_or(TaskParseError::Malformed)?;
        let internal_name = tool
            .get("internal_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let explicit_dir = tool
            .get("directory_name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let tag_name = tool
            .get("github_release")
            .and_then(Value::as_object)
            .and_then(|rel| rel.get("tag_name"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let dir_name = explicit_dir
            .or(internal_name)
            .or(tag_name)
            .unwrap_or(display_name)
            .to_owned();
        let tool_name = internal_name.unwrap_or(display_name).to_owned();
        return Ok(CompatWriteAction::RemoveTool {
            tool_name,
            dir_name,
        });
    }
    if body.keys().any(|k| {
        !matches!(
            k.as_str(),
            "tool_name" | "display_name" | "directory_name"
        )
    }) {
        return Err(TaskParseError::Malformed);
    }
    let dir_name = body
        .get("directory_name")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?
        .to_owned();
    let tool_name = body
        .get("tool_name")
        .and_then(Value::as_str)
        .or_else(|| body.get("display_name").and_then(Value::as_str))
        .unwrap_or(&dir_name)
        .to_owned();
    Ok(CompatWriteAction::RemoveTool {
        tool_name,
        dir_name,
    })
}

/// Extract Wine Cellar 0.1.7's `steam_compatibility_tool` uninstall descriptor
/// `(flavor, display_name, release_url, tag_name)` so the host manager can
/// map it to a verified `compatibilitytools.d` directory before planning.
pub(super) fn parse_uninstall_tool_descriptor(
    data: &str,
) -> Option<(Option<String>, String, Option<String>, Option<String>)> {
    if data.len() > protocol::MAX_CLIENT_FRAME {
        return None;
    }
    let value: Value = serde_json::from_str(data).ok()?;
    let map = value.as_object()?;
    if map.get("type").and_then(Value::as_str) != Some("Task")
        || map.keys().any(|k| k != "type" && k != "task")
    {
        return None;
    }
    let task = map.get("task")?.as_object()?;
    if !matches!(
        task.get("type").and_then(Value::as_str),
        Some("UninstallCompatibilityTool" | "RemoveCompatibilityTool")
    ) {
        return None;
    }
    let body = task.get("uninstall")?.as_object()?;
    let tool = body.get("steam_compatibility_tool")?.as_object()?;
    if tool.get("directory_name").and_then(Value::as_str).is_some() {
        return None;
    }
    let display_name = tool
        .get("display_name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && protocol::inert_text(s, protocol::MAX_DISPLAY_CHARS, false))?
        .to_owned();
    let flavor = body
        .get("flavor")
        .and_then(Value::as_str)
        .or_else(|| tool.get("flavor").and_then(Value::as_str))
        .filter(|f| protocol::FLAVORS.contains(f))
        .map(str::to_owned);
    let release = tool.get("github_release").and_then(Value::as_object);
    let release_url = release
        .and_then(|r| r.get("url"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let tag_name = release
        .and_then(|r| r.get("tag_name"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    Some((flavor, display_name, release_url, tag_name))
}

/// Extract and strictly validate the `release` object from a page-originated
/// `InstallCompatibilityTool` frame using `protocol::project_release`.
pub(super) fn extract_install_release(data: &str) -> Option<Value> {
    if data.len() > protocol::MAX_CLIENT_FRAME {
        return None;
    }
    let value: Value = serde_json::from_str(data).ok()?;
    let task = value.get("task")?.as_object()?;
    if task.get("type").and_then(Value::as_str) != Some("InstallCompatibilityTool") {
        return None;
    }
    let release = task.get("install")?.as_object()?.get("release")?;
    protocol::project_release(release).ok()
}

/// Parse one page-originated Wine Cellar `Task` JSON frame into a typed
/// compatibility-tool write action. Rejects unknown/unsupported tasks, extra
/// fields, malformed JSON, and oversized payloads.
pub(super) fn parse_task(data: &str) -> Result<CompatWriteAction, TaskParseError> {
    if data.len() > protocol::MAX_CLIENT_FRAME {
        return Err(TaskParseError::Oversize);
    }
    let value: Value = serde_json::from_str(data).map_err(|_| TaskParseError::Malformed)?;
    let map = value.as_object().ok_or(TaskParseError::Malformed)?;
    if map.get("type").and_then(Value::as_str) != Some("Task")
        || map.keys().any(|k| k != "type" && k != "task")
    {
        return Err(TaskParseError::Malformed);
    }
    let task = map
        .get("task")
        .and_then(Value::as_object)
        .ok_or(TaskParseError::Malformed)?;
    let kind = task
        .get("type")
        .and_then(Value::as_str)
        .ok_or(TaskParseError::Malformed)?;
    match kind {
        "SelectAppCompatibilityTool" => parse_select_app(task),
        "SetGlobalDefaultCompatibilityTool" => parse_set_global_default(task),
        "InstallCompatibilityTool" => parse_install(task),
        "UninstallCompatibilityTool" | "RemoveCompatibilityTool" => parse_remove(task),
        _ => Err(TaskParseError::UnsupportedTask),
    }
}

/// Classify one page-originated frame, strictly separating read-only status
/// queries (`RequestState`) from mutating compatibility-tool operations (`Task`).
#[cfg(test)]
pub(super) fn classify_client_request(data: &str) -> Result<BridgeRequest, TaskParseError> {
    match protocol::client_frame(data) {
        Ok(protocol::ClientFrame::RequestState) => Ok(BridgeRequest::ReadOnlyStatus),
        Ok(protocol::ClientFrame::Task) => parse_task(data).map(BridgeRequest::Mutating),
        Err(protocol::ClientError::Oversize) => Err(TaskParseError::Oversize),
        Err(protocol::ClientError::UnknownType) => Err(TaskParseError::UnsupportedTask),
        Err(protocol::ClientError::Malformed) => Err(TaskParseError::Malformed),
    }
}

fn sanitize_tool_label(raw: &str) -> String {
    let cleaned: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control() && protocol::inert_text(&c.to_string(), 1, false))
        .take(protocol::MAX_NAME_CHARS)
        .collect();
    if cleaned.is_empty() {
        "unknown".to_owned()
    } else {
        cleaned
    }
}

fn path_equivalent(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (fs::canonicalize(left), fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn is_safe_installed_dir(dir: &Path) -> bool {
    if dir.as_os_str().is_empty()
        || dir
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || dir
            .components()
            .all(|c| matches!(c, Component::RootDir | Component::Prefix(_)))
    {
        return false;
    }
    let Ok(dir_meta) = fs::symlink_metadata(dir) else {
        return false;
    };
    if local::is_symlink_or_reparse(&dir_meta) || !dir_meta.is_dir() {
        return false;
    }
    let Ok(proton_meta) = fs::symlink_metadata(dir.join("proton")) else {
        return false;
    };
    !local::is_symlink_or_reparse(&proton_meta) && proton_meta.is_file()
}

fn is_valid_catalog_label(entry: &CompatToolEntry) -> bool {
    is_valid_tool_name(&entry.name)
        && !entry.display.trim().is_empty()
        && protocol::inert_text(&entry.display, protocol::MAX_DISPLAY_CHARS, false)
}

fn is_valid_catalog_entry(entry: &CompatToolEntry) -> bool {
    is_valid_catalog_label(entry) && entry.dir.as_deref().is_none_or(is_safe_installed_dir)
}

/// Audit `<steam_root>/compatibilitytools.d` directory entries strictly read-only,
/// rejecting symlinks, non-directories, unsafe names, broken VDF layouts, and
/// folders missing a valid regular `proton` launcher script.
pub(super) fn scan_compat_tool_dir(steam_root: &Path) -> Result<CompatDirScan, CompatWriteError> {
    scan_compat_tool_dir_with(steam_root, local::compat::compat_registration_candidates)
}

fn scan_compat_tool_dir_with(
    steam_root: &Path,
    discover: impl FnOnce(&Path) -> Vec<local::compat::CompatTool>,
) -> Result<CompatDirScan, CompatWriteError> {
    let compat_root = match verified_compat_tools_dir(steam_root) {
        Ok(dir) => dir,
        Err(CompatWriteError::UnverifiedCompatRoot) => {
            if !steam_root.is_absolute() {
                return Err(CompatWriteError::UnverifiedCompatRoot);
            }
            let root_meta = fs::symlink_metadata(steam_root)
                .map_err(|_| CompatWriteError::UnverifiedCompatRoot)?;
            if local::is_symlink_or_reparse(&root_meta) {
                return Err(CompatWriteError::SymlinkRejected);
            }
            if !root_meta.is_dir() {
                return Err(CompatWriteError::UnverifiedCompatRoot);
            }
            let canon_root = fs::canonicalize(steam_root)
                .map_err(|_| CompatWriteError::UnverifiedCompatRoot)?;
            let compat_dir = canon_root.join("compatibilitytools.d");
            let compat_missing = matches!(
                fs::symlink_metadata(&compat_dir),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound
            );
            let steamapps_meta = fs::symlink_metadata(canon_root.join("steamapps"))
                .map_err(|_| CompatWriteError::UnverifiedCompatRoot)?;
            if compat_missing && !local::is_symlink_or_reparse(&steamapps_meta) && steamapps_meta.is_dir() {
                return Ok(CompatDirScan::default());
            }
            return Err(CompatWriteError::UnverifiedCompatRoot);
        }
        Err(err) => return Err(err),
    };
    let (unique, _) = unambiguous_catalog_candidates(discover(steam_root));
    let discovered: Vec<CompatToolEntry> = unique.iter()
        .map(CompatToolEntry::from)
        .filter(is_valid_catalog_entry)
        .collect();

    let mut raw_entries: Vec<(String, PathBuf)> = Vec::new();
    let entries = fs::read_dir(&compat_root).map_err(|e| CompatWriteError::IoFailed(e.to_string()))?;
    for entry in entries.take(protocol::MAX_TOOLS + 1) {
        if raw_entries.len() == protocol::MAX_TOOLS { return Err(CompatWriteError::UnverifiedCompatRoot); }
        let entry=entry.map_err(|_| CompatWriteError::UnverifiedCompatRoot)?;
        let leaf = entry.file_name().to_string_lossy().into_owned();
        raw_entries.push((leaf, entry.path()));
    }
    raw_entries.sort_by(|a, b| a.0.cmp(&b.0));

    let mut scan = CompatDirScan::default();
    let mut seen_names: BTreeSet<String> = BTreeSet::new();

    for (leaf, path) in raw_entries {
        if !is_valid_dir_name(&leaf) {
            scan.rejected_entries.push(leaf);
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            scan.rejected_entries.push(leaf);
            continue;
        };
        if local::is_symlink_or_reparse(&meta) || !meta.is_dir() {
            scan.rejected_entries.push(leaf);
            continue;
        }
        let Ok(confined) = confine_compat_tool_dir_shallow(steam_root, &leaf) else {
            scan.rejected_entries.push(leaf);
            continue;
        };
        if !confined.exists {
            scan.rejected_entries.push(leaf);
            continue;
        }

        let mut matched_any = false;
        for tool in &discovered {
            let Some(tool_dir) = tool.dir.as_deref() else {
                continue;
            };
            let canon_tool_dir = fs::canonicalize(tool_dir).unwrap_or_else(|_| tool_dir.to_path_buf());
            if canon_tool_dir != confined.path && !canon_tool_dir.starts_with(&confined.path) {
                continue;
            }
            if !is_safe_installed_dir(&canon_tool_dir) {
                continue;
            }
            matched_any = true;
            let key = tool.name.to_ascii_lowercase();
            if seen_names.insert(key) {
                scan.tools.push(CompatToolEntry {
                    name: tool.name.clone(),
                    display: tool.display.clone(),
                    dir: Some(canon_tool_dir),
                    valve_managed: tool.valve_managed,
                });
            }
        }
        if !matched_any {
            scan.rejected_entries.push(leaf);
        }
    }

    Ok(scan)
}

/// Build the trusted installed-tool catalog from Steam's filesystem when
/// available, enriched with validated host snapshot `compatTools` entries.
pub(super) fn installed_tools(
    snapshot_tools: Option<&Value>,
    steam_root: Option<&Path>,
) -> Vec<CompatToolEntry> {
    build_installed_tools(snapshot_tools, steam_root, false)
}

// A first-by-name inventory loses competing registrations. Inspect all
// current candidates before filtering by availability or bounding the list;
// neither a different architecture nor a stale page hint can break a tie.
fn unambiguous_catalog_candidates(
    candidates: Vec<local::compat::CompatTool>,
) -> (Vec<local::compat::CompatTool>, BTreeSet<String>) {
    let mut seen = BTreeSet::new();
    let mut ambiguous = BTreeSet::new();
    for tool in &candidates {
        let key = tool.name.to_ascii_lowercase();
        if !seen.insert(key.clone()) { ambiguous.insert(key); }
    }
    let unique = candidates.into_iter().filter(|tool|
        !ambiguous.contains(&tool.name.to_ascii_lowercase())).collect();
    (unique, ambiguous)
}

fn build_installed_tools(
    snapshot_tools: Option<&Value>,
    steam_root: Option<&Path>,
    require_live_snapshot: bool,
) -> Vec<CompatToolEntry> {
    let candidates = steam_root.map(local::compat::compat_registration_candidates)
        .unwrap_or_default();
    build_installed_tools_from_candidates(snapshot_tools, candidates, require_live_snapshot)
}

fn build_installed_tools_from_candidates(
    snapshot_tools: Option<&Value>,
    candidates: Vec<local::compat::CompatTool>,
    require_live_snapshot: bool,
) -> Vec<CompatToolEntry> {
    let mut entries: Vec<CompatToolEntry> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let (unique, ambiguous) = unambiguous_catalog_candidates(candidates);
    {
        for discovered in unique {
            if entries.len() >= protocol::MAX_TOOLS {
                break;
            }
            let tool = CompatToolEntry::from(&discovered);
            let key = tool.name.to_ascii_lowercase();
            let valid = if require_live_snapshot {
                // RequestState is a read-only catalog projection. For each
                // currently verified registry entry, including a non-Proton
                // commandline, take both key and display from that same entry.
                discovered.is_available_on_disk() && is_valid_catalog_label(&tool)
            } else {
                // The write planner keeps its existing directory/launcher checks.
                is_valid_catalog_entry(&tool)
            };
            if !valid {
                continue;
            }
            if seen.insert(key) {
                entries.push(tool);
            }
        }
    }

    if require_live_snapshot {
        // Initial RequestState and subsequent refreshes must agree. A matching
        // old hint is not current display/architecture or installation evidence.
        return entries;
    }

    if let Some(rows) = snapshot_tools.and_then(Value::as_array) {
        for row in rows.iter().take(protocol::MAX_TOOLS) {
            if entries.len() >= protocol::MAX_TOOLS {
                break;
            }
            let Some(name) = row.get("strToolName").and_then(Value::as_str) else {
                continue;
            };
            let Some(display) = row.get("strDisplayName").and_then(Value::as_str) else {
                continue;
            };
            if !is_valid_tool_name(name)
                || display.trim().is_empty()
                || !protocol::inert_text(display, protocol::MAX_DISPLAY_CHARS, false)
            {
                continue;
            }
            let key = name.to_ascii_lowercase();
            if !ambiguous.contains(&key) && seen.insert(key) {
                entries.push(CompatToolEntry {
                    name: name.to_owned(),
                    display: display.to_owned(),
                    dir: None,
                    valve_managed: false,
                });
            }
        }
    }
    entries
}

fn vdf_quoted_pair(line: &str) -> Option<(&str, &str)> {
    let rest = line.trim().strip_prefix('"')?;
    let key_end = rest.find('"')?;
    let key = &rest[..key_end];
    let after_key = rest[key_end + 1..].trim_start();
    let val_rest = after_key.strip_prefix('"')?;
    let val_end = val_rest.find('"')?;
    Some((key, &val_rest[..val_end]))
}

fn read_compat_vdf_display(dir: &Path) -> Option<String> {
    const MAX_VDF_BYTES: u64 = 64 * 1024;
    let vdf_path = dir.join("compatibilitytool.vdf");
    let meta = fs::symlink_metadata(&vdf_path).ok()?;
    if local::is_symlink_or_reparse(&meta) || !meta.is_file() || meta.len() > MAX_VDF_BYTES {
        return None;
    }
    let bytes = fs::read(&vdf_path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    for line in text.lines() {
        if let Some((key, value)) = vdf_quoted_pair(line)
            && key.eq_ignore_ascii_case("display_name")
        {
            let trimmed = value.trim();
            if !trimmed.is_empty() && protocol::inert_text(trimmed, protocol::MAX_DISPLAY_CHARS, false) {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

/// Strictly confined, read-only lookup inside `<steam_root>/compatibilitytools.d`
/// for non-Proton compatibility tools (e.g. Luxtorpeda / Boxtron) that ship a
/// `compatibilitytool.vdf` without a `proton` script. Rejects symlinks, invalid
/// directory names, and ambiguous matches (fails closed).
pub(super) fn find_compat_vdf_tool_dir(
    steam_root: &Path,
    display_name: &str,
    flavor: Option<&str>,
    tag_name: Option<&str>,
) -> Option<(String, String)> {
    let compat_root = verified_compat_tools_dir(steam_root).ok()?;
    let entries = fs::read_dir(&compat_root).ok()?;
    let mut raw: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.take(protocol::MAX_TOOLS + 1) {
        if raw.len() == protocol::MAX_TOOLS {
            return None;
        }
        let entry = entry.ok()?;
        let leaf = entry.file_name().to_string_lossy().into_owned();
        raw.push((leaf, entry.path()));
    }
    raw.sort_by(|a, b| a.0.cmp(&b.0));

    let flavor_tag = flavor.zip(tag_name).map(|(f, t)| format!("{f}{t}"));
    let mut exact_leaf_matches: Vec<(String, String)> = Vec::new();
    let mut vdf_display_matches: Vec<(String, String)> = Vec::new();

    for (leaf, path) in raw {
        if !is_valid_dir_name(&leaf) || !is_valid_tool_name(&leaf) {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if local::is_symlink_or_reparse(&meta) || !meta.is_dir() {
            continue;
        }
        let Ok(confined) = confine_compat_tool_dir_shallow(steam_root, &leaf) else {
            continue;
        };
        if !confined.exists {
            continue;
        }
        let vdf_meta = fs::symlink_metadata(confined.path.join("compatibilitytool.vdf")).ok();
        let has_regular_vdf = vdf_meta
            .as_ref()
            .is_some_and(|m| !local::is_symlink_or_reparse(m) && m.is_file());
        if !has_regular_vdf {
            continue;
        }
        let leaf_exact = leaf.eq_ignore_ascii_case(display_name)
            || flavor_tag
                .as_deref()
                .is_some_and(|ft| leaf.eq_ignore_ascii_case(ft));
        if leaf_exact {
            exact_leaf_matches.push((leaf.clone(), leaf));
            continue;
        }
        if read_compat_vdf_display(&confined.path)
            .as_deref()
            .is_some_and(|vdf_disp| vdf_disp.eq_ignore_ascii_case(display_name))
        {
            vdf_display_matches.push((leaf.clone(), leaf));
        }
    }

    if exact_leaf_matches.len() == 1 {
        return exact_leaf_matches.pop();
    }
    if exact_leaf_matches.is_empty() && vdf_display_matches.len() == 1 {
        return vdf_display_matches.pop();
    }
    None
}

/// Build a read-only `compatTools` JSON array for `RequestState`.
/// With a verified local root, both identity and display come from current
/// local discovery, including non-Proton entries with a real local commandline.
/// An older host snapshot cannot supply labels for a replacement registration.
///
/// Fails closed (`None`) when `snapshot_tools` is malformed or when neither a
/// verified snapshot array nor a verified Steam root is available.
pub(super) fn compat_tools_snapshot(
    snapshot_tools: Option<&Value>,
    steam_root: Option<&Path>,
) -> Option<Value> {
    if let Some(raw) = snapshot_tools
        && !raw.is_array()
    {
        return None;
    }
    let snapshot_verified = snapshot_tools.is_some_and(Value::is_array);
    let root_verified=if let Some(root)=steam_root {
        // Never display a stale snapshot as local discovery. Invalid/missing
        // roots or unreadable directories fail closed, while stray non-Proton
        // entries inside compatibilitytools.d are skipped individually.
        let _audit = scan_compat_tool_dir(root).ok()?;
        true
    }else{false};
    if !snapshot_verified && !root_verified {
        return None;
    }
    let discovered = build_installed_tools(snapshot_tools, steam_root, root_verified);
    Some(project_compat_tools(discovered))
}

fn project_compat_tools(discovered: Vec<CompatToolEntry>) -> Value {
    let mut rows = Vec::with_capacity(discovered.len().min(protocol::MAX_TOOLS));
    let mut seen: BTreeSet<String> = BTreeSet::new();
    for entry in discovered {
        if rows.len() >= protocol::MAX_TOOLS {
            break;
        }
        if !protocol::tool_name_ok(&entry.name)
            || entry.display.trim().is_empty()
            || !protocol::inert_text(&entry.display, protocol::MAX_DISPLAY_CHARS, false)
        {
            continue;
        }
        if seen.insert(entry.name.to_ascii_lowercase()) {
            rows.push(json!({
                "strToolName": entry.name,
                "strDisplayName": entry.display,
            }));
        }
    }
    Value::Array(rows)
}

/// The backend maintains its installed-management inventory separately. Only
/// the per-game chooser's available list is restricted to named Odin choices.
pub(super) type ShownRegistrations = BTreeMap<String, client::runtime_config::WineCellarRegistration>;

pub(super) fn selection_tools_snapshot(
    snapshot: Option<&Value>, root: Option<&Path>,
) -> Option<(Value, ShownRegistrations)> {
    selection_tools_with(snapshot, root, client::compat::WINE_CELLAR_NEEDS_ARM64,
        client::runtime_config::wine_cellar_current_catalog)
}

pub(super) fn selection_tools_with(
    snapshot: Option<&Value>, root: Option<&Path>, require_registration: bool,
    read_catalog: impl FnOnce(Option<&Path>) -> Option<client::runtime_config::GlobalCompatCatalog>,
) -> Option<(Value, ShownRegistrations)> {
    if !require_registration {
        return Some((compat_tools_snapshot(snapshot, root)?, BTreeMap::new()));
    }
    if snapshot.is_some_and(|rows| !rows.is_array()) { return None; }
    let root = root?;
    scan_compat_tool_dir(root).ok()?;
    let catalog = read_catalog(Some(root))?;
    let mut shown = BTreeMap::new();
    let rows = catalog.tools.iter().filter_map(|row| {
        // Inspect the complete, uncollapsed snapshot BEFORE bounding the UI.
        let (entry, registration) = selectable_entry(&catalog, row)?;
        shown.insert(entry.name.clone(), registration);
        Some(json!({"strToolName":entry.name,"strDisplayName":entry.display}))
    }).take(protocol::MAX_TOOLS).collect();
    Some((Value::Array(rows), shown))
}

fn selectable_entry(
    catalog: &client::runtime_config::GlobalCompatCatalog,
    row: &client::runtime_config::DiscoveredTool,
) -> Option<(CompatToolEntry, client::runtime_config::WineCellarRegistration)> {
    let witness = catalog.wine_cellar_registration(&row.name)?;
    let entry = CompatToolEntry {
        name: row.name.clone(), display: row.display.clone(),
        dir: Some(witness.install_dir().to_owned()),
        valve_managed: row.origin == client::runtime_config::CompatToolOrigin::ValveProton,
    };
    (protocol::tool_name_ok(&entry.name) && is_valid_catalog_entry(&entry)).then_some((entry, witness))
}

/// Derive active-tool protection state from the host's trusted snapshot `info`.
///
/// If `runtime` is omitted while `apps` is present (e.g., `Playback::Multiple`
/// or ambiguous launch state), fails closed by marking the session ambiguous.
pub(super) fn active_session_from_snapshot(
    info: &Value,
    installed: &[CompatToolEntry],
    global_default: Option<&str>,
    per_app: &BTreeMap<u32, String>,
) -> ActiveSession {
    let mut session = ActiveSession::idle();
    let runtime = info.get("runtime");
    let running = runtime
        .and_then(|r| r.get("running"))
        .and_then(Value::as_bool);
    let game = info.get("game").and_then(Value::as_object);

    if running == Some(false) && game.is_none() {
        return session;
    }
    if running != Some(true) {
        // Missing, malformed or contradictory telemetry cannot establish idle.
        return ActiveSession::ambiguous();
    }

    let running_app = game.and_then(|g| g.get("appid")).and_then(app_id);
    if let Some(id) = running_app {
        session.add_active_app(id);
    } else if running == Some(true) {
        session.mark_ambiguous();
        return session;
    }

    let snapshot_tool = game
        .and_then(|g| g.get("compat_tool"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let pinned_tool = running_app
        .and_then(|id| per_app.get(&id))
        .map(String::as_str)
        .filter(|s| !s.is_empty());

    // A saved preference may differ from the tool that actually launched.
    // If we cannot observe the running tool, don't infer that another is idle.
    let Some(observed) = snapshot_tool else {
        return ActiveSession::ambiguous();
    };
    if observed == client::NATIVE {
        return session;
    }
    let Some(entry) = find_installed_tool(installed, observed) else {
        return ActiveSession::ambiguous();
    };
    session.add_active_tool_name(observed);
    session.add_active_tool_name(&entry.name);
    session.add_active_tool_name(&entry.display);
    if let Some(dir) = &entry.dir {
        session.add_active_tool_dir(dir);
    }
    // Retain conservative protection for configured aliases as well as the
    // runtime identity; preferences never override the observed tool.
    for configured in [pinned_tool, global_default].into_iter().flatten() {
        if !configured.is_empty() && configured != client::NATIVE && configured != client::DEFAULT_PROTON {
            session.add_active_tool_name(configured);
        }
    }
    session
}

/// Explicit in-use / active-tool protection guard (`P05b`).
///
/// Refuses to remove any compatibility tool that is:
/// - currently used by a running or launching game,
/// - blocked by an ambiguous active playback session (fail closed),
/// - pinned as the active global default (in Aurora or Steam's `config.vdf`) or per-game choice,
/// - Valve- or system-managed, or
/// - invalid, outside `compatibilitytools.d`, symlinked, or missing.
///
/// Strictly read-only: never modifies Steam VDF files or `compatibilitytools.d`.
pub(super) fn can_remove_compat_tool(
    ctx: &CompatWriteContext,
    tool_name: &str,
    dir_name: &str,
) -> Result<CompatToolRemovalApproval, CompatToolRemovalBlocked> {
    let safe_label = sanitize_tool_label(tool_name);
    if !is_valid_tool_name(tool_name) || !is_valid_dir_name(dir_name) {
        return Err(CompatToolRemovalBlocked {
            tool: safe_label.clone(),
            reason: RemovalBlockReason::InvalidOrMissing,
            message: t!("Compatibility tool '{tool}' is missing or invalid. Original Steam settings were not changed.", tool = safe_label),
        });
    }

    if let Some(protected) = ctx.installed.iter().find(|entry| {
        entry.valve_managed
            && (entry.name.eq_ignore_ascii_case(tool_name)
                || entry.name.eq_ignore_ascii_case(dir_name)
                || entry
                    .dir
                    .as_deref()
                    .and_then(Path::file_name)
                    .and_then(|n| n.to_str())
                    .is_some_and(|leaf| leaf.eq_ignore_ascii_case(dir_name)))
    }) {
        let label = sanitize_tool_label(&protected.name);
        return Err(CompatToolRemovalBlocked {
            tool: protected.name.clone(),
            reason: RemovalBlockReason::ProtectedSystemTool,
            message: t!("Cannot remove system-managed compatibility tool '{tool}'.", tool = label),
        });
    }

    let Some(steam_root) = ctx.steam_root.as_deref() else {
        return Err(CompatToolRemovalBlocked {
            tool: safe_label.clone(),
            reason: RemovalBlockReason::InvalidOrMissing,
            message: t!("Compatibility tool '{tool}' is missing or invalid. Original Steam settings were not changed.", tool = safe_label),
        });
    };
    let target = match confine_compat_tool_dir_shallow(steam_root, dir_name) {
        Ok(target) if target.exists => target,
        _ => {
            return Err(CompatToolRemovalBlocked {
                tool: safe_label.clone(),
                reason: RemovalBlockReason::InvalidOrMissing,
                message: t!("Compatibility tool '{tool}' is missing or invalid. Original Steam settings were not changed.", tool = safe_label),
            });
        }
    };

    if let Some(protected) = ctx.installed.iter().find(|entry| {
        entry.valve_managed
            && entry
                .dir
                .as_deref()
                .is_some_and(|dir| path_equivalent(dir, &target.path))
    }) {
        let label = sanitize_tool_label(&protected.name);
        return Err(CompatToolRemovalBlocked {
            tool: protected.name.clone(),
            reason: RemovalBlockReason::ProtectedSystemTool,
            message: t!("Cannot remove system-managed compatibility tool '{tool}'.", tool = label),
        });
    }

    let mut identities: BTreeSet<String> = BTreeSet::new();
    identities.insert(tool_name.to_ascii_lowercase());
    identities.insert(dir_name.to_ascii_lowercase());
    let mut canonical_name = find_installed_tool(&ctx.installed, tool_name)
        .filter(|entry| {
            entry
                .dir
                .as_deref()
                .is_none_or(|dir| path_equivalent(dir, &target.path))
        })
        .map(|entry| entry.name.clone());

    for entry in &ctx.installed {
        let matches = entry.name.eq_ignore_ascii_case(tool_name)
            || entry.name.eq_ignore_ascii_case(dir_name)
            || entry.dir.as_deref().is_some_and(|dir| {
                path_equivalent(dir, &target.path)
                    || dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|leaf| leaf.eq_ignore_ascii_case(dir_name))
            });
        if matches {
            if canonical_name.is_none() {
                canonical_name = Some(entry.name.clone());
            }
            identities.insert(entry.name.to_ascii_lowercase());
            if !entry.display.trim().is_empty() {
                identities.insert(entry.display.trim().to_ascii_lowercase());
            }
        }
    }
    let canonical_name = canonical_name.unwrap_or_else(|| tool_name.to_owned());
    let display_tool = sanitize_tool_label(&canonical_name);
    let identity_matches = |value: &str| {
        let lowered = value.trim().to_ascii_lowercase();
        !lowered.is_empty() && identities.contains(&lowered)
    };

    if ctx.active.is_ambiguous() {
        return Err(CompatToolRemovalBlocked {
            tool: canonical_name,
            reason: RemovalBlockReason::AmbiguousActiveSession,
            message: t!("Cannot remove compatibility tool '{tool}' while an active game session cannot be verified.", tool = display_tool),
        });
    }

    let active_in_session = ctx
        .active
        .is_tool_active(&canonical_name, Some(dir_name), Some(&target.path))
        || identities
            .iter()
            .any(|id| ctx.active.is_tool_active(id, Some(dir_name), Some(&target.path)))
        || ctx
            .per_app
            .iter()
            .any(|(&app_id, pinned)| ctx.active.is_app_active(app_id) && identity_matches(pinned));
    if active_in_session {
        return Err(CompatToolRemovalBlocked {
            tool: canonical_name,
            reason: RemovalBlockReason::InUseByRunningGame,
            message: t!("Cannot remove compatibility tool '{tool}' while it is used by a running game.", tool = display_tool),
        });
    }

    // Read Steam's global default (`CompatToolMapping["0"]`) strictly read-only
    // so tools pinned in Steam's config.vdf are also protected from silent removal.
    let steam_vdf_global = local::compat::mapped_tool(steam_root, 0).map(|(name, _)| name);
    let affects_global_default = ctx
        .global_default
        .as_deref()
        .is_some_and(&identity_matches)
        || steam_vdf_global.as_deref().is_some_and(&identity_matches);
    let pinned_apps: Vec<u32> = ctx
        .per_app
        .iter()
        .filter(|(_, pinned)| identity_matches(pinned))
        .map(|(&app_id, _)| app_id)
        .collect();
    if affects_global_default || !pinned_apps.is_empty() {
        return Err(CompatToolRemovalBlocked {
            tool: canonical_name,
            reason: RemovalBlockReason::PinnedAsActive {
                affects_global_default,
                pinned_apps,
            },
            message: t!("Cannot remove compatibility tool '{tool}' while it is pinned as active.", tool = display_tool),
        });
    }

    Ok(CompatToolRemovalApproval {
        tool_name: canonical_name,
        dir_name: dir_name.to_owned(),
        confined_path: target.path,
    })
}

/// Render a deterministic localized protection notice for a blocked tool
/// removal (`P05b.05`) for the requested UI language without mutating global
/// locale state.
pub(super) fn removal_protection_notice_for(
    blocked: &CompatToolRemovalBlocked,
    lang: i18n::Lang,
) -> String {
    // The cached message was produced in the locale of the validation call;
    // the caller can request a different language later.
    let safe = sanitize_tool_label(&blocked.tool);
    let tool = safe.as_str();
    match blocked.reason {
        RemovalBlockReason::InUseByRunningGame =>
            tool_notice!(lang, t!("Cannot remove compatibility tool '{tool}' while it is used by a running game.", tool = tool)),
        RemovalBlockReason::AmbiguousActiveSession =>
            tool_notice!(lang, t!("Cannot remove compatibility tool '{tool}' while an active game session cannot be verified.", tool = tool)),
        RemovalBlockReason::PinnedAsActive { .. } =>
            tool_notice!(lang, t!("Cannot remove compatibility tool '{tool}' while it is pinned as active.", tool = tool)),
        RemovalBlockReason::ProtectedSystemTool =>
            tool_notice!(lang, t!("Cannot remove system-managed compatibility tool '{tool}'.", tool = tool)),
        RemovalBlockReason::InvalidOrMissing =>
            tool_notice!(lang, t!("Compatibility tool '{tool}' is missing or invalid. Original Steam settings were not changed.", tool = tool)),
    }
}

/// Detect the effective global default compatibility tool strictly read-only
/// (`P05b.06`), checking Aurora's override first, then Steam `config/config.vdf`
/// `CompatToolMapping["0"]`, and finally the automatic installed fallback.
///
/// Never mutates Steam `config.vdf` or `compatibilitytools.d`.
pub(super) fn detect_global_default_tool(
    steam_root: Option<&Path>,
    aurora_override: Option<&str>,
    installed: &[CompatToolEntry],
) -> GlobalDefaultDetection {
    let normalized_aurora = aurora_override
        .map(str::trim)
        .filter(|name| !name.is_empty() && *name != client::DEFAULT_PROTON && *name != client::NATIVE);

    let (source, configured) = if let Some(name) = normalized_aurora {
        (GlobalDefaultSource::AuroraOverride, Some(name.to_owned()))
    } else if let Some(steam_name) = steam_root
        .and_then(|root| local::compat::mapped_tool(root, 0))
        .map(|(name, _)| name.trim().to_owned())
        .filter(|name| !name.is_empty())
    {
        (GlobalDefaultSource::SteamConfigVdf, Some(steam_name))
    } else {
        (GlobalDefaultSource::AutomaticFallback, None)
    };

    if let Some(configured_name) = configured {
        match validate_tool_selection_localized(installed, &configured_name) {
            Ok(canonical) => {
                let display_name = find_installed_tool(installed, &canonical)
                    .map(|entry| entry.display.clone());
                return GlobalDefaultDetection {
                    source,
                    configured_name: Some(configured_name),
                    effective_tool: Some(canonical),
                    display_name,
                    is_missing: false,
                    warning: None,
                };
            }
            Err(err) => {
                let fallback_display = err
                    .fallback_tool
                    .as_deref()
                    .and_then(|name| find_installed_tool(installed, name))
                    .map(|entry| entry.display.clone());
                return GlobalDefaultDetection {
                    source,
                    configured_name: Some(configured_name),
                    effective_tool: err.fallback_tool.clone(),
                    display_name: fallback_display,
                    is_missing: true,
                    warning: Some(err),
                };
            }
        }
    }

    if let Some(fallback) = pick_fallback_tool(installed, None) {
        GlobalDefaultDetection {
            source: GlobalDefaultSource::AutomaticFallback,
            configured_name: None,
            effective_tool: Some(fallback.name.clone()),
            display_name: Some(fallback.display.clone()),
            is_missing: false,
            warning: None,
        }
    } else {
        GlobalDefaultDetection {
            source: GlobalDefaultSource::None,
            configured_name: None,
            effective_tool: None,
            display_name: None,
            is_missing: false,
            warning: None,
        }
    }
}

/// Validate a compatibility tool selection read-only and return a clear
/// localized error when missing or invalid, without mutating Steam VDF files.
pub(super) fn validate_tool_selection_localized(
    installed: &[CompatToolEntry],
    requested: &str,
) -> Result<String, LocalizedToolError> {
    match inspect_tool_selection(requested, installed) {
        ToolHealth::Available { canonical_name, .. } => Ok(canonical_name),
        ToolHealth::MissingOrInvalid(notice) => {
            let safe_tool = sanitize_tool_label(requested);
            Err(LocalizedToolError {
                requested: requested.to_owned(),
                fallback_tool: notice.fallback_tool,
                message: t!("Compatibility tool '{tool}' is missing or invalid. Original Steam settings were not changed.", tool = safe_tool),
            })
        }
    }
}

/// Evaluate any incoming Wine Cellar client frame, keeping read-only status
/// requests (`RequestState`) strictly separate from write-gated mutations (`Task`).
#[cfg(test)]
pub(super) fn evaluate_request(
    ctx: &CompatWriteContext,
    data: &str,
) -> Result<RequestDecision, TaskValidationError> {
    match classify_client_request(data).map_err(TaskValidationError::Parse)? {
        BridgeRequest::ReadOnlyStatus => Ok(RequestDecision::AllowReadOnlyStatus),
        BridgeRequest::Mutating(_) => {
            validate_task(ctx, data).map(RequestDecision::ValidatedMutation)
        }
    }
}

/// Parse and validate one Wine Cellar write task against the host's trusted
/// compatibility context, enforcing active-tool and pinned-tool removal guards.
#[cfg(test)]
pub(super) fn validate_task(
    ctx: &CompatWriteContext,
    data: &str,
) -> Result<CompatWritePlan, TaskValidationError> {
    validate_reviewed_task(ctx, data).map(|(plan, _)| plan)
}

/// Bind the exact physical registration to a native receipt, not to a page
/// field or a reusable K07 capability. Non-named commands need no witness.
pub(super) fn validate_reviewed_task(
    ctx: &CompatWriteContext, data: &str,
) -> Result<(CompatWritePlan, Option<client::runtime_config::WineCellarRegistration>), TaskValidationError> {
    validate_reviewed_task_with(ctx, data, client::compat::WINE_CELLAR_NEEDS_ARM64,
        client::runtime_config::wine_cellar_current_catalog)
}

pub(super) fn validate_reviewed_task_with(
    ctx: &CompatWriteContext, data: &str, require_registration: bool,
    current_catalog: impl FnOnce(Option<&Path>) -> Option<client::runtime_config::GlobalCompatCatalog>,
) -> Result<(CompatWritePlan, Option<client::runtime_config::WineCellarRegistration>), TaskValidationError> {
    if ctx.policy == WritePolicy::ReadOnly {
        return Err(TaskValidationError::Policy(
            CompatWriteError::ReadOnlyRejected,
        ));
    }
    let action = parse_task(data).map_err(TaskValidationError::Parse)?;
    client::compat::ensure_local_selection_scope(&action).map_err(TaskValidationError::Policy)?;
    // Tool metadata can outlive a removable drive or its launcher. Recheck
    // host-known paths for selections; never infer a new path from page data.
    let mut fresh;
    let mut registration = None;
    let ctx = if let Some(name) = action.named_selection() {
        fresh = ctx.clone();
        fresh.installed.retain(is_valid_catalog_entry);
        if require_registration
            && !matches!(&action, CompatWriteAction::SelectAppTool { app_id, .. }
                if *app_id == 0 || ctx.active.is_app_active(*app_id))
            && let Some(catalog) = current_catalog(ctx.steam_root.as_deref())
            && let Some(row) = catalog.tools.iter().find(|r| r.name.eq_ignore_ascii_case(name))
            && let Some((entry, witnessed)) = selectable_entry(&catalog, row)
        {
            // The inventory is capped independently and is not selection
            // evidence. Use this one verified native row in the existing plan.
            fresh.installed.retain(|old| !old.name.eq_ignore_ascii_case(&entry.name));
            fresh.installed.insert(0, entry);
            registration = Some(witnessed);
        }
        &fresh
    } else { ctx };
    let plan = match plan_compat_write(ctx, action.clone()) {
        Ok(plan) => plan,
        Err(CompatWriteError::ActiveToolInUse { tool, reason }) => {
            if let CompatWriteAction::RemoveTool {
                tool_name,
                dir_name,
            } = &action
                && let Err(blocked) = can_remove_compat_tool(ctx, tool_name, dir_name)
            {
                // Freshly validated in the current locale; keep the original receipt.
                return Err(TaskValidationError::Policy(CompatWriteError::ActiveToolInUse {
                    tool: blocked.tool,
                    reason: blocked.message,
                }));
            }
            return Err(TaskValidationError::Policy(
                CompatWriteError::ActiveToolInUse { tool, reason },
            ));
        }
        Err(CompatWriteError::MissingTool(mut notice)) => {
            notice.message = localized_fallback(&notice);
            return Err(TaskValidationError::Policy(CompatWriteError::MissingTool(notice)));
        }
        Err(err) => return Err(TaskValidationError::Policy(err)),
    };
    if let CompatWriteAction::RemoveTool {
        tool_name,
        dir_name,
    } = &plan.action
        && let Err(blocked) = can_remove_compat_tool(ctx, tool_name, dir_name)
    {
        let reason = removal_protection_notice_for(&blocked, i18n::language());
        return Err(TaskValidationError::Policy(
            CompatWriteError::ActiveToolInUse { tool: blocked.tool, reason },
        ));
    }
    if require_registration && registration.is_none() && plan.action.named_selection().is_some() {
        return Err(TaskValidationError::Policy(CompatWriteError::SelectionRegistrationChanged));
    }
    // A validated plan is not a local execution or approval result.
    Ok((plan, registration))
}

/// Per-operation K07 grant lookup key bound to the declaration, endpoint,
/// protocol, exact write capability and canonical operation arguments.
pub(super) fn grant_key(
    declaration: &Declaration,
    plan: &CompatWritePlan,
) -> (&'static str, Vec<Value>) {
    let args = declaration::write_capability_args(
        declaration,
        plan.permission_capability(),
        &plan.permission_args(),
    );
    (plan.permission_method(), vec![args])
}

/// Rebuild a strictly validated backend `InstallCompatibilityTool` frame from
/// an approved `CompatWritePlan` and an optional validated GitHub release
/// projection (carrying `assets` and GitHub release metadata required by Wine
/// Cask). Never forwards raw client JSON or non-GitHub asset URLs.
pub(super) fn build_backend_install_task_with_release(
    plan: &CompatWritePlan,
    projected_release: Option<&Value>,
) -> Option<String> {
    client::compat::ensure_local_selection_scope(&plan.action).ok()?;
    let CompatWriteAction::InstallTool {
        flavor,
        tag,
        dir_name,
        release_url,
        overwrite,
    } = &plan.action
    else {
        return None;
    };
    let release = if let Some(candidate) = projected_release {
        let mut validated = protocol::project_backend_release_for_task(candidate).ok()?;
        let obj = validated.as_object_mut()?;
        if obj.get("url").and_then(Value::as_str) != Some(release_url.as_str())
            || obj.get("tag_name").and_then(Value::as_str) != Some(tag.as_str())
        {
            return None;
        }
        obj.insert("url".into(), Value::String(release_url.clone()));
        obj.insert("tag_name".into(), Value::String(tag.clone()));
        validated
    } else {
        json!({
            "url": release_url,
            "tag_name": tag,
        })
    };
    let mut install = Map::new();
    install.insert("flavor".into(), Value::String(flavor.clone()));
    if projected_release.is_none() || dir_name != tag {
        install.insert("directory_name".into(), Value::String(dir_name.clone()));
    }
    if projected_release.is_none() || *overwrite {
        install.insert("overwrite".into(), Value::Bool(*overwrite));
    }
    install.insert("release".into(), release);
    let envelope = json!({
        "type": "Task",
        "task": {
            "type": "InstallCompatibilityTool",
            "install": Value::Object(install),
        }
    });
    serde_json::to_string(&envelope).ok()
}

/// Rebuild a minimal, strictly validated backend `InstallCompatibilityTool`
/// frame from an approved `CompatWritePlan`. Never forwards raw client JSON.
#[cfg(test)]
pub(super) fn build_backend_install_task(plan: &CompatWritePlan) -> Option<String> {
    build_backend_install_task_with_release(plan, None)
}

/// Build a bounded, safe host-authored Wine Cellar `Notification` JSON frame
/// for surfacing active-tool protection refusals and fallback notices.
pub(super) fn notification_envelope(message: &str) -> Option<String> {
    let sanitized: String = message
        .chars()
        .filter(|c| !c.is_control())
        .take(protocol::MAX_NOTIFICATION_CHARS)
        .collect();
    if sanitized.is_empty()
        || !protocol::inert_text(&sanitized, protocol::MAX_NOTIFICATION_CHARS, false)
    {
        return None;
    }
    Some(json!({"type": "Notification", "notification": sanitized}).to_string())
}

fn localized_fallback(notice: &client::compat::FallbackNotice) -> String {
    LocalizedToolError {
        requested: notice.missing_tool.clone(),
        fallback_tool: notice.fallback_tool.clone(),
        message: notice.message.clone(),
    }.actionable_warning()
}

/// Test oracle for selecting missing configured tools. Never emit this
/// host-only data in response to a page status query.
#[cfg(test)]
pub(super) fn startup_fallback_notices(
    installed: &[CompatToolEntry],
    global_default: Option<&str>,
    per_app: &BTreeMap<u32, String>,
) -> Vec<String> {
    let fresh: Vec<_> = installed.iter().filter(|tool| is_valid_catalog_entry(tool)).cloned().collect();
    detect_missing_configured_tools(&fresh, global_default, per_app)
        .into_iter()
        .filter_map(|notice| notification_envelope(&localized_fallback(&notice)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup_root() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("steam");
        let compat = root.join("compatibilitytools.d");
        let custom = compat.join("GE-Proton10-34");
        fs::create_dir_all(&custom).unwrap();
        fs::write(custom.join("proton"), b"#!/bin/sh\n").unwrap();
        fs::write(
            custom.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton10-34" { "install_path" "." "display_name" "GE-Proton 10-34" } } }"#,
        )
        .unwrap();
        (tmp, root, compat)
    }

    fn test_ctx(root: PathBuf, policy: WritePolicy, active: ActiveSession) -> CompatWriteContext {
        let compat = root.join("compatibilitytools.d");
        let valve = root.join("steamapps/common/Proton - Experimental");
        fs::create_dir_all(&valve).unwrap();
        fs::write(valve.join("proton"), b"fixture").unwrap();
        CompatWriteContext {
            policy,
            steam_root: Some(root.clone()),
            installed: vec![
                CompatToolEntry {
                    name: "proton-experimental-arm64".into(),
                    display: "Proton Experimental (ARM64)".into(),
                    dir: Some(root.join("steamapps/common/Proton - Experimental")),
                    valve_managed: true,
                },
                CompatToolEntry {
                    name: "GE-Proton10-34".into(),
                    display: "GE-Proton 10-34".into(),
                    dir: Some(compat.join("GE-Proton10-34")),
                    valve_managed: false,
                },
            ],
            global_default: None,
            per_app: BTreeMap::new(),
            active,
        }
    }

    #[test]
    fn write_policy_defaults_to_read_only_and_blocks_fixtures_or_demos() {
        assert_eq!(write_policy(false, true, None), WritePolicy::ReadOnly);
        assert_eq!(write_policy(false, true, Some("0")), WritePolicy::ReadOnly);
        assert_eq!(write_policy(false, true, Some("true")), WritePolicy::ReadOnly);
        assert_eq!(write_policy(true, true, Some("1")), WritePolicy::ReadOnly);
        assert_eq!(write_policy(false, false, Some("1")), WritePolicy::ReadOnly);
        assert_eq!(write_policy(false, true, Some("1")), WritePolicy::PermissionGated);
    }

    #[test]
    fn default_write_policy_is_permission_gated_only_for_verified_real_sessions() {
        assert_eq!(default_write_policy(false, true), WritePolicy::PermissionGated);
        assert_eq!(default_write_policy(true, true), WritePolicy::ReadOnly);
        assert_eq!(default_write_policy(false, false), WritePolicy::ReadOnly);
        assert_eq!(default_write_policy(true, false), WritePolicy::ReadOnly);
    }

    #[test]
    fn parse_task_handles_all_four_write_actions_and_rejects_unsupported_ones() {
        let select = json!({
            "type": "Task",
            "task": {"type": "SelectAppCompatibilityTool", "appid": 42, "tool": "GE-Proton10-34"}
        });
        assert_eq!(
            parse_task(&select.to_string()),
            Ok(CompatWriteAction::SelectAppTool {
                app_id: 42,
                choice: ToolChoice::Named("GE-Proton10-34".into()),
            })
        );

        let global = json!({
            "type": "Task",
            "task": {"type": "SetGlobalDefaultCompatibilityTool", "tool": null}
        });
        assert_eq!(
            parse_task(&global.to_string()),
            Ok(CompatWriteAction::SetGlobalDefault { tool: None })
        );

        let install = json!({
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
        });
        assert_eq!(
            parse_task(&install.to_string()),
            Ok(CompatWriteAction::InstallTool {
                flavor: "ProtonGE".into(),
                tag: "GE-Proton10-35".into(),
                dir_name: "GE-Proton10-35".into(),
                release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35".into(),
                overwrite: false,
            })
        );

        let remove = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "tool_name": "GE-Proton10-34",
                    "directory_name": "GE-Proton10-34"
                }
            }
        });
        assert_eq!(
            parse_task(&remove.to_string()),
            Ok(CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            })
        );

        for unsupported in [
            json!({"type": "Task", "task": {"type": "RestartSteam"}}),
            json!({"type": "Task", "task": {"type": "CheckForFlavorUpdates"}}),
            json!({"type": "Task", "task": {"type": "CancelTask"}}),
        ] {
            assert_eq!(
                parse_task(&unsupported.to_string()),
                Err(TaskParseError::UnsupportedTask)
            );
        }

        // Extra fields are rejected fail-closed.
        let extra = json!({
            "type": "Task",
            "task": {"type": "SetGlobalDefaultCompatibilityTool", "tool": null, "extra": 1}
        });
        assert_eq!(parse_task(&extra.to_string()), Err(TaskParseError::Malformed));
    }

    #[test]
    fn write_grant_key_never_collides_with_read_only_grant_or_other_actions() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());
        let d = declaration::wine_cellar();

        let install_plan = plan_compat_write(
            &ctx,
            CompatWriteAction::InstallTool {
                flavor: "ProtonGE".into(),
                tag: "GE-Proton10-35".into(),
                dir_name: "GE-Proton10-35".into(),
                release_url: "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35".into(),
                overwrite: false,
            },
        )
        .unwrap();
        let remove_plan = plan_compat_write(
            &ctx,
            CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            },
        )
        .unwrap();

        let (m1, a1) = grant_key(d, &install_plan);
        let (m2, a2) = grant_key(d, &remove_plan);
        assert_ne!(m1, declaration::CAPABILITY_METHOD);
        assert_ne!(m2, declaration::CAPABILITY_METHOD);
        assert_ne!(m1, m2);
        assert_ne!(a1, a2);
        assert_ne!(a1[0], declaration::capability_args(d));
    }

    #[test]
    fn active_session_from_snapshot_protects_running_game_and_fails_closed_on_multiple() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());

        let running_info = json!({
            "readOnly": true,
            "runtime": {"running": true},
            "game": {"appid": 42, "display_name": "Demo", "compat_tool": "GE-Proton10-34"},
            "apps": [{"appid": 42, "display_name": "Demo"}]
        });
        let active = active_session_from_snapshot(&running_info, &ctx.installed, None, &BTreeMap::new());
        assert!(active.is_app_active(42));
        assert!(active.is_tool_active("GE-Proton10-34", None, None));
        assert!(!active.is_tool_active("proton-experimental-arm64", None, None));

        // Omitted runtime with apps present means ambiguous/multiple playback -> fail closed.
        let ambiguous_info = json!({
            "readOnly": true,
            "game": null,
            "apps": [{"appid": 42, "display_name": "Demo"}]
        });
        let ambiguous = active_session_from_snapshot(&ambiguous_info, &ctx.installed, None, &BTreeMap::new());
        assert!(ambiguous.is_ambiguous());
        assert!(ambiguous.is_tool_active("GE-Proton10-34", None, None));
        assert!(ambiguous.is_tool_active("proton-experimental-arm64", None, None));

        // Idle runtime leaves tools unprotected for removal/overwrite.
        let idle_info = json!({
            "readOnly": true,
            "runtime": {"running": false},
            "game": null,
            "apps": []
        });
        let idle = active_session_from_snapshot(&idle_info, &ctx.installed, None, &BTreeMap::new());
        assert!(!idle.is_ambiguous());
        assert!(!idle.is_tool_active("GE-Proton10-34", None, None));
    }

    #[test]
    fn incomplete_session_and_stale_native_pin_do_not_allow_in_use_removal() {
        let (_tmp, root, _) = setup_root();
        let mut ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());
        let pins = BTreeMap::from([(7, client::NATIVE.to_owned())]);
        for info in [json!({}), json!({"runtime": {}, "game": null}),
            json!({"runtime": {"running": true}, "game": {"appid": 7}})]
        {
            ctx.active = active_session_from_snapshot(&info, &ctx.installed, None, &pins);
            assert!(ctx.active.is_ambiguous());
            assert!(can_remove_compat_tool(&ctx, "GE-Proton10-34", "GE-Proton10-34").is_err());
        }
        let info = json!({"runtime": {"running": true}, "game": {"appid": 7, "compat_tool": "GE-Proton10-34"}});
        ctx.active = active_session_from_snapshot(&info, &ctx.installed, None, &pins);
        let blocked = can_remove_compat_tool(&ctx, "GE-Proton10-34", "GE-Proton10-34").unwrap_err();
        assert_eq!(blocked.reason, RemovalBlockReason::InUseByRunningGame);
    }

    #[test]
    fn validate_task_blocks_read_only_active_tool_missing_tool_and_traversal() {
        let (_tmp, root, _compat) = setup_root();

        // 1. Read-only default always returns ReadOnlyRejected.
        let ro_ctx = test_ctx(root.clone(), WritePolicy::ReadOnly, ActiveSession::idle());
        let remove_json = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {"tool_name": "GE-Proton10-34", "directory_name": "GE-Proton10-34"}
            }
        })
        .to_string();
        assert_eq!(
            validate_task(&ro_ctx, &remove_json),
            Err(TaskValidationError::Policy(CompatWriteError::ReadOnlyRejected))
        );

        // 2. Active tool cannot be removed.
        let mut active = ActiveSession::idle();
        active.add_active_tool_name("GE-Proton10-34");
        let active_ctx = test_ctx(root.clone(), WritePolicy::PermissionGated, active);
        assert!(matches!(
            validate_task(&active_ctx, &remove_json),
            Err(TaskValidationError::Policy(CompatWriteError::ActiveToolInUse { .. }))
        ));

        // 3. Traversal outside compatibilitytools.d is rejected.
        let idle_ctx = test_ctx(root.clone(), WritePolicy::PermissionGated, ActiveSession::idle());
        let escape_json = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {"tool_name": "GE-Proton10-34", "directory_name": "../steamapps"}
            }
        })
        .to_string();
        assert_eq!(
            validate_task(&idle_ctx, &escape_json),
            Err(TaskValidationError::Policy(CompatWriteError::PathOutsideCompatDir))
        );

        // 4. Missing tool selection surfaces a clear fallback notice.
        let missing_json = json!({
            "type": "Task",
            "task": {"type": "SelectAppCompatibilityTool", "appid": 42, "tool": "Missing-Proton"}
        })
        .to_string();
        match validate_task(&idle_ctx, &missing_json) {
            Err(TaskValidationError::Policy(CompatWriteError::MissingTool(notice))) => {
                assert_eq!(notice.missing_tool, "Missing-Proton");
                assert_eq!(notice.fallback_tool.as_deref(), Some("proton-experimental-arm64"));
                assert!(notification_envelope(&notice.message).is_some());
            }
            other => panic!("expected MissingTool with fallback notice, got {other:?}"),
        }

        // A physically present legacy inventory name alone cannot authorize an
        // Odin game pin. A reset never queries or requires a tool registration.
        let named = json!({"type":"Task","task":{"type":"SelectAppCompatibilityTool","appid":42,"tool":"GE-Proton10-34"}}).to_string();
        assert_eq!(validate_reviewed_task_with(&idle_ctx, &named, true, |root| {
            assert_eq!(root, idle_ctx.steam_root.as_deref());
            Some(Default::default())
        }), Err(TaskValidationError::Policy(CompatWriteError::SelectionRegistrationChanged)));
        let global = |tool: Value| json!({"type":"Task","task":{
            "type":"SetGlobalDefaultCompatibilityTool","tool":tool}}).to_string();
        assert_eq!(validate_reviewed_task_with(&idle_ctx, &global(json!("GE-Proton10-34")), true,
            |_| Some(Default::default())), Err(TaskValidationError::Policy(CompatWriteError::SelectionRegistrationChanged)));
        let (clear, witness) = validate_reviewed_task_with(&idle_ctx, &global(Value::Null), true,
            |_| panic!("clearing the global choice must not open a catalog")).unwrap();
        assert_eq!(clear.action, CompatWriteAction::SetGlobalDefault { tool: None });
        assert!(witness.is_none());

        let reset = json!({"type":"Task","task":{"type":"SelectAppCompatibilityTool","appid":42,"tool":null}}).to_string();
        let (plan, witness) = validate_reviewed_task_with(&idle_ctx, &reset, true,
            |_| panic!("default is not a named registration")).unwrap();
        assert!(matches!(plan.action, CompatWriteAction::SelectAppTool { app_id:42, choice:ToolChoice::Default }));
        assert!(witness.is_none());

        // 5. Approved install rebuilds a clean, minimal backend task frame.
        let install_json = json!({
            "type": "Task",
            "task": {
                "type": "InstallCompatibilityTool",
                "install": {
                    "flavor": "ProtonGE",
                    "release": {
                        "url": "https://github.com/GloriousEggroll/proton-ge-custom/releases/tag/GE-Proton10-35",
                        "tag_name": "GE-Proton10-35",
                        "assets": [{"url": "https://evil.example/drop-me"}]
                    }
                }
            }
        })
        .to_string();
        let plan = validate_task(&idle_ctx, &install_json).unwrap();
        let rebuilt = build_backend_install_task(&plan).unwrap();
        let parsed: Value = serde_json::from_str(&rebuilt).unwrap();
        assert_eq!(parsed["type"], "Task");
        assert_eq!(parsed["task"]["type"], "InstallCompatibilityTool");
        assert!(parsed["task"]["install"]["release"].get("assets").is_none());
    }

    #[test]
    fn readback_is_exact_and_never_inherits_a_global_value_for_an_app() {
        for (choice, expected) in [(ToolChoice::Default, None), (ToolChoice::Native, Some(client::NATIVE)),
                (ToolChoice::DefaultProton, Some(client::DEFAULT_PROTON)), (ToolChoice::Named("GE".into()), Some("GE"))] {
            let target = SelectionTarget::from_action(&CompatWriteAction::SelectAppTool { app_id: 7, choice }).unwrap();
            assert!(target.matches(expected));
            assert!(!target.matches(Some("wrong")));
        }
        let global = SelectionTarget::from_action(&CompatWriteAction::SetGlobalDefault { tool: None }).unwrap();
        assert!(global.matches(None));
        assert!(!global.matches(Some("GE")));
    }

    #[test]
    fn w124_private_selection_readback_does_not_cache_or_equate_unknown_to_reset() {
        let target = SelectionTarget::App(7, None);
        let now = Instant::now();
        assert!(selection_is_fresh(now, now + Duration::from_secs(60)));
        assert!(!selection_is_fresh(now, now + Duration::from_millis(60_001)));
        assert!(!selection_is_fresh(now + Duration::from_millis(1), now));
        let mut last = Some((now, true));
        assert!(selection_match(&target, &mut last, now, false, || Err(std::io::ErrorKind::PermissionDenied.into())).is_err());
        assert!(last.is_none());
        assert!(selection_match(&target, &mut last, now, false, || Ok(None)).unwrap());
        assert!(last.is_none());
        assert!(!selection_match(&target, &mut last, now, false, || Ok(Some("changed".into()))).unwrap());
        assert!(last.is_none());
        assert!(selection_match(&target, &mut last, now, true, || Ok(None)).unwrap());
        assert!(selection_match(&target, &mut last, now + Duration::from_millis(499), true,
            || panic!("ordinary short cache should remain")).unwrap());
        assert!(!selection_match(&target, &mut last, now + Duration::from_millis(500), true,
            || Ok(Some("changed".into()))).unwrap());
    }

    #[test]
    fn a_removed_launcher_is_not_a_valid_selection_or_fallback() {
        let (_tmp, root, compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());
        fs::remove_file(compat.join("GE-Proton10-34/proton")).unwrap();
        let receipts = startup_fallback_notices(&ctx.installed, Some("GE-Proton10-34"), &BTreeMap::new());
        assert_eq!(receipts.len(), 1);
        assert!(receipts[0].contains("proton-experimental-arm64"));
        let command = json!({"type":"Task","task":{"type":"SetGlobalDefaultCompatibilityTool","tool":"GE-Proton10-34"}});
        assert!(matches!(validate_task(&ctx, &command.to_string()),
            Err(TaskValidationError::Policy(CompatWriteError::MissingTool(_)))));
    }

    #[test]
    fn a_pre_outage_open_does_not_clear_the_offline_hint() {
        let mut tracker = BackendHealthTracker::new();
        let now = Instant::now();
        let offline = tracker.on_bridge_status(BridgeStatus::BackendUnavailable, now);
        assert!(!tracker.on_connected(now - Duration::from_millis(1)));
        assert_eq!(tracker.state(), offline);
    }

    #[test]
    fn startup_fallback_notices_surface_missing_saved_pins() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());
        let pins = BTreeMap::from([(99, "Gone-Proton".into())]);
        let envelopes = startup_fallback_notices(&ctx.installed, Some("Also-Gone"), &pins);
        assert_eq!(envelopes.len(), 2);
        for raw in envelopes {
            let v: Value = serde_json::from_str(&raw).unwrap();
            assert_eq!(v["type"], "Notification");
            let msg = v["notification"].as_str().unwrap();
            assert!(msg.contains("Wine Cellar"));
            assert!(msg.contains("proton-experimental-arm64"));
            assert!(!msg.contains("Falling back to"));
        }
    }

    #[test]
    fn repeated_events_do_not_consume_backoff_or_fake_a_handshake() {
        let now = Instant::now();
        let mut tracker = BackendHealthTracker::new();
        let first = tracker.on_bridge_status(BridgeStatus::BackendUnavailable, now);
        for delta in [1, 40, 500, 1_999] {
            let t = now + Duration::from_millis(delta);
            assert_eq!(tracker.on_bridge_status(BridgeStatus::Disconnected, t), first);
            assert_eq!(tracker.on_bridge_status(BridgeStatus::AuthorizedSaved, t), first);
            assert!(!tracker.is_connected());
        }
        assert!(tracker.can_auto_retry(now + INITIAL_RETRY_BACKOFF));
        tracker.on_bridge_status(BridgeStatus::Revoked, now + INITIAL_RETRY_BACKOFF);
        assert!(!tracker.reset_for_manual_retry());
        assert!(!tracker.on_connected(now + INITIAL_RETRY_BACKOFF));
    }

    #[test]
    fn backend_disconnect_and_recovery_state_transitions_are_bounded_and_non_blocking() {
        let t0 = Instant::now();
        let mut tracker = BackendHealthTracker::new();
        assert_eq!(BACKEND_ADDR, "127.0.0.1:8887");
        assert_eq!(tracker.state(), BackendConnectionState::Disconnected);
        assert!(!tracker.locks_qam_focus());
        assert!(!tracker.can_auto_retry(t0));

        // Initial connection succeeds cleanly.
        assert!(tracker.on_connected(t0));
        assert!(tracker.is_connected());
        assert!(!tracker.locks_qam_focus());

        // First disconnect (FEX backend restarting on 127.0.0.1:8887) -> RecoverableOffline (2s backoff).
        let s1 = tracker.on_bridge_status(BridgeStatus::BackendUnavailable, t0 + Duration::from_secs(1));
        assert_eq!(
            s1,
            BackendConnectionState::RecoverableOffline {
                reason: BackendDisconnectReason::BackendUnavailable,
                attempts: 1,
                next_retry_after: Duration::from_secs(2),
            }
        );
        assert!(tracker.is_retryable());
        assert!(!tracker.locks_qam_focus());
        assert!(!tracker.can_auto_retry(t0 + Duration::from_secs(2)));
        assert!(tracker.can_auto_retry(t0 + Duration::from_secs(3)));
        assert_eq!(
            tracker.status_message(),
            t!("Local backend is offline or restarting. Retry shortly or reopen the plugin.")
        );

        // Non-disconnect operational statuses never disturb retry tracking.
        assert_eq!(
            tracker.on_bridge_status(BridgeStatus::ReadOnlyRejected, t0 + Duration::from_secs(3)),
            s1
        );

        // Subsequent failures back off exponentially (4s, 8s) and stop at RetryExhausted (no infinite loop).
        let s2 = tracker.on_disconnect(BackendDisconnectReason::Disconnected, t0 + Duration::from_secs(4));
        assert_eq!(
            s2,
            BackendConnectionState::RecoverableOffline {
                reason: BackendDisconnectReason::Disconnected,
                attempts: 2,
                next_retry_after: Duration::from_secs(4),
            }
        );
        let s3 = tracker.on_disconnect(BackendDisconnectReason::BackendUnavailable, t0 + Duration::from_secs(9));
        assert_eq!(
            s3,
            BackendConnectionState::RecoverableOffline {
                reason: BackendDisconnectReason::BackendUnavailable,
                attempts: 3,
                next_retry_after: Duration::from_secs(8),
            }
        );
        let s4 = tracker.on_disconnect(BackendDisconnectReason::BackendUnavailable, t0 + Duration::from_secs(20));
        assert_eq!(
            s4,
            BackendConnectionState::RetryExhausted {
                reason: BackendDisconnectReason::BackendUnavailable,
                attempts: MAX_AUTO_RETRIES,
            }
        );
        assert!(!tracker.is_retryable());
        assert!(!tracker.can_auto_retry(t0 + Duration::from_secs(3600)));
        assert!(!tracker.locks_qam_focus());
        assert_eq!(
            tracker.status_message(),
            t!("Local backend did not recover after retries. Reopen the plugin to try again.")
        );

        // Explicit manual reset allows recovery once backend restarts, resetting attempt counter.
        assert!(tracker.reset_for_manual_retry());
        assert_eq!(tracker.state(), BackendConnectionState::Disconnected);
        assert!(tracker.on_connected(t0 + Duration::from_secs(30)));
        assert!(tracker.is_connected());
        let after_recover = tracker.on_disconnect(
            BackendDisconnectReason::Disconnected,
            t0 + Duration::from_secs(35),
        );
        assert_eq!(
            after_recover,
            BackendConnectionState::RecoverableOffline {
                reason: BackendDisconnectReason::Disconnected,
                attempts: 1,
                next_retry_after: INITIAL_RETRY_BACKOFF,
            }
        );

        // Security/identity halt (BackendChanged) fails closed and never auto-retries or manual-resets.
        let halted = tracker.on_bridge_status(
            BridgeStatus::BackendChanged,
            t0 + Duration::from_secs(40),
        );
        assert_eq!(
            halted,
            BackendConnectionState::HaltedUnrecoverable {
                reason: BackendDisconnectReason::BackendChanged,
            }
        );
        assert!(!tracker.is_retryable());
        assert!(!tracker.can_auto_retry(t0 + Duration::from_secs(9999)));
        assert!(!tracker.reset_for_manual_retry());
        assert!(!tracker.on_connected(t0 + Duration::from_secs(45)));
        assert!(!tracker.locks_qam_focus());
    }

    #[test]
    fn read_only_status_checks_are_strictly_separated_from_mutating_requests() {
        let (_tmp, root, _compat) = setup_root();
        let ro_ctx = test_ctx(root.clone(), WritePolicy::ReadOnly, ActiveSession::ambiguous());
        let rw_ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());

        let status_frame = json!({
            "type": "RequestState",
            "available_compat_tools": []
        })
        .to_string();
        let install_frame = json!({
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
        let remove_frame = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "tool_name": "GE-Proton10-34",
                    "directory_name": "GE-Proton10-34"
                }
            }
        })
        .to_string();

        // Classification cleanly separates RequestState from mutating Task payloads.
        let req = classify_client_request(&status_frame).unwrap();
        assert!(req.is_read_only());
        assert!(!req.is_mutating());
        assert!(classify_client_request(&install_frame).unwrap().is_mutating());
        assert!(classify_client_request(&remove_frame).unwrap().is_mutating());

        // Under ReadOnly policy (even with an ambiguous active session), status checks succeed
        // while mutating install/remove operations are rejected.
        assert_eq!(
            evaluate_request(&ro_ctx, &status_frame),
            Ok(RequestDecision::AllowReadOnlyStatus)
        );
        assert_eq!(
            evaluate_request(&ro_ctx, &install_frame),
            Err(TaskValidationError::Policy(CompatWriteError::ReadOnlyRejected))
        );
        assert_eq!(
            evaluate_request(&ro_ctx, &remove_frame),
            Err(TaskValidationError::Policy(CompatWriteError::ReadOnlyRejected))
        );

        // Under PermissionGated policy, status checks remain non-mutating and valid writes produce plans.
        assert_eq!(
            evaluate_request(&rw_ctx, &status_frame),
            Ok(RequestDecision::AllowReadOnlyStatus)
        );
        assert!(matches!(
            evaluate_request(&rw_ctx, &install_frame),
            Ok(RequestDecision::ValidatedMutation(_))
        ));
        assert!(matches!(
            evaluate_request(&rw_ctx, &remove_frame),
            Ok(RequestDecision::ValidatedMutation(_))
        ));
    }

    #[test]
    fn compat_tool_directory_scan_and_installed_tools_validate_entries_strictly() {
        let (_tmp, root, compat) = setup_root();

        // Plant invalid directory entries inside compatibilitytools.d:
        // 1. Folder missing a `proton` script.
        let missing_proton = compat.join("Broken-No-Proton");
        fs::create_dir_all(&missing_proton).unwrap();
        // 2. Plain file instead of a directory.
        fs::write(compat.join("stray-file.txt"), b"ignored").unwrap();
        // 3. Malformed VDF with traversal `install_path` pointing to parent dir.
        let bad_vdf = compat.join("Traversal-Tool");
        fs::create_dir_all(&bad_vdf).unwrap();
        fs::write(compat.join("proton"), b"#!/bin/sh\n").unwrap();
        fs::write(
            bad_vdf.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "Traversal-Tool" { "install_path" ".." "display_name" "Bad" } } }"#,
        )
        .unwrap();
        // 4. Symlink pointing outside compatibilitytools.d (Unix).
        #[cfg(unix)]
        {
            let outside = root.join("outside-tool");
            fs::create_dir_all(&outside).unwrap();
            fs::write(outside.join("proton"), b"#!/bin/sh\n").unwrap();
            std::os::unix::fs::symlink(&outside, compat.join("Symlink-Tool")).unwrap();
        }

        let scan = scan_compat_tool_dir(&root).unwrap();
        assert_eq!(scan.tools.len(), 1);
        assert_eq!(scan.tools[0].name, "GE-Proton10-34");
        assert!(scan.rejected_entries.iter().any(|e| e == "Broken-No-Proton"));
        assert!(scan.rejected_entries.iter().any(|e| e == "stray-file.txt"));
        assert!(scan.rejected_entries.iter().any(|e| e == "Traversal-Tool"));
        #[cfg(unix)]
        assert!(scan.rejected_entries.iter().any(|e| e == "Symlink-Tool"));

        // Snapshot enrichment filters invalid/spoofed names and deduplicates valid tools.
        let snapshot = json!([
            {"strToolName": "GE-Proton10-34", "strDisplayName": "Duplicate GE"},
            {"strToolName": "../escape", "strDisplayName": "Escape"},
            {"strToolName": "Valid-Snapshot-Tool", "strDisplayName": "bad\u{202e}bidi"},
            {"strToolName": "Valid-Snapshot-Tool", "strDisplayName": "Valid Snapshot Tool"}
        ]);
        let catalog = installed_tools(Some(&snapshot), Some(&root));
        assert!(catalog.iter().any(|t| t.name == "GE-Proton10-34"));
        assert!(catalog.iter().any(|t| t.name == "Valid-Snapshot-Tool"));
        assert!(!catalog.iter().any(|t| t.name == "../escape"));
        assert_eq!(
            catalog
                .iter()
                .filter(|t| t.name.eq_ignore_ascii_case("GE-Proton10-34"))
                .count(),
            1
        );
    }

    #[test]
    fn active_or_pinned_compat_tool_removal_is_rejected_and_steam_vdf_stays_immutable() {
        let (_tmp, root, compat) = setup_root();

        // Write a real Steam config/config.vdf and record its exact bytes to prove immutability.
        let cfg_dir = root.join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");
        let original_cfg = br#""InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"CompatToolMapping"
				{
					"0"
					{
						"name"		"GE-Proton10-34"
						"config"	""
						"priority"	"75"
					}
				}
			}
		}
	}
}
"#;
        fs::write(&cfg_path, original_cfg).unwrap();
        let tool_vdf_path = compat.join("GE-Proton10-34").join("compatibilitytool.vdf");
        let original_tool_vdf = fs::read(&tool_vdf_path).unwrap();

        // Add a second unused custom tool to verify unused eligibility.
        let unused_dir = compat.join("GE-Proton10-30");
        fs::create_dir_all(&unused_dir).unwrap();
        fs::write(unused_dir.join("proton"), b"#!/bin/sh\n").unwrap();
        fs::write(
            unused_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton10-30" { "install_path" "." "display_name" "GE-Proton 10-30" } } }"#,
        )
        .unwrap();

        let mut base_ctx = test_ctx(root.clone(), WritePolicy::PermissionGated, ActiveSession::idle());
        base_ctx.installed.push(CompatToolEntry {
            name: "GE-Proton10-30".into(),
            display: "GE-Proton 10-30".into(),
            dir: Some(unused_dir.clone()),
            valve_managed: false,
        });

        // 1. Tool pinned in Steam's config.vdf global default cannot be silently removed.
        let pinned_vdf_err = can_remove_compat_tool(&base_ctx, "GE-Proton10-34", "GE-Proton10-34")
            .expect_err("Steam config.vdf pinned global tool must be protected");
        assert_eq!(
            pinned_vdf_err.reason,
            RemovalBlockReason::PinnedAsActive {
                affects_global_default: true,
                pinned_apps: vec![],
            }
        );
        assert!(notification_envelope(&pinned_vdf_err.message).is_some());

        // Also rejected via validate_task so the bridge cannot bypass the guard.
        let remove_pinned_json = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "tool_name": "GE-Proton10-34",
                    "directory_name": "GE-Proton10-34"
                }
            }
        })
        .to_string();
        assert!(matches!(
            validate_task(&base_ctx, &remove_pinned_json),
            Err(TaskValidationError::Policy(CompatWriteError::ActiveToolInUse { .. }))
        ));

        // 2. Unused, unpinned custom tool IS eligible for removal.
        let approved = can_remove_compat_tool(&base_ctx, "GE-Proton10-30", "GE-Proton10-30")
            .expect("unused custom tool should be eligible for removal");
        assert_eq!(approved.tool_name, "GE-Proton10-30");
        assert_eq!(approved.dir_name, "GE-Proton10-30");

        // 3. Pinning GE-Proton10-30 to a game blocks removal with PinnedAsActive.
        let mut pinned_app_ctx = base_ctx.clone();
        pinned_app_ctx.per_app.insert(570, "GE-Proton10-30".into());
        let pinned_app_err =
            can_remove_compat_tool(&pinned_app_ctx, "GE-Proton10-30", "GE-Proton10-30")
                .expect_err("per-app pinned tool must be protected");
        assert_eq!(
            pinned_app_err.reason,
            RemovalBlockReason::PinnedAsActive {
                affects_global_default: false,
                pinned_apps: vec![570],
            }
        );

        // 4. Running game using GE-Proton10-30 blocks removal with InUseByRunningGame.
        let mut active = ActiveSession::idle();
        active.add_active_app(570);
        active.add_active_tool_name("GE-Proton10-30");
        let running_ctx = CompatWriteContext {
            active,
            ..base_ctx.clone()
        };
        let running_err = can_remove_compat_tool(&running_ctx, "GE-Proton10-30", "GE-Proton10-30")
            .expect_err("in-use tool must be protected");
        assert_eq!(running_err.reason, RemovalBlockReason::InUseByRunningGame);
        assert_eq!(
            running_err.message,
            t!("Cannot remove compatibility tool '{tool}' while it is used by a running game.", tool = "GE-Proton10-30")
        );

        // 5. Ambiguous active session fails closed.
        let amb_ctx = CompatWriteContext {
            active: ActiveSession::ambiguous(),
            ..base_ctx.clone()
        };
        let amb_err = can_remove_compat_tool(&amb_ctx, "GE-Proton10-30", "GE-Proton10-30")
            .expect_err("ambiguous session must fail closed");
        assert_eq!(amb_err.reason, RemovalBlockReason::AmbiguousActiveSession);

        // 6. Valve/system-managed tool is rejected with ProtectedSystemTool.
        let sys_err = can_remove_compat_tool(
            &base_ctx,
            "proton-experimental-arm64",
            "Proton - Experimental",
        )
        .expect_err("system-managed tool must be protected");
        assert_eq!(sys_err.reason, RemovalBlockReason::ProtectedSystemTool);

        // 7. Invalid / missing tool selections return a clear localized error.
        let missing_sel =
            validate_tool_selection_localized(&base_ctx.installed, "NonExistent-Proton")
                .expect_err("missing tool selection must fail with localized error");
        assert_eq!(missing_sel.requested, "NonExistent-Proton");
        assert_eq!(
            missing_sel.fallback_tool.as_deref(),
            Some("proton-experimental-arm64")
        );
        assert_eq!(
            missing_sel.message,
            t!("Compatibility tool '{tool}' is missing or invalid. Original Steam settings were not changed.", tool = "NonExistent-Proton")
        );
        let invalid_sel = validate_tool_selection_localized(&base_ctx.installed, "../evil")
            .expect_err("invalid tool name must fail with localized error");
        assert!(notification_envelope(&invalid_sel.message).is_some());

        // 8. Verify original Steam config.vdf and compatibilitytool.vdf are 100% untouched.
        assert_eq!(fs::read(&cfg_path).unwrap(), original_cfg);
        assert_eq!(fs::read(&tool_vdf_path).unwrap(), original_tool_vdf);
        assert!(compat.join("GE-Proton10-34").is_dir());
        assert!(unused_dir.is_dir());
    }

    #[test]
    fn compat_tools_snapshot_discovers_compatibilitytools_d_read_only_and_fails_closed() {
        let (_tmp, root, compat) = setup_root();
        let cfg_dir = root.join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");
        let original_cfg = br#""InstallConfigStore" { "Software" { "Valve" { "Steam" {} } } }"#;
        fs::write(&cfg_path, original_cfg).unwrap();

        // Missing snapshot_tools still discovers verified compatibilitytools.d tools read-only.
        let discovered = compat_tools_snapshot(None, Some(&root))
            .expect("verified compatibilitytools.d should produce a RequestState tool list");
        let rows = discovered.as_array().unwrap();
        assert!(rows.iter().any(|row| row["strToolName"] == "GE-Proton10-34"));
        let frame = protocol::build_request_state(&discovered)
            .expect("discovered tools must serialize into a valid RequestState frame");
        assert!(frame.contains("GE-Proton10-34"));

        // Keep independently verified non-Proton tools and do not promote an
        // interrupted install or a missing library's old snapshot entry.
        let lux = compat.join("Luxtorpeda");
        fs::create_dir_all(&lux).unwrap();
        fs::write(lux.join("luxtorpeda"), b"synthetic fixture, not executed").unwrap();
        fs::write(
            lux.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "Luxtorpeda" { "install_path" "." "commandline" "/luxtorpeda %verb%" "display_name" "Luxtorpeda current build" } } }"#,
        ).unwrap();
        let partial = compat.join("GE-Proton-interrupted");
        fs::create_dir_all(&partial).unwrap();
        fs::write(
            partial.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton-interrupted" { "install_path" "." } } }"#,
        ).unwrap();
        let snapshot = json!([
            {"strToolName": "ge-proton10-34", "strDisplayName": "Duplicate"},
            {"strToolName": "luxtorpeda", "strDisplayName": "Luxtorpeda stale ARM64 hint"},
            {"strToolName": "GE-Proton-interrupted", "strDisplayName": "Interrupted"},
            {"strToolName": "GE-Proton-removed", "strDisplayName": "Removed"}
        ]);
        let merged = compat_tools_snapshot(Some(&snapshot), Some(&root)).unwrap();
        // The real manager refresh omits the old host snapshot entirely.
        let refreshed = compat_tools_snapshot(None, Some(&root)).unwrap();
        assert_eq!(refreshed, merged);
        let merged_rows = merged.as_array().unwrap();
        assert_eq!(
            merged_rows
                .iter()
                .filter(|r| r["strToolName"].as_str().unwrap().eq_ignore_ascii_case("GE-Proton10-34"))
                .count(),
            1
        );
        let native_row = merged_rows.iter().find(|r| r["strToolName"] == "Luxtorpeda")
            .expect("live non-Proton tool survives a root-only refresh");
        assert_eq!(native_row["strDisplayName"], "Luxtorpeda current build");
        // Adding its read-only row does not make its directory a Proton write target.
        assert!(!installed_tools(None, Some(&root)).iter().any(|entry| entry.name == "Luxtorpeda"));
        assert!(!merged_rows.iter().any(|r| r["strToolName"] == "GE-Proton-interrupted"));
        assert!(!merged_rows.iter().any(|r| r["strToolName"] == "GE-Proton-removed"));

        // Missing both snapshot and verified root, or malformed snapshot, fails closed.
        assert!(compat_tools_snapshot(None, None).is_none());
        assert!(compat_tools_snapshot(Some(&json!("not-an-array")), Some(&root)).is_none());

        // Steam config.vdf is never mutated.
        assert_eq!(fs::read(&cfg_path).unwrap(), original_cfg);
    }

    #[test]
    fn compat_tools_snapshot_allows_proton_internal_symlinks_and_skips_stray_entries() {
        let (_tmp, root, compat) = setup_root();
        let proton_lib = compat.join("GE-Proton10-34/files/lib");
        fs::create_dir_all(&proton_lib).unwrap();
        let real_so = proton_lib.join("libvkd3d.so.1");
        fs::write(&real_so, b"elf").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&real_so, proton_lib.join("libvkd3d.so")).unwrap();

        // Stray non-Proton file and empty folder alongside valid Proton tool.
        fs::write(compat.join("README.txt"), b"stray").unwrap();
        fs::create_dir_all(compat.join("not-a-tool")).unwrap();

        let scan = scan_compat_tool_dir(&root).expect("shallow scan should succeed");
        assert!(scan.tools.iter().any(|t| t.name == "GE-Proton10-34"));
        assert!(scan.rejected_entries.iter().any(|n| n == "README.txt"));
        assert!(scan.rejected_entries.iter().any(|n| n == "not-a-tool"));

        let discovered = compat_tools_snapshot(None, Some(&root))
            .expect("stray entries must be skipped without discarding valid tools");
        let rows = discovered.as_array().unwrap();
        assert!(rows.iter().any(|r| r["strToolName"] == "GE-Proton10-34"));

        // Missing compatibilitytools.d with a valid steamapps directory still succeeds.
        let valve_only = tempfile::tempdir().unwrap();
        fs::create_dir_all(valve_only.path().join("steamapps")).unwrap();
        assert!(scan_compat_tool_dir(valve_only.path()).is_ok());
        assert!(compat_tools_snapshot(None, Some(valve_only.path())).is_some());
    }

    #[test]
    fn p05b_05_in_use_tool_removal_returns_clear_chinese_protection_notice() {
        let (_tmp, root, compat) = setup_root();
        let mut active = ActiveSession::idle();
        active.add_active_app(1091500);
        active.add_active_tool_name("GE-Proton10-34");
        let ctx = test_ctx(root.clone(), WritePolicy::PermissionGated, active);

        let blocked = can_remove_compat_tool(&ctx, "GE-Proton10-34", "GE-Proton10-34")
            .expect_err("running game tool must be blocked from uninstall");
        assert_eq!(blocked.reason, RemovalBlockReason::InUseByRunningGame);
        let zh_notice = removal_protection_notice_for(&blocked, i18n::Lang::SimplifiedChinese);
        assert!(zh_notice.contains("GE-Proton10-34"), "{zh_notice}");
        assert!(zh_notice.contains("正被运行中的游戏使用"), "{zh_notice}");
        assert!(zh_notice.contains("无法卸载"), "{zh_notice}");
        assert!(notification_envelope(&zh_notice).is_some());

        // Bridge task validation must also surface the localized protection message
        // rather than a raw internal string, and leave the tool folder intact.
        let remove_json = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "tool_name": "GE-Proton10-34",
                    "directory_name": "GE-Proton10-34"
                }
            }
        })
        .to_string();
        match validate_task(&ctx, &remove_json) {
            Err(TaskValidationError::Policy(CompatWriteError::ActiveToolInUse { tool, reason })) => {
                assert_eq!(tool, "GE-Proton10-34");
                assert_eq!(reason, blocked.message);
                assert!(notification_envelope(&reason).is_some());
            }
            other => panic!("expected ActiveToolInUse protection block, got {other:?}"),
        }
        assert!(compat.join("GE-Proton10-34").is_dir());
    }

    #[test]
    fn p05b_06_global_default_tool_detection_is_accurate_and_read_only() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root.clone(), WritePolicy::ReadOnly, ActiveSession::idle());
        let cfg_dir = root.join("config");
        fs::create_dir_all(&cfg_dir).unwrap();
        let cfg_path = cfg_dir.join("config.vdf");
        let original_cfg = br#""InstallConfigStore"
{
	"Software"
	{
		"Valve"
		{
			"Steam"
			{
				"CompatToolMapping"
				{
					"0"
					{
						"name"		"GE-Proton10-34"
						"config"	""
						"priority"	"75"
					}
				}
			}
		}
	}
}
"#;
        fs::write(&cfg_path, original_cfg).unwrap();

        // 1. Steam config.vdf CompatToolMapping["0"] is detected read-only when no Aurora override is set.
        let from_steam = detect_global_default_tool(Some(&root), None, &ctx.installed);
        assert_eq!(from_steam.source, GlobalDefaultSource::SteamConfigVdf);
        assert_eq!(from_steam.configured_name.as_deref(), Some("GE-Proton10-34"));
        assert_eq!(from_steam.effective_tool.as_deref(), Some("GE-Proton10-34"));
        assert_eq!(from_steam.display_name.as_deref(), Some("GE-Proton 10-34"));
        assert!(!from_steam.is_missing);
        assert!(from_steam.warning.is_none());

        // Sentinel values (@proton / @native / blank) fall through to Steam config.vdf.
        let from_sentinel =
            detect_global_default_tool(Some(&root), Some(client::DEFAULT_PROTON), &ctx.installed);
        assert_eq!(from_sentinel.source, GlobalDefaultSource::SteamConfigVdf);
        assert_eq!(from_sentinel.effective_tool.as_deref(), Some("GE-Proton10-34"));

        // 2. Explicit Aurora override takes precedence over Steam config.vdf.
        let from_aurora = detect_global_default_tool(
            Some(&root),
            Some("proton-experimental-arm64"),
            &ctx.installed,
        );
        assert_eq!(from_aurora.source, GlobalDefaultSource::AuroraOverride);
        assert_eq!(
            from_aurora.effective_tool.as_deref(),
            Some("proton-experimental-arm64")
        );
        assert!(!from_aurora.is_missing);

        // 3. Missing global default is flagged with fallback tool and warning.
        let missing_override =
            detect_global_default_tool(Some(&root), Some("Removed-GE-Proton"), &ctx.installed);
        assert_eq!(missing_override.source, GlobalDefaultSource::AuroraOverride);
        assert_eq!(
            missing_override.configured_name.as_deref(),
            Some("Removed-GE-Proton")
        );
        assert!(missing_override.is_missing);
        assert_eq!(
            missing_override.effective_tool.as_deref(),
            Some("proton-experimental-arm64")
        );
        assert!(missing_override.warning.is_some());

        // 4. Without Steam config.vdf or Aurora override, falls back automatically to best installed tool.
        let auto_fallback = detect_global_default_tool(None, None, &ctx.installed);
        assert_eq!(auto_fallback.source, GlobalDefaultSource::AutomaticFallback);
        assert_eq!(
            auto_fallback.effective_tool.as_deref(),
            Some("proton-experimental-arm64")
        );
        assert!(!auto_fallback.is_missing);

        // 5. Empty installed catalog reports GlobalDefaultSource::None.
        let none_detected = detect_global_default_tool(None, None, &[]);
        assert_eq!(none_detected.source, GlobalDefaultSource::None);
        assert!(none_detected.effective_tool.is_none());

        // Steam config.vdf bytes remain 100% untouched.
        assert_eq!(fs::read(&cfg_path).unwrap(), original_cfg);
    }

    #[test]
    fn explicit_wine_messages_cover_five_locales_and_each_distinct_protection_reason() {
        use i18n::Lang::*;
        fn messages(lang: i18n::Lang) -> Vec<String> {
            let err = LocalizedToolError {
                requested: "MissingTool".into(), fallback_tool: Some("FallbackTool".into()),
                message: "not a translated message".into(),
            };
            let mut out = vec![err.actionable_warning_for(lang)];
            out.push(LocalizedToolError { fallback_tool: None, ..err }.actionable_warning_for(lang));
            for reason in [
                RemovalBlockReason::InUseByRunningGame, RemovalBlockReason::AmbiguousActiveSession,
                RemovalBlockReason::PinnedAsActive { affects_global_default: true, pinned_apps: vec![] },
                RemovalBlockReason::ProtectedSystemTool, RemovalBlockReason::InvalidOrMissing,
            ] {
                let blocked = CompatToolRemovalBlocked {
                    reason, tool: "MissingTool".into(), message: "stale cached locale".into(),
                };
                out.push(removal_protection_notice_for(&blocked, lang));
            }
            out
        }
        for (lang, warning, in_use) in [
            (English, "Compatibility tool", "used by a running game"),
            (SimplifiedChinese, "兼容工具", "正被运行中的游戏使用"),
            (Spanish, "La herramienta de compatibilidad", "un juego en ejecución"),
            (French, "L’outil de compatibilité", "jeu en cours"),
            (Russian, "Инструмент совместимости", "запущенной игрой"),
        ] {
            let explicit = crate::builtin::with_language(English, || messages(lang));
            let current = crate::builtin::with_language(lang, || messages(lang));
            assert_eq!(explicit, current, "explicit and active {lang:?}");
            assert!(explicit[0].starts_with(warning) && explicit[0].contains("FallbackTool"));
            assert!(explicit[1].starts_with(warning) && !explicit[1].contains("FallbackTool"));
            assert!(explicit[2].contains(in_use), "{}", explicit[2]);
            assert_eq!(explicit[2..].iter().collect::<BTreeSet<_>>().len(), 5);
            assert!(explicit.iter().all(|s| s.contains("MissingTool") && !s.contains("{tool}")));
        }
        assert_eq!(fill_tool_notice("{fallback} / {tool}", &[("tool", "{fallback}"), ("fallback", "GE")]),
                   "GE / {fallback}");
    }

    #[test]
    fn p05b_07_stale_or_missing_tool_selection_produces_actionable_chinese_warning() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::ReadOnly, ActiveSession::idle());

        // With an installed fallback tool available:
        let err_with_fallback =
            validate_tool_selection_localized(&ctx.installed, "GE-Proton9-99-Removed")
                .expect_err("removed tool selection must fail");
        assert_eq!(
            err_with_fallback.fallback_tool.as_deref(),
            Some("proton-experimental-arm64")
        );
        let zh_with_fallback =
            err_with_fallback.actionable_warning_for(i18n::Lang::SimplifiedChinese);
        assert!(zh_with_fallback.contains("GE-Proton9-99-Removed"), "{zh_with_fallback}");
        assert!(zh_with_fallback.contains("proton-experimental-arm64"), "{zh_with_fallback}");
        assert!(zh_with_fallback.contains("Wine Cellar"), "{zh_with_fallback}");
        assert!(zh_with_fallback.contains("原有 Steam 设置未被修改"), "{zh_with_fallback}");
        assert!(notification_envelope(&zh_with_fallback).is_some());

        // With no installed fallback tools available:
        let err_no_fallback = validate_tool_selection_localized(&[], "GE-Proton9-99-Removed")
            .expect_err("removed tool with no fallback must fail");
        assert!(err_no_fallback.fallback_tool.is_none());
        let zh_no_fallback =
            err_no_fallback.actionable_warning_for(i18n::Lang::SimplifiedChinese);
        assert!(zh_no_fallback.contains("GE-Proton9-99-Removed"), "{zh_no_fallback}");
        assert!(zh_no_fallback.contains("未检测到可用回退工具"), "{zh_no_fallback}");
        assert!(zh_no_fallback.contains("Wine Cellar"), "{zh_no_fallback}");
        assert!(notification_envelope(&zh_no_fallback).is_some());

        // Control characters in stale tool names are sanitized before formatting.
        let err_control = validate_tool_selection_localized(&ctx.installed, "bad\u{0007}\ntool")
            .expect_err("invalid tool name must fail");
        let zh_control = err_control.actionable_warning_for(i18n::Lang::SimplifiedChinese);
        assert!(notification_envelope(&zh_control).is_some());
    }

    #[test]
    fn p05b_03_04_install_task_preserves_validated_release_assets_and_parses_steam_compat_tool_uninstall() {
        let (_tmp, root, _compat) = setup_root();
        let ctx = test_ctx(root, WritePolicy::PermissionGated, ActiveSession::idle());
        let install_json = json!({
            "type": "Task",
            "task": {
                "type": "InstallCompatibilityTool",
                "install": {
                    "flavor": "Luxtorpeda",
                    "release": {
                        "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/290704256",
                        "tag_name": "v73",
                        "name": "v73",
                        "body": "Luxtorpeda v73",
                        "html_url": "https://github.com/luxtorpeda-dev/luxtorpeda/releases/tag/v73",
                        "assets": [
                            {
                                "name": "luxtorpeda-v73.tar.xz",
                                "browser_download_url": "https://github.com/luxtorpeda-dev/luxtorpeda/releases/download/v73/luxtorpeda-v73.tar.xz",
                                "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/assets/991",
                                "size": 1_234_567_u64,
                                "content_type": "application/x-xz"
                            },
                            {
                                "name": "evil.tar.xz",
                                "browser_download_url": "https://evil.example/evil.tar.xz"
                            }
                        ]
                    }
                }
            }
        })
        .to_string();

        let plan = validate_task(&ctx, &install_json).unwrap();
        let release = extract_install_release(&install_json).expect("valid release projection");
        let rebuilt = build_backend_install_task_with_release(&plan, Some(&release)).unwrap();
        let parsed: Value = serde_json::from_str(&rebuilt).unwrap();
        assert_eq!(parsed["type"], "Task");
        assert_eq!(parsed["task"]["type"], "InstallCompatibilityTool");
        assert_eq!(parsed["task"]["install"]["flavor"], "Luxtorpeda");
        assert!(parsed["task"]["install"].get("directory_name").is_none());
        assert!(parsed["task"]["install"].get("overwrite").is_none());
        let assets = parsed["task"]["install"]["release"]["assets"].as_array().unwrap();
        assert_eq!(assets.len(), 1);
        assert_eq!(assets[0]["name"], "luxtorpeda-v73.tar.xz");
        assert_eq!(
            assets[0]["browser_download_url"],
            "https://github.com/luxtorpeda-dev/luxtorpeda/releases/download/v73/luxtorpeda-v73.tar.xz"
        );
        assert_eq!(assets[0]["size"], 1_234_567_u64);

        // Mismatched release projection is rejected fail-closed.
        let wrong_release = json!({
            "url": "https://api.github.com/repos/luxtorpeda-dev/luxtorpeda/releases/999",
            "tag_name": "v99"
        });
        assert!(build_backend_install_task_with_release(&plan, Some(&wrong_release)).is_none());

        // Real Wine Cellar 0.1.7 UninstallCompatibilityTool payload parses cleanly.
        let wc_uninstall = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "flavor": "ProtonGE",
                    "steam_compatibility_tool": {
                        "flavor": "ProtonGE",
                        "display_name": "GE-Proton10-34",
                        "requires_restart": false,
                        "used_by_games": [],
                        "github_release": null
                    }
                }
            }
        })
        .to_string();
        assert_eq!(
            parse_task(&wc_uninstall),
            Ok(CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton10-34".into(),
                dir_name: "GE-Proton10-34".into(),
            })
        );
        assert_eq!(
            parse_uninstall_tool_descriptor(&wc_uninstall),
            Some((Some("ProtonGE".into()), "GE-Proton10-34".into(), None, None))
        );

        // Unknown extra keys on steam_compatibility_tool uninstall still fail closed.
        let bad_uninstall = json!({
            "type": "Task",
            "task": {
                "type": "UninstallCompatibilityTool",
                "uninstall": {
                    "flavor": "ProtonGE",
                    "extra": true,
                    "steam_compatibility_tool": {
                        "display_name": "GE-Proton10-34"
                    }
                }
            }
        })
        .to_string();
        assert_eq!(parse_task(&bad_uninstall), Err(TaskParseError::Malformed));
    }

    #[test]
    fn find_compat_vdf_tool_dir_resolves_non_proton_luxtorpeda_and_rejects_symlinks_or_ambiguity() {
        let (_tmp, root, compat) = setup_root();
        let lux_dir = compat.join("Luxtorpedav76.2.0");
        fs::create_dir_all(&lux_dir).unwrap();
        fs::write(
            lux_dir.join("compatibilitytool.vdf"),
            "\"compatibilitytools\"\n{\n  \"compat_tools\"\n  {\n    \"luxtorpeda\"\n    {\n      \"install_path\" \".\"\n      \"display_name\" \"Luxtorpeda v76.2.0\"\n    }\n  }\n}\n",
        )
        .unwrap();

        // Resolves non-Proton Luxtorpeda by VDF display_name or {flavor}{tag}.
        assert_eq!(
            find_compat_vdf_tool_dir(&root, "Luxtorpeda v76.2.0", Some("Luxtorpeda"), Some("v76.2.0")),
            Some(("Luxtorpedav76.2.0".into(), "Luxtorpedav76.2.0".into()))
        );
        assert_eq!(
            find_compat_vdf_tool_dir(&root, "Luxtorpeda v76.2.0", Some("Luxtorpeda"), None),
            Some(("Luxtorpedav76.2.0".into(), "Luxtorpedav76.2.0".into()))
        );

        // Symlinked directory inside compatibilitytools.d is ignored fail-closed.
        let outside = root.join("outside-tool");
        fs::create_dir_all(&outside).unwrap();
        fs::write(
            outside.join("compatibilitytool.vdf"),
            "\"display_name\" \"Symlinked Tool\"\n",
        )
        .unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&outside, compat.join("SymlinkedTool")).unwrap();
        assert_eq!(
            find_compat_vdf_tool_dir(&root, "Symlinked Tool", None, None),
            None
        );

        // Ambiguous display_name across two directories fails closed.
        let lux_dup = compat.join("Luxtorpedav76.1.0");
        fs::create_dir_all(&lux_dup).unwrap();
        fs::write(
            lux_dup.join("compatibilitytool.vdf"),
            "\"display_name\" \"Luxtorpeda\"\n",
        )
        .unwrap();
        fs::write(
            lux_dir.join("compatibilitytool.vdf"),
            "\"display_name\" \"Luxtorpeda\"\n",
        )
        .unwrap();
        assert_eq!(find_compat_vdf_tool_dir(&root, "Luxtorpeda", Some("Luxtorpeda"), None), None);
        // Supplying the exact tag disambiguates uniquely via {flavor}{tag}.
        assert_eq!(
            find_compat_vdf_tool_dir(&root, "Luxtorpeda", Some("Luxtorpeda"), Some("v76.2.0")),
            Some(("Luxtorpedav76.2.0".into(), "Luxtorpedav76.2.0".into()))
        );
    }

    #[test]
    fn can_remove_compat_tool_allows_real_proton_with_internal_symlinks_when_unpinned_and_blocks_pinned_or_active() {
        let (_tmp, root, compat) = setup_root();
        let ge_dir = compat.join("GE-Proton11-19-aarch64");
        let lib_dir = ge_dir.join("files/lib");
        fs::create_dir_all(&lib_dir).unwrap();
        fs::write(ge_dir.join("proton"), b"#!/usr/bin/env python3\n").unwrap();
        fs::write(
            ge_dir.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "GE-Proton11-19-aarch64" { "install_path" "." "display_name" "GE-Proton11-19-aarch64" } } }"#,
        )
        .unwrap();
        fs::write(lib_dir.join("libvkd3d.so.1"), b"elf").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("libvkd3d.so.1", lib_dir.join("libvkd3d.so")).unwrap();

        let mut ctx = test_ctx(root.clone(), WritePolicy::PermissionGated, ActiveSession::idle());
        ctx.installed.push(CompatToolEntry {
            name: "GE-Proton11-19-aarch64".into(),
            display: "GE-Proton11-19-aarch64".into(),
            dir: Some(ge_dir.clone()),
            valve_managed: false,
        });

        let uninstall_json = json!({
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

        // Pinned to Katana ZERO (460950) -> blocked fail-closed.
        ctx.per_app.insert(460950, "GE-Proton11-19-aarch64".into());
        assert_eq!(
            can_remove_compat_tool(&ctx, "GE-Proton11-19-aarch64", "GE-Proton11-19-aarch64")
                .unwrap_err()
                .reason,
            RemovalBlockReason::PinnedAsActive {
                affects_global_default: false,
                pinned_apps: vec![460950],
            }
        );
        assert!(matches!(
            validate_task(&ctx, &uninstall_json),
            Err(TaskValidationError::Policy(CompatWriteError::ActiveToolInUse { .. }))
        ));

        // Reset app pin -> allowed cleanly even with internal `.so` symlinks.
        ctx.per_app.remove(&460950);
        let approval = can_remove_compat_tool(&ctx, "GE-Proton11-19-aarch64", "GE-Proton11-19-aarch64")
            .expect("unpinned idle GE-Proton with internal symlinks must be removable");
        assert_eq!(approval.tool_name, "GE-Proton11-19-aarch64");
        assert_eq!(approval.dir_name, "GE-Proton11-19-aarch64");
        let plan = validate_task(&ctx, &uninstall_json)
            .expect("real Wine Cellar 0.1.7 UninstallCompatibilityTool must validate cleanly");
        assert_eq!(
            plan.action,
            CompatWriteAction::RemoveTool {
                tool_name: "GE-Proton11-19-aarch64".into(),
                dir_name: "GE-Proton11-19-aarch64".into(),
            }
        );
    }
}

#[cfg(test)]
mod wave25_backoff {
    use super::*;
    #[test]
    fn duplicate_notices_never_extend_deadlines_and_flapping_has_a_hard_stop(){
        let mut h=BackendHealthTracker::new();let mut now=Instant::now();
        for attempt in 1..=MAX_AUTO_RETRIES {
            let offline=h.on_disconnect(BackendDisconnectReason::Disconnected,now);
            if attempt==MAX_AUTO_RETRIES {assert!(matches!(offline,BackendConnectionState::RetryExhausted{..}));break;}
            let deadline=h.retry_deadline().unwrap();assert_eq!(h.on_disconnect(BackendDisconnectReason::Disconnected,now),offline);
            assert_eq!(h.retry_deadline(),Some(deadline));assert!(!h.can_auto_retry(now));
            assert!(h.can_auto_retry(deadline));assert!(h.on_connected(deadline));now=deadline+Duration::from_millis(1);
        }
        assert!(h.retry_deadline().is_none());assert!(!h.on_connected(now+Duration::from_secs(60)));
    }
    #[test]
    fn only_a_stable_handshake_resets_budget_and_identity_faults_never_retry(){
        let mut h=BackendHealthTracker::new();let a=Instant::now();h.on_disconnect(BackendDisconnectReason::BackendUnavailable,a);
        let b=h.retry_deadline().unwrap();h.on_connected(b);
        assert!(matches!(h.on_disconnect(BackendDisconnectReason::Disconnected,b+MAX_RETRY_BACKOFF),BackendConnectionState::RecoverableOffline{attempts:1,..}));
        h.on_disconnect(BackendDisconnectReason::BackendChanged,b+MAX_RETRY_BACKOFF);
        assert!(!h.is_retryable());assert!(!h.reset_for_manual_retry());
    }
}

#[cfg(test)]
mod m29c_readback_visit_tests {
    use super::*;

    fn app_action(app_id: u32, tool: Option<&str>) -> CompatWriteAction {
        CompatWriteAction::SelectAppTool {
            app_id,
            choice: match tool {
                None => ToolChoice::Default,
                Some(name) => ToolChoice::Named(name.to_owned()),
            },
        }
    }

    fn backend(handle_id: u64, pid: u32, inode: u64) -> SelectionBackend {
        SelectionBackend {
            handle_id,
            identity: BackendIdentity::fixture(pid, inode),
        }
    }

    #[test]
    fn m29c_selection_readback_book_binds_owner_view_backend_attempt_and_rejects_stale_delayed_results() {
        let mut book = SelectionReadbackBook::new();
        let now = Instant::now();
        let action_42 = app_action(42, Some("GE-Proton10-34"));
        let action_99 = app_action(99, Some("GE-Proton10-34"));

        // 1. New rejected attempt supersedes an earlier in-flight attempt so a
        //    delayed completion cannot repopulate the cleared diagnostic.
        let v1 = book.begin_visit(Some(101));
        let a1 = book.begin_attempt(v1).expect("first attempt");
        let t1 = book
            .arm_ticket(v1, backend(1, 2001, 5001), a1)
            .expect("first ticket");
        // Newer attempt arrives (and is rejected without publishing).
        let a2 = book.begin_attempt(v1).expect("second attempt");
        assert!(a2 > a1);
        assert!(
            !book.publish_with(&t1, &action_42, now, LocalSelectionReadback::bind),
            "delayed completion from superseded attempt must not publish"
        );
        assert_eq!(
            book.readback_with(Some(101), now, |_| Ok(Some("GE-Proton10-34".into())), |_| true),
            None
        );

        // 2. Retired handle or changed backend identity blocks delayed publication.
        let t2 = book
            .arm_ticket(v1, backend(1, 2001, 5001), a2)
            .expect("second ticket");
        let wrong_backend = SelectionTicket {
            backend: backend(1, 2002, 5002),
            ..t2.clone()
        };
        assert!(!book.publish_with(&wrong_backend, &action_42, now, LocalSelectionReadback::bind));
        book.retire_handle(v1, 1);
        assert!(
            !book.publish_with(&t2, &action_42, now, LocalSelectionReadback::bind),
            "delayed completion after handle close must not publish"
        );

        // 3. Closed visit blocks delayed publication; close-reopen clears old
        //    diagnostic and exact retired-visit clear preserves the newer visit.
        let a3 = book.begin_attempt(v1).expect("third attempt");
        let t3 = book
            .arm_ticket(v1, backend(2, 2001, 5001), a3)
            .expect("third ticket");
        assert!(book.publish_with(&t3, &action_42, now, LocalSelectionReadback::bind));
        assert_eq!(
            book.readback_with(Some(101), now, |_| Ok(Some("GE-Proton10-34".into())), |_| true),
            Some((t!("App {id}", id = 42), true))
        );
        // Normal close ends future publication for v1.
        book.close_visit(v1);
        assert!(!book.publish_with(&t3, &action_42, now, LocalSelectionReadback::bind));
        // Reopening Wine Cellar starts v2 and clears v1's readback immediately.
        let v2 = book.begin_visit(Some(101));
        assert_ne!(v1.view, v2.view);
        assert_eq!(
            book.readback_with(Some(101), now, |_| Ok(Some("GE-Proton10-34".into())), |_| true),
            None
        );
        assert!(
            !book.publish_with(&t3, &action_42, now, LocalSelectionReadback::bind),
            "old visit completion cannot repopulate after close-reopen"
        );

        // Publish on v2; retiring/clearing exact old visit v1 must NOT clear v2!
        let a4 = book.begin_attempt(v2).expect("v2 attempt");
        let t4 = book
            .arm_ticket(v2, backend(1, 3001, 6001), a4)
            .expect("v2 ticket");
        assert!(book.publish_with(&t4, &action_99, now, LocalSelectionReadback::bind));
        book.clear_for_visit(v1);
        book.retire_visit(v1);
        assert_eq!(
            book.readback_with(Some(101), now, |_| Ok(Some("GE-Proton10-34".into())), |_| true),
            Some((t!("App {id}", id = 99), true)),
            "clearing retired v1 must preserve newer visit v2 readback"
        );

        // 4. Foreign owner cannot read v2's diagnostic; owner switch retires v2
        //    and blocks v2's delayed result even if original owner returns.
        assert_eq!(
            book.readback_with(Some(202), now, |_| Ok(Some("GE-Proton10-34".into())), |_| true),
            None
        );
        assert_eq!(
            book.readback_with(None, now, |_| Ok(Some("GE-Proton10-34".into())), |_| true),
            None
        );
        book.sync_owner(Some(202));
        assert_eq!(
            book.readback_with(Some(101), now, |_| Ok(Some("GE-Proton10-34".into())), |_| true),
            None
        );
        assert!(
            !book.publish_with(&t4, &action_99, now, LocalSelectionReadback::bind),
            "delayed completion cannot repopulate after owner change"
        );

        // 5. Private non-cacheable readback re-reads every time and clears on Err.
        let v3 = book.begin_visit(Some(202));
        let a5 = book.begin_attempt(v3).expect("v3 attempt");
        let t5 = book
            .arm_ticket(v3, backend(1, 4001, 7001), a5)
            .expect("v3 ticket");
        assert!(book.publish_with(&t5, &action_42, now, LocalSelectionReadback::bind));
        let mut calls = 0usize;
        assert_eq!(
            book.readback_with(
                Some(202),
                now,
                |_| {
                    calls += 1;
                    Ok(Some("GE-Proton10-34".into()))
                },
                |_| false,
            ),
            Some((t!("App {id}", id = 42), true))
        );
        assert_eq!(
            book.readback_with(
                Some(202),
                now + Duration::from_millis(100),
                |_| {
                    calls += 1;
                    Ok(None)
                },
                |_| false,
            ),
            Some((t!("App {id}", id = 42), false))
        );
        assert_eq!(calls, 2, "private readback must never reuse the ordinary cache");
        assert_eq!(
            book.readback_with(
                Some(202),
                now + Duration::from_millis(200),
                |_| Err(std::io::ErrorKind::PermissionDenied.into()),
                |_| false,
            ),
            None
        );
        assert!(book.latest.is_none(), "readback error must clear diagnostic");
    }

    #[test]
    fn m57g_wine_cellar_refresh_refuses_collapsed_same_name_architecture_rows() {
        const KEY: &str = "fixture-proton";
        let root = tempfile::tempdir().unwrap();
        let steam = root.path().join("steam");
        let dirs = steam.join("compatibilitytools.d");
        fs::create_dir_all(steam.join("steamapps")).unwrap();
        let fixture = |leaf: &str, name: &str, display: &str, machine: u16| {
            let dir = dirs.join(leaf);
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("compatibilitytool.vdf"), format!(
                r#""compatibilitytools" {{ "compat_tools" {{ "{name}" {{ "install_path" "." "display_name" "{display}" }} }} }}"#
            )).unwrap();
            // A synthetic header only: never execute any launcher or set its permissions.
            let mut header = [0u8; 120];
            header[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
            header[16..18].copy_from_slice(&3u16.to_le_bytes());
            header[18..20].copy_from_slice(&machine.to_le_bytes());
            header[20] = 1; header[32] = 64; header[52] = 64; header[54] = 56; header[56] = 1;
            fs::write(dir.join("proton"), header).unwrap();
            dir
        };
        let x86 = fixture("A-x86",KEY,"Fixture same display",62);
        let arm = fixture("B-arm64",KEY,"Fixture same display",183);
        let other = fixture("C-other","fixture-distinct","Fixture same display",183);
        // Explicit synthetic roots: never consult host discovery directories.
        let discover = || local::compat::compat_registration_candidates_in(&steam,[dirs.clone()]);
        let initial = discover();
        let scan = || scan_compat_tool_dir_with(&steam, |_| discover()).unwrap();
        let scanned = scan();
        assert!(scanned.tools.iter().all(|entry| entry.name != KEY));
        assert!(scanned.rejected_entries.iter().any(|leaf| leaf == "A-x86"));
        assert!(scanned.rejected_entries.iter().any(|leaf| leaf == "B-arm64"));
        assert_eq!(initial.iter().filter(|entry| entry.name.eq_ignore_ascii_case(KEY)).count(), 2);
        assert!(initial.iter().all(|entry| entry.is_available_on_disk()));
        let hints = json!([
            {"strToolName": KEY, "strDisplayName": "Old wrong label"},
            {"strToolName": "fixture-distinct", "strDisplayName": "Old distinct label"}
        ]);
        let read = |candidates| build_installed_tools_from_candidates(Some(&hints),candidates,true);
        let write_context = |candidates| build_installed_tools_from_candidates(Some(&hints),candidates,false);
        for rows in [initial.clone(), initial.into_iter().rev().collect()] {
            let live = read(rows.clone());
            assert!(live.iter().all(|entry| !entry.name.eq_ignore_ascii_case(KEY)));
            assert_eq!(live.len(),1);
            assert_eq!(live[0].dir.as_deref().unwrap().canonicalize().unwrap(),other.canonicalize().unwrap());
            assert!(write_context(rows.clone()).iter().all(|entry| !entry.name.eq_ignore_ascii_case(KEY)));
            let initial = project_compat_tools(live);
            let refresh = project_compat_tools(build_installed_tools_from_candidates(None,rows,true));
            assert_eq!(initial,refresh);
            assert_eq!(refresh.as_array().unwrap()[0]["strToolName"], "fixture-distinct");
        }

        // Losing the x86 installation refreshes the one surviving physical
        // registration without inheriting the obsolete label or directory.
        fs::rename(&x86, root.path().join("retired-x86")).unwrap();
        let live = read(discover());
        let row=live.iter().find(|entry| entry.name == KEY).unwrap();
        assert_eq!(row.dir.as_deref().unwrap().canonicalize().unwrap(),arm.canonicalize().unwrap());
        assert_ne!(row.display,"Old wrong label");
        assert!(scan().tools.iter().any(|entry| entry.name == KEY));
        assert_eq!(project_compat_tools(live),project_compat_tools(
            build_installed_tools_from_candidates(None,discover(),true)));
        // Removing the actual launcher means no current claim, even while
        // the stale hint still describes the same name.
        fs::rename(arm.join("proton"),root.path().join("retired-arm-launcher")).unwrap();
        assert!(read(discover()).iter().all(|entry| entry.name != KEY));
        assert!(scan().tools.iter().all(|entry| entry.name != KEY));

        let non_proton = dirs.join("D-native");
        fs::create_dir_all(&non_proton).unwrap();
        fs::write(non_proton.join("native"), b"synthetic never executed").unwrap();
        fs::write(non_proton.join("compatibilitytool.vdf"),
            r#""compatibilitytools" { "compat_tools" { "native-fixture" { "install_path" "." "commandline" "/native %verb%" "display_name" "Native current" } } }"#).unwrap();
        let malformed = dirs.join("E-broken");
        fs::create_dir_all(&malformed).unwrap();
        fs::write(malformed.join("compatibilitytool.vdf"), b"invalid {").unwrap();
        let live = read(discover());
        assert!(live.iter().any(|entry| entry.name == "native-fixture"));
        assert!(!write_context(discover()).iter().any(|entry| entry.name == "native-fixture"));
        assert!(live.iter().all(|entry| entry.name != KEY && entry.name != "E-broken"));
        assert_eq!(project_compat_tools(live),project_compat_tools(
            build_installed_tools_from_candidates(None,discover(),true)));
    }
}
