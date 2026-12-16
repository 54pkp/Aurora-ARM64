//! The page can request a method on its own plugin, never select a Loader
//! path, an identity or an authorization. Keep its lifetime tied to the tab.
use super::super::{
    bundle::{self, Bundle},
    grants,
    inventory::Plugin,
    local_bridge::{self, BridgeCommand, BridgeOutput, BridgeStatus, Prepared},
    loader::{
        self,
        standard::{self, Access, Approval, Session},
    },
    renderer, services,
};
use super::{Action, Notice, Review, ReviewKind, shortcuts};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    future::{Future, poll_fn},
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    task::Poll,
    time::{Duration, Instant},
};
use tokio::{
    sync::mpsc,
    time::{sleep_until, timeout},
};
const REVIEW: Duration = Duration::from_secs(17);
const PENDING: usize = 16;
const DENIED_LIMIT: usize = 64;
// Each additional question needs time on the one trusted input surface.
// Bound the whole queue even under constant arrivals. The JS watchdog leaves
// another 18 seconds to dispatch, run a 10 second Loader operation and reply.
const REVIEW_STEP: Duration = Duration::from_secs(5);
const REVIEW_MAX: Duration = Duration::from_secs(92);
const ENTRY_MAX: Duration = Duration::from_secs(110);
const MAX_ID: u64 = (1 << 53) - 1;

enum CallError {
    Loader(loader::Failure),
    Service(&'static str),
}

type CallFuture<'a> = Pin<Box<dyn Future<Output = (u64, Result<Value, CallError>)> + Send + 'a>>;

pub(super) struct Client {
    pub events: mpsc::Sender<Notice>,
    pub ctx: egui::Context,
    pub frames: std::sync::Arc<std::sync::Mutex<Option<egui::ColorImage>>>,
}

impl Client {
    pub(super) fn post(&self, event: Notice) -> Result<(), Fault> {
        self.events.try_send(event).map_err(|_| Fault::Renderer)?;
        self.ctx.request_repaint();
        Ok(())
    }
}

#[derive(Debug, Copy, Clone)]
pub(in super::super) enum Fault {
    Source,
    Renderer,
    Loader(loader::Failure),
}
type R<T> = Result<T, Fault>;

enum RequestTarget {
    Loader,
    Shortcut(shortcuts::Operation),
}

struct Request {
    id: u64,
    method: String,
    args: Vec<Value>,
    target: RequestTarget,
}
struct Wait {
    until: Instant,
    persistent: bool,
    basis: Option<u64>,
    req: Request,
}
#[derive(Default)]
struct Queue {
    last_id: u64,
    confirmed: u64,
    pending: BTreeMap<u64, Wait>,
    // Requests explicitly denied in this open view. K06: the same method and
    // exact arguments must not re-open a sheet until the plugin is reopened.
    denied: VecDeque<(String, Vec<Value>)>,
}
impl Queue {
    fn id(&mut self, msg: &Value) -> R<u64> {
        let id = msg["id"]
            .as_u64()
            .filter(|id| *id > self.last_id && *id <= MAX_ID)
            .ok_or(Fault::Renderer)?;
        self.last_id = id;
        Ok(id)
    }
    // Confirmations are numbered when the user decides, not when the Loader
    // call starts, so dispatch order can be enforced by the caller.
    fn next_approval(&mut self) -> (u64, Approval) {
        self.confirmed += 1;
        let seq = self.confirmed;
        (seq, Approval::Confirmed(seq))
    }
    fn is_denied(&self, method: &str, args: &[Value]) -> bool {
        self.denied.iter().any(|(m, a)| m == method && a.as_slice() == args)
    }
    fn deny(&mut self, method: &str, args: &[Value]) -> Vec<u64> {
        if !self.is_denied(method, args) {
            if self.denied.len() >= DENIED_LIMIT {
                self.denied.pop_front();
            }
            self.denied.push_back((method.to_owned(), args.to_vec()));
        }
        let duplicates: Vec<u64> = self
            .pending
            .iter()
            .filter(|(_, w)| w.req.method == method && w.req.args.as_slice() == args)
            .map(|(&id, _)| id)
            .collect();
        for id in &duplicates {
            self.pending.remove(id);
        }
        duplicates
    }
    #[cfg(test)]
    fn ask(&mut self, req: Request, now: Instant) -> Option<Review> {
        self.ask_with(req, now, false)
    }
    #[cfg(test)]
    fn ask_with(&mut self, req: Request, now: Instant, persistent: bool) -> Option<Review> {
        let pretty = reviewable(&req.args)?;
        self.ask_checked(req, pretty, now, persistent, None)
    }
    fn ask_checked(
        &mut self,
        req: Request,
        pretty: String,
        now: Instant,
        persistent: bool,
        basis: Option<u64>,
    ) -> Option<Review> {
        if self.pending.len() >= PENDING || self.is_denied(&req.method, &req.args) {
            return None;
        }
        let until = match self.pending.last_key_value() {
            None => now + REVIEW,
            Some((_, prior)) => (now + REVIEW).max(prior.until + REVIEW_STEP).min(now + REVIEW_MAX),
        };
        let review = Review {
            id: req.id,
            method: req.method.clone(),
            args: pretty,
            until,
            persistent,
            kind: ReviewKind::Request,
        };
        self.pending.insert(req.id, Wait {
            until,
            persistent,
            basis,
            req,
        });
        Some(review)
    }
    fn cancel(&mut self, msg: &Value) -> R<u64> {
        let id = msg["id"]
            .as_u64()
            .filter(|id| (1..=self.last_id).contains(id))
            .ok_or(Fault::Renderer)?;
        self.pending.remove(&id);
        Ok(id)
    }
    fn decide(&mut self, id: u64, allow: bool, now: Instant) -> Option<(Request, Option<Approval>)> {
        let wait = self.pending.remove(&id)?;
        let approval = (allow && now < wait.until).then(|| self.next_approval().1);
        Some((wait.req, approval))
    }
    fn take_remember(
        &mut self,
        id: u64,
        now: Instant,
    ) -> Option<(Request, Option<(Instant, bool, Option<u64>)>)> {
        let wait = self.pending.remove(&id)?;
        let fresh = (now < wait.until).then_some((wait.until, wait.persistent, wait.basis));
        Some((wait.req, fresh))
    }
    fn clear_pending(&mut self) -> Vec<u64> {
        std::mem::take(&mut self.pending).into_keys().collect()
    }
}

// Confirmation tokens are also dispatch tickets. A token is reserved when the
// user decides, but the Loader call starts only in token order, so a slow
// "Always allow" save can never let a later approval overtake an earlier one.
enum ApprovalSlot {
    Pending,
    Ready(Request, Approval),
    Failed,
}

struct Approvals {
    slots: BTreeMap<u64, ApprovalSlot>,
    by_id: BTreeMap<u64, u64>,
    next: u64,
}

impl Default for Approvals {
    fn default() -> Self {
        Self {
            slots: BTreeMap::new(),
            by_id: BTreeMap::new(),
            next: 1,
        }
    }
}

impl Approvals {
    fn reserve(&mut self, id: u64, seq: u64) {
        debug_assert!(seq >= self.next && !self.slots.contains_key(&seq));
        self.slots.insert(seq, ApprovalSlot::Pending);
        self.by_id.insert(id, seq);
    }
    fn start(&mut self, id: u64, seq: u64, req: Request, approval: Approval) {
        debug_assert!(seq >= self.next && !self.slots.contains_key(&seq));
        self.slots.insert(seq, ApprovalSlot::Ready(req, approval));
        self.by_id.insert(id, seq);
    }
    fn complete(&mut self, seq: u64, req: Request, approval: Approval) {
        if matches!(self.slots.get(&seq), Some(ApprovalSlot::Pending)) {
            self.slots.insert(seq, ApprovalSlot::Ready(req, approval));
        }
    }
    // A token that was reserved but can never run must still occupy its slot
    // so the dispatch barrier advances past it.
    fn skip(&mut self, seq: u64) {
        self.slots.insert(seq, ApprovalSlot::Failed);
    }
    fn cancel_id(&mut self, id: u64) -> bool {
        let Some(seq) = self.by_id.remove(&id) else {
            return false;
        };
        if !matches!(self.slots.get(&seq), Some(ApprovalSlot::Failed)) {
            self.slots.insert(seq, ApprovalSlot::Failed);
        }
        true
    }
    fn cancel_matching(&mut self, method: &str, args: &[Value]) -> Vec<u64> {
        let found: Vec<(u64, u64)> = self
            .slots
            .iter()
            .filter_map(|(seq, slot)| match slot {
                ApprovalSlot::Ready(req, _) if req.method == method && req.args.as_slice() == args => {
                    Some((*seq, req.id))
                }
                _ => None,
            })
            .collect();
        for (seq, id) in &found {
            self.slots.insert(*seq, ApprovalSlot::Failed);
            self.by_id.remove(id);
        }
        found.into_iter().map(|(_, id)| id).collect()
    }
    fn cancel_all(&mut self) -> Vec<u64> {
        for slot in self.slots.values_mut() {
            if !matches!(slot, ApprovalSlot::Failed) {
                *slot = ApprovalSlot::Failed;
            }
        }
        std::mem::take(&mut self.by_id).into_keys().collect()
    }
    fn take_ready(&mut self) -> Option<(Request, Approval)> {
        loop {
            match self.slots.get(&self.next) {
                None | Some(ApprovalSlot::Pending) => return None,
                Some(ApprovalSlot::Failed) => {
                    self.slots.remove(&self.next);
                    self.next += 1;
                }
                Some(ApprovalSlot::Ready(..)) => {
                    let slot = self.slots.remove(&self.next).expect("approval slot exists");
                    self.next += 1;
                    if let ApprovalSlot::Ready(req, approval) = slot {
                        self.by_id.remove(&req.id);
                        return Some((req, approval));
                    }
                }
            }
        }
    }
    fn pending_len(&self) -> usize {
        self.slots.values().filter(|slot| !matches!(slot, ApprovalSlot::Failed)).count()
    }
}

// A confirmation must show the entire request on the trusted surface. Do not
// clip hidden parameters after a benign-looking prefix, or render bidi markup.
fn reviewable(args: &[Value]) -> Option<String> {
    let text = serde_json::to_string(args).ok()?;
    (text.chars().count() <= 512
        && !text.chars().any(|c| {
            matches!(c,
                '\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{2028}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}'
            )
        }))
    .then_some(text)
}

async fn send(tx: &mpsc::Sender<Value>, msg: Value) -> R<()> {
    timeout(Duration::from_secs(2), tx.send(msg))
        .await
        .map_err(|_| Fault::Renderer)?
        .map_err(|_| Fault::Renderer)
}

async fn reply(tx: &mpsc::Sender<Value>, id: u64, result: Result<Value, &'static str>) -> R<()> {
    let data = match result {
        Ok(v) => json!({"id":id,"result":v}),
        Err(why) => json!({"id":id,"error":why}),
    };
    send(tx, json!({"action":"reply","data":data})).await
}

// Keep the actual futures, not spawned tasks. Dropping one closes its
// oneshot receiver immediately. The Loader worker skips queued calls with
// closed receivers and checks again before sending a validated request.
async fn completed<F: Future + ?Sized>(calls: &mut BTreeMap<u64, Pin<Box<F>>>) -> (u64, F::Output) {
    poll_fn(|cx| {
        for (&id, future) in calls.iter_mut() {
            if let Poll::Ready(answer) = future.as_mut().poll(cx) {
                return Poll::Ready((id, answer));
            }
        }
        Poll::Pending
    })
    .await
}

fn rpc<'a>(session: &'a Session, req: Request, approval: Approval) -> CallFuture<'a> {
    let id = req.id;
    Box::pin(async move {
        let res = session
            .call(&req.method, req.args, approval)
            .await
            .map_err(CallError::Loader);
        (id, res)
    })
}

fn run_shortcut_op<'a>(ctx: shortcuts::Context, id: u64, op: shortcuts::Operation) -> CallFuture<'a> {
    Box::pin(async move {
        let res = tokio::task::spawn_blocking(move || ctx.execute(op))
            .await
            .unwrap_or(Err(shortcuts::Error::Storage))
            .map_err(|err| CallError::Service(err.client_message()));
        (id, res)
    })
}

fn can_dispatch_confirm(
    req: &Request,
    session: Option<&Session>,
    shortcut_ctx: Option<&shortcuts::Context>,
) -> bool {
    match &req.target {
        RequestTarget::Loader => session.is_some_and(|s| s.access(&req.method, &req.args) == Access::Confirm),
        RequestTarget::Shortcut(_) => shortcut_ctx.is_some(),
    }
}

async fn next(session: Option<&Session>) -> Result<standard::Event, loader::Failure> {
    match session {
        None => std::future::pending().await,
        Some(s) => s.next_event().await,
    }
}

#[derive(Clone)]
struct GrantState {
    bundle: Arc<Bundle>,
    fingerprint: String,
    scope: grants::Scope,
}

struct ViewGen {
    current: Arc<AtomicU64>,
}

impl ViewGen {
    fn new() -> Self {
        Self {
            current: Arc::new(AtomicU64::new(1)),
        }
    }
    fn active(&self) -> u64 {
        self.current.load(Ordering::Acquire)
    }
    fn advance(&self) {
        self.current.fetch_add(1, Ordering::AcqRel);
    }
    fn shared(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.current)
    }
}

impl Drop for ViewGen {
    fn drop(&mut self) {
        self.advance();
    }
}

// A permanent save is only valid while its review window, its view
// generation, the host side of the channel and an explicit cancel flag all
// still agree. Every check happens under the same lock that commits the file.
#[derive(Clone)]
struct SaveToken {
    until: Instant,
    events: mpsc::Sender<Notice>,
    generation: Arc<AtomicU64>,
    expected_gen: u64,
    cancelled: Arc<AtomicBool>,
}

impl SaveToken {
    fn is_valid(&self) -> bool {
        self.is_valid_at(Instant::now())
    }

    fn is_valid_at(&self, now: Instant) -> bool {
        now < self.until
            && !self.events.is_closed()
            && self.generation.load(Ordering::Acquire) == self.expected_gen
            && !self.cancelled.load(Ordering::Acquire)
    }
}

struct CancelOnDrop {
    cancelled: Arc<AtomicBool>,
    armed: bool,
}

impl CancelOnDrop {
    fn new(cancelled: Arc<AtomicBool>) -> Self {
        Self { cancelled, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if self.armed {
            self.cancelled.store(true, Ordering::Release);
        }
    }
}

enum CheckOutcome {
    Allowed,
    Ask,
    Invalidated,
}

enum SaveOutcome {
    Saved { created: bool },
    Failed,
    Invalidated,
    Revoked,
    Stale,
    CleanupFailed,
}

enum GrantOp {
    Check {
        req: Request,
        pretty: String,
        generation: u64,
        basis: Option<u64>,
        outcome: CheckOutcome,
    },
    Save {
        req: Request,
        deadline: Instant,
        generation: u64,
        outcome: SaveOutcome,
        grant: GrantState,
        seq: u64,
        approval: Approval,
    },
}

// Runs off the UI thread: recompute the verified content fingerprint and look
// up an exact saved record. The page never supplies the fingerprint or owner.
#[allow(clippy::too_many_arguments)]
fn check_grant(
    grant: GrantState,
    req: Request,
    pretty: String,
    expected_gen: u64,
    cancelled: Arc<AtomicBool>,
    events: mpsc::Sender<Notice>,
    generation: Arc<AtomicU64>,
) -> Pin<Box<dyn Future<Output = GrantOp> + Send>> {
    let mut guard = CancelOnDrop::new(Arc::clone(&cancelled));
    Box::pin(async move {
        let method = req.method.clone();
        let args = req.args.clone();
        let (outcome, basis) = tokio::task::spawn_blocking(move || {
            let outcome = if events.is_closed()
                || cancelled.load(Ordering::Acquire)
                || generation.load(Ordering::Acquire) != expected_gen
            {
                CheckOutcome::Ask
            } else if grant.bundle.grant_fingerprint().as_deref() != Some(grant.fingerprint.as_str()) {
                CheckOutcome::Invalidated
            } else if grant.scope.allowed(&method, &args) {
                CheckOutcome::Allowed
            } else {
                CheckOutcome::Ask
            };
            // Capture the basis with the review, not when the user later clicks
            // Always allow. A revocation/denial that lands between the sheet
            // appearing and the click then makes this save Stale instead of
            // being bypassed by a newly-read epoch.
            let basis = if matches!(outcome, CheckOutcome::Ask) {
                grant.scope.epoch()
            } else {
                None
            };
            (outcome, basis)
        })
        .await
        .unwrap_or((CheckOutcome::Invalidated, None));
        guard.disarm();
        GrantOp::Check {
            req,
            pretty,
            generation: expected_gen,
            basis,
            outcome,
        }
    })
}

// Runs off the UI thread: verify the fingerprint, capture the revocation epoch
// the user approved against, and commit only if the token is still valid at
// the final check immediately before the atomic rename.
#[allow(clippy::too_many_arguments)]
fn save_grant(
    grant: GrantState,
    req: Request,
    approval: Approval,
    seq: u64,
    token: SaveToken,
    basis: u64,
    deadline: Instant,
) -> Pin<Box<dyn Future<Output = GrantOp> + Send>> {
    let mut guard = CancelOnDrop::new(Arc::clone(&token.cancelled));
    let expected_gen = token.expected_gen;
    let rollback = grant.clone();
    Box::pin(async move {
        let method = req.method.clone();
        let args = req.args.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            if !token.is_valid() {
                return SaveOutcome::Revoked;
            }
            if grant.bundle.grant_fingerprint().as_deref() != Some(grant.fingerprint.as_str()) {
                return SaveOutcome::Invalidated;
            }
            if !token.is_valid() {
                return SaveOutcome::Revoked;
            }
            match grant.scope.remember(&method, &args, basis, || token.is_valid()) {
                Ok(grants::Saved::Added) => {
                    // A close/revoke can race the last check before rename.
                    // If the view or deadline went away after the commit, undo
                    // the record so nothing survives an invalidated approval.
                    if token.is_valid() {
                        SaveOutcome::Saved { created: true }
                    } else {
                        cleanup_outcome(grant.scope.revoke_method_outcome(&method, &args))
                    }
                }
                Ok(grants::Saved::Existing) => {
                    if token.is_valid() {
                        SaveOutcome::Saved { created: false }
                    } else {
                        SaveOutcome::Revoked
                    }
                }
                Err(grants::RememberError::Stale) => SaveOutcome::Stale,
                Err(grants::RememberError::Failed) => {
                    if !token.is_valid() {
                        SaveOutcome::Revoked
                    } else {
                        SaveOutcome::Failed
                    }
                }
            }
        })
        .await
        .unwrap_or(SaveOutcome::Failed);
        guard.disarm();
        GrantOp::Save {
            req,
            deadline,
            generation: expected_gen,
            outcome,
            grant: rollback,
            seq,
            approval,
        }
    })
}

// Roll back a record this approval created when the Loader call cannot run.
fn cleanup_outcome(outcome: grants::RevokeOutcome) -> SaveOutcome {
    match outcome {
        grants::RevokeOutcome::Failed => SaveOutcome::CleanupFailed,
        grants::RevokeOutcome::Removed | grants::RevokeOutcome::NotFound => SaveOutcome::Revoked,
    }
}

fn is_cleanup_failure(outcome: grants::RevokeOutcome) -> bool {
    matches!(outcome, grants::RevokeOutcome::Failed)
}

fn invalidate_grants<T>(grants: &mut Option<T>, view_gen: &ViewGen) -> bool {
    if grants.take().is_some() {
        view_gen.advance();
        true
    } else {
        false
    }
}

async fn revoke_saved(grant: &GrantState, method: &str, args: &[Value]) -> grants::RevokeOutcome {
    let grant = grant.clone();
    let method = method.to_owned();
    let args = args.to_vec();
    tokio::task::spawn_blocking(move || grant.scope.revoke_method_outcome(&method, &args))
        .await
        .unwrap_or(grants::RevokeOutcome::Failed)
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// Snapshot-derived game boundary for the active plugin view.
#[derive(Clone, Debug, PartialEq, Eq)]
struct GameTarget {
    running_appid: Option<u64>,
    viewed_appid: Option<u64>,
    running: Option<bool>,
}

impl GameTarget {
    fn from_snapshot(info: &Value) -> Self {
        Self {
            running_appid: info.get("game").and_then(|g| g.get("appid")).and_then(Value::as_u64),
            viewed_appid: info.get("viewedAppId").and_then(Value::as_u64),
            running: info.get("runtime").and_then(|r| r.get("running")).and_then(Value::as_bool),
        }
    }

    fn overlay_update(&self, data: &serde_json::Map<String, Value>) -> Option<Self> {
        let has_game = data.contains_key("game");
        let has_viewed = data.contains_key("viewedAppId");
        let has_runtime = data.contains_key("runtime");
        if !has_game && !has_viewed && !has_runtime {
            return None;
        }
        let next = Self {
            running_appid: if has_game {
                data.get("game").and_then(|g| g.get("appid")).and_then(Value::as_u64)
            } else {
                self.running_appid
            },
            viewed_appid: if has_viewed {
                data.get("viewedAppId").and_then(Value::as_u64)
            } else {
                self.viewed_appid
            },
            running: if has_runtime {
                data.get("runtime").and_then(|r| r.get("running")).and_then(Value::as_bool)
            } else {
                self.running
            },
        };
        (next != *self).then_some(next)
    }
}

/// Tracks the active D03 game-context generation and open page subscriptions.
/// Changing the selected detail-page game, changing the running game, or
/// closing the plugin immediately advances the generation and drops all
/// active subscriptions so a slow reply or event from game A can never write
/// or display against game B.
struct ContextFence {
    target: GameTarget,
    generation: u64,
    closed: bool,
    subscriptions: BTreeSet<u64>,
}

impl ContextFence {
    fn new(info: &Value) -> Self {
        Self {
            target: GameTarget::from_snapshot(info),
            generation: 1,
            closed: false,
            subscriptions: BTreeSet::new(),
        }
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_live(&self, generation: u64) -> bool {
        !self.closed && self.generation == generation
    }

    fn accept_reply<T>(&self, generation: u64, reply: T) -> Option<T> {
        self.is_live(generation).then_some(reply)
    }

    fn subscribe(&mut self, id: u64) -> Option<u64> {
        if self.closed {
            return None;
        }
        self.subscriptions.insert(id);
        Some(self.generation)
    }

    fn unsubscribe(&mut self, id: u64) -> bool {
        self.subscriptions.remove(&id)
    }

    fn has_subscription(&self, id: u64) -> bool {
        !self.closed && self.subscriptions.contains(&id)
    }

    /// Inspect an outbound `Action::Page` payload. When it changes the active
    /// running game or detail-page game, bump the generation and return all
    /// dropped subscription IDs. Language-only caption refreshes return `None`.
    fn apply_page_action(&mut self, action: &Value) -> Option<Vec<u64>> {
        if action.get("action").and_then(Value::as_str) != Some("update") {
            return None;
        }
        let data = action.get("data").and_then(Value::as_object)?;
        let next = self.target.overlay_update(data)?;
        self.target = next;
        self.generation = self.generation.saturating_add(1);
        let dropped = std::mem::take(&mut self.subscriptions).into_iter().collect();
        Some(dropped)
    }

    fn close(&mut self) -> Vec<u64> {
        self.closed = true;
        self.generation = self.generation.saturating_add(1);
        std::mem::take(&mut self.subscriptions).into_iter().collect()
    }
}

fn runtime_bridge_ok(
    caller_bridge_ok: bool,
    fixture: bool,
    has_preview: bool,
    has_session: bool,
    synthetic_only: bool,
) -> bool {
    caller_bridge_ok && !fixture && !has_preview && has_session && !synthetic_only
}

pub(super) async fn run(
    plugin: Plugin,
    mut info: Value,
    preview: Option<super::super::collection_preview::Preview>,
    fixture: bool,
    bridge_ok: bool,
    size: [u32; 2],
    mut actions: mpsc::Receiver<Action>,
    client: &Client,
    owner: Option<u64>,
) -> R<()> {
    let owner = owner.filter(|&id| id != 0 && !fixture);
    let has_preview = preview.is_some();
    let copy = plugin.clone();
    let (mut bundle, mut info, grant) = tokio::task::spawn_blocking(move || {
        if !fixture {
            services::extend(&mut info);
            if let Some(view) = preview {
                view.extend(&mut info);
            }
        }
        let source = bundle::load(&copy).map_err(|_| Fault::Source)?;
        // Verify the host's own content fingerprint and native plugin identity
        // before offering or replaying any permanent permission. The page's
        // claims about its name, version or permissions are never consulted.
        let grant = owner.and_then(|owner| {
            let fingerprint = source.grant_fingerprint()?;
            let scope = grants::scope(owner, &copy, &fingerprint)?;
            Some((fingerprint, scope))
        });
        Ok::<_, Fault>((source, info, grant))
    })
    .await
    .map_err(|_| Fault::Source)??;
    if client.events.is_closed() {
        return Ok(());
    }
    // Probe mode never opens the Loader, even if the virtual machine happens
    // to have a process named PluginLoader or a listening loopback port.
    let session = if fixture {
        None
    } else {
        tokio::select! {
            biased;
            _=client.events.closed()=>return Ok(()),
            ready=standard::open(&plugin, client.events.clone())=>Some(ready.map_err(Fault::Loader)?),
        }
    };
    if client.events.is_closed() {
        return Ok(());
    }
    info["name"] = json!(plugin.name);
    info["version"] = json!(plugin.version);
    info["visible"] = Value::Bool(true);
    // K09: only a verified declared plugin on a real Odin 3 session gets the
    // read-only local bridge (default on; AURORA_DECKY_LOCAL_BRIDGE=0 disables).
    let source = std::mem::take(&mut bundle.source);
    let bundle = Arc::new(bundle);
    let bridge_eligible = runtime_bridge_ok(
        bridge_ok,
        fixture,
        has_preview,
        session.is_some(),
        info["syntheticOnly"] == true,
    );
    let bridge = local_bridge::prepare(
        &plugin,
        &bundle,
        &info,
        owner,
        grant.as_ref().map(|(_, scope)| scope),
        fixture,
        bridge_eligible,
    );
    // The page's services become read-only when the local bridge is advertised
    // (contexts.js splits UI interactivity from service readOnly).
    // The native header's "Read only" label is still reserved for NPU only.
    let read_only = plugin.name == "Odin3 NPU Power" || matches!(&bridge, Prepared::Ready(_));
    info["readOnly"] = Value::Bool(read_only);
    let shortcut_ctx = shortcuts::Context::for_view(owner, &plugin, fixture, read_only);
    let mut data = info.clone();
    data["source"] = Value::String(source);
    if let Prepared::Ready(config) = &bridge {
        data["localBridge"] = config.advertisement();
    }
    let grants = grant.map(|(fingerprint, scope)| GrantState {
        bundle: Arc::clone(&bundle),
        fingerprint,
        scope,
    });
    let mut boot = json!({"action":"boot","width":size[0],"height":size[1],"data":null});
    boot["data"] = data;
    let (write, reader) = mpsc::channel(32);
    let (output, mut receive) = mpsc::channel(3);
    // The renderer drains stdout through disposal when these channels drop.
    let mut child = tokio::spawn(renderer::run(boot, reader, output));
    // A queued confirmation is only valid while its owning view exists.
    // Prioritize revocation even when both the loader and UI queue are ready.
    let result = tokio::select! {
        biased;
        _=client.events.closed()=>Ok(()),
        result=serve(session.as_ref(), info, client, &mut actions, &write, &mut receive, grants, bridge, shortcut_ctx)=>result,
    };
    drop(write);
    drop(receive);
    if let Some(session) = session {
        session.close().await;
    }
    if timeout(Duration::from_secs(3), &mut child).await.is_err() {
        child.abort();
        let _ = child.await;
    }
    result
}

#[allow(clippy::too_many_arguments)]
async fn serve<'a>(
    session: Option<&'a Session>,
    mut info: Value,
    client: &Client,
    actions: &mut mpsc::Receiver<Action>,
    write: &mpsc::Sender<Value>,
    receive: &mut mpsc::Receiver<renderer::Event>,
    mut grants: Option<GrantState>,
    bridge: Prepared,
    shortcut_ctx: Option<shortcuts::Context>,
) -> R<()> {
    // K09 bridge manager: one per plugin view. `bridge_cmd` drives it and
    // `bridge_out` carries page events, native status and authorization sheets
    // back through the same serve loop (one writer for the page channel).
    let (bridge_cmd, mut bridge_out, _bridge_task) = match bridge {
        Prepared::Ready(config) => {
            let (cmd_tx, cmd_rx) = mpsc::channel(32);
            let (out_tx, out_rx) = mpsc::channel(32);
            let task = local_bridge::start(config, client.events.clone(), cmd_rx, out_tx);
            (Some(cmd_tx), Some(out_rx), Some(AbortOnDrop(task)))
        }
        Prepared::Unavailable => {
            let _ = client.post(Notice::Bridge(BridgeStatus::Unavailable));
            (None, None, None)
        }
        Prepared::Off => (None, None, None),
    };
    let mut bridge_alive = bridge_out.is_some();
    let mut bridge_status: Option<BridgeStatus> = None;
    let view_gen = ViewGen::new();
    let mut fence = ContextFence::new(&info);
    let mut calls: BTreeMap<u64, CallFuture<'a>> = BTreeMap::new();
    let mut call_ids: BTreeMap<u64, u64> = BTreeMap::new();
    let mut call_gens: BTreeMap<u64, u64> = BTreeMap::new();
    let mut next_call = 0_u64;
    let mut approvals = Approvals::default();
    let mut grant_ops: BTreeMap<u64, Pin<Box<dyn Future<Output = GrantOp> + Send>>> = BTreeMap::new();
    let mut grant_meta: BTreeMap<u64, (String, Vec<Value>, Arc<AtomicBool>)> = BTreeMap::new();
    let mut requests = Queue::default();
    let mut start = Instant::now() + renderer::mount_timeout();
    let mut entry_waited = false;
    let mut mounted = false;
    let mut painted = false;
    let mut warnings = 0_u8;
    loop {
        if client.events.is_closed() {
            let _ = fence.close();
            return Ok(());
        }
        // Dispatch confirmed approvals strictly in decision order. A later
        // approval waits while an earlier one is still saving, never overtakes it.
        while calls.len() < PENDING {
            let Some((req, approval)) = approvals.take_ready() else {
                break;
            };
            match req.target {
                RequestTarget::Loader => {
                    if let Some(s) = session {
                        next_call += 1;
                        call_ids.insert(req.id, next_call);
                        call_gens.insert(next_call, fence.generation());
                        calls.insert(next_call, rpc(s, req, approval));
                    } else {
                        reply(write, req.id, Err("Not approved")).await?;
                    }
                }
                RequestTarget::Shortcut(op) => {
                    if let Some(ctx) = shortcut_ctx.clone() {
                        next_call += 1;
                        call_ids.insert(req.id, next_call);
                        call_gens.insert(next_call, fence.generation());
                        calls.insert(next_call, run_shortcut_op(ctx, req.id, op));
                    } else {
                        reply(write, req.id, Err("Aurora service unavailable")).await?;
                    }
                }
            }
        }
        let first = requests.pending.first_key_value().map(|(id, w)| (*id, w.until));
        let deadline = first.map_or(start, |(_, d)| d);
        // Process a cancellation already in the bounded renderer queue before
        // polling a newly approved RPC for the first time.
        let can_dispatch = receive.is_empty();
        tokio::select! {
            biased;
            _=client.events.closed()=>{
                let _ = fence.close();
                return Ok(());
            }
            _=sleep_until(start.into()), if !mounted||!painted=>{
                let _ = fence.close();
                return Err(Fault::Renderer);
            }
            _=sleep_until(deadline.into()), if first.is_some()=>{
                if let Some((id,_))=first{
                    requests.pending.remove(&id);
                    client.post(Notice::Expired(id))?;
                    reply(write,id,Err("Confirmation timed out")).await?;
                }
            }
            action=actions.recv()=>{
                match action{
                    None=>{
                        let _ = fence.close();
                        return Ok(());
                    }
                    Some(Action::Page(value))=>{
                        if let Some(dropped_subs) = fence.apply_page_action(&value) {
                            // D03: running game or detail-page game changed.
                            // Immediately drop stale subscriptions, pending
                            // reviews, queued approvals, grant ops, and
                            // in-flight RPC futures before forwarding the
                            // updated game context to the page.
                            view_gen.advance();
                            if let (Some(dst), Some(src)) =
                                (info.as_object_mut(), value.get("data").and_then(Value::as_object))
                            {
                                for key in ["game", "viewedAppId", "runtime"] {
                                    if let Some(val) = src.get(key) {
                                        dst.insert(key.to_owned(), val.clone());
                                    }
                                }
                            }
                            for sub_id in dropped_subs {
                                if let Some(tx) = &bridge_cmd {
                                    let _ = tx.try_send(BridgeCommand::Close { id: sub_id });
                                }
                                send(
                                    write,
                                    json!({"action":"bridge","data":{"id":sub_id,"event":"close","code":1000,"clean":true}}),
                                )
                                .await?;
                            }
                            let mut invalidated_ids: Vec<u64> = std::mem::take(&mut call_ids).into_keys().collect();
                            calls.clear();
                            call_gens.clear();
                            let expired_reviews = requests.clear_pending();
                            for rev_id in &expired_reviews {
                                client.post(Notice::Expired(*rev_id))?;
                            }
                            invalidated_ids.extend(expired_reviews);
                            invalidated_ids.extend(approvals.cancel_all());
                            for (op_id, (_, _, cancelled)) in std::mem::take(&mut grant_meta) {
                                cancelled.store(true, Ordering::Release);
                                invalidated_ids.push(op_id);
                            }
                            grant_ops.clear();
                            invalidated_ids.sort_unstable();
                            invalidated_ids.dedup();
                            for req_id in invalidated_ids {
                                if client.events.is_closed() {
                                    let _ = fence.close();
                                    return Ok(());
                                }
                                reply(write, req_id, Err("Context changed")).await?;
                            }
                        }
                        send(write,value).await?;
                    }
                    Some(Action::Decide(id,allow))=>{
                        if client.events.is_closed(){return Ok(())}
                        if id == local_bridge::REVIEW_ID {
                            if let Some(tx)=&bridge_cmd { let _=tx.try_send(BridgeCommand::Decide{allow}); }
                        } else if allow {
                            if let Some((req,approval))=requests.decide(id,true,Instant::now()){
                                if let Some(a @ Approval::Confirmed(seq))=approval{
                                    let ready = match &req.target {
                                        RequestTarget::Loader => session.is_some(),
                                        RequestTarget::Shortcut(_) => shortcut_ctx.is_some(),
                                    };
                                    if ready {
                                        approvals.start(req.id,seq,req,a);
                                    }else{
                                        approvals.skip(seq);
                                        reply(write,id,Err("Not approved")).await?;
                                    }
                                }else{
                                    reply(write,id,Err("Not approved")).await?;
                                }
                            }
                        } else if let Some((req,_))=requests.decide(id,false,Instant::now()){
                            // Explicit denial suppresses identical requests in this
                            // view and cancels anything identical still waiting to
                            // dispatch (queued approvals, grant checks, saves).
                            let duplicates=requests.deny(&req.method,&req.args);
                            let mut reply_ids=approvals.cancel_matching(&req.method,&req.args);
                            let op_keys: Vec<u64>=grant_meta
                                .iter()
                                .filter(|(_,(m,a,_))| m==&req.method && a.as_slice()==req.args.as_slice())
                                .map(|(&op_id,_)| op_id)
                                .collect();
                            for op_id in op_keys{
                                if let Some((_,_,cancelled))=grant_meta.remove(&op_id){
                                    cancelled.store(true,Ordering::Release);
                                }
                                grant_ops.remove(&op_id);
                                approvals.cancel_id(op_id);
                                if !reply_ids.contains(&op_id){reply_ids.push(op_id);}
                            }
                            reply_ids.sort_unstable();
                            reply_ids.dedup();
                            // A concurrent Always allow for the same request may
                            // already have committed. Explicit denial must win, so
                            // commit the cleanup revocation before acknowledging
                            // the denial; a save still in flight has already been
                            // cancelled and cannot recreate the record afterwards.
                            let mut cleanup_error=false;
                            if let Some(grant)=grants.clone(){
                                let (method,args)=(req.method.clone(),req.args.clone());
                                let outcome=revoke_saved(&grant,&method,&args).await;
                                if is_cleanup_failure(outcome){
                                    cleanup_error=true;
                                    invalidate_grants(&mut grants,&view_gen);
                                }
                            }
                            // A failed forward barrier or failed cleanup must not
                            // leave a reusable grant behind. Disable persistent
                            // grants for this view and tell the user.
                            if cleanup_error && !client.events.is_closed(){
                                let _=client.post(Notice::SaveFailed(id));
                            }
                            reply(write,id,Err("Not approved")).await?;
                            for rid in reply_ids{
                                if rid!=id{reply(write,rid,Err("Not approved")).await?;}
                            }
                            for dup_id in duplicates{
                                client.post(Notice::Expired(dup_id))?;
                                reply(write,dup_id,Err("Not approved")).await?;
                            }
                        }
                    }
                    Some(Action::Remember(id))=>{
                        if client.events.is_closed(){return Ok(())}
                        if id == local_bridge::REVIEW_ID {
                            if let Some(tx)=&bridge_cmd { let _=tx.try_send(BridgeCommand::Remember); }
                        } else if let Some((req,fresh))=requests.take_remember(id,Instant::now()){
                            let Some((deadline,persistent,basis))=fresh else{
                                reply(write,id,Err("Not approved")).await?;
                                continue;
                            };
                            if !persistent{
                                reply(write,id,Err("Not approved")).await?;
                                continue;
                            }
                            let Some(basis)=basis else{
                                client.post(Notice::SaveFailed(id))?;
                                reply(write,id,Err("Not approved")).await?;
                                continue;
                            };
                            let Some(grant)=grants.clone() else{
                                client.post(Notice::SaveFailed(id))?;
                                reply(write,id,Err("Not approved")).await?;
                                continue;
                            };
                            let target_ready = match &req.target {
                                RequestTarget::Loader => session.is_some(),
                                RequestTarget::Shortcut(_) => shortcut_ctx.is_some(),
                            };
                            if !target_ready {
                                client.post(Notice::SaveFailed(id))?;
                                reply(write,id,Err("Not approved")).await?;
                                continue;
                            }
                            if !can_dispatch_confirm(&req, session, shortcut_ctx.as_ref())
                                || reviewable(&req.args).is_none()
                                || requests.is_denied(&req.method,&req.args)
                                || !grant.scope.bindable(&req.method,&req.args)
                            {
                                reply(write,id,Err("Not approved")).await?;
                                continue;
                            }
                            if calls.len()+approvals.pending_len()>=PENDING{
                                reply(write,id,Err("Too many outstanding calls")).await?;
                                continue;
                            }
                            let (seq,approval)=requests.next_approval();
                            approvals.reserve(id,seq);
                            let cancelled=Arc::new(AtomicBool::new(false));
                            let token=SaveToken{
                                until:deadline,
                                events:client.events.clone(),
                                generation:view_gen.shared(),
                                expected_gen:view_gen.active(),
                                cancelled:Arc::clone(&cancelled),
                            };
                            grant_meta.insert(id,(req.method.clone(),req.args.clone(),cancelled));
                            grant_ops.insert(id,save_grant(grant,req,approval,seq,token,basis,deadline));
                        }
                    }
                }
            }
            event=receive.recv()=>{
                let mut msg=match event.ok_or(Fault::Renderer)?{
                    renderer::Event::Frame(frame)=>{
                        *client.frames.lock().map_err(|_|Fault::Renderer)?=Some(frame);
                        painted=true;
                        client.ctx.request_repaint();
                        continue;
                    }
                    renderer::Event::Message(value)=>value,
                };
                match msg["type"].as_str(){
                    Some("mounted") if !mounted=>mounted=true,
                    Some("back"|"close")=>{
                        let _ = fence.close();
                        client.post(Notice::Back)?;
                        return Ok(())
                    }
                    Some("warning")=>{
                        let socket=msg["code"]=="socket_unavailable";
                        let flag=if socket{1}else{2};
                        if warnings & flag==0{
                            warnings|=flag;
                            client.post(Notice::Warning(socket))?;
                        }
                    }
                    Some("keyboard")=>client.post(Notice::Keyboard(msg))?,
                    Some("bridge_open")=>{
                        let id=msg["id"].as_u64().filter(|id| *id>0 && *id<=MAX_ID);
                        let url=msg["url"].as_str().filter(|url| !url.is_empty() && url.len()<=256).map(str::to_owned);
                        if let (Some(id),Some(url))=(id,url){
                            let sent=bridge_cmd.as_ref().is_some_and(|tx| tx.try_send(BridgeCommand::Open{id,url}).is_ok());
                            if sent{
                                let _ = fence.subscribe(id);
                            }else{
                                send(write,json!({"action":"bridge","data":{"id":id,"event":"close","code":1006,"clean":false}})).await?;
                            }
                        }
                    }
                    Some("bridge_send")=>{
                        if let (Some(id),Some(data))=(msg["id"].as_u64(),msg["data"].as_str()){
                            if fence.has_subscription(id) {
                                if let Some(tx)=&bridge_cmd{let _=tx.try_send(BridgeCommand::Send{id,data:data.to_owned()});}
                            }
                        }
                    }
                    Some("bridge_close")=>{
                        if let Some(id)=msg["id"].as_u64(){
                            fence.unsubscribe(id);
                            if let Some(tx)=&bridge_cmd{let _=tx.try_send(BridgeCommand::Close{id});}
                        }
                    }
                    Some("cancel")=>{
                        let id=requests.cancel(&msg)?;
                        if let Some(seq)=call_ids.remove(&id){
                            calls.remove(&seq);
                            call_gens.remove(&seq);
                        }
                        if let Some((_,_,cancelled))=grant_meta.remove(&id){
                            cancelled.store(true,Ordering::Release);
                        }
                        grant_ops.remove(&id);
                        approvals.cancel_id(id);
                        client.post(Notice::Expired(id))?;
                    }
                    Some("service")=>{
                        let id=requests.id(&msg)?;
                        let method=msg["method"].as_str().ok_or(Fault::Renderer)?;
                        if let Some(value)=services::answer(&info,method,&msg["args"]){
                            if client.events.is_closed(){return Ok(())}
                            reply(write,id,Ok(value)).await?;
                            continue;
                        }
                        if !shortcuts::is_shortcut_method(method,&msg["args"]){
                            if client.events.is_closed(){return Ok(())}
                            reply(write,id,Err("Aurora service unavailable")).await?;
                            continue;
                        }
                        let Some(ctx)=shortcut_ctx.as_ref() else{
                            if client.events.is_closed(){return Ok(())}
                            reply(write,id,Err("Aurora service unavailable")).await?;
                            continue;
                        };
                        let op=match shortcuts::parse_request(method,&msg["args"]){
                            Ok(op)=>op,
                            Err(err)=>{
                                if client.events.is_closed(){return Ok(())}
                                reply(write,id,Err(err.client_message())).await?;
                                continue;
                            }
                        };
                        if !op.is_mutating(){
                            if calls.len()>=PENDING{
                                reply(write,id,Err("Too many outstanding calls")).await?;
                                continue;
                            }
                            next_call+=1;
                            call_ids.insert(id,next_call);
                            call_gens.insert(next_call,fence.generation());
                            calls.insert(next_call,run_shortcut_op(ctx.clone(),id,op));
                            continue;
                        }
                        let req=Request{
                            id,
                            method:op.grant_method().to_owned(),
                            args:op.canonical_args(),
                            target:RequestTarget::Shortcut(op),
                        };
                        if requests.is_denied(&req.method,&req.args){
                            reply(write,id,Err("Not approved")).await?;
                            continue;
                        }
                        let Some(pretty)=reviewable(&req.args) else{
                            reply(write,id,Err("Cannot review this request")).await?;
                            continue;
                        };
                        if requests.pending.len()+grant_ops.len()+approvals.pending_len()>=PENDING{
                            reply(write,id,Err("Cannot review this request")).await?;
                            continue;
                        }
                        let grantable=grants.as_ref().filter(|g| g.scope.bindable(&req.method,&req.args)).cloned();
                        if let Some(grant)=grantable{
                            let cancelled=Arc::new(AtomicBool::new(false));
                            grant_meta.insert(id,(req.method.clone(),req.args.clone(),Arc::clone(&cancelled)));
                            grant_ops.insert(id,check_grant(
                                grant,
                                req,
                                pretty,
                                view_gen.active(),
                                cancelled,
                                client.events.clone(),
                                view_gen.shared(),
                            ));
                        }else if let Some(review)=requests.ask_checked(req,pretty,Instant::now(),false,None){
                            if !mounted && !entry_waited {
                                start=Instant::now()+ENTRY_MAX;
                                entry_waited=true;
                            }
                            client.post(Notice::Ask(review))?;
                        }else{
                            reply(write,id,Err("Cannot review this request")).await?;
                        }
                    }
                    Some("call")=>{
                        let id=requests.id(&msg)?;
                        let method=msg["method"].as_str().ok_or(Fault::Renderer)?.to_owned();
                        let Value::Array(args)=msg["args"].take() else{return Err(Fault::Renderer)};
                        let Some(s)=session else{
                            reply(write,id,Err("Isolated preview")).await?;
                            continue;
                        };
                        if calls.len()>=PENDING{
                            reply(write,id,Err("Too many outstanding calls")).await?;
                            continue;
                        }
                        let req=Request{id,method,args,target:RequestTarget::Loader};
                        match s.access(&req.method,&req.args){
                            Access::Denied=>reply(write,id,Err("Permission denied")).await?,
                            Access::ReadOnly=>{
                                next_call+=1;
                                call_ids.insert(id,next_call);
                                call_gens.insert(next_call,fence.generation());
                                calls.insert(next_call,rpc(s,req,Approval::Automatic));
                            },
                            Access::Confirm=>{
                                if requests.is_denied(&req.method,&req.args){
                                    reply(write,id,Err("Not approved")).await?;
                                    continue;
                                }
                                let Some(pretty)=reviewable(&req.args) else{
                                    reply(write,id,Err("Cannot review this request")).await?;
                                    continue;
                                };
                                if requests.pending.len()+grant_ops.len()+approvals.pending_len()>=PENDING{
                                    reply(write,id,Err("Cannot review this request")).await?;
                                    continue;
                                }
                                let grantable=grants.as_ref().filter(|g| g.scope.bindable(&req.method,&req.args)).cloned();
                                if let Some(grant)=grantable{
                                    let cancelled=Arc::new(AtomicBool::new(false));
                                    grant_meta.insert(id,(req.method.clone(),req.args.clone(),Arc::clone(&cancelled)));
                                    grant_ops.insert(id,check_grant(
                                        grant,
                                        req,
                                        pretty,
                                        view_gen.active(),
                                        cancelled,
                                        client.events.clone(),
                                        view_gen.shared(),
                                    ));
                                }else if let Some(review)=requests.ask_checked(req,pretty,Instant::now(),false,None){
                                    // An async plugin may await a reviewed call in its entry point.
                                    // Allow a single extension, bounded by the JS RPC deadline.
                                    if !mounted && !entry_waited {
                                        start=Instant::now()+ENTRY_MAX;
                                        entry_waited=true;
                                    }
                                    client.post(Notice::Ask(review))?;
                                }else{
                                    reply(write,id,Err("Cannot review this request")).await?;
                                }
                            }
                        }
                    }
                    _=>return Err(Fault::Renderer),
                }
            }
            out = async { match bridge_out.as_mut() { Some(rx) => rx.recv().await, None => std::future::pending().await } }, if bridge_alive => {
                match out {
                    Some(BridgeOutput::Page(data)) => {
                        if client.events.is_closed() || fence.closed {
                            return Ok(());
                        }
                        if let Some(id) = data.get("id").and_then(Value::as_u64) {
                            if data.get("event").and_then(Value::as_str) == Some("close") {
                                fence.unsubscribe(id);
                            } else if !fence.has_subscription(id) {
                                continue;
                            }
                        }
                        send(write, json!({"action":"bridge","data":data})).await?;
                    }
                    Some(BridgeOutput::Status(status)) => {
                        if bridge_status != Some(status) {
                            bridge_status = Some(status);
                            client.post(Notice::Bridge(status))?;
                        }
                    }
                    Some(BridgeOutput::Ask(review)) => client.post(Notice::Ask(review))?,
                    Some(BridgeOutput::Expired(id)) => client.post(Notice::Expired(id))?,
                    Some(BridgeOutput::SaveFailed) => client.post(Notice::SaveFailed(local_bridge::REVIEW_ID))?,
                    None => bridge_alive = false,
                }
            }
            event=next(session)=>{
                let event=event.map_err(Fault::Loader)?;
                if client.events.is_closed() || fence.closed {
                    return Ok(());
                }
                send(write,json!({"action":"emit","data":event})).await?;
            }
            (id,op)=completed(&mut grant_ops), if can_dispatch && !grant_ops.is_empty()=>{
                grant_ops.remove(&id);
                grant_meta.remove(&id);
                if client.events.is_closed(){
                    let cleanup_error=match &op{
                        GrantOp::Save{outcome:SaveOutcome::CleanupFailed,..}=>true,
                        GrantOp::Save{outcome:SaveOutcome::Saved{created:true},grant,req,..}=>{
                            is_cleanup_failure(revoke_saved(grant,&req.method,&req.args).await)
                        }
                        _=>false,
                    };
                    if cleanup_error {
                        invalidate_grants(&mut grants,&view_gen);
                    }
                    return Ok(());
                }
                match op{
                    GrantOp::Check{req,pretty,generation,basis,outcome}=>{
                        let request_id=req.id;
                        if requests.is_denied(&req.method,&req.args){
                            reply(write,request_id,Err("Not approved")).await?;
                            continue;
                        }
                        if matches!(outcome,CheckOutcome::Invalidated){
                            invalidate_grants(&mut grants,&view_gen);
                        }
                        let fresh_gen=grants.is_some()&&generation==view_gen.active();
                        match outcome{
                            CheckOutcome::Allowed if fresh_gen=>{
                                if can_dispatch_confirm(&req, session, shortcut_ctx.as_ref()){
                                    if calls.len()+approvals.pending_len()>=PENDING{
                                        reply(write,request_id,Err("Too many outstanding calls")).await?;
                                    }else{
                                        let (seq,approval)=requests.next_approval();
                                        approvals.start(request_id,seq,req,approval);
                                    }
                                }else{
                                    reply(write,request_id,Err("Not approved")).await?;
                                }
                            }
                            CheckOutcome::Allowed|CheckOutcome::Ask|CheckOutcome::Invalidated=>{
                                let persistent=fresh_gen&&basis.is_some();
                                if let Some(review)=requests.ask_checked(req,pretty,Instant::now(),persistent,basis){
                                    // An async plugin may await a reviewed call in its entry point.
                                    // Allow a single extension, bounded by the JS RPC deadline.
                                    if !mounted && !entry_waited {
                                        start=Instant::now()+ENTRY_MAX;
                                        entry_waited=true;
                                    }
                                    client.post(Notice::Ask(review))?;
                                }else{
                                    reply(write,request_id,Err("Cannot review this request")).await?;
                                }
                            }
                        }
                    }
                    GrantOp::Save{req,deadline,generation,outcome,grant,seq,approval}=>{
                        let request_id=req.id;
                        if matches!(outcome,SaveOutcome::Invalidated){
                            invalidate_grants(&mut grants,&view_gen);
                        }
                        let fresh_gen=grants.is_some()&&generation==view_gen.active();
                        match outcome{
                            SaveOutcome::Saved{created}=>{
                                let expired=Instant::now()>=deadline;
                                let denied=requests.is_denied(&req.method,&req.args);
                                let session_ok=can_dispatch_confirm(&req, session, shortcut_ctx.as_ref());
                                if !fresh_gen||expired||denied||!session_ok{
                                    // Nothing may survive an approval that can no
                                    // longer run. Only undo a record we created.
                                    let mut cleanup_error=false;
                                    if created{
                                        let outcome=revoke_saved(&grant,&req.method,&req.args).await;
                                        if is_cleanup_failure(outcome){
                                            cleanup_error=true;
                                            invalidate_grants(&mut grants,&view_gen);
                                        }
                                    }
                                    approvals.cancel_id(request_id);
                                    if (cleanup_error||!denied)&&!client.events.is_closed(){
                                        let _=client.post(Notice::SaveFailed(request_id));
                                    }
                                    reply(write,request_id,Err("Not approved")).await?;
                                }else{
                                    approvals.complete(seq,req,approval);
                                }
                            }
                            SaveOutcome::Failed|SaveOutcome::Stale|SaveOutcome::Invalidated=>{
                                approvals.cancel_id(request_id);
                                client.post(Notice::SaveFailed(request_id))?;
                                reply(write,request_id,Err("Not approved")).await?;
                            }
                            SaveOutcome::Revoked=>{
                                approvals.cancel_id(request_id);
                                if fresh_gen&&!client.events.is_closed(){
                                    let _=client.post(Notice::SaveFailed(request_id));
                                }
                                reply(write,request_id,Err("Not approved")).await?;
                            }
                            SaveOutcome::CleanupFailed=>{
                                // The record this approval created may still
                                // exist. Disable persistent grants and fail
                                // closed; never let a later check reuse it.
                                approvals.cancel_id(request_id);
                                invalidate_grants(&mut grants,&view_gen);
                                if !client.events.is_closed(){
                                    let _=client.post(Notice::SaveFailed(request_id));
                                }
                                reply(write,request_id,Err("Not approved")).await?;
                            }
                        }
                    }
                }
            }
            (seq,(id,answer))=completed(&mut calls), if can_dispatch && !calls.is_empty()=>{
                calls.remove(&seq);
                call_ids.remove(&id);
                let issued = call_gens.remove(&seq).unwrap_or(0);
                if client.events.is_closed() {
                    let _ = fence.close();
                    return Ok(());
                }
                let Some(answer) = fence.accept_reply(issued, answer) else {
                    continue;
                };
                let result=match answer{
                    Ok(v)=>Ok(v),
                    Err(CallError::Loader(loader::Failure::Timeout))=>Err("Plugin timed out. Check the result before retrying."),
                    Err(CallError::Loader(_))=>Err("Plugin call failed"),
                    Err(CallError::Service(msg))=>Err(msg),
                };
                reply(write,id,result).await?;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(id: u64) -> Request {
        Request {
            id,
            method: "example".into(),
            args: vec![json!(1)],
            target: RequestTarget::Loader,
        }
    }

    #[test]
    fn request_ids_are_unique_across_both_channels() {
        let mut q = Queue::default();
        for id in [json!(-1), json!(0), json!("42"), json!(MAX_ID + 1)] {
            assert!(q.id(&json!({"id":id})).is_err());
        }
        assert_eq!(q.id(&json!({"id":7})).unwrap(), 7);
        for id in [5, 7] {
            assert!(q.id(&json!({"id":id})).is_err());
        }
    }

    #[test]
    fn review_is_bound_to_current_call_and_expires() {
        let mut q = Queue::default();
        let now = Instant::now();
        for id in 1..=4 {
            q.ask(req(id), now).unwrap();
        }
        assert!(q.decide(1, false, now).unwrap().1.is_none());
        assert!(q.decide(1, true, now).is_none());
        // A queued request keeps its own deadline even if the first was rejected.
        let second = now + REVIEW + REVIEW_STEP;
        assert!(q.decide(2, true, second).unwrap().1.is_none());
        assert!(q.decide(2, true, second).is_none());
        for id in 3..=4 {
            let (request, Some(Approval::Confirmed(seq))) = q.decide(id, true, second).unwrap() else {
                panic!()
            };
            assert_eq!(request.id, id);
            assert_eq!(request.args, vec![json!(1)]);
            assert_eq!(seq, id - 2);
            assert!(q.decide(id, true, second).is_none());
        }
    }

    #[test]
    fn a_single_call_expires_exactly_at_its_deadline() {
        let now = Instant::now();
        let mut q = Queue::default();
        let review = q.ask(req(1), now).unwrap();
        assert_eq!(review.until, now + REVIEW);
        assert!(q.decide(1, true, review.until).unwrap().1.is_none());
        assert!(q.decide(1, true, review.until).is_none());
        let next = q.ask(req(2), review.until).unwrap();
        assert!(q.decide(2, true, next.until - Duration::from_nanos(1)).unwrap().1.is_some());
    }

    #[test]
    fn a_burst_of_calls_leaves_time_for_each_question_but_never_waits_forever() {
        let mut q = Queue::default();
        let now = Instant::now();
        for id in 1..=PENDING as u64 {
            let review = q.ask(req(id), now).unwrap();
            assert_eq!(review.until.duration_since(now), REVIEW + REVIEW_STEP * (id as u32 - 1));
        }
        assert!(q.ask(req(17), now).is_none());
        assert_eq!(q.pending[&16].until, now + REVIEW_MAX);
        for id in 1..=PENDING as u64 {
            let (_, approval) = q.decide(id, true, now + Duration::from_secs(3 * id)).unwrap();
            assert!(matches!(approval, Some(Approval::Confirmed(seq)) if seq==id));
        }
    }

    #[test]
    fn cancellation_is_local_and_cannot_suppress_future_calls() {
        let mut q = Queue::default();
        let now = Instant::now();
        for id in 1..=3 {
            q.id(&json!({"id":id})).unwrap();
            q.ask(req(id), now).unwrap();
        }
        for id in [json!(4), json!(0), json!("2"), json!(-1)] {
            assert!(q.cancel(&json!({"id":id})).is_err());
        }
        for _ in 0..2 {
            assert_eq!(q.cancel(&json!({"id":2})).unwrap(), 2);
        }
        assert!(q.decide(2, true, now).is_none());
        assert!(q.decide(1, true, now).unwrap().1.is_some());
        assert!(q.decide(3, true, now).unwrap().1.is_some());
        assert_eq!(q.id(&json!({"id":4})).unwrap(), 4);
    }

    #[tokio::test]
    async fn removing_a_call_immediately_closes_only_its_response_channel() {
        let (first, a) = tokio::sync::oneshot::channel::<u64>();
        let (last, b) = tokio::sync::oneshot::channel();
        let mut calls = BTreeMap::from([(1, Box::pin(a)), (2, Box::pin(b))]);
        assert!(!first.is_closed());
        calls.remove(&1);
        assert!(first.is_closed());
        assert!(!last.is_closed());
        last.send(22).unwrap();
        let (id, value) = completed(&mut calls).await;
        assert_eq!((id, value.unwrap()), (2, 22));
    }

    #[test]
    fn no_confirmation_for_clipped_or_bidi_parameters() {
        assert!(reviewable(&[json!("x".repeat(512))]).is_none());
        assert!(reviewable(&[json!("\u{202e}ok")]).is_none());
        assert_eq!(reviewable(&[json!("画面")]).unwrap(), r#"["画面"]"#);
    }

    #[test]
    fn repeat_denial_suppresses_duplicates_and_resets_on_new_queue() {
        let mut q = Queue::default();
        let now = Instant::now();
        let make = |id, method: &str, arg: i32| Request {
            id,
            method: method.into(),
            args: vec![json!(arg)],
            target: RequestTarget::Loader,
        };
        assert!(q.ask(make(1, "poll", 1), now).is_some());
        assert!(q.ask(make(2, "poll", 1), now).is_some());
        assert!(q.ask(make(3, "poll", 2), now).is_some());
        assert!(q.ask(make(4, "other", 1), now).is_some());
        assert!(q.ask(make(5, "poll", 1), now).is_some());

        let (denied_req, approval) = q.decide(1, false, now).unwrap();
        assert!(approval.is_none());
        assert_eq!(q.deny(&denied_req.method, &denied_req.args), vec![2, 5]);
        assert!(q.is_denied("poll", &[json!(1)]));
        assert!(q.decide(2, true, now).is_none());
        assert!(q.decide(5, true, now).is_none());
        assert!(q.ask(make(6, "poll", 1), now).is_none());

        // Different args or method remain reviewable and approvable.
        assert!(q.decide(3, true, now).unwrap().1.is_some());
        assert!(q.decide(4, true, now).unwrap().1.is_some());
        assert!(q.ask(make(7, "poll", 2), now).is_some());
        assert!(q.ask(make(8, "other", 1), now).is_some());

        // Fresh reopen (new Queue) resets denials; only then is the same request
        // reviewable again, and it still requires an explicit approval.
        let mut reopened = Queue::default();
        assert!(!reopened.is_denied("poll", &[json!(1)]));
        assert!(reopened.ask(make(1, "poll", 1), now).is_some());
    }

    #[test]
    fn repeat_denial_table_is_bounded() {
        let mut q = Queue::default();
        for i in 0..(DENIED_LIMIT + 5) {
            assert!(q.deny("poll", &[json!(i)]).is_empty());
        }
        assert_eq!(q.denied.len(), DENIED_LIMIT);
        assert!(!q.is_denied("poll", &[json!(0)]));
        assert!(!q.is_denied("poll", &[json!(4)]));
        assert!(q.is_denied("poll", &[json!(5)]));
        assert!(q.is_denied("poll", &[json!(DENIED_LIMIT + 4)]));
    }

    #[test]
    fn approval_sequence_is_shared_by_remember_once_and_replay() {
        let mut q = Queue::default();
        let now = Instant::now();

        // Saved-grant replay consumes sequence 1.
        let (seq, approval) = q.next_approval();
        assert_eq!(seq, 1);
        assert!(matches!(approval, Approval::Confirmed(1)));

        // One-shot approval consumes sequence 2.
        let one_shot = q.ask_with(req(1), now, false).unwrap();
        assert!(!one_shot.persistent);
        assert!(matches!(q.decide(1, true, now).unwrap().1, Some(Approval::Confirmed(2))));

        // Rememberable review returns a fresh deadline and persistent=true; the
        // caller reserves sequence 3 when the user clicks Always allow.
        let review = q.ask_with(req(2), now, true).unwrap();
        assert!(review.persistent);
        let (_, fresh) = q.take_remember(2, now).unwrap();
        assert_eq!(fresh, Some((review.until, true, None)));
        let (seq, approval) = q.next_approval();
        assert_eq!(seq, 3);
        assert!(matches!(approval, Approval::Confirmed(3)));
        assert!(q.take_remember(2, now).is_none());

        // Expired remember request is rejected; non-persistent review reports persistent=false.
        let expired = q.ask_with(req(3), now, true).unwrap();
        assert_eq!(q.take_remember(3, expired.until).unwrap().1, None);
        let non_persistent = q.ask_with(req(4), now, false).unwrap();
        assert_eq!(q.take_remember(4, now).unwrap().1, Some((non_persistent.until, false, None)));

        // A persistent review carries the basis captured when the sheet was
        // created; take_remember returns it for the save.
        let timed = req(5);
        let pretty = reviewable(&timed.args).unwrap();
        let review = q.ask_checked(timed, pretty, now, true, Some(42)).unwrap();
        assert_eq!(
            q.take_remember(5, now).unwrap().1,
            Some((review.until, true, Some(42)))
        );
    }

    #[test]
    fn approvals_dispatch_in_approval_order_even_when_saves_finish_out_of_order() {
        let mut a = Approvals::default();
        // Review #1 (Always allow, seq 1) is still saving; review #2 (Allow once,
        // seq 2) is already approved; review #3 (Always allow, seq 3) is saving.
        a.reserve(11, 1);
        a.start(21, 2, req(21), Approval::Confirmed(2));
        a.reserve(31, 3);
        // Nothing may overtake the pending first approval.
        assert!(a.take_ready().is_none());

        // #1 commits after #2 was approved; dispatch order is still 1, 2.
        a.complete(1, req(11), Approval::Confirmed(1));
        let (first, approval) = a.take_ready().unwrap();
        assert_eq!(first.id, 11);
        assert!(matches!(approval, Approval::Confirmed(1)));
        let (second, _) = a.take_ready().unwrap();
        assert_eq!(second.id, 21);
        // #3 was cancelled while still saving: it is skipped, never dispatched.
        a.cancel_id(31);
        assert!(a.take_ready().is_none());
        assert_eq!(a.pending_len(), 0);

        // Out-of-order save completions still respect the barrier.
        let mut b = Approvals::default();
        b.reserve(10, 1);
        b.reserve(20, 2);
        b.complete(2, req(20), Approval::Confirmed(2));
        assert!(b.take_ready().is_none());
        b.complete(1, req(10), Approval::Confirmed(1));
        assert_eq!(b.take_ready().unwrap().0.id, 10);
        assert_eq!(b.take_ready().unwrap().0.id, 20);
    }

    #[test]
    fn denying_identical_request_cancels_waiting_approvals_only() {
        let mut a = Approvals::default();
        a.reserve(1, 1);
        a.start(
            2,
            2,
            Request {
                id: 2,
                method: "set_x".into(),
                args: vec![json!(1)],
                target: RequestTarget::Loader,
            },
            Approval::Confirmed(2),
        );
        a.start(
            3,
            3,
            Request {
                id: 3,
                method: "set_y".into(),
                args: vec![json!(1)],
                target: RequestTarget::Loader,
            },
            Approval::Confirmed(3),
        );
        assert_eq!(a.cancel_matching("set_x", &[json!(1)]), vec![2]);
        a.complete(1, req(1), Approval::Confirmed(1));
        // The matching approval is gone; the unrelated one still dispatches.
        assert_eq!(a.take_ready().unwrap().0.id, 1);
        assert_eq!(a.take_ready().unwrap().0.id, 3);
    }

    #[test]
    fn save_token_revokes_on_deadline_close_generation_and_drop() {
        let now = Instant::now();
        let until = now + REVIEW;
        let view_gen = ViewGen::new();
        let (tx, rx) = mpsc::channel::<Notice>(1);
        let cancelled = Arc::new(AtomicBool::new(false));
        let token = SaveToken {
            until,
            events: tx.clone(),
            generation: view_gen.shared(),
            expected_gen: view_gen.active(),
            cancelled: Arc::clone(&cancelled),
        };
        assert!(token.is_valid_at(now));
        assert!(token.is_valid_at(until - Duration::from_nanos(1)));
        assert!(!token.is_valid_at(until));

        // Disarmed guard does not revoke; armed guard revokes on drop.
        {
            let mut guard = CancelOnDrop::new(Arc::clone(&cancelled));
            guard.disarm();
        }
        assert!(token.is_valid_at(now));
        {
            let _guard = CancelOnDrop::new(Arc::clone(&cancelled));
        }
        assert!(!token.is_valid_at(now));

        // Generation advance and ViewGen drop revoke pending tokens.
        let fresh_cancel = Arc::new(AtomicBool::new(false));
        let token2 = SaveToken {
            until,
            events: tx.clone(),
            generation: view_gen.shared(),
            expected_gen: view_gen.active(),
            cancelled: Arc::clone(&fresh_cancel),
        };
        assert!(token2.is_valid_at(now));
        view_gen.advance();
        assert!(!token2.is_valid_at(now));

        let token3 = SaveToken {
            until,
            events: tx.clone(),
            generation: view_gen.shared(),
            expected_gen: view_gen.active(),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        assert!(token3.is_valid_at(now));
        drop(view_gen);
        assert!(!token3.is_valid_at(now));

        // Closing the Notice receiver revokes even if generation and cancel flag are untouched.
        let view_gen2 = ViewGen::new();
        let token4 = SaveToken {
            until,
            events: tx,
            generation: view_gen2.shared(),
            expected_gen: view_gen2.active(),
            cancelled: Arc::new(AtomicBool::new(false)),
        };
        assert!(token4.is_valid_at(now));
        drop(rx);
        assert!(!token4.is_valid_at(now));
    }

    #[test]
    fn cleanup_outcomes_distinguish_failure_and_invalidate_grants() {
        assert!(matches!(
            cleanup_outcome(grants::RevokeOutcome::Failed),
            SaveOutcome::CleanupFailed
        ));
        assert!(matches!(
            cleanup_outcome(grants::RevokeOutcome::Removed),
            SaveOutcome::Revoked
        ));
        assert!(matches!(
            cleanup_outcome(grants::RevokeOutcome::NotFound),
            SaveOutcome::Revoked
        ));
        assert!(is_cleanup_failure(grants::RevokeOutcome::Failed));
        assert!(!is_cleanup_failure(grants::RevokeOutcome::Removed));
        assert!(!is_cleanup_failure(grants::RevokeOutcome::NotFound));

        let view_gen = ViewGen::new();
        let before = view_gen.active();
        let mut slots = Some(());
        assert!(invalidate_grants(&mut slots, &view_gen));
        assert!(slots.is_none());
        assert_eq!(view_gen.active(), before + 1);
        let after = view_gen.active();
        let mut empty: Option<()> = None;
        assert!(!invalidate_grants(&mut empty, &view_gen));
        assert_eq!(view_gen.active(), after);
    }

    #[test]
    fn runtime_bridge_gate_fails_closed_for_fixture_preview_synthetic_or_missing_session() {
        assert!(runtime_bridge_ok(true, false, false, true, false));
        assert!(!runtime_bridge_ok(false, false, false, true, false), "caller disallowed");
        assert!(!runtime_bridge_ok(true, true, false, true, false), "fixture");
        assert!(!runtime_bridge_ok(true, false, true, true, false), "collection preview");
        assert!(!runtime_bridge_ok(true, false, false, false, false), "no loader session");
        assert!(!runtime_bridge_ok(true, false, false, true, true), "syntheticOnly info");
    }

    #[test]
    fn shortcut_mutations_require_context_and_share_review_queue_gates() {
        let plugin = Plugin {
            name: "Armada Emulation".into(),
            version: Some("1.0.0".into()),
            api_version: Some(1),
            root: false,
            status: super::super::super::inventory::Status::Loaded,
            loaded_version: Some("1.0.0".into()),
        };
        let ctx = shortcuts::Context::for_view(Some(42), &plugin, false, false).unwrap();
        let op = shortcuts::parse_request(
            "add_shortcut",
            &json!({
                "name": "Super Mario World",
                "exe": "/usr/bin/flatpak",
                "launch_options": "run org.libretro.RetroArch"
            }),
        )
        .unwrap();
        let request = Request {
            id: 1,
            method: op.grant_method().to_owned(),
            args: op.canonical_args(),
            target: RequestTarget::Shortcut(op),
        };
        assert!(!can_dispatch_confirm(&request, None, None));
        assert!(can_dispatch_confirm(&request, None, Some(&ctx)));
        assert!(reviewable(&request.args).is_some());

        let mut q = Queue::default();
        let now = Instant::now();
        let review = q.ask(request, now).unwrap();
        assert_eq!(review.method, "aurora_shortcut_add");
        let (denied, approval) = q.decide(1, false, now).unwrap();
        assert!(approval.is_none());
        assert!(q.deny(&denied.method, &denied.args).is_empty());
        assert!(q.is_denied(&denied.method, &denied.args));
    }

    #[test]
    fn game_switch_fence_invalidates_stale_rpcs_subscriptions_and_ignores_language_refresh() {
        let info = json!({
            "game": {"appid": 10},
            "viewedAppId": 10,
            "runtime": {"running": true},
            "language": "schinese"
        });
        let mut fence = ContextFence::new(&info);
        let gen_a = fence.generation();
        assert_eq!(fence.subscribe(101), Some(gen_a));
        assert_eq!(fence.subscribe(102), Some(gen_a));
        assert!(fence.has_subscription(101));

        // Language caption refresh must NOT drop subscriptions or bump generation.
        assert_eq!(
            fence.apply_page_action(&json!({"action": "update", "data": {"language": "english"}})),
            None
        );
        assert_eq!(fence.generation(), gen_a);
        assert!(fence.has_subscription(101));
        assert_eq!(fence.accept_reply(gen_a, "ok-a"), Some("ok-a"));

        // Switching selected detail-page game from 10 -> 20 drops subscriptions
        // and invalidates gen_a immediately.
        let dropped = fence
            .apply_page_action(&json!({"action": "update", "data": {"viewedAppId": 20}}))
            .unwrap();
        assert_eq!(dropped, vec![101, 102]);
        let gen_b = fence.generation();
        assert!(gen_b > gen_a);
        assert!(!fence.has_subscription(101));
        assert_eq!(fence.accept_reply(gen_a, "slow-a"), None);
        assert_eq!(fence.accept_reply(gen_b, "fresh-b"), Some("fresh-b"));

        // Switching running game from 10 -> 30 and then to Idle invalidates again.
        assert_eq!(fence.subscribe(201), Some(gen_b));
        let dropped = fence
            .apply_page_action(&json!({
                "action": "update",
                "data": {"game": {"appid": 30}, "runtime": {"running": true}}
            }))
            .unwrap();
        assert_eq!(dropped, vec![201]);
        let gen_c = fence.generation();
        assert!(gen_c > gen_b);
        assert_eq!(fence.accept_reply(gen_b, "slow-b"), None);

        assert_eq!(fence.subscribe(301), Some(gen_c));
        let dropped = fence
            .apply_page_action(&json!({
                "action": "update",
                "data": {"game": null, "runtime": {"running": false}}
            }))
            .unwrap();
        assert_eq!(dropped, vec![301]);
        let gen_idle = fence.generation();
        assert!(gen_idle > gen_c);
        assert_eq!(fence.accept_reply(gen_c, "slow-c"), None);

        // Plugin close drops all remaining subscriptions and permanently rejects replies.
        assert_eq!(fence.subscribe(401), Some(gen_idle));
        assert_eq!(fence.close(), vec![401]);
        assert!(!fence.has_subscription(401));
        assert_eq!(fence.accept_reply(gen_idle, "late-after-close"), None);
        assert_eq!(fence.subscribe(402), None);
    }

    #[test]
    fn game_switch_clears_pending_reviews_and_queued_approvals_without_reusing_ids() {
        let mut q = Queue::default();
        let mut approvals = Approvals::default();
        let now = Instant::now();
        for id in 1..=3 {
            assert_eq!(q.id(&json!({"id": id})).unwrap(), id);
            q.ask(req(id), now).unwrap();
        }
        let (req1, Some(Approval::Confirmed(seq1))) = q.decide(1, true, now).unwrap() else {
            panic!("expected confirmed approval");
        };
        approvals.start(req1.id, seq1, req1, Approval::Confirmed(seq1));
        let (seq2, _) = q.next_approval();
        approvals.reserve(2, seq2);

        // Game switch clears pending reviews and cancels all queued approvals,
        // while keeping request IDs and approval sequences strictly monotonic.
        let cleared_reviews = q.clear_pending();
        assert_eq!(cleared_reviews, vec![2, 3]);
        let mut cancelled_approvals = approvals.cancel_all();
        cancelled_approvals.sort_unstable();
        assert_eq!(cancelled_approvals, vec![1, 2]);
        assert!(approvals.take_ready().is_none());
        assert_eq!(approvals.pending_len(), 0);
        assert!(q.id(&json!({"id": 3})).is_err());

        // New approval for game B dispatches cleanly after skipped slots.
        assert_eq!(q.id(&json!({"id": 4})).unwrap(), 4);
        q.ask(req(4), now).unwrap();
        let (req4, Some(Approval::Confirmed(seq3))) = q.decide(4, true, now).unwrap() else {
            panic!("expected fresh approval");
        };
        approvals.start(req4.id, seq3, req4, Approval::Confirmed(seq3));
        let (dispatched, _) = approvals.take_ready().unwrap();
        assert_eq!(dispatched.id, 4);
    }

    #[tokio::test]
    async fn slow_game_a_rpc_dropped_on_game_switch_never_reaches_game_b() {
        let mut fence = ContextFence::new(&json!({"game": {"appid": 10}, "viewedAppId": 10, "runtime": {"running": true}}));
        let gen_a = fence.generation();
        let (tx_a, rx_a) = tokio::sync::oneshot::channel::<Value>();
        let mut calls: BTreeMap<u64, Pin<Box<tokio::sync::oneshot::Receiver<Value>>>> = BTreeMap::new();
        let mut call_gens: BTreeMap<u64, u64> = BTreeMap::new();
        calls.insert(1, Box::pin(rx_a));
        call_gens.insert(1, gen_a);

        // Switching to Game B drops Game A's in-flight call immediately.
        assert!(
            fence
                .apply_page_action(&json!({"action": "update", "data": {"game": {"appid": 20}}}))
                .is_some()
        );
        calls.clear();
        call_gens.clear();
        assert!(tx_a.is_closed());
        assert_eq!(fence.accept_reply(gen_a, json!({"from": "game-a"})), None);

        // Game B issues a fresh RPC under the new generation and receives its own reply.
        let gen_b = fence.generation();
        let (tx_b, rx_b) = tokio::sync::oneshot::channel::<Value>();
        calls.insert(2, Box::pin(rx_b));
        call_gens.insert(2, gen_b);
        tx_b.send(json!({"from": "game-b"})).unwrap();
        let (seq, answer) = completed(&mut calls).await;
        let issued = call_gens.remove(&seq).unwrap();
        assert_eq!(fence.accept_reply(issued, answer.unwrap()), Some(json!({"from": "game-b"})));
    }
}
