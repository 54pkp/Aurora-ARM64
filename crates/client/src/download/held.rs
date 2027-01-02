//! User-visible, account-local downloads awaiting an explicit decision.
//! Only typed transport failures receive a reconnect ticket. Persisted detail
//! text, including an old transfer-only snapshot, never authorizes a retry.
use super::{
    AppId, FreeToolLicenseProjection, FreeToolLicenseState, FrozenWorkerStage, InstallRequest,
    PauseOrigin, odin::Target,
};
use super::auto_guard::{Release, blocked};
use local::odin_storage::StorageError;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Review,
    Confirm,
    /// Issued only by a real disconnect's sealed, account-local retry batch.
    Reconnect { generation: u64 },
    AskRemove,
    AskEnable,
    Enable,
    Remove,
    Back,
}

/// A queued removal never authorizes canceling a worker, even for the same app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CancelTarget {
    Queued { revision: u64 },
    Active { job: u64, paused: bool },
}

/// Pre-contracted user-facing summary key for a download paused after an error.
pub const PAUSED_FAILURE_SUMMARY: &str =
    "Download paused after an error. Resume or review in Downloads.";

/// Typed cause recorded when a manually paused download fails.
/// Legacy persisted rows without an explicit type decode as `Unknown` so
/// arbitrary error text is never treated as proof of a local storage fault.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PausedFailureCause {
    Storage,
    Transfer,
    Unknown,
}

#[derive(Clone, Debug)]
pub enum Reason {
    Saved,
    Paused,
    PausedFailure(Option<String>),
    Legacy,
    Storage(String),
    /// Resumable CDN/network/auth failure with `.sirpart` preserved for manual Retry.
    Transfer(String),
    NotReady,
    ReleaseChanged,
}

impl Reason {
    pub fn is_paused_failure(&self) -> bool {
        matches!(self, Self::PausedFailure(_))
    }

    pub fn paused_failure_detail(&self) -> Option<&str> {
        match self {
            Self::PausedFailure(detail) => detail.as_deref(),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub enum Step {
    Idle,
    Review(Target),
    Removing,
}

#[derive(Clone, Debug)]
pub struct Row {
    pub request: InstallRequest,
    pub reason: Reason,
    pub step: Step,
    pub row_id: u64,
    pub ticket: u64,
    pub commit_failed: bool,
    prompt: u64,
    // Distinct from the human review ticket. Never persist a process ticket.
    network_ticket: Option<NetworkTicket>,
    // Typed cause for Reason::PausedFailure; legacy rows without one stay Unknown.
    paused_failure_cause: Option<PausedFailureCause>,
}

#[derive(Clone, Copy, Debug)]
struct NetworkTicket {
    key: u64,
    // Restored capabilities can be snapshotted, but never impersonate a late worker.
    source_job: Option<u64>,
}

#[derive(Clone, Debug)]
struct ReconnectBatch {
    generation: u64,
    online: bool,
    worker: Option<(AppId, u64)>,
    keys: BTreeSet<u64>,
}

pub(crate) fn ticket() -> u64 {
    // Process-wide, never persisted. A stale button cannot act on a new
    // session's download even for the same account and app.
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Row {
    /// One capability for this particular failed attempt. A user review,
    /// cancellation or replacement worker revokes it.
    pub fn reconnect_ticket(&self) -> Option<u64> {
        if matches!((&self.reason, &self.step), (Reason::Transfer(_), Step::Idle))
            && !self.commit_failed && frozen(&self.request).is_some() {
            self.network_ticket.map(|t| t.key)
        } else { None }
    }

    pub fn reconnect_ticket_for_job(&self, (app, job): (AppId, u64)) -> Option<u64> {
        if self.request.app_id != app || self.network_ticket?.source_job != Some(job) { return None; }
        self.reconnect_ticket()
    }

    pub fn step(&self, visit: u64) -> &Step {
        if self.prompt == visit { &self.step } else { &Step::Idle }
    }

    pub fn paused_failure_cause(&self) -> Option<PausedFailureCause> {
        match &self.reason {
            Reason::PausedFailure(_) => self.paused_failure_cause.or(Some(PausedFailureCause::Unknown)),
            _ => None,
        }
    }

    pub fn is_storage_paused_failure(&self) -> bool {
        matches!(self.paused_failure_cause(), Some(PausedFailureCause::Storage))
    }

    fn manual_review_blocked(&mut self, error: Option<StorageError>) {
        // These are two separate facts: the user paused, and a later attempt
        // to review that same destination was blocked. A failed check is not
        // consent to resume and must not make the row look unpaused.
        match error {
            Some(error) if matches!(self.reason, Reason::Paused | Reason::PausedFailure(_)) => {
                self.reason = Reason::PausedFailure(Some(error.to_string()));
                self.paused_failure_cause = Some(PausedFailureCause::Storage);
            }
            Some(error) => {
                self.reason = Reason::Storage(error.to_string());
                self.paused_failure_cause = None;
            }
            // Unready catalog/queue is not new failure evidence. Keep the last
            // known disk/transfer cause and any manual pause, without granting a retry.
            None if matches!(self.reason, Reason::Paused | Reason::PausedFailure(_) | Reason::Storage(_) | Reason::Transfer(_)) => {}
            None => {
                self.reason = Reason::NotReady;
                self.paused_failure_cause = None;
            }
        }
    }
}

// Keep forward-compatible JSON on its owner, never in Queue::unknown.
// Otherwise enabling updates or acknowledging one build would resurrect it
// on the next restart. None is the single app-wide hold. Several distinct
// payloads can describe one hold, but cannot themselves authorize retries.
#[derive(Clone, Default)]
struct SkipMetadata(BTreeMap<Option<Release>, Vec<Arc<Value>>>);

impl std::fmt::Debug for SkipMetadata {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SkipMetadata").field("groups", &self.0.len()).finish()
    }
}

impl SkipMetadata {
    fn keep(&mut self, release: Option<Release>, item: Value) {
        // Plain typed rows are reproduced from the bounded release list.
        if release.is_some() && item.as_object().is_some_and(|o| o.len() == 2)
            && item.get("release").and_then(Value::as_object).is_some_and(|o| o.len() == 2)
        {
            return;
        }
        self.0.entry(release).or_default().push(Arc::new(item));
    }

    // Preserve the first occurrence and avoid scanning an unbounded list
    // for every old or future-format marker in a local queue.
    fn dedup(&mut self) {
        for rows in self.0.values_mut().filter(|rows| rows.len() > 1) {
            let mut seen = std::collections::HashSet::new();
            rows.retain(|row| seen.insert(row.clone()));
        }
    }

    fn forget(&mut self, release: Release) {
        self.0.remove(&Some(release));
    }

    fn write(&self, list: &mut Vec<Value>, id: AppId, release: Option<&Release>) {
        if let Some(rows) = self.0.get(&release.cloned()) {
            list.extend(rows.iter().map(|v| (**v).clone()));
        } else if let Some(tag) = release {
            list.push(serde_json::json!({"skip_auto": id, "release": tag}));
        } else {
            list.push(serde_json::json!({"skip_auto": id}));
        }
    }
}

#[derive(Clone, Debug)]
pub struct Skipped {
    pub app_id: AppId,
    pub row_id: u64,
    pub releases: Vec<Release>,
    pub unknown: bool,
    pub ticket: u64,
    pub commit_failed: bool,
    prompt: Option<u64>,
    metadata: SkipMetadata,
}

impl Skipped {
    pub fn blocks(&self, proposed: Option<&Release>) -> bool {
        self.unknown || self.releases.iter().any(|r| blocked(Some(r), proposed))
    }

    pub fn confirming(&self, visit: u64) -> bool {
        self.prompt == Some(visit)
    }
}

fn frozen(req: &InstallRequest) -> Option<&Release> {
    req.target.as_ref()?.release.as_ref().filter(|r| r.valid_for(&req.branch))
}

fn decode_paused_failure(item: &Value) -> (Reason, Option<PausedFailureCause>) {
    // Legacy snapshots wrote both disk and network reasons into `pause_storage`
    // or `pause_error` without a type tag. Without an explicit `pause_cause`,
    // decode as `Unknown` so UI only offers Downloads review.
    let cause = match item.get("pause_cause").and_then(Value::as_str) {
        Some("storage") => PausedFailureCause::Storage,
        Some("transfer") => PausedFailureCause::Transfer,
        _ => PausedFailureCause::Unknown,
    };
    let detail = if cause == PausedFailureCause::Storage {
        item.get("pause_storage")
            .or_else(|| item.get("pause_error"))
    } else {
        item.get("pause_error")
            .or_else(|| item.get("pause_storage"))
    }
    .and_then(Value::as_str)
    .map(str::to_owned);
    (Reason::PausedFailure(detail), Some(cause))
}

// Only distinct, explicit user cancellations consume slots. Neither
// catalog refreshes nor attempts, failures, or restarts age these records.
const RELEASES_PER_APP: usize = 8;

#[derive(Clone, Debug)]
struct Worker {
    app_id: AppId,
    job: u64,
    games: std::collections::BTreeSet<AppId>,
    pause_origin: Option<PauseOrigin>,
    // Ephemeral session-only state; never serialized by Queue::encode.
    frozen: Option<FrozenWorkerStage>,
    persisted: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Queue {
    pub rows: Vec<Row>,
    pub paused: Option<(AppId, StorageError)>,
    pub unsaved: bool,
    pub unreadable: bool,
    pub damaged: bool,
    dismissed: BTreeMap<AppId, Skipped>,
    // Manual and restored jobs do not pass through the UI's auto_queued.
    // Deduplicate non-storage failures for this login only.
    failed: BTreeMap<AppId, Option<Release>>,
    worker: Option<Worker>,
    // Ephemeral, owner/login/row-scoped free-runtime license projection.
    // Never serialized to disk, never grants ownership or retry authority.
    free_tool_licenses: BTreeMap<AppId, FreeToolLicenseProjection>,
    // Ephemeral, like worker tickets. Never trust an AppId alone after requeue.
    queue_revision: u64,
    // Only this transient counter is shared between session and UI snapshots.
    visit: Arc<AtomicU64>,
    // Copied with each UI snapshot, never shared or serialized. Unlike visit,
    // an old published snapshot cannot start referring to a later connection.
    reconnect: Option<ReconnectBatch>,
    pub catalog_ready: bool,
    unknown: Vec<Value>,
}

impl Queue {
    /// Stop dispatch and recovery together. Otherwise a worker finishing
    /// between two catalogs could reject the next job as a version change.
    pub(crate) fn begin_catalog_refresh(&mut self, apps_fresh: &mut bool, restored: &mut bool) -> bool {
        *apps_fresh = false;
        if self.rows.iter().any(|row| matches!(row.reason, Reason::Saved)) {
            *restored = false;
        }
        std::mem::take(&mut self.catalog_ready)
    }

    pub(crate) fn disconnected(&mut self, real_loss: bool) {
        self.reconnect = real_loss.then(|| ReconnectBatch {
            generation: ticket(),
            online: false,
            worker: self.worker.as_ref()
                .filter(|w| w.pause_origin != Some(PauseOrigin::Manual))
                .map(|w| (w.app_id, w.job)),
            keys: self.current_reconnect_keys(),
        });
    }

    pub(crate) fn recovered(&mut self) {
        // The loss, not a later catalog/queue snapshot, seals membership.
        // Only the exact worker captured at loss may add its terminal ticket.
        self.prune_reconnect();
        if let Some(batch) = &mut self.reconnect {
            batch.online = true;
        }
    }

    pub fn reconnect_generation(&self) -> Option<u64> {
        self.reconnect.as_ref().filter(|b| b.online).map(|b| b.generation)
    }

    pub fn admits_reconnect(&self, generation: u64, key: u64) -> bool {
        self.reconnect.as_ref().is_some_and(|b| b.online && b.generation == generation && b.keys.contains(&key))
            && self.rows.iter().find(|row| row.reconnect_ticket() == Some(key))
                .is_some_and(|row| self.admissible_reconnect_ticket(row) == Some(key))
    }

    pub(crate) fn has_reconnect_wake(&self) -> bool {
        self.reconnect.as_ref().is_some_and(|b| b.online && !b.keys.is_empty())
    }

    fn unblocked_reconnect_ticket(&self, row: &Row) -> Option<u64> {
        let key = row.reconnect_ticket()?;
        (!self.dismissed.get(&row.request.app_id)
            .is_some_and(|mark| mark.blocks(frozen(&row.request)))).then_some(key)
    }

    fn admissible_reconnect_ticket(&self, row: &Row) -> Option<u64> {
        let key = self.unblocked_reconnect_ticket(row)?;
        (self.rows.iter().filter(|other| other.request.app_id == row.request.app_id)
            .take(2).count() == 1).then_some(key)
    }

    fn current_reconnect_keys(&self) -> BTreeSet<u64> {
        // Dispatch has exactly one owner per AppId. Count every held branch,
        // including paused/non-retry rows, rather than electing a winner.
        let mut by_app = BTreeMap::new();
        for row in &self.rows {
            by_app.entry(row.request.app_id)
                .and_modify(|key| *key = None)
                .or_insert_with(|| self.unblocked_reconnect_ticket(row));
        }
        by_app.into_values().flatten().collect()
    }

    pub(crate) fn prune_reconnect(&mut self) {
        if self.reconnect.as_ref().is_none_or(|batch| batch.keys.is_empty()) { return; }
        let current = self.current_reconnect_keys();
        if let Some(batch) = &mut self.reconnect {
            batch.keys.retain(|key| current.contains(key));
        }
    }

    pub fn has(&self, id: AppId) -> bool {
        self.rows.iter().any(|row| row.request.app_id == id)
    }

    pub fn visit(&self) -> u64 {
        self.visit.load(Ordering::Acquire)
    }

    pub fn leave(&self) {
        self.visit.fetch_add(1, Ordering::AcqRel);
    }

    pub fn has_skip(&self, id: AppId) -> bool {
        self.dismissed.contains_key(&id)
    }

    pub fn skipped(&self) -> impl Iterator<Item = &Skipped> {
        self.dismissed.values()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty() && self.dismissed.is_empty()
    }

    pub fn skip_auto(&self, id: AppId, release: Option<&Release>) -> bool {
        self.has(id) || self.unreadable
            || self.failed.get(&id).is_some_and(|last| blocked(last.as_ref(), release))
            || self.dismissed.get(&id)
            .is_some_and(|skip| !self.catalog_ready || skip.blocks(release))
    }

    pub(crate) fn admit_manual(&self, req: &mut InstallRequest, app: Option<&model::OwnedApp>) -> bool {
        if self.has(req.app_id) { return false; }
        if self.catalog_ready {
            self.pin(req, app);
        } else if let Some(target)=req.target.as_mut() {
            // No catalog-wide release proof yet. Keep a previously pinned
            // release, but do not mint or carry a dismissed-release retry.
            target.retry=None;
            target.pending_retry=self.dismissed.get(&req.app_id).map(|mark|mark.row_id);
        }
        if let Some(mark) = self.dismissed.get(&req.app_id) {
            if self.catalog_ready && frozen(req).is_some() {
                if let Some(target) = req.target.as_mut() { target.retry = Some(mark.row_id); }
            }
        }
        true
    }

    /// Re-select an existing queued request without changing its destination,
    /// frozen release or preferences. A later cancellation revokes this consent.
    pub(crate) fn note_manual(&self, req: &mut InstallRequest) {
        if let Some(target)=req.target.as_mut() {
            target.retry=None;
            target.pending_retry=self.dismissed.get(&req.app_id).map(|mark|mark.row_id);
        }
    }

    fn suppress(&mut self, app_id: AppId, release: Option<Release>) {
        let row_id = ticket();
        let mut item = self.dismissed.remove(&app_id).unwrap_or(Skipped {
            app_id, row_id, releases: Vec::new(), unknown: false, ticket: row_id,
            commit_failed: false, prompt: None,
            metadata: SkipMetadata::default(),
        });
        match release {
            Some(tag) => {
                item.releases.retain(|r| r != &tag);
                if item.releases.len() == RELEASES_PER_APP {
                    let evicted = item.releases.remove(0);
                    item.metadata.forget(evicted);
                }
                item.releases.push(tag);
            }
            None => item.unknown = true,
        }
        // A new cancellation invalidates all outstanding acknowledgements.
        item.row_id = row_id;
        item.ticket = row_id;
        item.commit_failed = false;
        item.prompt = None;
        self.dismissed.insert(app_id, item);
    }

    pub(crate) fn dismiss(&mut self, req: &InstallRequest) {
        self.suppress(req.app_id, frozen(req).cloned());
        self.free_tool_licenses.remove(&req.app_id);
        self.retire_cancelled_reconnects(Some(req.app_id));
        self.prune_reconnect();
    }

    fn retire_cancelled_reconnects(&mut self, app: Option<AppId>) {
        // Keep the user's held rows and their review tickets. Only automatic
        // retry authority for a cancelled release (or unknown app-wide hold)
        // is retired; another verified branch is not the cancelled release.
        for row in &mut self.rows {
            if row.network_ticket.is_some() && app.is_none_or(|id| id == row.request.app_id)
                && self.dismissed.get(&row.request.app_id)
                    .is_some_and(|mark| mark.blocks(frozen(&row.request)))
            {
                row.network_ticket = None;
            }
        }
    }

    pub(crate) fn release(&self, req: &InstallRequest, app: Option<&model::OwnedApp>) -> Option<Release> {
        let app = app.filter(|app| self.catalog_ready && app.app_id == req.app_id)?;
        Release::lookup(&req.branch, &app.branches)
    }

    pub(crate) fn pin(&self, req: &mut InstallRequest, app: Option<&model::OwnedApp>) {
        let release = self.release(req, app);
        if let Some(target) = &mut req.target {
            target.release = release;
            target.retry = None;
            target.pending_retry = None;
        }
    }

    fn allowed(&self, req: &InstallRequest, now: Option<&Release>, manual: bool, ready: bool) -> bool {
        let pinned = frozen(req);
        if pinned.is_some() && pinned != now { return false; }
        let Some(mark) = self.dismissed.get(&req.app_id) else { return true };
        if !ready || pinned.is_none() { return false; }
        let retry = req.target.as_ref().and_then(|t| t.retry);
        !mark.blocks(now) || (manual && retry == Some(mark.row_id))
    }

    /// Reviewing a storage location never grants permission to retry a
    /// skipped version. A changed release needs a separate user decision.
    pub(crate) fn review_current(&mut self, key: u64, apps: &std::collections::HashMap<AppId, model::OwnedApp>) -> bool {
        let Some(index) = self.rows.iter().position(|row| row.ticket == key || row.reconnect_ticket() == Some(key)) else { return false };
        let req = &self.rows[index].request;
        let now = self.release(req, apps.get(&req.app_id));
        if self.allowed(req, now.as_ref(), false, self.catalog_ready) { return true; }
        let row = &mut self.rows[index];
        row.reason = Reason::ReleaseChanged;
        row.paused_failure_cause = None;
        row.network_ticket = None;
        row.step = Step::Idle;
        row.ticket = ticket();
        row.commit_failed = false;
        self.prune_reconnect();
        false
    }

    pub(crate) fn dispatch(&mut self, req: &mut InstallRequest, app: &model::OwnedApp) -> bool {
        let now = self.release(req, Some(app));
        self.dispatch_release(req, app, now, self.catalog_ready)
    }

    /// Only the session's explicit manual path may call this, after accepting
    /// complete per-app metadata and current owned package membership for the
    /// same owner/connection/queue request. It never grants global readiness,
    /// revives a held request, or resets an existing frozen release.
    pub(crate) fn dispatch_manual_current(&mut self, req: &mut InstallRequest, app: &model::OwnedApp) -> bool {
        if self.has(req.app_id) {return false;}
        let now=Release::lookup(&req.branch,&app.branches);
        if now.is_none() {return false;}
        self.dispatch_release(req,app,now,true)
    }

    fn dispatch_release(&mut self, req:&mut InstallRequest, app:&model::OwnedApp, now:Option<Release>, ready:bool)->bool {
        // A depot may reuse public files on a known beta, but a missing
        // or locked beta must not install public files under that beta name.
        if req.branch != "public" && now.is_none() { return false; }
        if !ready || req.app_id != app.app_id { return false; }
        if let Some(target)=req.target.as_mut() {
            if let Some(expected)=target.pending_retry.take() {
                let Some(release)=now.as_ref() else {return false};
                if !self.dismissed.get(&req.app_id).is_some_and(|mark|mark.row_id==expected)
                    || target.release.as_ref().is_some_and(|pinned|pinned!=release) {
                    return false;
                }
                target.release=Some(release.clone());
                target.retry=Some(expected);
            }
        }
        if !self.allowed(req, now.as_ref(), true, ready) {return false;}
        if let Some(target) = &mut req.target { target.release = now; }
        // The worker now owns this install. A confirmation opened before dispatch
        // cannot remove/requeue this job, even if the same page is still displayed.
        for row in self.rows.iter_mut().filter(|r| r.request.app_id == req.app_id) {
            row.step = Step::Idle;
            row.network_ticket = None;
            row.ticket = ticket();
        }
        self.prune_reconnect();
        if let Some(mark) = self.dismissed.get_mut(&req.app_id) {
            mark.prompt = None;
            mark.ticket = ticket(); // Keep row_id: it identifies the manual retry receipt.
        }
        self.refresh_queue_revision();
        self.free_tool_licenses.remove(&req.app_id);
        self.worker = Some(Worker {
            app_id: req.app_id,
            job: ticket(),
            games: Default::default(),
            pause_origin: None,
            frozen: None,
            persisted: false,
        });
        true
    }

    /// The worker's Ok follows successful manifest publication. A progress
    /// tick, a newer catalog or a late Ok after cancel cannot clear a mark.
    pub(crate) fn finish(&mut self, id: AppId, active: Option<&InstallRequest>, success: bool) {
        if !self.worker.as_ref().is_some_and(|w| w.app_id == id) { return; }
        self.worker = None;
        let Some(req) = active.filter(|r| success && r.app_id == id) else { return };
        self.failed.remove(&id);
        let Some(done) = frozen(req) else { return };
        let Some(mark) = self.dismissed.get_mut(&id) else { return };
        if req.target.as_ref().and_then(|t| t.retry) != Some(mark.row_id) || !mark.releases.contains(done) {
            return;
        }
        mark.releases.retain(|r| r != done);
        mark.metadata.forget(done.clone());
        if mark.releases.is_empty() && !mark.unknown {
            self.dismissed.remove(&id);
        } else {
            mark.ticket = ticket();
            mark.prompt = None;
            mark.commit_failed = false;
        }
    }

    /// The worker can fail while paused (including before its first progress
    /// tick). Manual intent survives failures even if Progress was reset.
    pub(crate) fn complete(&mut self, id: AppId, req: Option<&InstallRequest>,
        result: Result<(), &super::Failure>) {
        let Some((_, source_job)) = self.worker().filter(|(app, _)| *app == id) else { return };
        let paused = self.manually_paused(id);
        let previous = if self.paused.is_some_and(|(app, _)| app == id) {
            self.paused.take().map(|(_, e)| e)
        } else { None };
        self.finish(id, req, result.is_ok());
        if let (Err(failure), Some(req)) = (result, req.filter(|r| r.app_id == id)) {
            let storage = failure.storage;
            // A clean pause stays in the running worker or the persisted queue;
            // only a real worker error enters this branch.
            if !paused && failure.is_resumable_hold() && let Some(error) = previous {
                // A wake/Resume storage check can park this exact worker without
                // a manual marker. Its later transfer error cannot turn that
                // storage hold into transport-owned automatic retry authority.
                self.hold_with_cause(
                    req.clone(),
                    Reason::PausedFailure(Some(error.to_string())),
                    Some(PausedFailureCause::Storage),
                );
            } else if paused {
                if failure.preserves_verified_files() {
                    // Report this attempt's actual cause before an older storage warning.
                    let (detail, cause) = if let Some(err) = storage {
                        (Some(err.to_string()), PausedFailureCause::Storage)
                    } else if failure.is_storage() {
                        (Some(failure.message.clone()), PausedFailureCause::Storage)
                    } else if failure.is_resumable_hold() {
                        (Some(failure.message.clone()), PausedFailureCause::Transfer)
                    } else if failure.kind == super::failure::FailureKind::Integrity {
                        // The newer, typed verification failure is not a disk
                        // error. Keep the manual hold and require normal review.
                        (Some(failure.message.clone()), PausedFailureCause::Unknown)
                    } else if let Some(err) = previous {
                        (Some(err.to_string()), PausedFailureCause::Storage)
                    } else {
                        (None, PausedFailureCause::Unknown)
                    };
                    self.hold_with_cause(req.clone(), Reason::PausedFailure(detail), Some(cause));
                }
            } else if failure.is_storage() {
                self.hold(req.clone(), Reason::Storage(storage.map_or_else(|| failure.message.clone(), |e| e.to_string())));
            } else if failure.is_resumable_hold() {
                self.hold(req.clone(), Reason::Transfer(failure.message.clone()));
                // A manual cancel may beat the terminal network report. Its
                // existing frozen-release hold must not mint a new capability.
                if failure.is_transient_network() && self.allowed(req, frozen(req), false, self.catalog_ready) {
                    if let Some(row) = self.rows.last_mut() {
                        row.network_ticket = Some(NetworkTicket { key: ticket(), source_job: Some(source_job) });
                    }
                }
            } else {
                self.failed.insert(id, frozen(req).cloned());
            }
        }
        let source = (id, source_job);
        if self.reconnect.as_ref().is_some_and(|batch| batch.worker == Some(source)) {
            let key = self.rows.last().and_then(|row| {
                let key = row.reconnect_ticket_for_job(source)?;
                (self.admissible_reconnect_ticket(row) == Some(key)).then_some(key)
            });
            if let Some(batch) = &mut self.reconnect {
                batch.worker = None;
                batch.keys.extend(key);
            }
        }
    }

    pub(crate) fn refresh_queue_revision(&mut self) {
        self.queue_revision = ticket();
    }

    pub fn queued_target(&self) -> Option<CancelTarget> {
        (self.queue_revision != 0).then_some(CancelTarget::Queued { revision: self.queue_revision })
    }

    pub(crate) fn matches_cancel(
        &self, id: AppId, expected: CancelTarget, active: Option<(AppId, bool)>,
        request: Option<AppId>, queue: &VecDeque<InstallRequest>,
    ) -> bool {
        if self.has(id) { return false; }
        let queued = queue.iter().filter(|r| r.app_id == id).count();
        match expected {
            CancelTarget::Queued { .. } => self.queued_target() == Some(expected) && queued == 1
                && request != Some(id) && !active.is_some_and(|(app, _)| app == id)
                && !self.worker().is_some_and(|(app, _)| app == id),
            CancelTarget::Active { job, paused } => queued == 0 && request == Some(id)
                && self.worker() == Some((id, job)) && active == Some((id, paused)),
        }
    }

    pub fn worker(&self) -> Option<(AppId, u64)> {
        self.worker.as_ref().map(|w| (w.app_id, w.job))
    }

    pub fn worker_frozen(&self) -> Option<FrozenWorkerStage> {
        self.worker.as_ref().and_then(|w| w.frozen)
    }

    pub fn worker_persisted(&self) -> bool {
        self.worker.as_ref().is_some_and(|w| w.frozen.is_none() && w.persisted)
    }

    /// True only when pausing this active worker can promise a resumable pause.
    /// Frozen DLC/language jobs still in their unaccepted review window expire
    /// at the review deadline instead of becoming an ordinary resumable pause.
    pub fn worker_pause_allowed(&self, id: AppId) -> bool {
        self.worker
            .as_ref()
            .is_some_and(|w| w.app_id == id && super::frozen_preparing_pause_allowed(w.frozen))
    }

    pub(crate) fn set_worker_frozen(&mut self, stage: Option<FrozenWorkerStage>) {
        if let Some(w) = self.worker.as_mut() {
            w.frozen = stage;
            if stage.is_some() {
                w.persisted = false;
            }
        }
    }

    pub(crate) fn set_worker_persisted(&mut self, persisted: bool) {
        if let Some(w) = self.worker.as_mut() {
            w.persisted = persisted && w.frozen.is_none();
        }
    }

    pub fn paused_for_game(&self, id: AppId) -> bool {
        self.worker.as_ref().is_some_and(|w| w.app_id == id && w.pause_origin == Some(PauseOrigin::GameplayPolicy) && !w.games.is_empty())
    }

    /// A live storage failure belongs to the currently tracked worker only.
    /// It is independent of the transient network/game/sleep pause flags.
    pub(crate) fn active_storage_pause(&self, id: AppId) -> Option<&StorageError> {
        self.worker().filter(|(app, _)| *app == id)?;
        self.paused.as_ref().filter(|(app, _)| *app == id).map(|(_, error)| error)
    }

    /// Once the original active worker accepted a cancellation, retire its
    /// pause ownership without creating a dismissed release or a retry row.
    /// Frozen content is explicitly reviewed again, not suppressed as an update.
    pub(crate) fn retire_cancelled_worker_pause(&mut self, id: AppId) {
        let Some((_, job)) = self.worker().filter(|(app, _)| *app == id) else { return; };
        self.manual_control(id, false);
        if self.paused.as_ref().is_some_and(|(app, _)| *app == id) { self.paused = None; }
        if let Some(batch) = &mut self.reconnect && batch.worker == Some((id, job)) {
            batch.worker = None;
        }
        self.prune_reconnect();
    }

    /// Read-only observation of the manual origin on this exact live job.
    /// A new job, even for the same AppID, never inherits the old origin.
    pub fn worker_manually_paused(&self, (app, job): (AppId, u64)) -> bool {
        app != 0 && job != 0 && self.worker() == Some((app, job)) && self.manually_paused(app)
    }

    pub(crate) fn manually_paused(&self, id: AppId) -> bool {
        self.worker.as_ref().is_some_and(|w| w.app_id == id && w.pause_origin == Some(PauseOrigin::Manual))
    }

    pub(crate) fn manual_control(&mut self, id: AppId, paused: bool) {
        if let Some(w) = self.worker.as_mut().filter(|w| w.app_id == id) {
            if paused && !super::frozen_preparing_pause_allowed(w.frozen) {
                return;
            }
            w.games.clear();
            w.pause_origin = paused.then_some(PauseOrigin::Manual);
            if paused && let Some(batch) = &mut self.reconnect && batch.worker == Some((id, w.job)) {
                // User ownership retires this loss's receipt even if the
                // same worker is later explicitly resumed.
                batch.worker = None;
            }
        }
    }

    /// Synchronize the authoritative gameplay pause marker for this exact worker
    /// job against the actor's real pause ownership and currently running games.
    /// Never modifies another job, never steals `PauseOrigin::Manual`, and gives
    /// storage/manual/sleep pauses precedence without unpausing any worker.
    pub(crate) fn sync_game_pause(
        &mut self,
        job: u64,
        owns_gameplay_pause: bool,
        active_games: impl IntoIterator<Item = AppId>,
    ) -> bool {
        let Some(w) = self.worker.as_mut().filter(|w| w.job == job) else { return false };
        let storage_paused = self.paused.is_some_and(|(app, _)| app == w.app_id);
        if w.pause_origin == Some(PauseOrigin::Manual) {
            return false;
        }
        if !owns_gameplay_pause || storage_paused {
            if w.pause_origin == Some(PauseOrigin::GameplayPolicy) || !w.games.is_empty() {
                if w.pause_origin == Some(PauseOrigin::GameplayPolicy) {
                    w.pause_origin = None;
                }
                w.games.clear();
                return true;
            }
            return false;
        }
        if w.pause_origin.is_some() && w.pause_origin != Some(PauseOrigin::GameplayPolicy) {
            return false;
        }
        let next: std::collections::BTreeSet<AppId> = active_games
            .into_iter()
            .filter(|&game| game != 0)
            .collect();
        if next.is_empty() {
            if w.pause_origin == Some(PauseOrigin::GameplayPolicy) || !w.games.is_empty() {
                w.pause_origin = None;
                w.games.clear();
                return true;
            }
            return false;
        }
        let changed = w.pause_origin != Some(PauseOrigin::GameplayPolicy) || w.games != next;
        w.pause_origin = Some(PauseOrigin::GameplayPolicy);
        w.games = next;
        changed
    }

    pub(crate) fn set_free_tool_license(&mut self, projection: FreeToolLicenseProjection) {
        if projection.owner == 0 || projection.login_epoch == 0 || projection.app_id == 0 {
            return;
        }
        self.free_tool_licenses.insert(projection.app_id, projection);
    }

    pub(crate) fn clear_free_tool_license(&mut self, owner: model::SteamId, app_id: AppId) -> bool {
        if self.free_tool_licenses.get(&app_id).is_some_and(|p| p.owner == owner) {
            self.free_tool_licenses.remove(&app_id).is_some()
        } else {
            false
        }
    }

    pub(crate) fn clear_all_free_tool_licenses(&mut self) -> bool {
        let had = !self.free_tool_licenses.is_empty();
        self.free_tool_licenses.clear();
        had
    }

    pub fn free_tool_waiting_membership(&self, owner: model::SteamId, login_epoch: u64, app_id: AppId) -> bool {
        self.free_tool_licenses.get(&app_id).is_some_and(|p| {
            p.matches_scope(owner, login_epoch, app_id, None)
                && p.state == FreeToolLicenseState::AwaitingMembership
        })
    }

    pub fn free_tool_hold_state(
        &self,
        owner: model::SteamId,
        login_epoch: u64,
        row: &Row,
    ) -> Option<FreeToolLicenseState> {
        if !matches!(row.reason, Reason::NotReady) {
            return None;
        }
        let projection = self.free_tool_licenses.get(&row.request.app_id)?;
        projection
            .matches_scope(owner, login_epoch, row.request.app_id, Some(row.row_id))
            .then_some(projection.state)
    }

    /// Only the exact worker actually paused for play may be resumed at
    /// game exit. User actions supersede all outstanding automatic pauses.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn game_pause(&mut self, job: u64, game: AppId, playing: bool, paused: bool) -> bool {
        let Some(w) = self.worker.as_mut().filter(|w| w.job == job) else { return false };
        if playing {
            if game == 0 { return false; }
            if w.pause_origin == Some(PauseOrigin::GameplayPolicy) {
                // More games or a duplicate start while the worker pause ack is pending.
                w.games.insert(game);
                return false;
            }
            if paused || w.pause_origin.is_some() { return false; }
            w.pause_origin = Some(PauseOrigin::GameplayPolicy);
            w.games.insert(game);
            true
        } else if w.pause_origin == Some(PauseOrigin::GameplayPolicy)
            && w.games.remove(&game) && w.games.is_empty() {
            w.pause_origin = None;
            paused
        } else {
            false
        }
    }

    pub(crate) fn hold(&mut self, request: InstallRequest, reason: Reason) -> u64 {
        let cause = matches!(reason, Reason::PausedFailure(_)).then_some(PausedFailureCause::Unknown);
        self.hold_with_cause(request, reason, cause)
    }

    fn hold_with_cause(
        &mut self,
        mut request: InstallRequest,
        reason: Reason,
        paused_failure_cause: Option<PausedFailureCause>,
    ) -> u64 {
        if let Some(t) = request.target.as_mut() { t.retry = None; }
        let (reason, paused_failure_cause) = if request.target.is_none() {
            (Reason::Legacy, None)
        } else {
            let cause = matches!(reason, Reason::PausedFailure(_))
                .then_some(paused_failure_cause.unwrap_or(PausedFailureCause::Unknown));
            (reason, cause)
        };
        let row_id = ticket();
        self.rows.push(Row {
            request,
            reason,
            step: Step::Idle,
            row_id,
            ticket: row_id,
            commit_failed: false,
            prompt: 0,
            network_ticket: None,
            paused_failure_cause,
        });
        self.prune_reconnect();
        row_id
    }

    pub(crate) fn load(input: std::io::Result<Vec<u8>>) -> Self {
        match input {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Ok(bytes) => Self::decode(&bytes).unwrap_or_else(|| Self { unreadable: true, ..Self::default() }),
            _ => Self { unreadable: true, ..Self::default() },
        }
    }

    fn decode(bytes: &[u8]) -> Option<Self> {
        let mut state = Self::default();
        for item in serde_json::from_slice::<Vec<Value>>(bytes).ok()? {
            if let Some(marker) = item.get("skip_auto") {
                let Some(id) = marker.as_u64().and_then(|v| AppId::try_from(v).ok()) else {
                    // Even a malformed marker must not fall through to InstallRequest.
                    state.damaged = true;
                    state.unknown.push(item);
                    continue;
                };
                // A positional array also deserializes into a Rust struct. Only
                // the named object form is a known release on disk.
                let release = item.get("release").filter(|v| v.is_object())
                    .and_then(|v| <Release as serde::Deserialize>::deserialize(v).ok())
                    .filter(|r| item.get("app_id").is_none() && r.valid_for(&r.branch));
                state.suppress(id, release.clone());
                state.dismissed.get_mut(&id)?.metadata.keep(release, item);
                continue;
            }
            let request = serde_json::from_value::<InstallRequest>(item.clone()).or_else(|e| {
                // Old or unreadable identity: keep the request, never guess
                // whether the original was a new install or an update.
                let mut fallback = item.clone();
                fallback.as_object_mut().ok_or(e)?.remove("target");
                serde_json::from_value(fallback)
            });
            let Ok(req) = request else {
                state.damaged = true;
                state.unknown.push(item);
                continue;
            };
            // Legacy pause intent can survive alongside a newer transfer tag.
            // A mixed-format row is not a transport-owned retry receipt.
            let held = item.get("held");
            let legacy_paused = item.get("paused").and_then(Value::as_bool) == Some(true);
            let legacy_failure = item.get("paused_failure").and_then(Value::as_bool) == Some(true);
            let failure_fields = ["pause_cause", "pause_storage", "pause_error"]
                .into_iter().any(|key| item.get(key).is_some());
            let malformed_pause = ["paused", "paused_failure"].into_iter()
                .any(|key| item.get(key).is_some_and(|v| v.as_bool().is_none()));
            let mixed_transfer = held.is_some_and(|v| v == "transfer");
            let (reason, paused_cause) = match held {
                _ if held.is_some_and(|v| v == "paused_failed")
                    || (legacy_failure && (held.is_none() || mixed_transfer
                        || held.is_some_and(|v| v == "paused")))
                    || (mixed_transfer && failure_fields) => decode_paused_failure(&item),
                _ if legacy_paused && (held.is_none() || mixed_transfer) => (Reason::Paused, None),
                None if req.target.as_ref().is_some_and(Target::restorable) => (Reason::Saved, None),
                None => (Reason::Storage(StorageError::ConfirmationRequired.to_string()), None),
                Some(value) if value == "paused" => (Reason::Paused, None),
                Some(value) if value == "transfer" => (
                    Reason::Transfer(
                        item.get("transfer_error")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    ),
                    None,
                ),
                Some(value) if value == "version" => (Reason::ReleaseChanged, None),
                Some(value) if value == "waiting" => (Reason::NotReady, None),
                Some(value) => (
                    Reason::Storage(value.as_str().map(str::to_owned)
                        .unwrap_or_else(|| StorageError::ConfirmationRequired.to_string())),
                    None,
                ),
            };
            let resumable_network = matches!(&reason, Reason::Transfer(_))
                && !legacy_paused && !legacy_failure && !failure_fields && !malformed_pause
                && item.get("retry_on_reconnect").and_then(Value::as_bool) == Some(true);
            state.hold_with_cause(req, reason, paused_cause);
            if resumable_network {
                state.rows.last_mut()?.network_ticket = Some(NetworkTicket { key: ticket(), source_job: None });
            }
        }
        for mark in state.dismissed.values_mut() {
            mark.metadata.dedup();
        }
        // Old snapshots may have the typed retry hint before or after a
        // cancellation. Clearing the hint in memory is format-compatible.
        state.retire_cancelled_reconnects(None);
        Some(state)
    }

    pub(crate) fn encode(&self, active: Option<&InstallRequest>, paused: bool, queue: &VecDeque<InstallRequest>) -> std::io::Result<Vec<u8>> {
        if self.unreadable {
            return Err(std::io::Error::other("refusing to replace an unreadable queue"));
        }
        let mut list = Vec::new();
        if let Some(req) = active {
            let mut item = serde_json::to_value(req)?;
            if let Some(error) = self.active_storage_pause(req.app_id) {
                // Use the same typed, non-reconnectable on-disk form as the
                // existing terminal paused failure. Even if another controller
                // owned the old paused bit, this exact disk error holds recovery.
                item["held"] = "paused_failed".into();
                item["pause_cause"] = "storage".into();
                item["pause_storage"] = error.to_string().into();
            } else if paused {
                item["held"] = "paused".into();
            }
            list.push(item);
        }
        for req in queue {
            list.push(serde_json::to_value(req)?);
        }
        for row in &self.rows {
            let mut item = serde_json::to_value(&row.request)?;
            match &row.reason {
                Reason::Saved if matches!(row.step, Step::Idle) => {}
                Reason::PausedFailure(detail) => {
                    item["held"] = "paused_failed".into();
                    let cause = row.paused_failure_cause().unwrap_or(PausedFailureCause::Unknown);
                    match cause {
                        PausedFailureCause::Storage => {
                            item["pause_cause"] = "storage".into();
                            if let Some(error) = detail { item["pause_storage"] = error.clone().into(); }
                        }
                        PausedFailureCause::Transfer => {
                            item["pause_cause"] = "transfer".into();
                            if let Some(error) = detail { item["pause_error"] = error.clone().into(); }
                        }
                        PausedFailureCause::Unknown => {
                            item["pause_cause"] = "unknown".into();
                            if let Some(error) = detail { item["pause_error"] = error.clone().into(); }
                        }
                    }
                }
                Reason::Paused => item["held"] = "paused".into(),
                Reason::Transfer(reason) => {
                    item["held"] = "transfer".into();
                    item["transfer_error"] = reason.clone().into();
                    if row.reconnect_ticket().is_some() {
                        item["retry_on_reconnect"] = true.into();
                    }
                }
                Reason::ReleaseChanged => item["held"] = "version".into(),
                Reason::Storage(reason) => item["held"] = reason.clone().into(),
                _ => item["held"] = "waiting".into(),
            }
            list.push(item);
        }
        for skip in self.skipped() {
            if skip.unknown { skip.metadata.write(&mut list, skip.app_id, None); }
            for release in &skip.releases {
                skip.metadata.write(&mut list, skip.app_id, Some(release));
            }
        }
        list.extend_from_slice(&self.unknown);
        Ok(serde_json::to_vec_pretty(&list)?)
    }

    pub(crate) fn restore(&mut self, queue: &mut VecDeque<InstallRequest>, eligible: impl Fn(AppId) -> bool) {
        // A duplicate can precede its paused sibling in an old snapshot.
        // Keep ambiguous entries for explicit review in either order.
        let mut seen = std::collections::BTreeSet::new();
        let duplicates: std::collections::BTreeSet<_> = self.rows.iter()
            .map(|r| r.request.app_id).filter(|id| !seen.insert(*id)).collect();
        for mut row in std::mem::take(&mut self.rows) {
            if matches!(row.reason, Reason::Saved) && matches!(row.step, Step::Idle) {
                if !duplicates.contains(&row.request.app_id) && eligible(row.request.app_id)
                    && !self.skip_auto(row.request.app_id, frozen(&row.request))
                    && !queue.iter().any(|q| q.app_id == row.request.app_id)
                {
                    queue.push_back(row.request);
                    continue;
                }
                row.reason = if self.has_skip(row.request.app_id) { Reason::ReleaseChanged } else { Reason::NotReady };
            }
            self.rows.push(row);
        }
    }

    /// Retire only automatic recovery for this exact human review receipt.
    /// The caller owns validation of the user's intent and durable persistence;
    /// this neither queues a request nor changes the row's review state.
    pub(crate) fn revoke_reconnect_for_review_ticket(&mut self, review_ticket: u64) -> bool {
        let revoked = self.rows.iter_mut().find(|row| row.ticket == review_ticket)
            .and_then(|row| row.network_ticket.take()).is_some();
        if revoked { self.prune_reconnect(); }
        revoked
    }

    pub(crate) fn reject_commit(&mut self, key: u64) {
        if let Some(skip) = self.dismissed.values_mut().find(|skip| skip.ticket == key) {
            skip.ticket = ticket();
            skip.commit_failed = true;
        }
        if let Some(row) = self.rows.iter_mut().find(|row| row.ticket == key || row.network_ticket.is_some_and(|t| t.key == key)) {
            row.network_ticket = None;
            row.ticket = ticket();
            row.commit_failed = true;
            self.prune_reconnect();
        }
    }

    // True requests a durable commit; only a successful enqueue may dispatch.
    pub(crate) fn resolve(&mut self, key: u64, visit: u64, action: Action, ready: bool, queue: &mut VecDeque<InstallRequest>) -> bool {
        self.resolve_with_storage(key, visit, action, ready, queue, (Target::review, Target::check))
    }

    fn resolve_with_storage(
        &mut self,
        key: u64,
        visit: u64,
        action: Action,
        ready: bool,
        queue: &mut VecDeque<InstallRequest>,
        (review, check): (
            impl FnOnce(&InstallRequest) -> Result<Target, StorageError>,
            impl FnOnce(&Target, AppId) -> Result<(), StorageError>,
        ),
    ) -> bool {
        self.resolve_with_admission(key, visit, action, ready, queue, (review, check),
            super::odin::allows_network_recovery)
    }

    // Production session passes its own exact gate so the third (pre-volume)
    // check can return a correlated closed-window outcome. Other callers
    // preserve the original policy and storage checks.
    pub(crate) fn resolve_for_session(
        &mut self, key: u64, visit: u64, action: Action, ready: bool,
        queue: &mut VecDeque<InstallRequest>, allow_network: impl FnOnce() -> bool,
    ) -> bool {
        self.resolve_with_admission(key, visit, action, ready, queue,
            (Target::review, Target::check), allow_network)
    }

    fn resolve_with_admission(
        &mut self,
        key: u64,
        visit: u64,
        action: Action,
        ready: bool,
        queue: &mut VecDeque<InstallRequest>,
        (review, check): (
            impl FnOnce(&InstallRequest) -> Result<Target, StorageError>,
            impl FnOnce(&Target, AppId) -> Result<(), StorageError>,
        ),
        allow_network: impl FnOnce() -> bool,
    ) -> bool {
        if self.visit() != visit { return false; }
        if let Some(skip) = self.dismissed.values_mut().find(|s| s.ticket == key) {
            let id = skip.app_id;
            match action {
                Action::AskEnable => skip.prompt = Some(visit),
                Action::Back => skip.prompt = None,
                Action::Enable if skip.confirming(visit) => {
                    // Do not enqueue a request or trigger a scan here.
                    self.failed.remove(&id);
                    self.dismissed.remove(&id);
                    return true;
                }
                _ => return false,
            }
            skip.commit_failed = false;
            skip.ticket = ticket();
            return false;
        }
        // Reconnect uses the same transaction/rollback, release check and worker
        // pump as an explicit Confirm, but cannot approve a storage rebind.
        if action == Action::Confirm && let Some(i) = self.rows.iter().position(|r| r.reconnect_ticket() == Some(key)) {
            let req = &self.rows[i].request;
            let id = req.app_id;
            if !ready || !self.catalog_ready || self.unreadable || self.damaged || self.unsaved
                || self.rows.iter().filter(|r| r.request.app_id == id).count() != 1
                || self.worker.is_some() || !queue.is_empty() || !self.allowed(req, frozen(req), false, self.catalog_ready) {
                return false;
            }
            if !allow_network() { return false; }
            if let Err(reason) = Target::check_reconnect(req) {
                let row = &mut self.rows[i];
                row.reason = Reason::Storage(reason.to_string());
                row.paused_failure_cause = None;
                row.network_ticket = None;
                row.ticket = ticket();
            } else {
                queue.push_back(self.rows.remove(i).request);
                self.refresh_queue_revision();
            }
            self.prune_reconnect();
            return true;
        }
        let Some(index) = self.rows.iter().position(|r| r.ticket == key) else { return false };
        if matches!(action, Action::Review | Action::Confirm)
            && self.worker.as_ref().is_some_and(|w| w.app_id == self.rows[index].request.app_id)
        { return false; }
        // A same-AppId persisted queue can retain both a stale failure and a
        // separate manual pause. Confirming the former is not consent to bypass
        // the latter. Permit an explicit review of the exact paused row, while
        // requiring other independent held rows to stay inert.
        let paused_sibling = self.rows.iter().enumerate().any(|(other, row)| {
            other != index && row.request.app_id == self.rows[index].request.app_id
                && matches!(row.reason, Reason::Paused | Reason::PausedFailure(_))
        });
        let row = &mut self.rows[index];
        if row.prompt != visit {
            row.prompt = visit;
            row.step = Step::Idle;
        }
        let id = row.request.app_id;
        match (action, &row.step) {
            (Action::AskRemove, Step::Idle) => row.step = Step::Removing,
            (Action::Back, _) => row.step = Step::Idle,
            (Action::Remove, Step::Removing) => {
                let removed = self.rows.remove(index);
                self.dismiss(&removed.request);
                return true;
            }
            (Action::Review, Step::Idle) if row.request.target.is_some() => {
                if !ready {
                    row.manual_review_blocked(None);
                } else {
                    match review(&row.request) {
                        Ok(candidate) => row.step = Step::Review(candidate),
                        Err(e) => row.manual_review_blocked(Some(e)),
                    }
                }
            }
            (Action::Confirm, Step::Review(candidate)) => {
                if !ready || paused_sibling || queue.iter().any(|q| q.app_id == id) {
                    row.manual_review_blocked(None);
                } else if let Err(e) = check(candidate, id) {
                    row.manual_review_blocked(Some(e));
                } else {
                    row.request.target = Some(candidate.clone());
                    let confirmed = self.rows.remove(index);
                    if self.free_tool_licenses.get(&id).is_some_and(|p| p.row_id == Some(confirmed.row_id)) {
                        self.free_tool_licenses.remove(&id);
                    }
                    queue.push_back(confirmed.request);
                    // The caller commits this path without save_downloads.
                    self.refresh_queue_revision();
                    self.prune_reconnect();
                    return true;
                }
                row.step = Step::Idle;
            }
            _ => return false,
        }
        // An accepted human action supersedes this attempt's reconnect right.
        // Commit its revocation even without enqueueing: otherwise a restart
        // can restore the old retry_on_reconnect flag from the saved queue.
        row.commit_failed = false;
        let revoked_reconnect = self.revoke_reconnect_for_review_ticket(key);
        self.rows[index].ticket = ticket();
        revoked_reconnect
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(branch: &str, build_id: u64) -> model::OwnedApp {
        model::OwnedApp {
            app_id: 17, branches: vec![model::Branch { name: branch.into(), build_id, ..Default::default() }],
            ..Default::default()
        }
    }

    // Synthetic identity only. No call to preview, check, the network or a real game library.
    fn request(branch: &str) -> InstallRequest {
        serde_json::from_value(serde_json::json!({
            "app_id":17, "library":"/sample", "steam_root":"/base", "branch":branch,
            "language":"schinese", "skip_dlc":[],
            "target":{"library":{
                "root":"/sample","canonical":"/sample","boot":"fixture","mount":1,
                "unique_mount":5,"mount_point":"/","device":1,"root_inode":7,"apps_inode":8
            },"folder":"Example","update":true}
        })).unwrap()
    }

    fn live() -> Queue {
        Queue { catalog_ready: true, ..Queue::default() }
    }

    #[test]
    fn w53_manual_pause_projection_is_exact_worker_and_not_a_policy_pause() {
        let mut queue = live();
        let item = |job, pause_origin| Worker {
            app_id: 17, job, pause_origin, games: Default::default(), frozen: None, persisted: false,
        };
        assert!(!queue.worker_manually_paused((17, 41)));
        queue.worker = Some(item(41, None));
        queue.manual_control(17, true);
        assert!(queue.worker_manually_paused((17, 41)));
        assert!(!queue.worker_manually_paused((18, 41)));
        assert!(!queue.worker_manually_paused((17, 42)));
        queue.manual_control(17, false);
        assert!(!queue.worker_manually_paused((17, 41)));
        for origin in [PauseOrigin::GameplayPolicy, PauseOrigin::Sleep, PauseOrigin::ScheduleWindow] {
            queue.worker = Some(item(42, Some(origin)));
            assert!(!queue.worker_manually_paused((17, 42)));
        }
        queue.worker = Some(item(42, Some(PauseOrigin::Manual)));
        assert!(!queue.worker_manually_paused((17, 41)));
        assert!(queue.worker_manually_paused((17, 42)));
    }

    #[test]
    fn m29w_pause_cause_round_trip_keeps_class_but_retires_old_row_tickets() {
        let mut q = live();
        let unknown = q.hold(request("public"), Reason::PausedFailure(None));
        let mut disk_req = request("public");
        disk_req.app_id = 18;
        let storage = q.hold_with_cause(
            disk_req, Reason::PausedFailure(Some("synthetic".into())), Some(PausedFailureCause::Storage),
        );
        assert_ne!(unknown, storage);
        let expected = [(17, unknown, PausedFailureCause::Unknown), (18, storage, PausedFailureCause::Storage)];
        let restored = Queue::decode(&q.encode(None, false, &VecDeque::new()).unwrap()).unwrap();
        for (app, old, cause) in expected {
            let original = q.rows.iter().find(|row| row.request.app_id == app).unwrap();
            assert_eq!((original.row_id, original.ticket, original.paused_failure_cause()), (old, old, Some(cause)));
            let new = restored.rows.iter().find(|row| row.request.app_id == app).unwrap();
            assert_eq!(new.paused_failure_cause(), Some(cause));
            assert!(new.row_id != unknown && new.row_id != storage);
            assert_eq!(new.ticket, new.row_id);
            assert!(new.reconnect_ticket().is_none());
        }
    }

    #[test]
    fn w106_manual_current_dispatch_does_not_grant_catalog_or_background_readiness() {
        let mut q=Queue::default();
        let successful=app("public",7);
        let mut req=request("public");
        assert!(q.admit_manual(&mut req,None));
        assert!(!q.dispatch(&mut req,&successful));
        assert!(q.dispatch_manual_current(&mut req,&successful));
        assert!(!q.catalog_ready);
        assert_eq!(frozen(&req),Some(&Release{branch:"public".into(),build_id:7}));
        q.complete(17,Some(&req),Ok(()));
        assert!(!q.dispatch(&mut request("public"),&successful)); // auto/restore remains gated
    }

    #[test]
    fn w106_manual_current_dispatch_preserves_frozen_release_and_dismissed_hold() {
        let old=app("public",7);
        let current=app("public",8);
        let mut q=live();
        let mut req=request("public");
        q.pin(&mut req,Some(&old));
        q.catalog_ready=false;
        assert!(q.admit_manual(&mut req,None));
        assert!(!q.dispatch_manual_current(&mut req,&current)); // pinned selection changed
        assert!(!q.dispatch_manual_current(&mut request("public"),&app("public",0)));
        q.dismiss(&req);
        let mut fresh_request=request("public");
        assert!(q.admit_manual(&mut fresh_request,None));
        // A cancellation after the explicit click revokes the pending consent.
        q.dismiss(&req);
        assert!(!q.dispatch_manual_current(&mut fresh_request,&old));
        q.hold(req,Reason::Saved);
        assert!(!q.dispatch_manual_current(&mut request("public"),&current)); // held review is still required
        assert!(!q.catalog_ready);
        assert!(q.worker().is_none());
    }

    #[test]
    fn w109_manual_late_metadata_spends_only_the_marker_seen_at_selection() {
        let old=app("public",7);
        let mut q=Queue::default();
        let mut req=request("public");
        q.dismiss(&req);
        assert!(q.admit_manual(&mut req,None));
        assert!(req.target.as_ref().unwrap().retry.is_none());
        assert!(q.skip_auto(req.app_id,None));
        assert!(!q.dispatch(&mut request("public"),&old));
        assert!(q.dispatch_manual_current(&mut req,&old));
        let target=req.target.as_ref().unwrap();
        assert_eq!(target.release, Release::lookup("public",&old.branches));
        assert_eq!(target.retry,Some(q.dismissed[&req.app_id].row_id));
        assert!(!q.catalog_ready);
        assert!(q.skip_auto(req.app_id,target.release.as_ref()));
    }

    #[test]
    fn reviewed_cancel_cannot_follow_dequeue_requeue_or_replacement_worker() {
        let mut q = live();
        let mut pending = VecDeque::from([request("public")]);
        assert_eq!(q.queued_target(), None);
        q.refresh_queue_revision();
        let remove = q.queued_target().unwrap();
        assert!(q.matches_cancel(17, remove, Some((99, false)), Some(99), &pending));
        q.refresh_queue_revision();
        assert!(!q.matches_cancel(17, remove, None, None, &pending));
        let remove = q.queued_target().unwrap();
        let mut req = pending.pop_front().unwrap();
        assert!(!q.matches_cancel(17, remove, None, None, &pending));
        assert!(q.dispatch(&mut req, &app("public", 13)));
        let active = Some((17, false));
        assert!(!q.matches_cancel(17, remove, active, Some(17), &pending));
        let cancel = CancelTarget::Active { job: q.worker().unwrap().1, paused: false };
        assert!(q.matches_cancel(17, cancel, active, Some(17), &pending));
        assert!(!q.matches_cancel(17, cancel, active, None, &pending));
        assert!(!q.matches_cancel(17, cancel, Some((17, true)), Some(17), &pending));
        pending.push_back(req.clone());
        assert!(!q.matches_cancel(17, cancel, active, Some(17), &pending));
        assert!(!q.matches_cancel(17, remove, active, Some(17), &pending));
        pending.clear();
        q.complete(17, Some(&req), Ok(()));
        assert!(!q.matches_cancel(17, cancel, None, None, &pending));
        assert!(q.dispatch(&mut req, &app("public", 13)));
        assert!(!q.matches_cancel(17, cancel, active, Some(17), &pending));
        assert!(q.worker().is_some() && !q.has_skip(17));
    }

    #[test]
    fn unverified_nonpublic_branch_cannot_dispatch_public_content() {
        let mut locked = app("beta", 9);
        locked.branches[0].password = true;
        let mut duplicate = app("beta", 9);
        duplicate.branches.push(model::Branch { name: "beta".into(), build_id: 10, ..Default::default() });
        for unavailable in [locked, duplicate, app("beta", 0), app("Beta", 9), app("public", 9)] {
            let mut q = live();
            let mut req = request("beta");
            q.pin(&mut req, Some(&unavailable));
            assert!(!q.dispatch(&mut req, &unavailable));
            assert!(q.worker().is_none());
        }
        assert!(live().dispatch(&mut request("beta"), &app("beta", 9)));
        assert!(live().dispatch(&mut request("public"), &app("public", 0)));
    }

    #[test]
    fn refresh_keeps_same_release_pending_and_restores_saved_jobs_only_once() {
        for saved in [false, true] {
            let mut q = live();
            let mut pending = VecDeque::new();
            let mut req = request("public");
            let current = app("public", 14);
            q.pin(&mut req, Some(&current));
            if saved { q.hold(req, Reason::Saved); } else { pending.push_back(req); }
            let (mut fresh, mut restored) = (true, true);
            assert!(q.begin_catalog_refresh(&mut fresh, &mut restored));
            assert!(!fresh && !q.catalog_ready);
            assert_eq!(restored, !saved);
            assert!(!q.begin_catalog_refresh(&mut fresh, &mut restored));
            assert_eq!(pending.len(), usize::from(!saved));
            assert_eq!(q.rows.len(), usize::from(saved));

            q.catalog_ready = true;
            if !restored { q.restore(&mut pending, |_| true); }
            q.restore(&mut pending, |_| true);
            assert!(q.rows.is_empty());
            let mut req = pending.pop_front().unwrap();
            assert!(pending.is_empty());
            assert!(q.dispatch(&mut req, &current));
        }
    }

    fn restart(q: &Queue, pending: &VecDeque<InstallRequest>) -> Queue {
        Queue::load(Ok(q.encode(None, false, pending).unwrap()))
    }

    fn action(q: &mut Queue, ticket: u64, visit: u64, action: Action) -> bool {
        let mut pending = VecDeque::new();
        let committed = q.resolve(ticket, visit, action, false, &mut pending);
        assert!(pending.is_empty(), "never recreate a removed task");
        committed
    }

    #[test]
    fn ordinary_cancel_survives_restart_without_blocking_a_new_verified_release() {
        let mut q = live();
        let mut req = request("beta");
        q.pin(&mut req, Some(&app("beta", 14)));
        q.dismiss(&req);
        let mut q = restart(&q, &VecDeque::new());
        assert!(q.rows.is_empty());
        let proposed = |name: &str, build: u64| Release { branch: String::from(name), build_id: build };
        assert!(q.skip_auto(17, Some(&proposed("beta", 15))), "cached apps do not lift a cancellation");
        q.catalog_ready = true;
        assert!(q.skip_auto(17, Some(&proposed("beta", 14))));
        assert!(q.skip_auto(17, None));
        assert!(!q.skip_auto(17, Some(&proposed("beta", 15))));
        assert!(!q.skip_auto(17, Some(&proposed("public", 14))));
        assert!(!q.skip_auto(18, None));
    }

    #[test]
    fn removing_a_failed_worker_uses_its_pinned_build_even_after_refresh() {
        let mut q = live();
        let mut req = request("public");
        q.pin(&mut req, Some(&app("public", 12)));
        assert!(q.dispatch(&mut req, &app("public", 12)));
        q.finish(17, Some(&req), false);
        q.hold(req, Reason::Storage("full".into()));
        let mut q = restart(&q, &VecDeque::new());
        let key = q.rows[0].ticket;
        assert!(!action(&mut q, key, 0, Action::AskRemove));
        let key = q.rows[0].ticket;
        assert!(action(&mut q, key, 0, Action::Remove));
        let skip = q.skipped().next().unwrap();
        assert_eq!(skip.releases[0].build_id, 12);
        assert!(q.rows.is_empty());
    }

    #[test]
    fn revalidate_before_dispatch_after_waiting_behind_another_game() {
        let mut q = live();
        let mut req = request("public");
        q.pin(&mut req, Some(&app("public", 12)));
        q.dismiss(&req);
        q.pin(&mut req, Some(&app("public", 13)));
        let mut restored = restart(&q, &VecDeque::from([req]));
        restored.catalog_ready = true;
        let mut pending = VecDeque::new();
        restored.restore(&mut pending, |_| true);
        let mut req = pending.pop_front().unwrap();
        assert!(!restored.dispatch(&mut req, &app("public", 12)));
        assert!(!restored.dispatch(&mut req, &app("public", 0)));
        assert!(!restored.dispatch(&mut req, &app("beta", 13)));
        assert!(restored.dispatch(&mut req, &app("public", 13)));
        assert!(restored.has_skip(17));
    }

    #[test]
    fn old_or_unreadable_release_requires_explicit_enable_without_enqueue() {
        for input in [
            r#"[{"skip_auto":17}]"#,
            r#"[{"skip_auto":17,"release":{"branch":"beta","build_id":0}}]"#,
            r#"[{"skip_auto":17,"release":"bad"}]"#,
        ] {
            let mut q = Queue::decode(input.as_bytes()).unwrap();
            q.catalog_ready = true;
            let candidate = Release::lookup("beta", &app("beta", 45).branches);
            assert!(q.skip_auto(17, candidate.as_ref()));
            let key = q.dismissed[&17].ticket;
            assert!(!action(&mut q, key, 0, Action::Enable));
            assert!(!action(&mut q, key, 0, Action::AskEnable));
            assert!(!action(&mut q, key, 0, Action::Enable));
            let next = q.dismissed[&17].ticket;
            q.reject_commit(next);
            assert!(q.dismissed[&17].commit_failed);
            assert!(!action(&mut q, next, 0, Action::Enable));
            let current = q.dismissed[&17].ticket;
            assert!(action(&mut q, current, 0, Action::Enable));
            assert!(restart(&q, &VecDeque::new()).is_empty());
        }
    }

    fn release(build: u64) -> Release { Release { branch: "public".into(), build_id: build } }

    fn marked(build: u64) -> Queue {
        let mut q = live();
        q.suppress(17, Some(release(build)));
        q
    }

    fn skip_metadata(rows: Value) -> Queue {
        let mut q = Queue::load(Ok(serde_json::to_vec(&rows).unwrap()));
        assert!(!q.unreadable);
        q.catalog_ready = true;
        q
    }

    fn encoded_markers(q: &Queue) -> Vec<Value> {
        serde_json::from_slice(&q.encode(None, false, &VecDeque::new()).unwrap()).unwrap()
    }

    #[test]
    fn skip_metadata_roundtrips_and_unknown_release_never_narrows() {
        let typed = serde_json::json!({"skip_auto":17,"release":{"branch":"public","build_id":u64::MAX,"future":42},"other":[true,null]});
        let old = serde_json::json!({"skip_auto":17,"future":{"label":"opaque-value"}});
        let opaque = serde_json::json!({"skip_auto":17,"release":{"build":"unknown","retry":123}});
        let input = serde_json::json!([typed,old,opaque,old]);
        let mut q = skip_metadata(input);
        assert_eq!(q.dismissed[&17].releases, [release(u64::MAX)]);
        assert!(!format!("{:?}", q.dismissed[&17]).contains("opaque-value"));
        for _ in 0..3 {
            assert!(q.skip_auto(17, Some(&release(55))));
            let next = app("public", 55);
            let mut req = request("public");
            q.pin(&mut req, Some(&next));
            assert!(!q.dispatch(&mut req, &next));
            let rows = encoded_markers(&q);
            assert_eq!(rows, [old.clone(), opaque.clone(), typed.clone()]);
            q = skip_metadata(Value::Array(rows));
        }
    }

    #[test]
    fn skip_metadata_unrecognized_release_shapes_stay_blocked() {
        for raw in [
            serde_json::json!(["public",12]), serde_json::json!(null),
            serde_json::json!({"branch":" public","build_id":12}),
            serde_json::json!({"branch":"public","build_id":0}),
            serde_json::json!({"branch":"public","build_id":"12"}),
        ] {
            let row = serde_json::json!({"skip_auto":17,"release":raw});
            let q = skip_metadata(serde_json::json!([row]));
            assert!(q.dismissed[&17].releases.is_empty());
            assert!(q.skip_auto(17, Some(&release(13))));
            assert_eq!(encoded_markers(&q), [row]);
        }
    }

    #[test]
    fn skip_metadata_only_confirmed_enable_clears_owned_rows() {
        let other = serde_json::json!({"skip_auto":18,"extension":1});
        let mut q = skip_metadata(serde_json::json!([
            {"skip_auto":17,"future":true}, {"skip_auto":17,"release":"opaque"},
            {"skip_auto":17,"release":{"branch":"public","build_id":12},"note":1}, other,
            {"other_future_record":9}
        ]));
        let original = encoded_markers(&q);
        let ticket = q.dismissed[&17].ticket;
        assert!(!action(&mut q, ticket, 0, Action::AskEnable));
        assert!(!action(&mut q, ticket, 0, Action::Enable));
        assert_eq!(encoded_markers(&q), original);
        let confirmed = q.dismissed[&17].ticket;
        assert!(action(&mut q, confirmed, 0, Action::Enable));
        let q = restart(&q, &VecDeque::new());
        assert!(!q.has_skip(17) && q.has_skip(18));
        assert_eq!(encoded_markers(&q), [other, serde_json::json!({"other_future_record":9})]);
    }

    #[test]
    fn skip_metadata_manual_success_clears_only_the_acknowledged_release() {
        let newer = serde_json::json!({"skip_auto":17,"release":{"branch":"public","build_id":13},"future":"keep"});
        let mut q = skip_metadata(serde_json::json!([
            {"skip_auto":17,"release":{"branch":"public","build_id":12,"extended":true}},
            {"skip_auto":17,"release":{"branch":"public","build_id":12},"another":1}, newer
        ]));
        assert!(!q.skip_auto(17, Some(&release(14))));
        let chosen = app("public", 12);
        let mut req = request("public");
        assert!(q.admit_manual(&mut req, Some(&chosen)) && q.dispatch(&mut req, &chosen));
        q.dismiss(&req);
        q.finish(17, Some(&req), true);
        assert_eq!(encoded_markers(&q).len(), 3);
        assert!(q.admit_manual(&mut req, Some(&chosen)) && q.dispatch(&mut req, &chosen));
        q.finish(17, Some(&req), true);
        let mut q = restart(&q, &VecDeque::new());
        q.catalog_ready = true;
        assert!(!q.skip_auto(17, Some(&release(12))) && q.skip_auto(17, Some(&release(13))));
        assert_eq!(encoded_markers(&q), [newer]);
    }

    #[test]
    fn skip_metadata_eviction_and_readdition_do_not_revive_old_fields() {
        let mut rows = vec![serde_json::json!({"skip_auto":17,"release":["future"]})];
        for build in 1..=32 {
            let row = serde_json::json!({"skip_auto":17,"release":{"branch":"public","build_id":build},"revision":build});
            rows.extend([row.clone(), row]);
        }
        let mut q = skip_metadata(Value::Array(rows));
        assert_eq!(q.dismissed[&17].releases.len(), RELEASES_PER_APP);
        assert_eq!(encoded_markers(&q).len(), RELEASES_PER_APP + 1);
        q.suppress(17, Some(release(1)));
        let q = restart(&q, &VecDeque::new());
        let rows = encoded_markers(&q);
        assert_eq!(rows.len(), RELEASES_PER_APP + 1);
        assert_eq!(rows.last().unwrap(), &serde_json::json!({"skip_auto":17,"release":release(1)}));
        assert!(rows.iter().all(|m| m.get("revision").is_none_or(|v| v.as_u64().unwrap() > 25)));
        assert!(q.dismissed[&17].unknown);
    }

    #[test]
    fn skip_metadata_cannot_restore_a_job_from_a_mixed_or_malformed_marker() {
        for marker in [serde_json::json!(17), serde_json::json!("unknown")] {
            let mut row = serde_json::to_value(request("public")).unwrap();
            row["skip_auto"] = marker.clone();
            row["release"] = serde_json::json!(release(11));
            let mut q = skip_metadata(serde_json::json!([row]));
            let mut pending = VecDeque::new();
            q.restore(&mut pending, |_| true);
            assert!(q.rows.is_empty() && pending.is_empty());
            assert_eq!(encoded_markers(&q), [row]);
            if marker.is_number() {
                assert!(q.skip_auto(17, Some(&release(12))));
            } else {
                assert!(q.damaged);
            }
        }
    }

    #[test]
    fn newer_attempt_dispatch_failure_crash_and_rollback_keep_previous_skip() {
        let mut q = marked(12);
        let mut req = request("public");
        let next = app("public", 13);
        q.pin(&mut req, Some(&next));
        assert!(q.dispatch(&mut req, &next));
        let mut crash = Queue::load(Ok(q.encode(Some(&req), false, &VecDeque::new()).unwrap()));
        crash.catalog_ready = true;
        let mut pending = VecDeque::new();
        crash.restore(&mut pending, |_| true);
        assert!(!crash.dispatch(&mut pending.pop_front().unwrap(), &app("public", 12)));
        assert!(crash.skip_auto(17, Some(&release(12))));
        q.finish(17, Some(&req), false);
        let mut again = restart(&q, &VecDeque::new());
        again.catalog_ready = true;
        assert!(again.skip_auto(17, Some(&release(12))));
        assert!(!again.skip_auto(17, Some(&release(13))));
        assert!(again.dispatch(&mut req, &next));
        again.finish(17, Some(&req), true);
        assert!(again.skip_auto(17, Some(&release(12))), "success on a different release");
    }

    #[test]
    fn explicit_retry_is_ephemeral_and_only_exact_success_clears_it() {
        let mut q = marked(12);
        let mut req = request("public");
        let chosen = app("public", 12);
        assert!(q.admit_manual(&mut req, Some(&chosen)));
        assert!(q.has_skip(17));
        assert!(q.dispatch(&mut req, &chosen));
        let bytes = q.encode(Some(&req), false, &VecDeque::new()).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("\"retry\""));
        let mut after = Queue::load(Ok(bytes));
        after.catalog_ready = true;
        let mut pending = VecDeque::new();
        after.restore(&mut pending, |_| true);
        assert!(pending.is_empty() && after.has(17) && after.has_skip(17));
        q.finish(17, Some(&req), false);
        assert!(q.has_skip(17));
        assert!(q.admit_manual(&mut req, Some(&chosen)));
        assert!(q.dispatch(&mut req, &chosen));
        q.finish(17, Some(&req), true);
        assert!(!q.has_skip(17));
        assert!(restart(&q, &VecDeque::new()).is_empty());
    }

    #[test]
    fn stale_success_cannot_clear_new_cancellation_or_unknown_marker() {
        let mut q = marked(12);
        let mut req = request("public");
        let chosen = app("public", 12);
        q.admit_manual(&mut req, Some(&chosen));
        assert!(q.dispatch(&mut req, &chosen));
        q.dismiss(&req);
        q.finish(17, Some(&req), true);
        assert!(q.has_skip(17));
        q.admit_manual(&mut req, Some(&chosen));
        assert!(q.dispatch(&mut req, &chosen));
        q.finish(17, None, true);
        assert!(q.has_skip(17));
        q.suppress(17, None);
        q.admit_manual(&mut req, Some(&chosen));
        assert!(q.dispatch(&mut req, &chosen));
        q.finish(17, Some(&req), true);
        assert!(q.dismissed[&17].unknown);
    }

    #[test]
    fn multiple_canceled_builds_are_distinct_bounded_and_survive_restart() {
        let mut q = marked(12);
        q.suppress(17, Some(release(13)));
        let mut q = restart(&q, &VecDeque::new());
        q.catalog_ready = true;
        assert!(q.skip_auto(17, Some(&release(12))));
        assert!(q.skip_auto(17, Some(&release(13))));
        assert!(!q.skip_auto(17, Some(&release(14))));
        let mut req = request("public");
        let selected = app("public", 13);
        q.admit_manual(&mut req, Some(&selected));
        assert!(q.dispatch(&mut req, &selected));
        q.finish(17, Some(&req), true);
        assert!(q.skip_auto(17, Some(&release(12))));
        assert!(!q.skip_auto(17, Some(&release(13))));
        for build in 20..60 {
            q.suppress(17, Some(release(build)));
            q.suppress(17, Some(release(build)));
        }
        let mut q = restart(&q, &VecDeque::new());
        q.catalog_ready = true;
        assert_eq!(q.dismissed[&17].releases.len(), RELEASES_PER_APP);
        assert!(!q.dismissed[&17].unknown);
        assert!(q.skip_auto(17, Some(&release(59))));
        assert!(!q.skip_auto(17, Some(&release(60))));
    }

    #[test]
    fn paused_restart_and_location_review_do_not_silently_change_build() {
        let mut q = marked(12);
        let mut req = request("public");
        let latest = app("public", 13);
        q.pin(&mut req, Some(&latest));
        assert!(q.dispatch(&mut req, &latest));
        let mut q = Queue::load(Ok(q.encode(Some(&req), true, &VecDeque::new()).unwrap()));
        q.catalog_ready = true;
        let mut pending = VecDeque::new();
        q.restore(&mut pending, |_| true);
        assert!(pending.is_empty() && matches!(q.rows[0].reason, Reason::Paused));
        let old = std::collections::HashMap::from([(17, app("public", 12))]);
        let key = q.rows[0].ticket;
        assert!(!q.review_current(key, &old));
        assert!(matches!(q.rows[0].reason, Reason::ReleaseChanged));
        assert!(q.has_skip(17));
        assert_ne!(q.rows[0].ticket, key);
        let current = std::collections::HashMap::from([(17, latest)]);
        assert!(q.review_current(q.rows[0].ticket, &current));
        assert!(q.has_skip(17));
    }

    #[test]
    fn play_exit_never_overrides_manual_resume_then_pause_or_manual_pause_first() {
        let mut q = live();
        let mut req = request("public");
        assert!(q.dispatch(&mut req, &app("public", 13)));
        let (_, job) = q.worker().unwrap();
        assert!(!q.game_pause(job, 1, true, true), "already paused by the user");
        assert!(!q.game_pause(job, 1, false, true));
        assert!(q.game_pause(job, 1, true, false));
        assert!(q.paused_for_game(17));
        q.manual_control(17, false); // resume
        q.manual_control(17, true); // pause
        assert!(!q.game_pause(job, 1, false, true));
        assert!(!q.paused_for_game(17));
        assert!(matches!(Queue::load(Ok(q.encode(Some(&req), true, &VecDeque::new()).unwrap())).rows[0].reason, Reason::Paused));
    }

    #[test]
    fn successful_dispatch_expires_only_that_apps_held_confirmation() {
        let mut q = live();
        let mut req = request("public");
        let mut other = req.clone();
        other.app_id = 19;
        q.hold(req.clone(), Reason::Paused);
        q.hold(other, Reason::Paused);
        let (old, other) = (q.rows[0].ticket, q.rows[1].ticket);
        q.rows[0].step = Step::Review(req.target.clone().unwrap());
        q.rows[1].step = Step::Removing;
        assert!(q.dispatch(&mut req, &app("public", 13)));
        assert_ne!(q.rows[0].ticket, old);
        assert!(matches!(q.rows[0].step, Step::Idle));
        assert_eq!(q.rows[1].ticket, other);
        assert!(matches!(q.rows[1].step, Step::Removing));
        let mut pending = VecDeque::new();
        let (visit, new_ticket) = (q.visit(), q.rows[0].ticket);
        assert!(!q.resolve(old, visit, Action::Confirm, true, &mut pending));
        assert!(!q.resolve(new_ticket, visit, Action::Review, true, &mut pending));
        assert!(pending.is_empty());
    }

    #[test]
    fn game_pause_is_scoped_to_the_original_worker_and_all_active_games() {
        let mut q = live();
        let mut req = request("public");
        assert!(q.dispatch(&mut req, &app("public", 13)));
        let (_, first) = q.worker().unwrap();
        assert!(!q.game_pause(first, 0, true, false));
        assert!(q.game_pause(first, 10, true, false));
        assert!(!q.game_pause(first, 10, true, false)); // same start before pause ack
        assert!(!q.game_pause(first, 11, true, false)); // second game before pause ack
        assert!(!q.game_pause(first, 11, true, true));
        assert!(!q.game_pause(first, 10, false, true));
        assert!(q.game_pause(first, 11, false, true));
        assert!(!q.game_pause(first, 11, false, true));
        assert!(q.game_pause(first, 10, true, false));
        q.finish(17, None, false);
        assert!(q.dispatch(&mut req, &app("public", 13)));
        let (_, second) = q.worker().unwrap();
        assert_ne!(first, second);
        assert!(!q.game_pause(first, 10, false, true));
        assert!(!q.game_pause(second, 10, false, true));
        assert!(!q.game_pause(first, 20, true, false));
    }

    #[test]
    fn manual_pause_survives_manifest_network_and_storage_failures_then_restart() {
        for storage in [None, Some(StorageError::Full)] {
            let mut q = marked(12);
            let mut req = request("public");
            q.pin(&mut req, Some(&app("public", 13)));
            assert!(q.dispatch(&mut req, &app("public", 13)));
            let (_, job) = q.worker().unwrap();
            assert!(q.game_pause(job, 5, true, false));
            q.manual_control(17, false);
            q.manual_control(17, true);
            assert!(q.manually_paused(17));
            assert!(!q.game_pause(job, 5, false, true));
            let failure = match storage {
                Some(err) => super::super::Failure::from(err),
                None => super::super::Failure::from("network error"),
            };
            q.complete(17, Some(&req), Err(&failure));
            assert!(q.worker().is_none() && q.has(17));
            let mut next = restart(&q, &VecDeque::new());
            next.catalog_ready = true;
            let mut pending = VecDeque::new();
            next.restore(&mut pending, |_| true);
            assert!(pending.is_empty() && next.skip_auto(17, Some(&release(14))));
            let Reason::PausedFailure(reason) = &next.rows[0].reason else { panic!("lost user pause") };
            assert_eq!(reason.as_deref(), storage.map(|s| s.to_string()).as_deref());
            assert_eq!(frozen(&next.rows[0].request), Some(&release(13)));
            assert!(next.has_skip(17));
        }
    }

    #[test]
    fn m28y_held_review_and_confirm_keep_manual_pause_and_exact_failed_volume() {
        let mut q = live();
        let mut req = request("public");
        let game = app("public", 13);
        q.pin(&mut req, Some(&game));
        assert!(q.dispatch(&mut req, &game));
        q.manual_control(17, true);
        let full = super::super::Failure::from(StorageError::Full);
        q.complete(17, Some(&req), Err(&full));

        let mut sibling = request("public");
        sibling.app_id = 42;
        sibling.library = "/other-volume".into();
        q.hold(sibling, Reason::Paused);
        let sibling_ticket = q.rows[1].ticket;
        let original = req.target.as_ref().unwrap();
        let mut pending = VecDeque::new();
        let visit = q.visit();
        let row_id = q.rows[0].row_id;
        let mut key = q.rows[0].ticket;

        // No catalog yet: do not probe the disk or replace the last known reason.
        assert!(!q.resolve_with_storage(key, visit, Action::Review, false, &mut pending, (
            |_| panic!("not ready to review"),
            |_, _| panic!("unreviewed confirm"),
        )));
        assert_eq!(q.rows[0].reason.paused_failure_detail(), Some(StorageError::Full.to_string().as_str()));

        // The same original request is rechecked; simulate the target going offline.
        key = q.rows[0].ticket;
        assert!(!q.resolve_with_storage(key, visit, Action::Review, true, &mut pending, (
            |request| {
                assert_eq!(request.app_id, 17);
                assert_eq!(request.target.as_ref(), Some(original));
                Err(StorageError::Unavailable)
            },
            |_, _| panic!("review cannot confirm"),
        )));
        assert_eq!(q.rows[0].reason.paused_failure_detail(), Some(StorageError::Unavailable.to_string().as_str()));
        assert!(q.rows[0].is_storage_paused_failure());
        assert_eq!(q.rows[0].row_id, row_id);
        assert_eq!(q.rows[1].ticket, sibling_ticket);
        assert!(matches!(q.rows[1].reason, Reason::Paused));

        // A fresh review succeeds but the original volume becomes full before
        // confirmation. Revalidation uses this app and reviewed target only.
        assert!(!q.resolve_with_storage(q.rows[0].ticket, visit, Action::Review, true, &mut pending, (
            |request| Ok(request.target.as_ref().unwrap().clone()),
            |_, _| panic!("review cannot confirm"),
        )));
        assert!(matches!(q.rows[0].step(visit), Step::Review(_)));
        assert!(!q.resolve_with_storage(q.rows[0].ticket, visit, Action::Confirm, true, &mut pending, (
            |_| panic!("confirm cannot rebind"),
            |candidate, app| {
                assert_eq!(app, 17);
                assert_eq!(candidate, original);
                Err(StorageError::Full)
            },
        )));
        // Neither the previous review key nor a different visit may probe
        // or spend the latest confirmation.
        for (stale_key, stale_visit) in [(key, visit), (q.rows[0].ticket, visit.wrapping_sub(1))] {
            assert!(!q.resolve_with_storage(stale_key, stale_visit, Action::Confirm, true, &mut pending, (
                |_| panic!("stale confirmation"),
                |_, _| panic!("stale confirmation"),
            )));
        }
        assert!(matches!(q.rows[0].step(visit), Step::Idle));
        assert_eq!(q.rows[0].row_id, row_id);
        assert_eq!(q.rows[0].request.target.as_ref(), Some(original));
        assert!(q.rows[0].reconnect_ticket().is_none());
        assert!(pending.is_empty());

        // No saved pause or failed disk review can queue itself on restart.
        let mut restored = restart(&q, &pending);
        restored.restore(&mut pending, |_| true);
        assert!(pending.is_empty());
        assert_eq!(restored.rows[0].reason.paused_failure_detail(), Some(StorageError::Full.to_string().as_str()));
        assert!(restored.rows[0].is_storage_paused_failure());
        assert_eq!(restored.rows[0].request.target.as_ref(), Some(original));
        assert_eq!(restored.rows[1].request.library, std::path::Path::new("/other-volume"));
    }

    #[test]
    fn m28y_blocked_readback_does_not_erase_known_disk_or_create_pause() {
        for initial in [Reason::Paused, Reason::Storage(StorageError::Full.to_string())] {
            let paused = matches!(initial, Reason::Paused);
            let mut q = live();
            q.hold(request("public"), initial);
            let visit = q.visit();
            let mut pending = VecDeque::new();
            assert!(!q.resolve(q.rows[0].ticket, visit, Action::Review, false, &mut pending));
            if paused {
                assert!(matches!(q.rows[0].reason, Reason::Paused));
            } else {
                assert!(matches!(&q.rows[0].reason, Reason::Storage(text) if text == &StorageError::Full.to_string()));
            }
            assert!(!q.resolve_with_storage(q.rows[0].ticket, visit, Action::Review, true, &mut pending, (
                |_| Err(StorageError::Unavailable),
                |_, _| panic!("review cannot confirm"),
            )));
            if paused {
                assert_eq!(q.rows[0].reason.paused_failure_detail(), Some(StorageError::Unavailable.to_string().as_str()));
        assert!(q.rows[0].is_storage_paused_failure());
            } else {
                assert!(matches!(&q.rows[0].reason, Reason::Storage(text) if text == &StorageError::Unavailable.to_string()));
            }
            assert!(pending.is_empty());
            assert!(q.rows[0].reconnect_ticket().is_none());
        }
    }

    #[test]
    fn m30zb_transfer_hold_keeps_failure_detail_when_review_or_confirm_not_ready() {
        use super::super::failure::{FailureKind, PROXY_AUTH_NOTICE};
        let game = app("public", 13);
        // Auth failures do not get a network capability. Use their real typed
        // worker receipts without making a request; network does get one.
        let failures = [
            super::super::Failure {
                message: PROXY_AUTH_NOTICE.into(),
                kind: FailureKind::ProxyAuth,
                storage: None,
            },
            super::super::Failure {
                message: depot::cdn::CDN_AUTH_TERMINAL_NOTICE.into(),
                kind: FailureKind::CdnAuth,
                storage: None,
            },
            super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset)),
        ];
        for failure in &failures {
            for action in [Action::Review, Action::Confirm] {
                let mut q = live();
                let mut req = request("public");
                q.pin(&mut req, Some(&game));
                assert!(q.dispatch(&mut req, &game));
                q.complete(17, Some(&req), Err(failure));
                assert_eq!(q.rows.len(), 1);
                let original = q.rows[0].request.target.clone();
                let row_id = q.rows[0].row_id;
                let worker_key = q.rows[0].network_ticket.map(|t| t.key);
                assert_eq!(worker_key.is_some(), failure.kind == FailureKind::Network);
                assert_eq!(q.rows[0].reconnect_ticket(), worker_key);
                let first = q.rows[0].ticket;
                let visit = q.visit();
                let mut pending = VecDeque::new();

                if action == Action::Confirm {
                    // Enter Review via the production route. A human review
                    // already revokes reconnect, even if confirmation is delayed.
                    assert_eq!(q.resolve_with_storage(first, visit, Action::Review, true, &mut pending, (
                        |request| {
                            assert_eq!(request.target, original);
                            Ok(request.target.as_ref().unwrap().clone())
                        },
                        |_, _| panic!("review cannot confirm"),
                    )), worker_key.is_some());
                    assert!(matches!(q.rows[0].step(visit), Step::Review(_)));
                    assert_ne!(q.rows[0].ticket, first);
                    assert!(q.rows[0].network_ticket.is_none());
                }
                let key = q.rows[0].ticket;
                // Not-ready is neither consent to resume nor new disk evidence.
                // Verify no storage probe/check or enqueue happens on either route.
                assert_eq!(q.resolve_with_storage(key, visit, action, false, &mut pending, (
                    |_| panic!("unready review cannot probe the target"),
                    |_, _| panic!("unready confirmation cannot check the target"),
                )), action == Action::Review && worker_key.is_some());
                let row = &q.rows[0];
                assert!(matches!(&row.reason, Reason::Transfer(detail) if detail == &failure.message),
                    "lost {:?} detail after {:?}", failure.kind, action);
                assert!(matches!(row.step, Step::Idle));
                assert!(matches!(row.step(visit), Step::Idle));
                assert_eq!(row.row_id, row_id);
                assert_ne!(row.ticket, key);
                assert_eq!(row.request.target, original);
                assert!(row.network_ticket.is_none());
                assert!(row.reconnect_ticket().is_none());
                assert!(!row.commit_failed);
                assert!(pending.is_empty());

                // Neither the old human key nor the revoked worker key can be spent.
                for stale in [Some(key), worker_key].into_iter().flatten() {
                    assert!(!q.resolve_with_storage(stale, visit, Action::Confirm, true, &mut pending, (
                        |_| panic!("stale key cannot review"),
                        |_, _| panic!("stale key cannot confirm"),
                    )));
                }
                let bytes = q.encode(None, false, &pending).unwrap();
                let json: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
                assert_eq!(json.len(), 1);
                assert_eq!(json[0]["held"].as_str(), Some("transfer"));
                assert_eq!(json[0]["transfer_error"].as_str(), Some(failure.message.as_str()));
                assert!(json[0].get("retry_on_reconnect").is_none());
                let mut restored = Queue::decode(&bytes).unwrap();
                restored.restore(&mut pending, |_| true);
                assert!(pending.is_empty());
                assert_eq!(restored.rows.len(), 1);
                let row = &restored.rows[0];
                assert!(matches!(&row.reason, Reason::Transfer(detail) if detail == &failure.message));
                assert!(matches!(row.step, Step::Idle));
                assert_eq!(row.request.target, original);
                assert_ne!(row.ticket, key);
                assert!(row.network_ticket.is_none());
                assert!(row.reconnect_ticket().is_none());
                assert_eq!(restored.encode(None, false, &pending).unwrap(), bytes);
            }
        }
    }

    #[test]
    fn w3_paused_retry_keeps_latest_network_reason_across_restart() {
        let game = app("public", 13);

        // 1. Network reset after manual pause (even with an older storage pause warning)
        //    keeps the latest network detail as typed Transfer, never Storage, and never auto-resumes.
        let mut q = live();
        let mut req = request("public");
        q.pin(&mut req, Some(&game));
        assert!(q.dispatch(&mut req, &game));
        q.manual_control(17, true);
        q.paused = Some((17, StorageError::Full));
        let cause = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        q.complete(17, Some(&req), Err(&cause));
        let encoded_net: Vec<Value> =
            serde_json::from_slice(&q.encode(None, false, &VecDeque::new()).unwrap()).unwrap();
        assert_eq!(encoded_net[0].get("pause_cause").and_then(Value::as_str), Some("transfer"));
        assert_eq!(encoded_net[0].get("pause_error").and_then(Value::as_str), Some(cause.message.as_str()));
        assert!(encoded_net[0].get("pause_storage").is_none());
        let mut restored = restart(&q, &VecDeque::new());
        let mut queue = VecDeque::new();
        restored.restore(&mut queue, |_| true);
        assert!(queue.is_empty());
        assert_eq!(restored.rows[0].reason.paused_failure_detail(), Some(cause.message.as_str()));
        assert_eq!(restored.rows[0].paused_failure_cause(), Some(PausedFailureCause::Transfer));
        assert!(!restored.rows[0].is_storage_paused_failure());
        assert!(restored.rows[0].reconnect_ticket().is_none());

        // 2. Proxy HTTP 407 while manually paused also stays typed Transfer without auto-resume.
        let mut q407 = live();
        let mut req407 = request("public");
        q407.pin(&mut req407, Some(&game));
        assert!(q407.dispatch(&mut req407, &game));
        q407.manual_control(17, true);
        q407.paused = Some((17, StorageError::Full));
        let proxy_407 = super::super::Failure {
            message: super::super::failure::PROXY_AUTH_NOTICE.into(),
            kind: super::super::failure::FailureKind::ProxyAuth,
            storage: None,
        };
        q407.complete(17, Some(&req407), Err(&proxy_407));
        let mut restored407 = restart(&q407, &VecDeque::new());
        restored407.restore(&mut queue, |_| true);
        assert!(queue.is_empty());
        assert_eq!(
            restored407.rows[0].reason.paused_failure_detail(),
            Some(super::super::failure::PROXY_AUTH_NOTICE)
        );
        assert_eq!(restored407.rows[0].paused_failure_cause(), Some(PausedFailureCause::Transfer));
        assert!(!restored407.rows[0].is_storage_paused_failure());
        assert!(restored407.rows[0].reconnect_ticket().is_none());

        // 3. Real full-disk failure while manually paused stays typed Storage across restart.
        let mut q_full = live();
        let mut req_full = request("public");
        q_full.pin(&mut req_full, Some(&game));
        assert!(q_full.dispatch(&mut req_full, &game));
        q_full.manual_control(17, true);
        let full = super::super::Failure::from(StorageError::Full);
        q_full.complete(17, Some(&req_full), Err(&full));
        let encoded_full: Vec<Value> =
            serde_json::from_slice(&q_full.encode(None, false, &VecDeque::new()).unwrap()).unwrap();
        assert_eq!(encoded_full[0].get("pause_cause").and_then(Value::as_str), Some("storage"));
        assert_eq!(
            encoded_full[0].get("pause_storage").and_then(Value::as_str),
            Some(StorageError::Full.to_string().as_str())
        );
        assert!(encoded_full[0].get("pause_error").is_none());
        let mut restored_full = restart(&q_full, &VecDeque::new());
        restored_full.restore(&mut queue, |_| true);
        assert!(queue.is_empty());
        assert_eq!(
            restored_full.rows[0].reason.paused_failure_detail(),
            Some(StorageError::Full.to_string().as_str())
        );
        assert_eq!(restored_full.rows[0].paused_failure_cause(), Some(PausedFailureCause::Storage));
        assert!(restored_full.rows[0].is_storage_paused_failure());
        assert!(restored_full.rows[0].reconnect_ticket().is_none());

        // 4. Unknown non-storage failure while manually paused stays Unknown and never auto-resumes.
        let mut q_unknown = live();
        let mut req_unknown = request("public");
        q_unknown.pin(&mut req_unknown, Some(&game));
        assert!(q_unknown.dispatch(&mut req_unknown, &game));
        q_unknown.manual_control(17, true);
        let opaque = super::super::Failure::from("opaque error");
        q_unknown.complete(17, Some(&req_unknown), Err(&opaque));
        let mut restored_unknown = restart(&q_unknown, &VecDeque::new());
        restored_unknown.restore(&mut queue, |_| true);
        assert!(queue.is_empty());
        assert_eq!(restored_unknown.rows[0].reason.paused_failure_detail(), None);
        assert_eq!(restored_unknown.rows[0].paused_failure_cause(), Some(PausedFailureCause::Unknown));
        assert!(!restored_unknown.rows[0].is_storage_paused_failure());
        assert!(restored_unknown.rows[0].reconnect_ticket().is_none());

        // 5. Legacy / unclear snapshots without a known `pause_cause` decode as Unknown,
        //    so UI only routes to Downloads and never guesses a storage problem.
        let full_text = StorageError::Full.to_string();
        for (extra_key, extra_val, legacy_held, legacy_cause) in [
            ("pause_storage", "connection reset by peer", Some("paused_failed"), None),
            ("pause_storage", full_text.as_str(), Some("paused_failed"), None),
            ("pause_error", full_text.as_str(), None, None),
            ("pause_storage", full_text.as_str(), Some("paused_failed"), Some("future_kind")),
        ] {
            let mut item = serde_json::to_value(request("public")).unwrap();
            if let Some(held_tag) = legacy_held {
                item["held"] = held_tag.into();
            } else {
                item["paused_failure"] = true.into();
            }
            if let Some(cause_tag) = legacy_cause {
                item["pause_cause"] = cause_tag.into();
            }
            item[extra_key] = extra_val.into();
            let mut legacy = Queue::load(Ok(serde_json::to_vec(&vec![item]).unwrap()));
            legacy.catalog_ready = true;
            legacy.restore(&mut queue, |_| true);
            assert!(queue.is_empty());
            assert!(legacy.rows[0].reason.is_paused_failure());
            assert_eq!(legacy.rows[0].reason.paused_failure_detail(), Some(extra_val));
            assert_eq!(legacy.rows[0].paused_failure_cause(), Some(PausedFailureCause::Unknown));
            assert!(!legacy.rows[0].is_storage_paused_failure());
            assert!(legacy.rows[0].reconnect_ticket().is_none());
        }
    }

    #[test]
    fn transient_error_does_not_auto_repeat_a_manual_job_in_the_same_login() {
        let mut q = marked(12);
        let mut req = request("public");
        let next = app("public", 13);
        assert!(q.admit_manual(&mut req, Some(&next)));
        assert!(q.dispatch(&mut req, &next));
        let failure = super::super::Failure::from("transient error");
        q.complete(17, Some(&req), Err(&failure));
        assert!(q.skip_auto(17, Some(&release(13))));
        assert!(!q.skip_auto(17, Some(&release(14))));
        let mut later = restart(&q, &VecDeque::new());
        later.catalog_ready = true;
        assert!(later.skip_auto(17, Some(&release(12))));
        assert!(!later.skip_auto(17, Some(&release(13))));
        assert!(q.admit_manual(&mut req, Some(&next)));
        assert!(q.dispatch(&mut req, &next));
        q.complete(17, Some(&req), Ok(()));
        assert!(q.skip_auto(17, Some(&release(12))));
        assert!(!q.skip_auto(17, Some(&release(13))));
    }

    #[test]
    fn cancel_after_manual_pause_never_recreates_task_on_late_error() {
        let mut q = live();
        let mut req = request("public");
        assert!(q.dispatch(&mut req, &app("public", 13)));
        q.manual_control(17, true);
        q.dismiss(&req);
        let failure = super::super::Failure::from(StorageError::Full);
        q.complete(17, None, Err(&failure));
        assert!(!q.has(17) && q.has_skip(17));
        assert!(!q.skip_auto(17, Some(&release(14))));
    }

    #[test]
    fn a_duplicate_saved_job_cannot_bypass_a_paused_job_in_either_order() {
        for reversed in [false, true] {
            let mut q = live();
            q.hold(request("public"), Reason::Saved);
            q.hold(request("public"), Reason::Paused);
            if reversed { q.rows.reverse(); }
            let mut q = restart(&q, &VecDeque::new());
            q.catalog_ready = true;
            let mut pending = VecDeque::new();
            q.restore(&mut pending, |_| true);
            assert!(pending.is_empty());
            assert_eq!(q.rows.len(), 2);
            assert!(q.rows.iter().any(|r| matches!(r.reason, Reason::Paused)));
        }
    }

    #[test]
    fn old_page_or_session_cannot_confirm_another_visit() {
        let mut q = live();
        q.hold(request("public"), Reason::Paused);
        let initial = q.rows[0].ticket;
        assert!(!action(&mut q, initial, 0, Action::AskRemove));
        let confirm = q.rows[0].ticket;
        let ui = q.clone();
        ui.leave();
        assert!(matches!(q.rows[0].step(q.visit()), Step::Idle));
        assert!(!action(&mut q, confirm, 0, Action::Remove));
        assert!(!action(&mut q, confirm, 1, Action::Remove));
        let mut next = restart(&q, &VecDeque::new());
        assert_ne!(next.rows[0].ticket, confirm);
        assert!(!action(&mut next, confirm, 0, Action::Remove));
        assert!(next.has(17));
        next.dismiss(&request("beta"));
        let key = next.dismissed[&17].ticket;
        assert!(!action(&mut next, key, 0, Action::AskEnable));
        let key = next.dismissed[&17].ticket;
        next.leave();
        assert!(!action(&mut next, key, 0, Action::Enable));
        assert!(!action(&mut next, key, 1, Action::Enable));
        assert!(next.dismissed.contains_key(&17));
    }

    #[test]
    fn paused_active_and_queued_downloads_persist_and_restore_cleanly() {
        let q = live();
        let active_paused = request("public");
        let mut queued_req = request("beta");
        queued_req.app_id = 42;
        let pending = VecDeque::from([queued_req.clone()]);

        let bytes = q.encode(Some(&active_paused), true, &pending).unwrap();
        let mut reloaded = Queue::load(Ok(bytes));
        assert!(!reloaded.unreadable);
        assert!(!reloaded.damaged);
        reloaded.catalog_ready = true;

        let mut restored_queue = VecDeque::new();
        reloaded.restore(&mut restored_queue, |_| true);
        // Queued job restores into the active dispatch queue in order.
        assert_eq!(restored_queue.len(), 1);
        assert_eq!(restored_queue[0].app_id, 42);
        assert_eq!(restored_queue[0].branch, "beta");
        // Paused active job stays held as Paused rather than auto-resuming.
        assert_eq!(reloaded.rows.len(), 1);
        assert_eq!(reloaded.rows[0].request.app_id, 17);
        assert!(matches!(reloaded.rows[0].reason, Reason::Paused));
    }

    #[test]
    fn paused_failure_preserves_internal_and_sd_target_libraries_across_restart() {
        let mk_lib_req = |app_id: AppId, library: &str, mount_point: &str, folder: &str| -> InstallRequest {
            serde_json::from_value(serde_json::json!({
                "app_id": app_id,
                "library": library,
                "steam_root": "/home/odin/.local/share/Steam",
                "branch": "public",
                "language": "english",
                "skip_dlc": [],
                "target": {
                    "library": {
                        "root": library,
                        "canonical": library,
                        "boot": "fixture-boot",
                        "mount": 4,
                        "unique_mount": 9,
                        "mount_point": mount_point,
                        "device": 2,
                        "root_inode": 11,
                        "apps_inode": 12
                    },
                    "folder": folder,
                    "update": false
                }
            }))
            .unwrap()
        };

        let mut q = live();
        let mut internal_req = mk_lib_req(
            17,
            "/home/odin/.local/share/Steam",
            "/home/odin",
            "InternalGame",
        );
        let mut sd_req = mk_lib_req(
            42,
            "/run/media/odin/SDCARD/SteamLibrary",
            "/run/media/odin/SDCARD",
            "SdGame",
        );
        let internal_app = app("public", 101);
        let mut sd_app = app("public", 202);
        sd_app.app_id = 42;

        // Internal game fails while manually paused with a transient network/403 error (storage = None).
        assert!(q.dispatch(&mut internal_req, &internal_app));
        q.manual_control(17, true);
        let net_failure = super::super::Failure::from("network error");
        q.complete(17, Some(&internal_req), Err(&net_failure));

        // SD card game fails while manually paused with StorageError::Unavailable (e.g. card unmounted).
        assert!(q.dispatch(&mut sd_req, &sd_app));
        q.manual_control(42, true);
        let sd_failure = super::super::Failure::from(StorageError::Unavailable);
        q.complete(42, Some(&sd_req), Err(&sd_failure));

        let bytes = q.encode(None, false, &VecDeque::new()).unwrap();
        let mut reloaded = Queue::load(Ok(bytes.clone()));
        assert!(!reloaded.unreadable && !reloaded.damaged);
        reloaded.catalog_ready = true;
        let mut restored_queue = VecDeque::new();
        reloaded.restore(&mut restored_queue, |_| true);
        assert!(restored_queue.is_empty(), "PausedFailure rows must stay held after restart");
        assert_eq!(reloaded.rows.len(), 2);

        let internal_row = reloaded.rows.iter().find(|r| r.request.app_id == 17).unwrap();
        assert!(internal_row.reason.is_paused_failure());
        assert_eq!(internal_row.reason.paused_failure_detail(), None);
        assert_eq!(internal_row.request.library, std::path::Path::new("/home/odin/.local/share/Steam"));
        assert!(!internal_row.request.target.as_ref().unwrap().is_removable());

        let sd_row = reloaded.rows.iter().find(|r| r.request.app_id == 42).unwrap();
        assert!(sd_row.reason.is_paused_failure());
        assert_eq!(
            sd_row.reason.paused_failure_detail(),
            Some(StorageError::Unavailable.to_string().as_str())
        );
        assert_eq!(
            sd_row.request.library,
            std::path::Path::new("/run/media/odin/SDCARD/SteamLibrary")
        );
        let sd_target = sd_row.request.target.as_ref().unwrap();
        assert!(sd_target.is_removable());
        assert_eq!(
            sd_target.location(),
            (
                std::path::Path::new("/run/media/odin/SDCARD/SteamLibrary"),
                std::path::Path::new("/run/media/odin/SDCARD")
            )
        );

        // Also verify cross-compatibility with download::decode_queue.
        let decoded = super::super::decode_queue(&bytes).unwrap();
        assert_eq!(decoded.len(), 2);
        let sd_persisted = decoded.iter().find(|e| e.request.app_id == 42).unwrap();
        assert!(sd_persisted.paused);
        assert!(sd_persisted.paused_failure);
        assert_eq!(
            sd_persisted.pause_error.as_deref(),
            Some(StorageError::Unavailable.to_string().as_str())
        );
        assert_eq!(
            sd_persisted.request.library,
            std::path::Path::new("/run/media/odin/SDCARD/SteamLibrary")
        );
    }

    #[test]
    fn wave33_reconnect_tickets_belong_to_one_attempt_and_never_come_from_display_text() {
        let game = app("public", 13);
        let net = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let mut q = live();
        let mut req = request("public");
        q.pin(&mut req, Some(&game));
        assert!(q.dispatch(&mut req, &game));
        q.complete(17, Some(&req), Err(&net));
        let first = q.rows[0].reconnect_ticket().unwrap();
        assert_ne!(first, q.rows[0].ticket);
        let mut r = restart(&q, &VecDeque::new());
        let second = r.rows[0].reconnect_ticket().unwrap();
        assert_ne!(first, second);
        let visit = r.visit();
        let mut queue = VecDeque::new();
        // Offline, ordinary restoration, and the old ticket grant no dispatch.
        assert!(!r.resolve(second, visit, Action::Confirm, false, &mut queue));
        assert!(!r.resolve(first, visit, Action::Confirm, true, &mut queue));
        r.restore(&mut queue, |_| true);
        assert!(queue.is_empty());
        let apps = std::collections::HashMap::from([(17, app("public", 14))]);
        r.catalog_ready = true;
        assert!(!r.review_current(second, &apps));
        assert!(matches!(r.rows[0].reason, Reason::ReleaseChanged));
        assert!(r.rows[0].reconnect_ticket().is_none());

        let mut old = live();
        old.hold(req.clone(), Reason::Transfer(net.message.clone()));
        assert!(restart(&old, &queue).rows[0].reconnect_ticket().is_none());
        let mut paused = live();
        assert!(paused.dispatch(&mut req, &game));
        paused.manual_control(17, true);
        paused.complete(17, Some(&req), Err(&net));
        assert!(restart(&paused, &queue).rows[0].reconnect_ticket().is_none());
    }

    #[test]
    fn wave22_offline_timeout_and_interrupt_preserve_transfer_row_and_manual_hold() {
        use std::io::{Error, ErrorKind};
        for kind in [ErrorKind::ConnectionReset, ErrorKind::NetworkUnreachable, ErrorKind::TimedOut, ErrorKind::Interrupted] {
            for manual in [false, true] {
                let mut q = live();
                let mut req = request("public");
                let current = app("public", 55);
                q.pin(&mut req, Some(&current));
                assert!(q.dispatch(&mut req, &current));
                if manual { q.manual_control(17, true); }
                let failure = super::super::Failure::from(depot::Error::Io(Error::new(kind, "private-path")));
                assert!(failure.preserves_verified_files());
                q.complete(17, Some(&req), Err(&failure));
                let mut restored = restart(&q, &VecDeque::new());
                let reason = &restored.rows[0].reason;
                if manual {
                    assert!(reason.is_paused_failure());
                } else {
                    assert!(matches!(reason, Reason::Transfer(text) if !text.contains("private-path")));
                }
                let mut pending = VecDeque::new();
                restored.restore(&mut pending, |_| true);
                assert!(pending.is_empty(), "restarting alone must not authorize a retry");
            }
        }
    }

    #[test]
    fn cdn_auth_and_network_failures_stay_in_resumable_held_state_and_paused_never_becomes_paused_failure() {
        let mut q = live();
        let mut req = request("public");
        let current = app("public", 55);
        q.pin(&mut req, Some(&current));

        // Network / NoEligibleServers / ManifestRequestCodeDenied -> held as Reason::Transfer
        for err in [
            depot::Error::NoServers,
            depot::Error::NoEligibleServers {
                cell_id: 47,
                total_returned: 8,
                https_only_filtered: 0,
            },
            depot::Error::ManifestRequestCodeDenied {
                depot: 1001,
                gid: 2002,
                eresult: 15,
            },
        ] {
            q.rows.clear();
            assert!(q.dispatch(&mut req, &current));
            let failure = super::super::Failure::from(err);
            q.complete(17, Some(&req), Err(&failure));
            assert_eq!(q.rows.len(), 1, "resumable transfer failure must stay in held");
            assert!(matches!(&q.rows[0].reason, Reason::Transfer(msg) if !msg.is_empty()));
            assert!(!q.failed.contains_key(&17), "must not dump resumable failure into unrecoverable failed");
            // Survives restart cleanly as Reason::Transfer.
            let reloaded = restart(&q, &VecDeque::new());
            assert_eq!(reloaded.rows.len(), 1);
            assert!(matches!(&reloaded.rows[0].reason, Reason::Transfer(msg) if !msg.is_empty()));
        }

        // A clean user pause is persisted by the session, not reported as an
        // artificial terminal worker error. A recovered pause never gets a ticket.
        q.rows.clear();
        assert!(q.dispatch(&mut req, &current));
        q.manual_control(17, true);
        let bytes = q.encode(Some(&req), q.manually_paused(17), &VecDeque::new()).unwrap();
        let restored = Queue::load(Ok(bytes));
        assert_eq!(restored.rows.len(), 1);
        assert!(matches!(restored.rows[0].reason, Reason::Paused));
        assert!(restored.rows[0].reconnect_ticket().is_none());
    }

    #[test]
    fn s4_3_l08_11_disconnect_reconnect_ticket_prunes_after_consume_and_preserves_sibling_rows() {
        let mut q = live();
        let net = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));

        let mut req_a = request("public");
        let app_a = app("public", 101);
        q.pin(&mut req_a, Some(&app_a));
        assert!(q.dispatch(&mut req_a, &app_a));
        q.complete(17, Some(&req_a), Err(&net));

        let mut req_b = request("public");
        req_b.app_id = 42;
        let mut app_b = app("public", 202);
        app_b.app_id = 42;
        q.pin(&mut req_b, Some(&app_b));
        assert!(q.dispatch(&mut req_b, &app_b));
        q.complete(42, Some(&req_b), Err(&net));

        q.disconnected(true);
        q.recovered();
        let generation = q.reconnect_generation().unwrap();
        let key_a = q.rows[0].reconnect_ticket().unwrap();
        let key_b = q.rows[1].reconnect_ticket().unwrap();
        assert!(q.has_reconnect_wake());
        assert!(q.admits_reconnect(generation, key_a) && q.admits_reconnect(generation, key_b));

        // Reviewing/changing release on row A prunes ONLY key A immediately while preserving row B.
        let newer_a = std::collections::HashMap::from([(17, app("public", 102))]);
        assert!(!q.review_current(key_a, &newer_a));
        assert!(!q.admits_reconnect(generation, key_a));
        assert!(q.admits_reconnect(generation, key_b));
        assert!(q.has_reconnect_wake());

        // Rejecting commit on row B immediately clears the final wake key.
        q.reject_commit(key_b);
        assert!(!q.admits_reconnect(generation, key_b));
        assert!(!q.has_reconnect_wake());
    }

    #[test]
    fn w52_reconnect_seals_before_a_late_original_worker_finishes() {
        let mut q = live();
        let net = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let game = app("public", 50);
        let mut first = request("public");
        assert!(q.dispatch(&mut first, &game));
        q.complete(17, Some(&first), Err(&net));
        let kept = q.rows[0].reconnect_ticket().unwrap();

        let mut old = request("public");
        old.app_id = 42;
        let mut other = app("public", 51);
        other.app_id = 42;
        assert!(q.dispatch(&mut old, &other));
        let source = q.worker().unwrap();
        q.disconnected(true);
        assert!(q.reconnect_generation().is_none() && !q.has_reconnect_wake());
        q.complete(42, Some(&old), Err(&net));
        let late = q.rows[1].reconnect_ticket_for_job(source).unwrap();

        // Exercise the Queue boundary with another job completed between
        // notification of loss and delivery of the online receipt.
        let mut newer = request("public");
        newer.app_id = 43;
        other.app_id = 43;
        assert!(q.dispatch(&mut newer, &other));
        q.complete(43, Some(&newer), Err(&net));
        let after_loss = q.rows[2].reconnect_ticket().unwrap();

        q.recovered();
        let generation = q.reconnect_generation().unwrap();
        assert!(q.admits_reconnect(generation, kept));
        assert!(q.admits_reconnect(generation, late));
        assert!(!q.admits_reconnect(generation, after_loss));
        q.recovered();
        assert!(!q.admits_reconnect(generation, after_loss));
        q.disconnected(true);
        q.recovered();
        let next = q.reconnect_generation().unwrap();
        assert_ne!(generation, next);
        assert!(q.admits_reconnect(next, after_loss));
        assert!(!q.admits_reconnect(generation, late));
    }

    #[test]
    fn w52_manual_pause_retires_a_captured_worker_even_if_resumed_before_its_error() {
        let net = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        for pause_before_loss in [true, false] {
            for finish_before_online in [true, false] {
                let mut q = live();
                let mut req = request("public");
                assert!(q.dispatch(&mut req, &app("public", 53)));
                let source = q.worker().unwrap();
                if pause_before_loss { q.manual_control(17, true); }
                q.disconnected(true);
                if !pause_before_loss { q.manual_control(17, true); }
                q.manual_control(17, false);
                if !finish_before_online { q.recovered(); }
                q.complete(17, Some(&req), Err(&net));
                let key = q.rows[0].reconnect_ticket_for_job(source).unwrap();
                if finish_before_online { q.recovered(); }
                let generation = q.reconnect_generation().unwrap();
                assert!(!q.admits_reconnect(generation, key) && !q.has_reconnect_wake());
                q.disconnected(true);
                q.recovered();
                assert!(q.admits_reconnect(q.reconnect_generation().unwrap(), key));
            }
        }
    }

    #[test]
    fn m26o_user_pause_owns_the_worker_and_persisted_hold_through_reconnect_and_game_exit() {
        let net = super::super::Failure::from(std::io::Error::from(
            std::io::ErrorKind::ConnectionReset,
        ));
        for pause_before_loss in [true, false] {
            for recover_before_terminal in [true, false] {
                let mut q = live();
                let mut other = request("public");
                other.app_id = 42;
                let mut other_app = app("public", 78);
                other_app.app_id = 42;
                assert!(q.dispatch(&mut other, &other_app));
                q.complete(42, Some(&other), Err(&net));
                let sibling = q.rows[0].reconnect_ticket().unwrap();

                let mut req = request("public");
                assert!(q.dispatch(&mut req, &app("public", 77)));
                let (id, job) = q.worker().unwrap();
                assert!(q.game_pause(job, 99, true, false));
                assert!(q.paused_for_game(id));
                if pause_before_loss { q.manual_control(id, true); }
                q.disconnected(true);
                if !pause_before_loss { q.manual_control(id, true); }
                if recover_before_terminal { q.recovered(); }
                assert!(!q.game_pause(job, 100, true, true));
                assert!(!q.game_pause(job, 99, false, true));
                assert!(!q.game_pause(job, 100, false, true));
                assert!(q.manually_paused(id));
                assert_eq!(q.worker(), Some((id, job)));

                q.complete(id, Some(&req), Err(&net));
                if !recover_before_terminal { q.recovered(); }
                let generation = q.reconnect_generation().unwrap();
                assert!(q.admits_reconnect(generation, sibling));
                let paused = q.rows.iter().find(|row| row.request.app_id == id).unwrap();
                assert!(paused.reason.is_paused_failure());
                assert!(paused.reconnect_ticket().is_none());
                assert!(q.skip_auto(id, frozen(&req)));

                let mut queue = VecDeque::new();
                let mut restored = restart(&q, &queue);
                restored.disconnected(true);
                restored.recovered();
                restored.restore(&mut queue, |_| true);
                assert!(queue.is_empty());
                assert!(restored.skip_auto(id, frozen(&req)));
                let paused = restored.rows.iter().find(|row| row.request.app_id == id).unwrap();
                assert!(paused.reason.is_paused_failure());
                assert!(paused.reconnect_ticket().is_none());
            }
        }
    }

    #[test]
    fn w52_ambiguous_sibling_retires_old_batch_key_without_losing_other_apps_or_branches() {
        let mut q = live();
        let net = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let mut first = request("public");
        assert!(q.dispatch(&mut first, &app("public", 60)));
        q.complete(17, Some(&first), Err(&net));
        let public = q.rows[0].reconnect_ticket().unwrap();
        let mut other = app("public", 61);
        other.app_id = 42;
        let mut sibling = request("public");
        sibling.app_id = 42;
        assert!(q.dispatch(&mut sibling, &other));
        q.complete(42, Some(&sibling), Err(&net));
        let independent = q.rows[1].reconnect_ticket().unwrap();

        q.disconnected(true);
        q.recovered();
        let generation = q.reconnect_generation().unwrap();
        assert!(q.admits_reconnect(generation, public));
        let mut beta = request("beta");
        q.pin(&mut beta, Some(&app("beta", 60)));
        q.hold(beta, Reason::Paused);
        assert!(!q.admits_reconnect(generation, public));
        assert!(q.admits_reconnect(generation, independent));

        let mut pending = VecDeque::new();
        let visit = q.visit();
        let index = 2;
        let open = q.rows[index].ticket;
        assert!(!q.resolve(open, visit, Action::AskRemove, true, &mut pending));
        let remove = q.rows[index].ticket;
        assert!(q.resolve(remove, visit, Action::Remove, true, &mut pending));
        assert!(pending.is_empty());
        assert_eq!(q.rows[0].reconnect_ticket(), Some(public));
        assert!(!q.admits_reconnect(generation, public));
        assert!(q.admits_reconnect(generation, independent));
        q.disconnected(true);
        q.recovered();
        let next = q.reconnect_generation().unwrap();
        assert!(q.admits_reconnect(next, public));
        assert!(q.admits_reconnect(next, independent));
    }

    #[test]
    fn w52_cancelled_release_retires_its_retry_hint_not_the_other_verified_branch() {
        let mut q = live();
        let mut public = request("public");
        let mut beta = request("beta");
        q.pin(&mut public, Some(&app("public", 7)));
        q.pin(&mut beta, Some(&app("beta", 7)));
        let transfer = |req: &InstallRequest| {
            let mut item = serde_json::to_value(req).unwrap();
            item["held"] = "transfer".into();
            item["retry_on_reconnect"] = true.into();
            item
        };
        let cancel = serde_json::json!({"skip_auto": 17, "release": frozen(&public).unwrap()});
        let p = transfer(&public);
        let b = transfer(&beta);
        for items in [vec![cancel.clone(), p.clone(), b.clone()], vec![p.clone(), b.clone(), cancel]] {
            let mut loaded = Queue::load(Ok(serde_json::to_vec(&items).unwrap()));
            assert!(loaded.rows[0].reconnect_ticket().is_none());
            assert!(loaded.rows[1].reconnect_ticket().is_some());
            let mut pending = VecDeque::new();
            let visit = loaded.visit();
            let ask = loaded.skipped().next().unwrap().ticket;
            assert!(!loaded.resolve(ask, visit, Action::AskEnable, true, &mut pending));
            let enable = loaded.skipped().next().unwrap().ticket;
            assert!(loaded.resolve(enable, visit, Action::Enable, true, &mut pending));
            assert!(!loaded.has_skip(17));
            assert!(loaded.rows[0].reconnect_ticket().is_none() && pending.is_empty());
        }

        let mut live = Queue::load(Ok(serde_json::to_vec(&[p, b]).unwrap()));
        let exact_review = live.rows[0].ticket;
        assert!(live.rows[0].reconnect_ticket().is_some());
        live.dismiss(&public);
        assert_eq!(live.rows[0].ticket, exact_review);
        assert!(live.rows[0].reconnect_ticket().is_none());
        assert!(live.rows[1].reconnect_ticket().is_some());
        let bytes = live.encode(None, false, &VecDeque::new()).unwrap();
        let saved: Vec<Value> = serde_json::from_slice(&bytes).unwrap();
        assert!(saved[0].get("retry_on_reconnect").is_none());
        assert_eq!(saved[1]["retry_on_reconnect"], true);
        assert!(saved.iter().all(|item| item.get("source_job").is_none() && item.get("generation").is_none()));
    }

    #[test]
    fn w52_manual_reselect_helper_revokes_only_the_exact_human_ticket() {
        let net = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let mut q = live();
        let mut req = request("public");
        assert!(q.dispatch(&mut req, &app("public", 8)));
        q.complete(17, Some(&req), Err(&net));
        let mut second = request("public");
        second.app_id = 42;
        let mut other = app("public", 9);
        other.app_id = 42;
        assert!(q.dispatch(&mut second, &other));
        q.complete(42, Some(&second), Err(&net));
        q.disconnected(true);
        q.recovered();
        let generation = q.reconnect_generation().unwrap();
        let automatic = q.rows[0].reconnect_ticket().unwrap();
        let review = q.rows[0].ticket;
        let independent = q.rows[1].reconnect_ticket().unwrap();

        assert!(!q.revoke_reconnect_for_review_ticket(automatic));
        assert!(q.admits_reconnect(generation, automatic));
        assert!(q.revoke_reconnect_for_review_ticket(review));
        assert!(!q.revoke_reconnect_for_review_ticket(review));
        assert!(!q.admits_reconnect(generation, automatic));
        assert!(q.admits_reconnect(generation, independent));
        assert_eq!(q.rows[0].ticket, review);
        assert!(matches!(q.rows[0].step, Step::Idle));
        assert!(restart(&q, &VecDeque::new()).rows[0].reconnect_ticket().is_none());
    }

    #[test]
    fn w52_held_user_review_commits_only_its_reconnect_revocation() {
        let net = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        for action in [Action::Review, Action::AskRemove] {
            let mut q = live();
            let mut first = request("public");
            assert!(q.dispatch(&mut first, &app("public", 13)));
            q.complete(17, Some(&first), Err(&net));

            let mut sibling = request("public");
            sibling.app_id = 42;
            let mut second_app = app("public", 14);
            second_app.app_id = 42;
            assert!(q.dispatch(&mut sibling, &second_app));
            q.complete(42, Some(&sibling), Err(&net));

            let mut pending = VecDeque::new();
            let before_review = restart(&q, &pending);
            assert!(before_review.rows[0].reconnect_ticket().is_some());
            q.disconnected(true);
            q.recovered();
            let generation = q.reconnect_generation().unwrap();
            let key = q.rows[0].reconnect_ticket().unwrap();
            let sibling_key = q.rows[1].reconnect_ticket().unwrap();
            let review = q.rows[0].ticket;
            let visit = q.visit();

            // Neither an old view nor an unreviewed Confirm is user consent.
            assert!(!q.resolve(review, visit.wrapping_sub(1), action, false, &mut pending));
            assert!(!q.resolve(review, visit, Action::Confirm, false, &mut pending));
            assert!(q.admits_reconnect(generation, key));

            // The actor must persist the accepted review even when it cannot
            // yet check storage, or when it merely opens the removal prompt.
            assert!(q.resolve(review, visit, action, false, &mut pending));
            assert!(pending.is_empty());
            assert!(!q.admits_reconnect(generation, key));
            assert!(q.admits_reconnect(generation, sibling_key));

            let mut restored = restart(&q, &pending);
            restored.disconnected(true);
            restored.recovered();
            let next_generation = restored.reconnect_generation().unwrap();
            assert_eq!(restored.rows[0].request.app_id, 17);
            assert!(restored.rows[0].reconnect_ticket().is_none());
            assert!(restored.admits_reconnect(next_generation, restored.rows[1].reconnect_ticket().unwrap()));
        }
    }

    #[test]
    fn s4_3_l11_08_update_queue_detects_newer_build_after_dismiss_and_revalidates_before_dispatch() {
        let mut q = live();
        let old = app("public", 100);
        let newer = app("public", 101);
        let mut req = request("public");
        q.pin(&mut req, Some(&old));
        q.dismiss(&req);

        // Same build stays suppressed, while a verified newer build is eligible to queue.
        let old_rel = Release::lookup("public", &old.branches);
        let new_rel = Release::lookup("public", &newer.branches);
        assert!(q.skip_auto(17, old_rel.as_ref()));
        assert!(!q.skip_auto(17, new_rel.as_ref()));

        // Pinning the newer update build dispatches cleanly when catalog still matches,
        // and rejects dispatch if the catalog moved again while queued.
        q.pin(&mut req, Some(&newer));
        assert!(!q.dispatch(&mut req, &app("public", 102)));
        assert!(q.dispatch(&mut req, &newer));
        q.complete(17, Some(&req), Ok(()));
        assert!(q.worker().is_none());
    }

    #[tokio::test]
    async fn w94_l08_11_proxy_auth_407_holds_resumable_transfer_without_auto_reconnect_ticket() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 512];
            let _ = sock.read(&mut buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
        });
        let http_err = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .get(format!("http://{addr}/chunk"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap_err()
            .without_url();
        srv.await.unwrap();

        let failure = super::super::Failure::from(depot::Error::Http(http_err));
        assert!(failure.is_resumable_hold());
        assert!(!failure.is_transient_network());

        let mut q = live();
        let game = app("public", 105);
        let mut req = request("public");
        q.pin(&mut req, Some(&game));
        assert!(q.dispatch(&mut req, &game));
        q.complete(17, Some(&req), Err(&failure));
        assert_eq!(q.rows.len(), 1);
        assert!(matches!(&q.rows[0].reason, Reason::Transfer(msg) if msg.contains("407")));
        assert!(
            q.rows[0].reconnect_ticket().is_none(),
            "HTTP 407 proxy auth failure must never mint an automatic reconnect ticket"
        );
    }

    #[test]
    fn m29d_sync_game_pause_handles_two_game_rotation_offline_exit_and_precedence() {
        let mut q = live();
        let mut req = request("public");
        assert!(q.dispatch(&mut req, &app("public", 13)));
        let (_, job) = q.worker().unwrap();

        // Game 10 starts -> owns gameplay pause.
        assert!(q.sync_game_pause(job, true, [10]));
        assert!(q.paused_for_game(17));
        assert!(!q.sync_game_pause(job, true, [10]));
        // Game 11 also starts, then Game 10 exits -> still paused for Game 11.
        assert!(q.sync_game_pause(job, true, [10, 11]));
        assert!(q.sync_game_pause(job, true, [11]));
        assert!(q.paused_for_game(17));
        // Wrong job ID cannot modify or clear the marker.
        assert!(!q.sync_game_pause(job + 1, false, []));
        assert!(q.paused_for_game(17));
        // Last game exits offline -> throttle transferred to NetworkLost -> marker clears.
        assert!(q.sync_game_pause(job, false, []));
        assert!(!q.paused_for_game(17));
        assert!(!q.sync_game_pause(job, false, []));

        // Storage pause takes precedence and clears any stale gameplay marker.
        assert!(q.sync_game_pause(job, true, [12]));
        assert!(q.paused_for_game(17));
        q.paused = Some((17, StorageError::Full));
        assert!(q.sync_game_pause(job, true, [12]));
        assert!(!q.paused_for_game(17));
        q.paused = None;

        // Explicit manual pause is never stolen by gameplay start or cleared by game exit.
        q.manual_control(17, true);
        assert!(q.manually_paused(17));
        assert!(!q.sync_game_pause(job, true, [13]));
        assert!(!q.paused_for_game(17));
        assert!(q.manually_paused(17));
        assert!(!q.sync_game_pause(job, false, []));
        assert!(q.manually_paused(17));
    }

    #[test]
    fn m30b_active_storage_pause_survives_restart_without_reconnect_authority() {
        // Simulate the actual resume / sleep-wake storage refusal while the
        // original worker still owns its request (no terminal Failure yet).
        for (error, manual, paused_bit) in [(StorageError::Full, true, true),
            (StorageError::Unavailable, false, false)] {
            let mut q = live();
            let mut req = request("public");
            let game = app("public", 13);
            q.pin(&mut req, Some(&game));
            assert!(q.dispatch(&mut req, &game));
            if manual { q.manual_control(17, true); }
            q.paused = Some((17, error));
            assert_eq!(q.active_storage_pause(17), Some(&error));
            assert!(!q.has(17), "still an active worker, not a terminal held row");
            let encoded = q.encode(Some(&req), paused_bit, &VecDeque::new()).unwrap();
            let items: Vec<Value> = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(items.len(), 1);
            assert_eq!(items[0].get("held").and_then(Value::as_str), Some("paused_failed"));
            assert_eq!(items[0].get("pause_cause").and_then(Value::as_str), Some("storage"));
            assert_eq!(items[0].get("pause_storage").and_then(Value::as_str), Some(error.to_string().as_str()));
            assert!(items[0].get("retry_on_reconnect").is_none());
            let mut reopened = Queue::load(Ok(encoded));
            assert!(reopened.worker().is_none());
            assert_eq!(reopened.rows.len(), 1);
            assert_eq!(reopened.rows[0].paused_failure_cause(), Some(PausedFailureCause::Storage));
            assert_eq!(reopened.rows[0].reason.paused_failure_detail(), Some(error.to_string().as_str()));
            assert!(reopened.rows[0].reconnect_ticket().is_none());
            let mut queue = VecDeque::new();
            reopened.restore(&mut queue, |_| true);
            assert!(queue.is_empty(), "even an otherwise eligible release must not auto-resume");
            let again = Queue::load(Ok(reopened.encode(None, false, &queue).unwrap()));
            assert_eq!(again.rows[0].reason.paused_failure_detail(), Some(error.to_string().as_str()));
            assert!(again.rows[0].reconnect_ticket().is_none());
        }

        // A stale marker for another AppID cannot taint the plain current pause.
        let mut q = live();
        let mut req = request("public");
        assert!(q.dispatch(&mut req, &app("public", 13)));
        q.paused = Some((18, StorageError::Full));
        assert!(q.active_storage_pause(17).is_none());
        let saved = Queue::load(Ok(q.encode(Some(&req), true, &VecDeque::new()).unwrap()));
        assert!(matches!(&saved.rows[0].reason, Reason::Paused));
        assert!(!saved.rows[0].is_storage_paused_failure());
    }


    #[test]
    fn m46f_paused_integrity_replaces_old_storage_copy_without_granting_retry() {
        let game = app("public", 13);
        for recovered_before_terminal in [false, true] {
            let mut q = live();
            let mut req = request("public");
            assert!(q.dispatch(&mut req, &game));
            let key = q.worker().unwrap();
            q.manual_control(key.0, true);
            q.paused = Some((key.0, StorageError::Full));
            q.disconnected(true);
            if recovered_before_terminal { q.recovered(); }
            let failure = super::super::Failure::from(depot::Error::Format("fixture digest mismatch".into()));
            q.complete(key.0, Some(&req), Err(&failure));
            if !recovered_before_terminal { q.recovered(); }

            let items = VecDeque::new();
            let mut restored = restart(&q, &items);
            for held in [&q, &restored] {
                assert_eq!(held.rows.len(), 1);
                let row = &held.rows[0];
                assert_eq!(row.request.app_id, key.0);
                assert_eq!(frozen(&row.request), frozen(&req));
                assert_eq!(row.request.target.as_ref().unwrap().location(),
                    req.target.as_ref().unwrap().location());
                assert!(row.reason.is_paused_failure());
                assert_eq!(row.reason.paused_failure_detail(), Some("Download data could not be verified."));
                assert!(!row.is_storage_paused_failure());
                assert!(row.reconnect_ticket().is_none());
                assert!(!held.has_reconnect_wake());
            }
            let mut pending = VecDeque::new();
            restored.restore(&mut pending, |_| true);
            assert!(pending.is_empty(), "A manual pause cannot resume on reconnect or restart");
        }
    }

    #[test]
    fn m43j_exact_storage_hold_survives_late_network_terminal_and_same_app_successor() {
        let failure = super::super::Failure::from(std::io::Error::from(
            std::io::ErrorKind::ConnectionReset,
        ));
        for held_before_loss in [false, true] {
            for terminal_before_recovery in [false, true] {
                let mut held = live();
                let mut req = request("public");
                let game = app("public", 13);
                assert!(held.dispatch(&mut req, &game));
                let key = held.worker().unwrap();

                // Same entry sequence as a gameplay/managed wake whose target
                // recheck refused storage while the worker was still alive.
                // No explicit Pause was issued, so manual origin is absent.
                assert!(held.sync_game_pause(key.1, true, [99]));
                if held_before_loss {
                    held.paused = Some((key.0, StorageError::Unavailable));
                }
                held.disconnected(true);
                if !held_before_loss {
                    held.paused = Some((key.0, StorageError::Unavailable));
                }
                assert!(held.sync_game_pause(key.1, false, []));
                assert!(!held.sync_game_pause(key.1, false, []));
                assert!(!held.worker_manually_paused(key));
                if !terminal_before_recovery { held.recovered(); }
                held.complete(key.0, Some(&req), Err(&failure));
                if terminal_before_recovery { held.recovered(); }

                let generation = held.reconnect_generation().unwrap();
                assert!(!held.has_reconnect_wake(), "late transport cannot own the refused target");
                assert_eq!(held.rows[0].paused_failure_cause(), Some(PausedFailureCause::Storage));
                assert_eq!(held.rows[0].reason.paused_failure_detail(),
                    Some(StorageError::Unavailable.to_string().as_str()));
                assert!(held.rows[0].reconnect_ticket_for_job(key).is_none());

                let mut queue = VecDeque::new();
                let mut restored = restart(&held, &queue);
                restored.disconnected(true);
                restored.recovered();
                restored.restore(&mut queue, |_| true);
                assert!(queue.is_empty() && !restored.has_reconnect_wake());
                assert!(restored.rows[0].is_storage_paused_failure());

                // A real explicit review/confirm with only synthetic target
                // success can still start a clean successor for the same App.
                let visit = held.visit();
                let row = held.rows[0].ticket;
                held.resolve_with_storage(row, visit, Action::Review, true, &mut queue,
                    (|r| Ok(r.target.clone().unwrap()), |_, _| Ok(())));
                let confirm = held.rows[0].ticket;
                assert!(held.resolve_with_storage(confirm, visit, Action::Confirm, true, &mut queue,
                    (|_| panic!("confirm must use the reviewed target"), |_, _| Ok(()))));
                let mut next = queue.pop_front().unwrap();
                assert!(queue.is_empty() && held.dispatch(&mut next, &game));
                let new_key = held.worker().unwrap();
                assert_ne!(new_key, key);
                assert!(held.active_storage_pause(new_key.0).is_none());
                assert!(!held.sync_game_pause(key.1, false, []));
                held.disconnected(true);
                held.complete(new_key.0, Some(&next), Err(&failure));
                held.recovered();
                let ticket = held.rows[0].reconnect_ticket_for_job(new_key).unwrap();
                assert!(held.rows[0].reconnect_ticket_for_job(key).is_none());
                assert!(!held.admits_reconnect(generation, ticket));
                let new_generation = held.reconnect_generation().unwrap();
                assert!(held.admits_reconnect(new_generation, ticket));
                assert!(held.revoke_reconnect_for_review_ticket(held.rows[0].ticket));
                held.recovered();
                assert!(!held.admits_reconnect(new_generation, ticket));
                assert!(!held.has_reconnect_wake());
            }
        }
    }

    #[test]
    fn m30b_frozen_cancel_retires_pause_without_suppressing_new_language() {
        let game = app("public", 13);
        let mut q = live();
        let mut req = request("public");
        assert!(q.dispatch(&mut req, &game));
        q.set_worker_frozen(Some(FrozenWorkerStage::Accepted));
        q.manual_control(17, true);
        q.paused = Some((17, StorageError::Unavailable));
        let old = q.worker().unwrap();
        q.retire_cancelled_worker_pause(18);
        assert!(q.manually_paused(17) && q.paused.is_some());
        q.retire_cancelled_worker_pause(17);
        assert!(!q.manually_paused(17) && q.paused.is_none());
        assert_eq!(q.worker(), Some(old), "retain the worker until its terminal");
        let cancelled = super::super::Failure::from(depot::Error::Cancelled);
        q.complete(17, None, Err(&cancelled)); // frozen terminal does not persist the request
        assert!(q.worker().is_none() && q.rows.is_empty());
        assert!(!q.has_skip(17), "a cancelled language review is not a dismissed release");
        let mut next = request("public");
        next.language = "english".into();
        assert!(q.admit_manual(&mut next, Some(&game)));
        assert!(q.dispatch(&mut next, &game));
        assert_ne!(q.worker(), Some(old));
        assert_eq!(next.language, "english");
        assert!(!q.manually_paused(17) && q.paused.is_none());
    }

    #[test]
    fn m29d_frozen_worker_stage_and_persistence_never_serialize_and_block_preparing_pause() {
        let mut q = live();
        let mut req = request("public");
        assert!(q.dispatch(&mut req, &app("public", 13)));
        q.set_worker_frozen(Some(FrozenWorkerStage::ReviewPending));
        q.set_worker_persisted(true);
        assert_eq!(q.worker_frozen(), Some(FrozenWorkerStage::ReviewPending));
        assert!(!q.worker_persisted());
        assert!(!q.worker_pause_allowed(17));
        // Manual pause must be refused during unaccepted frozen review.
        q.manual_control(17, true);
        assert!(!q.manually_paused(17));

        // After acceptance: pause in-session is allowed, but worker is still never persisted.
        q.set_worker_frozen(Some(FrozenWorkerStage::Accepted));
        q.set_worker_persisted(true);
        assert_eq!(q.worker_frozen(), Some(FrozenWorkerStage::Accepted));
        assert!(!q.worker_persisted());
        assert!(q.worker_pause_allowed(17));
        q.manual_control(17, true);
        assert!(q.manually_paused(17));

        // Encoded JSON contains no frozen authorization and restart sees no frozen worker.
        let bytes = q.encode(None, false, &VecDeque::new()).unwrap();
        let reloaded = Queue::load(Ok(bytes));
        assert!(reloaded.worker().is_none());
        assert_eq!(reloaded.worker_frozen(), None);
        assert!(!reloaded.worker_persisted());
    }

    #[test]
    fn m29d_free_tool_license_projection_is_ephemeral_scoped_and_cleared_on_ownership_or_remove() {
        let mut q = live();
        let owner = 77;
        let epoch = 9;
        q.set_free_tool_license(FreeToolLicenseProjection {
            owner,
            login_epoch: epoch,
            app_id: 17,
            row_id: None,
            state: FreeToolLicenseState::AwaitingMembership,
        });
        assert!(q.free_tool_waiting_membership(owner, epoch, 17));
        assert!(!q.free_tool_waiting_membership(owner + 1, epoch, 17));
        assert!(!q.free_tool_waiting_membership(owner, epoch + 1, 17));

        let row_id = q.hold(request("public"), Reason::NotReady);
        q.set_free_tool_license(FreeToolLicenseProjection {
            owner,
            login_epoch: epoch,
            app_id: 17,
            row_id: Some(row_id),
            state: FreeToolLicenseState::TimedOut,
        });
        assert!(!q.free_tool_waiting_membership(owner, epoch, 17));
        assert_eq!(
            q.free_tool_hold_state(owner, epoch, &q.rows[0]),
            Some(FreeToolLicenseState::TimedOut)
        );
        assert_eq!(q.free_tool_hold_state(owner + 1, epoch, &q.rows[0]), None);
        assert_eq!(q.free_tool_hold_state(owner, epoch + 1, &q.rows[0]), None);

        // Restart does not serialize ephemeral free-tool license projections.
        let reloaded = restart(&q, &VecDeque::new());
        assert_eq!(reloaded.free_tool_hold_state(owner, epoch, &reloaded.rows[0]), None);

        // Clearing on independent ownership receipt keeps the held row intact for explicit review.
        assert!(!q.clear_free_tool_license(owner + 1, 17));
        assert!(q.clear_free_tool_license(owner, 17));
        assert_eq!(q.rows.len(), 1);
        assert_eq!(q.free_tool_hold_state(owner, epoch, &q.rows[0]), None);
    }


    #[test]
    fn m44g_schedule_closed_reconnect_cannot_unpause_or_resurrect_cancelled_rows() {
        use super::super::{LocalClockTime, ScheduleWindow, ThrottlePolicy, schedule};
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            ..Default::default()
        };
        let open = || Some(LocalClockTime::new(22, 0));
        let closed = || Some(LocalClockTime::new(6, 0));
        assert!(schedule::allows(&policy, open));
        assert!(!schedule::allows(&policy, closed));
        assert!(!schedule::allows(&policy, || None));
        let net = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        for manual_before_loss in [false, true] {
            for terminal_before_recovery in [false, true] {
                let mut q = live();
                let mut pending = VecDeque::new();
                let mut background = request("public");
                background.app_id = 42;
                let mut background_game = app("public", 13);
                background_game.app_id = 42;
                assert!(q.dispatch(&mut background, &background_game));
                let old_background = q.worker().unwrap();
                q.complete(42, Some(&background), Err(&net));
                let auto = q.rows[0].reconnect_ticket_for_job(old_background).unwrap();

                let mut manual = request("public");
                let game = app("public", 14);
                assert!(q.dispatch(&mut manual, &game));
                let old_manual = q.worker().unwrap();
                assert!(q.sync_game_pause(old_manual.1, true, [99]));
                if manual_before_loss { q.manual_control(17, true); }
                q.disconnected(true);
                if !manual_before_loss { q.manual_control(17, true); }
                assert!(q.reconnect_generation().is_none());
                assert!(!q.sync_game_pause(old_manual.1, false, []));
                assert!(q.worker_manually_paused(old_manual));
                if !terminal_before_recovery { q.recovered(); }
                q.complete(17, Some(&manual), Err(&net));
                if terminal_before_recovery { q.recovered(); }
                let generation = q.reconnect_generation().unwrap();
                assert!(q.admits_reconnect(generation, auto));
                let paused = q.rows.iter().find(|row| row.request.app_id == 17).unwrap();
                assert!(paused.reason.is_paused_failure());
                assert!(paused.reconnect_ticket().is_none());

                // The pre-volume schedule gate refuses this still-current
                // background ticket; neither storage nor any other row is touched.
                let visit = q.visit();
                let gate_calls = std::cell::Cell::new(0);
                for clock in [closed(), None] {
                    assert!(!q.resolve_with_admission(auto, visit, Action::Confirm, true, &mut pending,
                        (|_| panic!("automatic recovery must not review"), |_, _| panic!("must not check reviewed target")),
                        || { gate_calls.set(gate_calls.get() + 1); schedule::allows(&policy, || clock) }));
                    assert!(q.admits_reconnect(generation, auto));
                    assert!(pending.is_empty());
                    assert!(q.rows.iter().find(|row| row.request.app_id == 17).unwrap().reason.is_paused_failure());
                }
                assert_eq!(gate_calls.get(), 2);

                // A user's cancellation during the closed window retires
                // that exact background retry. Opening the window is not a
                // grant for the cancelled row or for the independent manual hold.
                let review = q.rows.iter().find(|row| row.request.app_id == 42).unwrap().ticket;
                assert!(q.resolve(review, visit, Action::AskRemove, false, &mut pending));
                let remove = q.rows.iter().find(|row| row.request.app_id == 42).unwrap().ticket;
                assert!(q.resolve(remove, visit, Action::Remove, false, &mut pending));
                assert!(schedule::allows(&policy, open));
                assert!(!q.admits_reconnect(generation, auto));
                assert!(!q.resolve_with_admission(auto, visit, Action::Confirm, true, &mut pending,
                    (|_| panic!("retired review"), |_, _| panic!("retired target")),
                    || panic!("retired network ticket reached schedule")));
                assert!(q.has_skip(42) && !q.has(42));
                assert!(q.has(17) && pending.is_empty());

                // The original release remains suppressed, but a new release
                // can own a fresh worker independent of the old manual pause.
                let mut successor = request("public");
                successor.app_id = 42;
                background_game.branches[0].build_id += 1;
                q.pin(&mut successor, Some(&background_game));
                assert!(q.dispatch(&mut successor, &background_game));
                let new_background = q.worker().unwrap();
                assert_ne!(new_background, old_background);
                assert!(!q.worker_manually_paused(new_background));
                assert!(!q.sync_game_pause(old_background.1, false, []));
                assert!(!q.sync_game_pause(old_manual.1, false, []));
                q.disconnected(true);
                q.complete(42, Some(&successor), Err(&net));
                q.recovered();
                let new_generation = q.reconnect_generation().unwrap();
                let new_auto = q.rows.iter().find(|row| row.request.app_id == 42).unwrap()
                    .reconnect_ticket_for_job(new_background).unwrap();
                assert_ne!(generation, new_generation);
                assert!(q.admits_reconnect(new_generation, new_auto));
                assert!(!q.admits_reconnect(generation, new_auto));
                assert!(!q.admits_reconnect(new_generation, auto));
                assert!(q.rows.iter().find(|row| row.request.app_id == 17).unwrap().reason.is_paused_failure());
            }
        }
    }

    #[test]
    fn m48j_sleep_wake_and_link_restore_do_not_steal_a_manual_hold() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let owner = 77;
        let failure = super::super::Failure::from(std::io::Error::from(
            std::io::ErrorKind::ConnectionReset,
        ));
        for wake_already_seen in [false, true] {
            for terminal_before_online in [false, true] {
                let mut q = live();
                let mut req = request("public");
                let game = app("public", 13);
                assert!(q.dispatch(&mut req, &game));
                let worker = q.worker().unwrap();
                let mut origin = crate::TransferOrigin::default();
                origin.observe(owner, Some(worker));
                let mut throttle = super::super::WorkerThrottle::default();
                let paused = AtomicBool::new(false);
                let sleep = origin.control(crate::Command::sleep_download(owner, worker, false)).unwrap();
                assert!(throttle.accept_sleep(&sleep, owner, Some(worker), false, &paused));
                q.disconnected(true);
                let wake = origin.control(crate::Command::sleep_download(owner, worker, true)).unwrap();
                if wake_already_seen {
                    assert!(throttle.accept_sleep(&wake, owner, Some(worker), false, &paused));
                    assert!(!throttle.release_sleep(owner, Some(worker), false, &paused));
                    assert!(throttle.pending_wake_is_current(owner, Some(worker)));
                }
                origin.manual(&crate::Command::PauseDownload { app_id: worker.0 });
                throttle.manual(false, false);
                q.manual_control(worker.0, true);

                if !terminal_before_online { q.recovered(); }
                assert!(q.worker_manually_paused(worker));
                assert!(!throttle.accept_sleep(&wake, owner, Some(worker), false, &paused));
                assert!(!throttle.release_sleep(owner, Some(worker), true, &paused));
                assert!(paused.load(Ordering::Acquire));
                q.complete(worker.0, Some(&req), Err(&failure));
                if terminal_before_online { q.recovered(); }

                assert!(!q.has_reconnect_wake());
                assert_eq!(q.rows[0].paused_failure_cause(), Some(PausedFailureCause::Transfer));
                assert!(q.rows[0].reconnect_ticket().is_none());
                let mut pending = VecDeque::new();
                let mut restored = restart(&q, &pending);
                restored.disconnected(true);
                restored.recovered();
                restored.restore(&mut pending, |_| true);
                assert!(pending.is_empty() && !restored.has_reconnect_wake());
                assert_eq!(restored.rows[0].paused_failure_cause(), Some(PausedFailureCause::Transfer));
            }
        }
    }

    #[test]
    fn m48j_accepted_cancel_retires_wake_and_old_queue_identity_without_poisoning_successors() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let owner = 77;
        let failure = super::super::Failure::from(std::io::Error::from(
            std::io::ErrorKind::ConnectionReset,
        ));
        for terminal_before_online in [false, true] {
            let mut q = live();
            let mut req = request("public");
            let game = app("public", 13);
            assert!(q.dispatch(&mut req, &game));
            let worker = q.worker().unwrap();
            let mut origin = crate::TransferOrigin::default();
            origin.observe(owner, Some(worker));
            let mut throttle = super::super::WorkerThrottle::default();
            let paused = AtomicBool::new(false);
            let sleep = origin.control(crate::Command::sleep_download(owner, worker, false)).unwrap();
            assert!(throttle.accept_sleep(&sleep, owner, Some(worker), false, &paused));
            q.disconnected(true);
            let wake = origin.control(crate::Command::sleep_download(owner, worker, true)).unwrap();
            assert!(throttle.accept_sleep(&wake, owner, Some(worker), false, &paused));

            // Same state changes as the ordinary actor path after successful
            // worker cancellation. Its late terminal has no active request.
            origin.manual(&crate::Command::CancelDownload { app_id: worker.0 });
            throttle.forget_sleep();
            q.dismiss(&req);
            q.manual_control(worker.0, false);
            if !terminal_before_online { q.recovered(); }
            assert!(!throttle.release_sleep(owner, Some(worker), true, &paused));
            assert!(paused.load(Ordering::Acquire));
            q.complete(worker.0, None, Err(&failure));
            if terminal_before_online { q.recovered(); }

            let old_generation = q.reconnect_generation().unwrap();
            assert!(q.rows.is_empty() && !q.has_reconnect_wake());
            assert!(q.skip_auto(worker.0, frozen(&req)));
            assert!(!q.dispatch(&mut request("public"), &game));

            // The actual account-local Queue replacement, not a shared map.
            // Test both this owner's newer build and another owner's same App.
            let mut other = live();
            for (next_owner, next_queue, next_build) in [
                (owner, &mut q, 14),
                (owner + 1, &mut other, 13),
            ] {
                let mut next = request("public");
                let catalog = app("public", next_build);
                next_queue.pin(&mut next, Some(&catalog));
                assert!(next_queue.dispatch(&mut next, &catalog));
                let successor = next_queue.worker().unwrap();
                assert_ne!(worker, successor);
                assert!(!throttle.accept_sleep(&wake, next_owner, Some(successor), false, &paused));
                next_queue.disconnected(true);
                next_queue.complete(successor.0, Some(&next), Err(&failure));
                next_queue.recovered();
                let generation = next_queue.reconnect_generation().unwrap();
                let key = next_queue.rows[0].reconnect_ticket_for_job(successor).unwrap();
                assert_ne!(generation, old_generation);
                assert!(next_queue.admits_reconnect(generation, key));
                assert!(!next_queue.admits_reconnect(old_generation, key));
                assert!(next_queue.rows[0].reconnect_ticket_for_job(worker).is_none());
            }
        }
    }

    #[test]
    fn m51f_old_failure_confirmation_cannot_bypass_same_app_manual_hold() {
        use super::super::{LocalClockTime, ScheduleWindow, ThrottlePolicy, schedule};
        let policy = ThrottlePolicy {
            allowed_window: Some(ScheduleWindow::from_hours(22, 6)),
            ..Default::default()
        };
        let fail = super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let game = app("public", 13);
        for reverse in [false, true] {
            for recovery_before_terminal in [false, true] {
                let mut q = live();
                let mut req = request("public");
                assert!(q.dispatch(&mut req, &game));
                let failed_worker = q.worker().unwrap();
                q.disconnected(true);
                q.complete(17, Some(&req), Err(&fail));
                q.recovered();
                let failed_key = q.rows[0].reconnect_ticket_for_job(failed_worker).unwrap();

                // A persisted queue can contain an active user-paused request
                // and an older transfer-only failure for the same title.
                // The decoder must keep both identities, never elect a winner.
                let mut same = req.clone();
                same.language = "english".into();
                q.hold(same.clone(), Reason::Paused);
                if reverse { q.rows.reverse(); }
                let mut q = restart(&q, &VecDeque::new());
                q.catalog_ready = true;
                let mut pending = VecDeque::new();
                q.restore(&mut pending, |_| true);
                assert!(pending.is_empty() && q.rows.len()==2);
                let old_row = q.rows.iter().find(|r| matches!(r.reason,Reason::Transfer(_))).unwrap().row_id;
                let pause_row = q.rows.iter().find(|r| matches!(r.reason,Reason::Paused)).unwrap().row_id;
                let key = q.rows.iter().find(|r| r.row_id==old_row).unwrap().reconnect_ticket().unwrap();
                assert_ne!(key, failed_key);
                q.disconnected(true);
                q.recovered();
                let generation = q.reconnect_generation().unwrap();
                assert!(!q.admits_reconnect(generation,key));
                for clock in [Some(LocalClockTime::new(6,0)), Some(LocalClockTime::new(22,0))] {
                    let visit=q.visit();
                    assert!(!q.resolve_with_admission(key,visit,Action::Confirm,true,&mut pending,
                        (|_| panic!("automatic recovery cannot review"),|_,_| panic!("automatic recovery cannot rebind")),
                        || schedule::allows(&policy, || clock)));
                    assert!(pending.is_empty());
                }
                // Selecting Retry on the obsolete failure is not explicit
                // permission to resume the separately paused request.
                let visit=q.visit();
                let old_review=q.rows.iter().find(|r|r.row_id==old_row).unwrap().ticket;
                assert!(q.resolve_with_storage(old_review,visit,Action::Review,true,&mut pending,
                    (|r| Ok(r.target.as_ref().unwrap().clone()),|_,_|panic!("unexpected confirm"))));
                let old_confirm=q.rows.iter().find(|r|r.row_id==old_row).unwrap().ticket;
                let checked=std::cell::Cell::new(false);
                assert!(!q.resolve_with_storage(old_confirm,visit,Action::Confirm,true,&mut pending,
                    (|_|panic!("unexpected review"),|_,_| {checked.set(true); Ok(())})),
                    "stale failure must not jump the manual hold for the same AppId");
                assert!(!checked.get() && pending.is_empty());
                assert!(q.rows.iter().any(|r|r.row_id==pause_row && matches!(r.reason,Reason::Paused)));
                assert!(!q.admits_reconnect(generation,key));

                // Only reviewing and confirming the exact paused row may put
                // this title back in the pending queue, independently of the
                // automatic clock. The other failure stays held; its old
                // confirmation and retry ticket cannot be replayed.
                let fresh=q.rows.iter().find(|r|r.row_id==pause_row).unwrap().ticket;
                assert!(!q.resolve_with_storage(fresh,visit,Action::Review,true,&mut pending,
                    (|r|{assert_eq!(r.language,"english");Ok(r.target.as_ref().unwrap().clone())},|_,_|panic!("unexpected confirm"))));
                let confirm=q.rows.iter().find(|r|r.row_id==pause_row).unwrap().ticket;
                assert!(q.resolve_with_admission(confirm,visit,Action::Confirm,true,&mut pending,
                    (|_|panic!("unexpected review"),|_,id|{assert_eq!(id,17);Ok(())}),
                    || panic!("manual consent must not use automatic schedule gate")));
                assert_eq!(pending.len(),1);
                let mut resumed=pending.pop_front().unwrap();
                assert_eq!(resumed.language,"english");
                assert!(q.dispatch(&mut resumed,&game));
                let worker=q.worker().unwrap();
                assert_ne!(worker,failed_worker);
                assert!(!q.resolve(old_confirm,visit,Action::Confirm,true,&mut pending));
                assert!(pending.is_empty());
                q.manual_control(17,true);
                q.disconnected(true);
                if recovery_before_terminal { q.recovered(); }
                q.complete(17,Some(&resumed),Err(&fail));
                if !recovery_before_terminal { q.recovered(); }
                assert!(!q.has_reconnect_wake());
                assert_eq!(q.rows.len(),2);
                assert!(q.rows.iter().any(|r|r.reason.is_paused_failure() && r.paused_failure_cause()==Some(PausedFailureCause::Transfer)));
                assert!(q.rows.iter().all(|r|r.reconnect_ticket().is_none()));
                assert!(pending.is_empty());
            }
        }
    }

    #[test]
    fn m51f_independent_paused_failure_cannot_be_resumed_by_other_duplicate_confirmation() {
        let mut q=live();
        let mut first=request("public");
        let game=app("public",13);
        q.pin(&mut first,Some(&game));
        q.hold(first.clone(),Reason::PausedFailure(Some("typed paused failure fixture".into())));
        q.hold(first.clone(),Reason::Saved);
        let visit=q.visit();
        let old=q.rows[1].ticket;
        let mut pending=VecDeque::new();
        assert!(!q.resolve_with_storage(old,visit,Action::Review,true,&mut pending,
            (|r|Ok(r.target.as_ref().unwrap().clone()),|_,_|panic!("unexpected confirm"))));
        let confirm=q.rows[1].ticket;
        let hold_ticket=q.rows[0].ticket;
        assert!(!q.resolve_with_storage(confirm,visit,Action::Confirm,true,&mut pending,
            (|_|panic!("unexpected review"),|_,_|panic!("other paused row must fence storage confirmation"))));
        assert!(pending.is_empty());
        assert_eq!(q.rows[0].ticket,hold_ticket);
        assert!(q.rows[0].reason.is_paused_failure());
        assert_eq!(q.rows[0].reason.paused_failure_detail(),Some("typed paused failure fixture"));
        assert_eq!(q.rows[0].paused_failure_cause(),Some(PausedFailureCause::Unknown));
        // A different title is not affected by this title's manual hold.
        let mut other=first;
        other.app_id=42;
        q.hold(other,Reason::Paused);
        let select=q.rows[2].ticket;
        assert!(!q.resolve_with_storage(select,visit,Action::Review,true,&mut pending,
            (|r|Ok(r.target.as_ref().unwrap().clone()),|_,_|panic!("unexpected confirm"))));
        assert!(q.resolve_with_storage(q.rows[2].ticket,visit,Action::Confirm,true,&mut pending,
            (|_|panic!("unexpected review"),|_,id|{assert_eq!(id,42);Ok(())})));
        assert_eq!(pending.len(),1);
    }



    fn m53w_mixed_marker_case(extra: Value, cause: Option<PausedFailureCause>, manual: bool) {
        let net=super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let mut q=live();
        let mut req=request("public");
        assert!(q.dispatch(&mut req,&app("public",75)));
        let source=q.worker().unwrap();
        q.complete(17,Some(&req),Err(&net));
        let old=q.rows[0].reconnect_ticket_for_job(source).unwrap();
        let mut good=request("public");good.app_id=42;
        let mut good_app=app("public",76);good_app.app_id=42;
        assert!(q.dispatch(&mut good,&good_app));
        q.complete(42,Some(&good),Err(&net));
        let original:Vec<Value>=serde_json::from_slice(&q.encode(None,false,&VecDeque::new()).unwrap()).unwrap();
        assert_eq!(original[0]["held"],"transfer");
        assert_eq!(original[0]["retry_on_reconnect"],true);
            for reversed in [false,true] {
                let mut list=original.clone();
                for (k,v) in extra.as_object().unwrap(){ list[0][k]=v.clone(); }
                if reversed {list.reverse();}
                let mut loaded=Queue::load(Ok(serde_json::to_vec(&list).unwrap()));
                loaded.catalog_ready=true;
                let row=loaded.rows.iter().find(|r|r.request.app_id==17).unwrap();
                let row_id=row.row_id;
                assert!(row.reconnect_ticket().is_none(),"mixed persisted pause markers cannot authorize recovery: {extra}");
                assert!(row.network_ticket.is_none(),"do not preserve an unusable capability");
                if let Some(cause)=cause {
                    assert!(row.reason.is_paused_failure());
                    assert_eq!(row.paused_failure_cause(),Some(cause));
                    if let Some(detail)=extra.get("pause_storage").or_else(||extra.get("pause_error")).and_then(Value::as_str) {
                        assert_eq!(row.reason.paused_failure_detail(),Some(detail));
                    }
                } else if manual {assert!(matches!(row.reason,Reason::Paused));}
                else {assert!(matches!(row.reason,Reason::Transfer(_)));}
                let waiting=loaded.rows.iter().find(|r|r.request.app_id==42).unwrap().reconnect_ticket().unwrap();
                loaded.disconnected(true);
                loaded.recovered();
                let generation=loaded.reconnect_generation().unwrap();
                loaded.rows.reverse();
                loaded.recovered();
                assert!(loaded.admits_reconnect(generation,waiting));
                assert!(!loaded.admits_reconnect(generation,old));
                assert_eq!(loaded.current_reconnect_keys(),[waiting].into_iter().collect());
                let mut pending=VecDeque::new();
                loaded.restore(&mut pending, |_|true);
                assert!(pending.is_empty());
                // A restart canonicalizes the mixed row without restoring the retired hint.
                let reparsed=restart(&loaded,&pending);
                assert!(reparsed.rows.iter().find(|r|r.request.app_id==17).unwrap().reconnect_ticket().is_none());
                let visit=loaded.visit();
                let review=loaded.rows.iter().find(|r|r.row_id==row_id).unwrap().ticket;
                assert!(!loaded.resolve_with_storage(review,visit,Action::Review,true,&mut pending,
                    (|r|Ok(r.target.as_ref().unwrap().clone()),|_,_|panic!("review cannot confirm"))));
                let confirm=loaded.rows.iter().find(|r|r.row_id==row_id).unwrap().ticket;
                assert!(loaded.resolve_with_admission(confirm,visit,Action::Confirm,true,&mut pending,
                    (|_|panic!("no implicit review"),|_,id|{assert_eq!(id,17);Ok(())}),
                    ||panic!("manual consent must be independent of reconnect scheduling")));
                assert_eq!(pending.len(),1);
                assert_eq!(pending[0].app_id,17);
                assert!(loaded.admits_reconnect(generation,waiting));
                assert!(!loaded.resolve_with_admission(confirm,visit,Action::Confirm,true,&mut pending,
                    (|_|panic!("stale review"),|_,_|panic!("stale confirmation")),||panic!("stale auto")));
                assert_eq!(pending.len(),1);
            }
    }


    #[test]
    fn m53w_mixed_legacy_pause_retires_network() { m53w_mixed_marker_case(serde_json::json!({"paused":true}),None,true); }

    #[test]
    fn m53w_mixed_legacy_storage_failure_retires_network() { m53w_mixed_marker_case(serde_json::json!({"paused_failure":true,"pause_cause":"storage","pause_storage":"dummy space failure"}),Some(PausedFailureCause::Storage),true); }

    #[test]
    fn m53w_mixed_pending_storage_metadata_retires_network() { m53w_mixed_marker_case(serde_json::json!({"pause_cause":"storage","pause_storage":"dummy pending space check"}),Some(PausedFailureCause::Storage),true); }

    #[test]
    fn m53w_mixed_unknown_pause_failure_retires_network() { m53w_mixed_marker_case(serde_json::json!({"pause_error":"dummy old failure"}),Some(PausedFailureCause::Unknown),true); }

    #[test]
    fn m53w_malformed_pause_flag_retires_network() { m53w_mixed_marker_case(serde_json::json!({"paused":"true"}),None,false); }

    #[test]
    fn m53w_malformed_failed_flag_retires_network() { m53w_mixed_marker_case(serde_json::json!({"paused_failure":null}),None,false); }
    #[test]
    fn m53w_explicit_false_legacy_flags_still_allow_current_typed_transfer_and_cancel_retires_it() {
        let net=super::super::Failure::from(std::io::Error::from(std::io::ErrorKind::ConnectionReset));
        let mut q=live();
        let mut req=request("public");
        let mut game=app("public",81);
        assert!(q.dispatch(&mut req,&game));
        q.complete(17,Some(&req),Err(&net));
        let mut items:Vec<Value>=serde_json::from_slice(&q.encode(None,false,&VecDeque::new()).unwrap()).unwrap();
        items[0]["paused"]=false.into();
        items[0]["paused_failure"]=false.into();
        let mut q=Queue::load(Ok(serde_json::to_vec(&items).unwrap()));
        q.catalog_ready=true;
        let key=q.rows[0].reconnect_ticket().expect("explicit false does not invalidate genuine typed network wait");
        q.disconnected(true);q.recovered();let generation=q.reconnect_generation().unwrap();
        assert!(q.admits_reconnect(generation,key));
        let mut pending=VecDeque::new();
        let visit=q.visit();
        // Open a user Remove confirmation, cancel it with Back. The exact old
        // network hint must stay retired, though fresh manual review remains.
        let review=q.rows[0].ticket;
        assert!(q.resolve(review,visit,Action::AskRemove,false,&mut pending));
        let back=q.rows[0].ticket;
        assert!(!q.resolve(back,visit,Action::Back,false,&mut pending));
        q.recovered();
        assert!(!q.admits_reconnect(generation,key));
        assert!(!q.has_reconnect_wake());
        assert!(matches!(q.rows[0].reason,Reason::Transfer(_)));
        let mut req2=req.clone();
        let old_confirm=q.rows[0].ticket;
        assert!(!q.resolve(old_confirm,visit,Action::Confirm,true,&mut pending));
        let review=q.rows[0].ticket;
        assert!(!q.resolve(review,visit,Action::AskRemove,false,&mut pending));
        let remove=q.rows[0].ticket;
        assert!(q.resolve(remove,visit,Action::Remove,false,&mut pending));
        assert!(!q.has(17)&&q.has_skip(17));
        game.branches[0].build_id+=1;
        q.pin(&mut req2,Some(&game));assert!(q.dispatch(&mut req2,&game));
        let worker=q.worker().unwrap();
        q.disconnected(true);q.complete(17,Some(&req2),Err(&net));q.recovered();
        let now=q.reconnect_generation().unwrap();
        let current=q.rows[0].reconnect_ticket_for_job(worker).unwrap();
        assert_ne!(key,current);
        assert!(!q.admits_reconnect(generation,current));
        assert!(!q.admits_reconnect(now,key));
        assert!(q.admits_reconnect(now,current));
    }

    #[test]
    fn m53w_non_transfer_held_reason_does_not_lose_existing_failure_or_release_review() {
        let mut q=live();
        let mut req=request("public");
        q.pin(&mut req,Some(&app("public",82)));
        for (held,expected) in [
            ("No space available on the selected drive","storage"),
            ("version","version"),
            ("waiting","waiting"),
            ("paused","paused"),
        ] {
            let mut wire=serde_json::to_value(&req).unwrap();
            wire["held"]=held.into();
            wire["paused"]=true.into();
            wire["retry_on_reconnect"]=true.into();
            let mut queue=Queue::load(Ok(serde_json::to_vec(&[wire]).unwrap()));
            queue.catalog_ready=true;
            let row=&queue.rows[0];
            match (expected,&row.reason) {
                ("storage",Reason::Storage(text))=>assert_eq!(text,held),
                ("version",Reason::ReleaseChanged)|("waiting",Reason::NotReady)|("paused",Reason::Paused)=>{},
                _=>panic!("explicit non-transport cause was lost: {:?}",row.reason),
            }
            assert!(row.reconnect_ticket().is_none() && row.network_ticket.is_none());
            queue.disconnected(true);queue.recovered();
            assert!(!queue.has_reconnect_wake());
        }
    }

}
