//! Current-account email opt-out, independent from SteamNotification delivery.
//! Only an explicit current Settings visit admits an empty self read. A change
//! requires a live confirmed snapshot, complete pre-read, one SET and exact
//! independent post-read. No automatic fetch, replay, retry or external link.
mod wire;
use super::Scope;
use model::SteamId;
use net::{Connection, Packet, eresult};
use std::{
    future::Future, pin::Pin,
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, Ordering}},
    time::{Duration, Instant},
};
use tokio::sync::{oneshot, watch};

const FRESH: Duration = Duration::from_secs(60);
const CALL_LIMIT: Duration = Duration::from_secs(8);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmailOption {
    AllMarketing,
    WishlistSales,
    SeasonalPromo,
    WishlistReleases,
    CuratorConnect,
    CreatorHomeReleases,
    InLibraryEvents,
    LoyaltyAwardsReceived,
    PartnerMessages,
    YearInReview,
    WishlistDemoReleases,
    CreatorHomeDemoReleases,
    SeasonPassShip,
    RoadmapShip,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmailOptionsAvailability {
    Writable,
    Incomplete,
    /// Additional service data has no demonstrated safe preservation contract.
    /// No private row, count, identifier or value is exposed.
    AdditionalOptionsUnverified,
    NotCurrent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum EmailOptionsError {
    NotCurrent,
    Busy,
    StaleSnapshot,
    ReadUnavailable,
    /// SET was issued or its readback could not confirm the result. Never retry automatically.
    WriteUnconfirmed,
    ReadbackMismatch,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct UiOwner {
    owner: SteamId,
    epoch: u64,
    floor: u64,
}

impl UiOwner {
    fn current(state: &crate::State) -> Option<Self> {
        // Existing LaunchEpoch witness is cleared at login/offline boundaries.
        // Do not authorize against an old epoch in the same-account relogin gap.
        (state.phase == crate::state::Phase::LoggedIn && state.online()
            && state.connection_attempt.is_none() && state.steam_id != 0
            && state.launch_epoch != 0 && state.catalog_license_epoch == state.launch_epoch
            && !state.account.is_empty() && state.account != "demo"
            && !crate::offline::is_ephemeral(state.steam_id))
            .then_some(Self { owner: state.steam_id, epoch: state.launch_epoch, floor: state.connection_attempt_floor })
    }
}

fn fresh(observed: Instant, now: Instant) -> bool {
    now.checked_duration_since(observed).is_some_and(|age| age < FRESH)
}

fn visit_live(lease: &Weak<AtomicBool>) -> bool {
    lease.upgrade().is_some_and(|live| live.load(Ordering::Acquire))
}

/// Actor-minted current self readback. It cannot supply account-level values
/// to a different view or after the source age / transport authority expires.
#[derive(Clone)]
pub struct EmailOptionsSnapshot {
    scope: Scope,
    ui: UiOwner,
    observed: Instant,
    data: Arc<wire::Readback>,
    witness: Weak<()>,
    visit: Weak<AtomicBool>,
}

impl std::fmt::Debug for EmailOptionsSnapshot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmailOptionsSnapshot").field("live", &self.live_at(Instant::now())).finish_non_exhaustive()
    }
}

impl EmailOptionsSnapshot {
    fn live_at(&self, now: Instant) -> bool {
        self.witness.strong_count() != 0 && visit_live(&self.visit) && fresh(self.observed, now)
    }

    pub fn is_current(&self, state: &crate::State) -> bool {
        self.live_at(Instant::now()) && UiOwner::current(state) == Some(self.ui)
    }

    /// Deadline for a UI's already-presented, read-only history. It never
    /// renews the observation or reauthorizes a write against that history.
    pub fn presentation_deadline(&self, state: &crate::State) -> Option<Instant> {
        self.is_current(state).then(|| self.observed.checked_add(FRESH)).flatten()
    }

    /// This is the actual optional opt-out value, not an enabled flag or a
    /// guessed email delivery bit. Missing remains None.
    pub fn opted_out(&self, state: &crate::State, option: EmailOption) -> Option<bool> {
        self.is_current(state).then(|| self.data.opted_out(option)).flatten()
    }

    pub fn availability(&self, state: &crate::State) -> EmailOptionsAvailability {
        if !self.is_current(state) { return EmailOptionsAvailability::NotCurrent; }
        self.data.availability()
    }

    /// Global opt-out disables the individual email switches without changing
    /// underlying values. No inference from missing global or row data.
    pub fn effective_enabled(&self, state: &crate::State, option: EmailOption) -> Option<bool> {
        if option == EmailOption::AllMarketing { return None; }
        let all = self.opted_out(state, EmailOption::AllMarketing)?;
        let row = self.opted_out(state, option)?;
        Some(!all && !row)
    }

    /// Call only on the user's explicitly confirmed desired value in this
    /// exact visit. This is not an inversion, a cached default or a command.
    pub fn confirm_change(&self, state: &crate::State, option: EmailOption, opted_out: bool)
        -> Option<ConfirmedEmailOptionChange>
    {
        if !self.is_current(state) { return None; }
        self.data.change(option, opted_out)?;
        Some(ConfirmedEmailOptionChange { snapshot: self.clone(), option, opted_out })
    }
}

/// Private fields and no Clone; the queue's internal envelope is single-use.
pub struct ConfirmedEmailOptionChange {
    snapshot: EmailOptionsSnapshot,
    option: EmailOption,
    opted_out: bool,
}
impl ConfirmedEmailOptionChange {
    pub(crate) fn is_current(&self, state: &crate::State) -> bool { self.snapshot.is_current(state) }
}

#[derive(Clone, Debug)]
pub enum EmailOptionsState {
    Loading,
    Ready(EmailOptionsSnapshot),
    Applying,
    Unavailable(EmailOptionsError),
}

pub type EmailOptionsResult = Result<EmailOptionsSnapshot, EmailOptionsError>;

/// Keep only while the currently visible settings visit owns this read.
/// Drop on leaving, cover, identity change or cancellation; never retain it
/// in a global cache. A copied snapshot cannot keep a visit alive.
pub struct EmailOptionsWatch {
    receiver: watch::Receiver<EmailOptionsState>,
    lease: Arc<AtomicBool>,
    ui: UiOwner,
}

impl Drop for EmailOptionsWatch {
    fn drop(&mut self) { self.lease.store(false, Ordering::Release); }
}

impl EmailOptionsWatch {
    pub fn state(&self, state: &crate::State) -> EmailOptionsState {
        if UiOwner::current(state) != Some(self.ui) {
            self.lease.store(false, Ordering::Release);
            return EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent);
        }
        if !self.lease.load(Ordering::Acquire) {
            return EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent);
        }
        let state = self.receiver.borrow().clone();
        match &state {
            EmailOptionsState::Ready(snapshot) if !snapshot.live_at(Instant::now()) =>
                EmailOptionsState::Unavailable(EmailOptionsError::StaleSnapshot),
            EmailOptionsState::Loading | EmailOptionsState::Applying if self.receiver.has_changed().is_err() =>
                EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent),
            _ => state,
        }
    }

    pub async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        self.receiver.changed().await
    }
}

#[derive(Clone)]
pub(super) struct View {
    sender: watch::Sender<EmailOptionsState>,
    lease: Weak<AtomicBool>,
    ui: UiOwner,
}

impl View {
    fn observing(&self) -> bool { visit_live(&self.lease) && !self.sender.is_closed() }
    fn publish(&self, state: EmailOptionsState) { self.sender.send_replace(state); }
}

#[derive(Clone)]
pub(super) struct Reply(Arc<Mutex<Option<oneshot::Sender<EmailOptionsResult>>>>);

impl Reply {
    fn new() -> (Self, oneshot::Receiver<EmailOptionsResult>) {
        let (tx, rx) = oneshot::channel();
        (Self(Arc::new(Mutex::new(Some(tx)))), rx)
    }
    fn observing(&self) -> bool {
        self.0.try_lock().ok().is_some_and(|tx| tx.as_ref().is_some_and(|tx| !tx.is_closed()))
    }
    fn deliver(&self, outcome: EmailOptionsResult) -> bool {
        self.0.try_lock().ok().and_then(|mut slot| slot.take()).is_some_and(|tx| tx.send(outcome).is_ok())
    }
    fn finish(&self, result: EmailOptionsResult) { let _ = self.deliver(result); }
}

pub(super) enum Intent {
    Watch(View),
    Set { confirmed: ConfirmedEmailOptionChange, reply: Reply },
}

pub(super) fn watch(state: &crate::State) -> Option<(Intent, EmailOptionsWatch)> {
    let ui = UiOwner::current(state)?;
    let lease = Arc::new(AtomicBool::new(true));
    let (sender, receiver) = watch::channel(EmailOptionsState::Loading);
    let view = View { sender, lease: Arc::downgrade(&lease), ui };
    Some((Intent::Watch(view), EmailOptionsWatch { receiver, lease, ui }))
}

pub(super) fn set(confirmed: ConfirmedEmailOptionChange) -> (Intent, oneshot::Receiver<EmailOptionsResult>) {
    let (reply, rx) = Reply::new();
    (Intent::Set { confirmed, reply }, rx)
}

pub(super) fn reject(intent: Intent, reason: EmailOptionsError) {
    match intent {
        Intent::Watch(view) => view.publish(EmailOptionsState::Unavailable(reason)),
        Intent::Set { reply, .. } => reply.finish(Err(reason)),
    }
}

#[derive(Clone)]
pub(super) struct Observed {
    since: Instant,
    data: wire::Readback,
}

fn accepts_reply(scope: Scope, packet: &Packet, method: &str) -> bool {
    packet.emsg == net::emsg::SERVICE_METHOD_RESPONSE
        && packet.header.eresult == Some(eresult::OK)
        && scope.accepts_sender(packet)
        && packet.header.target_job_name.as_deref().is_none_or(|name| name == method)
}

async fn read(conn: &Connection, scope: Scope, permit: impl Fn() -> bool)
    -> Result<Observed, EmailOptionsError>
{
    use EmailOptionsError::{NotCurrent, ReadUnavailable};
    if !scope.uses(conn) || !permit() { return Err(NotCurrent); }
    let since = Instant::now();
    let result = tokio::time::timeout(CALL_LIMIT, conn.call_packet(wire::GET, &wire::GetRequest {}))
        .await.map_err(|_| ReadUnavailable)?.map_err(|_| ReadUnavailable)?;
    if !scope.uses(conn) || !permit() { return Err(NotCurrent); }
    if !accepts_reply(scope, &result, wire::GET) { return Err(ReadUnavailable); }
    let data = wire::decode(&result.body).ok_or(ReadUnavailable)?;
    Ok(Observed { since, data })
}

async fn change(conn: &Connection, scope: Scope, before: Arc<wire::Readback>,
    observed: Instant, option: EmailOption, opted_out: bool, issued: &AtomicBool, permit: impl Fn() -> bool)
    -> Result<Observed, EmailOptionsError>
{
    use EmailOptionsError::{NotCurrent, ReadbackMismatch, StaleSnapshot, WriteUnconfirmed};
    let preflight = read(conn, scope, &permit).await?;
    let desired = match_preflight(&before, &preflight.data, observed, Instant::now(), option, opted_out)
        .ok_or(StaleSnapshot)?;
    // No async wait, deferred send or lock acquisition between this guard and
    // the ordinary existing call_packet future's first poll. View/transport
    // invalidation before this point prevents issuing SET; an already issued
    // server operation cannot be undone.
    if !scope.uses(conn) || !permit() { return Err(NotCurrent); }
    // Mark the issue boundary before first polling the service call; any later
    // cancellation cannot truthfully claim that the server did not apply it.
    issued.store(true, Ordering::Release);
    let packet = tokio::time::timeout(CALL_LIMIT, conn.call_packet(wire::SET, &desired))
        .await.map_err(|_| WriteUnconfirmed)?.map_err(|_| WriteUnconfirmed)?;
    if !scope.uses(conn) || !permit() { return Err(WriteUnconfirmed); }
    if !accepts_reply(scope, &packet, wire::SET) || !wire::empty_ack(&packet.body) {
        return Err(WriteUnconfirmed);
    }
    // Same issued action's fresh independent readback, never a UI echo.
    let actual = read(conn, scope, &permit).await.map_err(|_| WriteUnconfirmed)?;
    if !actual.data.confirms(&desired) { return Err(ReadbackMismatch); }
    Ok(actual)
}

fn match_preflight(before: &wire::Readback, current: &wire::Readback,
    observed: Instant, now: Instant, option: EmailOption, opted_out: bool) -> Option<wire::Flags>
{
    if !fresh(observed, now) || before != current { return None; }
    current.change(option, opted_out)
}

type Job = Pin<Box<dyn Future<Output = Result<Observed, EmailOptionsError>> + Send>>;

struct Flight {
    scope: Scope,
    job: Job,
    live: Arc<AtomicBool>,
    issued: Arc<AtomicBool>,
    reply: Option<Reply>,
}
impl Flight {
    fn permit(live: &AtomicBool, view: &View, reply: Option<&Reply>) -> bool {
        live.load(Ordering::Acquire) && view.observing() && reply.is_none_or(Reply::observing)
    }
    fn retirement_error(&self, reason: EmailOptionsError) -> EmailOptionsError {
        if self.issued.load(Ordering::Acquire) { EmailOptionsError::WriteUnconfirmed } else { reason }
    }
}

type ReadJob = Box<dyn FnOnce(Arc<AtomicBool>, View) -> Job + Send>;

struct PendingWatch {
    scope: Scope,
    view: View,
    read: ReadJob,
}

pub(super) enum Next {
    Finished(Result<Observed, EmailOptionsError>),
    ViewClosed,
}

#[derive(Default)]
pub(super) struct Gate {
    scope: Option<Scope>,
    view: Option<View>,
    current: Option<(Arc<()>, EmailOptionsSnapshot)>,
    flight: Option<Flight>,
    pending_watch: Option<PendingWatch>,
}

impl Gate {
    fn invalidate(&mut self, reason: EmailOptionsError) {
        let reason=self.flight.as_ref().map_or(reason,|f|f.retirement_error(reason));
        self.scope = None;
        self.current = None;
        if let Some(flight) = &self.flight {
            flight.live.store(false, Ordering::Release);
            if let Some(reply) = &flight.reply { reply.finish(Err(flight.retirement_error(reason))); }
        }
        if let Some(view) = self.view.take() {
            view.publish(EmailOptionsState::Unavailable(reason));
        }
    }

    // Real transport retirement drops the old operation; a view closure
    // invalidates immediately but drains the already-issued same-CM call.
    pub(super) fn retire(&mut self) {
        self.invalidate(EmailOptionsError::NotCurrent);
        self.flight = None;
        if let Some(pending) = self.pending_watch.take() {
            pending.view.publish(EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent));
        }
    }

    fn current_snapshot(&self, offered: &EmailOptionsSnapshot, scope: Scope, now: Instant) -> bool {
        let Some((token, actual)) = &self.current else { return false };
        offered.scope == scope && actual.scope == scope && offered.live_at(now)
            && actual.live_at(now) && offered.ui == actual.ui
            && Weak::ptr_eq(&offered.witness, &Arc::downgrade(token))
            && Weak::ptr_eq(&offered.visit, &actual.visit)
    }

    pub(super) fn submit(&mut self, intent: Intent, live: Option<Scope>, conn: &Connection) {
        use EmailOptionsError::{NotCurrent, StaleSnapshot};
        let Some(scope) = live.filter(|s| s.uses(conn) && !crate::offline::is_ephemeral(s.owner))
        else { self.retire(); reject(intent, NotCurrent); return };
        match intent {
            Intent::Watch(view) => {
                let conn = conn.clone();
                self.submit_watch(PendingWatch { scope, view, read: Box::new(move |permit, view| {
                    Box::pin(async move {
                        read(&conn, scope, || Flight::permit(&permit, &view, None)).await
                    })
                }) });
            }
            Intent::Set { confirmed, reply } => {
                self.retire_other_scope(scope);
                if self.flight.is_some() { reply.finish(Err(EmailOptionsError::Busy)); return; }
                let Some(view) = self.view.as_ref().filter(|v| v.observing()).cloned()
                else { reply.finish(Err(NotCurrent)); return; };
                if !reply.observing() || self.scope != Some(scope) {
                    reply.finish(Err(NotCurrent)); return;
                }
                let snapshot = confirmed.snapshot;
                if !self.current_snapshot(&snapshot, scope, Instant::now())
                    || snapshot.data.change(confirmed.option, confirmed.opted_out).is_none() {
                    reply.finish(Err(StaleSnapshot)); return;
                }
                let before = snapshot.data;
                let observed = snapshot.observed;
                let option = confirmed.option;
                let opted_out = confirmed.opted_out;
                self.current = None;
                view.publish(EmailOptionsState::Applying);
                let live = Arc::new(AtomicBool::new(true));
                let permit = live.clone();
                let pending = reply.clone();
                let issued = Arc::new(AtomicBool::new(false));
                let issue = issued.clone();
                let conn = conn.clone();
                let job = Box::pin(async move {
                    change(&conn, scope, before, observed, option, opted_out, &issue,
                        || Flight::permit(&permit, &view, Some(&pending))).await
                });
                self.flight = Some(Flight { scope, job, live, issued, reply: Some(reply) });
            }
        }
    }

    // An old view may close before its last transport operation has drained.
    // Keep that operation and at most one queued read on the same connection.
    // Neither is valid on a different authenticated connection.
    fn retire_other_scope(&mut self, scope: Scope) {
        if self.scope.is_some_and(|current| current != scope)
            || self.flight.as_ref().is_some_and(|flight| flight.scope != scope)
            || self.pending_watch.as_ref().is_some_and(|pending| pending.scope != scope)
        {
            self.retire();
        }
    }

    fn submit_watch(&mut self, pending: PendingWatch) {
        use EmailOptionsError::{Busy, NotCurrent};
        self.retire_other_scope(pending.scope);
        if !pending.scope.belongs(pending.view.ui.owner, pending.view.ui.epoch)
            || !pending.view.observing() {
            pending.view.publish(EmailOptionsState::Unavailable(NotCurrent));
            return;
        }
        if let Some(flight) = &self.flight {
            if flight.scope != pending.scope || self.view.as_ref().is_some_and(View::observing)
                || self.pending_watch.as_ref().is_some_and(|request| request.view.observing()) {
                pending.view.publish(EmailOptionsState::Unavailable(Busy));
                return;
            }
            // Revoke the old visit now; keep only its single draining flight.
            // This slot carries a new explicitly observed GET, never a SET ticket.
            self.invalidate(NotCurrent);
            self.pending_watch = Some(pending);
        } else {
            self.start_watch(pending);
        }
    }

    fn start_watch(&mut self, pending: PendingWatch) {
        let PendingWatch { scope, view, read } = pending;
        self.invalidate(EmailOptionsError::NotCurrent);
        self.scope = Some(scope);
        self.view = Some(view.clone());
        let live = Arc::new(AtomicBool::new(true));
        let job = read(live.clone(), view);
        self.flight = Some(Flight {
            scope, job, live, issued: Arc::new(AtomicBool::new(false)), reply: None,
        });
    }

    pub(super) async fn next(&mut self) -> Next {
        let view = self.view.as_ref().map(|view| view.sender.clone());
        match (self.flight.as_mut(), view) {
            (Some(flight), Some(view)) => tokio::select! {
                biased;
                _ = view.closed() => Next::ViewClosed,
                result = &mut flight.job => Next::Finished(result),
            },
            (Some(flight), None) => Next::Finished(flight.job.as_mut().await),
            (None, Some(view)) => { view.closed().await; Next::ViewClosed },
            (None, None) => std::future::pending().await,
        }
    }

    pub(super) fn complete(&mut self, next: Next, live: Option<Scope>) {
        self.complete_flight(next, live);
        if self.flight.is_none() && let Some(pending) = self.pending_watch.take() {
            if live == Some(pending.scope) && pending.view.observing() {
                self.start_watch(pending);
            } else {
                pending.view.publish(EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent));
            }
        }
    }

    fn complete_flight(&mut self, next: Next, live: Option<Scope>) {
        use EmailOptionsError::{NotCurrent, StaleSnapshot};
        let Next::Finished(result) = next else {
            let reason=self.flight.as_ref().map_or(NotCurrent,|f|f.retirement_error(NotCurrent));
            self.invalidate(reason); return;
        };
        let Some(flight) = self.flight.take() else { return };
        let Some(scope) = live.filter(|scope| self.scope == Some(*scope) && flight.scope == *scope) else {
            if let Some(reply) = &flight.reply { reply.finish(Err(flight.retirement_error(NotCurrent))); }
            self.invalidate(flight.retirement_error(NotCurrent)); return;
        };
        let Some(view) = self.view.as_ref().filter(|view| Flight::permit(&flight.live, view, flight.reply.as_ref())).cloned()
        else {
            if let Some(reply) = &flight.reply { reply.finish(Err(flight.retirement_error(NotCurrent))); }
            self.invalidate(flight.retirement_error(NotCurrent)); return;
        };
        let result = result.and_then(|observed| {
            if !fresh(observed.since, Instant::now()) { return Err(StaleSnapshot); }
            let token = Arc::new(());
            let snapshot = EmailOptionsSnapshot { scope, ui: view.ui, observed: observed.since,
                data: Arc::new(observed.data), witness: Arc::downgrade(&token), visit: view.lease.clone() };
            Ok((token, snapshot))
        });
        match result {
            Ok((token, snapshot)) => {
                let retirement=flight.retirement_error(NotCurrent);
                if flight.reply.is_some_and(|reply| !reply.deliver(Ok(snapshot.clone()))) || !view.observing() {
                    self.invalidate(retirement);
                    return;
                }
                self.current = Some((token, snapshot.clone()));
                view.publish(EmailOptionsState::Ready(snapshot));
            }
            Err(reason) => {
                if let Some(reply) = flight.reply { reply.finish(Err(reason)); }
                self.invalidate(reason);
            }
        }
    }
}

impl Drop for Gate { fn drop(&mut self) { self.retire(); } }

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    fn state() -> crate::State {
        let mut state = crate::State::default();
        state.apply(&crate::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&crate::Event::LaunchEpoch { owner: 7, epoch: 9 });
        state.apply(&crate::Event::Link(crate::Link::Online));
        state
    }

    pub(in crate::session::notifications) fn fixture() -> (Gate, EmailOptionsWatch, crate::State, Scope) {
        let state=state();
        let (Intent::Watch(view), watch) = watch(&state).unwrap() else { panic!("watch") };
        let scope=Scope::new(7,9,2,true).unwrap();
        let flight=Flight { scope, job:Box::pin(std::future::pending()), live:Arc::new(AtomicBool::new(true)), issued:Arc::new(AtomicBool::new(false)), reply:None };
        let mut gate = Gate::default();
        gate.scope = Some(scope);
        gate.view = Some(view);
        gate.flight = Some(flight);
        gate.complete(Next::Finished(Ok(Observed { since:Instant::now(),data:wire::fixture() })),Some(scope));
        (gate,watch,state,scope)
    }

    #[test]
    fn w52_email_visit_readonly_retires_on_drop_identity_epoch_and_ttl() {
        let (mut gate,watch,mut state,scope)=fixture();
        let EmailOptionsState::Ready(snapshot)=watch.state(&state) else { panic!("readback") };
        assert_eq!(snapshot.availability(&state),EmailOptionsAvailability::Writable);
        assert_eq!(snapshot.opted_out(&state,EmailOption::WishlistSales),Some(false));
        assert!(snapshot.confirm_change(&state,EmailOption::WishlistSales,true).is_some());
        let future=snapshot.observed+FRESH;
        assert!(!snapshot.live_at(future));
        assert!(!fresh(future,snapshot.observed));
        assert!(!gate.current_snapshot(&snapshot,Scope::new(7,9,3,true).unwrap(),Instant::now()));
        assert!(!gate.current_snapshot(&snapshot,Scope::new(8,9,2,true).unwrap(),Instant::now()));
        assert!(!gate.current_snapshot(&snapshot,Scope::new(7,10,2,true).unwrap(),Instant::now()));
        assert!(gate.current_snapshot(&snapshot,scope,Instant::now()));
        state.apply(&crate::Event::LoggedIn { steam_id:7,account:"fixture".into() });
        assert!(matches!(watch.state(&state),EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent)));
        state.apply(&crate::Event::LaunchEpoch { owner:7,epoch:10 });
        state.apply(&crate::Event::Link(crate::Link::Online));
        assert!(!snapshot.is_current(&state));
        drop(watch);
        gate.complete(Next::ViewClosed,Some(scope));
        assert!(!snapshot.live_at(Instant::now()));
    }

    #[test]
    fn w52_m26l_email_sparse_global_opt_out_never_mints_a_row_or_a_fresh_deadline() {
        let (mut gate, watch, state, scope) = fixture();
        let EmailOptionsState::Ready(prior) = watch.state(&state) else { panic!("initial readback") };
        assert_eq!(prior.presentation_deadline(&state), prior.observed.checked_add(FRESH));
        let sparse = wire::decode(&[0x10, 1, 0xa8, 1, 1]).unwrap(); // Only global opt-out and self.
        gate.flight = Some(Flight { scope, job: Box::pin(std::future::pending()), live: Arc::new(AtomicBool::new(true)),
            issued: Arc::new(AtomicBool::new(false)), reply: None });
        gate.complete(Next::Finished(Ok(Observed { since: Instant::now(), data: sparse })), Some(scope));
        let EmailOptionsState::Ready(next) = watch.state(&state) else { panic!("sparse but valid readback") };
        assert_eq!(prior.presentation_deadline(&state), None);
        assert_eq!(next.opted_out(&state, EmailOption::AllMarketing), Some(true));
        assert_eq!(next.effective_enabled(&state, EmailOption::WishlistSales), None);
        assert!(next.confirm_change(&state, EmailOption::WishlistSales, true).is_none());
        gate.retire();
        assert_eq!(next.presentation_deadline(&state), None);
    }

    #[test]
    fn w52_email_preflight_requires_full_same_snapshot_age_and_exact_requested_value() {
        let before=wire::fixture();
        let now=Instant::now();
        let desired=match_preflight(&before,&before,now,now,EmailOption::WishlistSales,true).unwrap();
        assert!(!before.confirms(&desired));
        assert!(match_preflight(&before,&before,now,now+FRESH,EmailOption::WishlistSales,true).is_none());
        let sparse=wire::decode(&[0x10,0,0xa8,1,1]).unwrap();
        assert!(match_preflight(&before,&sparse,now,now,EmailOption::WishlistSales,true).is_none());
        assert!(match_preflight(&sparse,&sparse,now,now,EmailOption::WishlistSales,true).is_none());
        assert!(match_preflight(&before,&before,now,now,EmailOption::WishlistSales,false).is_none());
    }

    #[test]
    fn w52_email_completion_rejects_retired_transport_dropped_reply_and_mismatch() {
        let (mut gate,watch,state,scope)=fixture();
        let EmailOptionsState::Ready(old)=watch.state(&state) else { panic!("snapshot") };
        let (reply,rx)=Reply::new();
        gate.current=None;
        gate.flight=Some(Flight{scope,job:Box::pin(std::future::pending()),live:Arc::new(AtomicBool::new(true)),issued:Arc::new(AtomicBool::new(false)),reply:Some(reply)});
        gate.complete(Next::Finished(Err(EmailOptionsError::ReadbackMismatch)),Some(scope));
        assert!(matches!(rx.blocking_recv(),Ok(Err(EmailOptionsError::ReadbackMismatch))));
        assert!(matches!(watch.state(&state),EmailOptionsState::Unavailable(EmailOptionsError::ReadbackMismatch)));
        assert!(!old.is_current(&state));
        let (mut gate,watch,state,scope)=fixture();
        let (reply,rx)=Reply::new();
        drop(rx);
        gate.current=None;
        gate.flight=Some(Flight{scope,job:Box::pin(std::future::pending()),live:Arc::new(AtomicBool::new(true)),issued:Arc::new(AtomicBool::new(false)),reply:Some(reply)});
        gate.complete(Next::Finished(Ok(Observed{since:Instant::now(),data:wire::fixture()})),Some(scope));
        assert!(gate.current.is_none());
        assert!(matches!(watch.state(&state),EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent)));
        let (mut gate,watch,state,scope)=fixture();
        gate.flight=Some(Flight{scope,job:Box::pin(std::future::pending()),live:Arc::new(AtomicBool::new(true)),issued:Arc::new(AtomicBool::new(false)),reply:None});
        gate.complete(Next::Finished(Ok(Observed{since:Instant::now(),data:wire::fixture()})),Scope::new(7,9,3,true));
        assert!(gate.current.is_none());
        assert!(matches!(watch.state(&state),EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent)));
    }

    #[test]
    fn w52_email_revoke_before_issue_vs_after_issue_never_claims_rollback() {
        for issued in [false,true] {
            let (mut gate,watch,state,scope)=fixture();
            let (reply,rx)=Reply::new();
            gate.current=None;
            gate.flight=Some(Flight{scope,job:Box::pin(std::future::pending()),live:Arc::new(AtomicBool::new(true)),issued:Arc::new(AtomicBool::new(issued)),reply:Some(reply)});
            gate.complete(Next::ViewClosed,Some(scope));
            let reason=if issued {EmailOptionsError::WriteUnconfirmed}else{EmailOptionsError::NotCurrent};
            assert!(matches!(rx.blocking_recv(),Ok(Err(actual)) if actual==reason));
            assert!(matches!(watch.state(&state),EmailOptionsState::Unavailable(actual) if actual==reason));
            assert!(gate.flight.is_some(),"same-CM issue drains before reentry");
            gate.retire();
        }
    }

    #[tokio::test]
    async fn w53_email_explicit_reopen_drains_then_issues_one_fresh_get() {
        use std::sync::atomic::AtomicUsize;
        for issued_set in [false, true] {
            for disposition in ["stay", "exit", "rekey"] {
                let (mut gate, old_watch, state, scope) = fixture();
                let (reply, old_reply) = Reply::new();
                let (finish, drain) = oneshot::channel::<Observed>();
                gate.flight = Some(Flight {
                    scope,
                    job: Box::pin(async move { drain.await.map_err(|_| EmailOptionsError::ReadUnavailable) }),
                    live: Arc::new(AtomicBool::new(true)),
                    issued: Arc::new(AtomicBool::new(issued_set)),
                    reply: issued_set.then_some(reply),
                });
                drop(old_watch);
                // Exercise both actor interleavings: receiving the new Watch
                // either before or after the closure event has invalidated A.
                if !issued_set {
                    let closed = gate.next().await;
                    assert!(matches!(closed, Next::ViewClosed));
                    gate.complete(closed, Some(scope));
                }
                let calls = Arc::new(AtomicUsize::new(0));
                let mock_get = |calls: Arc<AtomicUsize>| -> ReadJob {
                    Box::new(move |permit, view| Box::pin(async move {
                        assert!(Flight::permit(&permit, &view, None));
                        calls.fetch_add(1, Ordering::Relaxed);
                        Ok(Observed { since: Instant::now(), data: wire::fixture() })
                    }))
                };
                let open = |gate: &mut Gate| {
                    let (Intent::Watch(view), watch) = watch(&state).unwrap() else { unreachable!() };
                    gate.submit_watch(PendingWatch { scope, view, read: mock_get(calls.clone()) });
                    watch
                };
                let new_watch = open(&mut gate);
                assert!(matches!(new_watch.state(&state), EmailOptionsState::Loading));
                let duplicate = open(&mut gate);
                assert!(matches!(duplicate.state(&state), EmailOptionsState::Unavailable(EmailOptionsError::Busy)));
                assert_eq!(calls.load(Ordering::Relaxed), 0);
                let new_watch = if disposition == "exit" { drop(new_watch); None } else { Some(new_watch) };
                assert!(finish.send(Observed { since: Instant::now(), data: wire::fixture() }).is_ok());
                let finished = gate.next().await;
                let new_scope = if disposition == "rekey" { Scope::new(7,9,3,true) } else { Some(scope) };
                gate.complete(finished, new_scope);
                assert!(gate.current.is_none(), "old completion did not publish to the new visit");
                if issued_set {
                    assert!(matches!(old_reply.await, Ok(Err(EmailOptionsError::WriteUnconfirmed))));
                }
                if disposition == "stay" {
                    let new_watch = new_watch.unwrap();
                    assert!(matches!(new_watch.state(&state), EmailOptionsState::Loading));
                    assert!(gate.flight.as_ref().is_some_and(|flight| flight.reply.is_none() && !flight.issued.load(Ordering::Relaxed)));
                    let finished = gate.next().await;
                    gate.complete(finished, Some(scope));
                    assert!(matches!(new_watch.state(&state), EmailOptionsState::Ready(_)));
                    assert_eq!(calls.load(Ordering::Relaxed), 1);
                } else {
                    assert_eq!(calls.load(Ordering::Relaxed), 0);
                }
                assert!(gate.flight.is_none() && gate.pending_watch.is_none());
            }
        }
    }

    #[test]
    fn w53_email_new_session_retires_view_closed_draining_flight() {
        for issued in [false, true] {
            let (mut gate, old_watch, mut state, scope) = fixture();
            let EmailOptionsState::Ready(old) = old_watch.state(&state) else { panic!("old snapshot") };
            let (reply, rx) = Reply::new();
            let live = Arc::new(AtomicBool::new(true));
            gate.current = None;
            gate.flight = Some(Flight { scope, job: Box::pin(std::future::pending()),
                live: live.clone(), issued: Arc::new(AtomicBool::new(issued)), reply: Some(reply) });
            gate.complete(Next::ViewClosed, Some(scope));
            let reason = if issued { EmailOptionsError::WriteUnconfirmed } else { EmailOptionsError::NotCurrent };
            assert!(matches!(rx.blocking_recv(), Ok(Err(actual)) if actual == reason));
            assert!(matches!(old_watch.state(&state), EmailOptionsState::Unavailable(actual) if actual == reason));
            assert!(gate.scope.is_none() && gate.flight.as_ref().is_some_and(|f| f.scope == scope));
            assert!(!live.load(Ordering::Acquire) && !old.is_current(&state));

            // The same authenticated transport must still drain; no second
            // read, write, or retry is started while this flight is pending.
            let (Intent::Watch(same_view), same_watch) = watch(&state).unwrap() else { panic!("watch") };
            gate.submit_watch(PendingWatch {
                scope, view: same_view, read: Box::new(|_, _| panic!("same-scope flight must drain")),
            });
            assert!(matches!(same_watch.state(&state), EmailOptionsState::Loading));
            assert!(gate.pending_watch.is_some());
            let (Intent::Watch(duplicate), busy) = watch(&state).unwrap() else { panic!("watch") };
            gate.submit_watch(PendingWatch {
                scope, view: duplicate, read: Box::new(|_, _| panic!("duplicate read started")),
            });
            assert!(matches!(busy.state(&state), EmailOptionsState::Unavailable(EmailOptionsError::Busy)));

            // A new login and transport may start its own Watch immediately.
            state.apply(&crate::Event::LoggedIn { steam_id: 7, account: "fixture".into() });
            state.apply(&crate::Event::LaunchEpoch { owner: 7, epoch: 10 });
            state.apply(&crate::Event::Link(crate::Link::Online));
            let next_scope = Scope::new(7, 10, 3, true).unwrap();
            let (Intent::Watch(new_view), new_watch) = watch(&state).unwrap() else { panic!("new watch") };
            let started = Arc::new(AtomicBool::new(false));
            let observed = started.clone();
            gate.submit_watch(PendingWatch {
                scope: next_scope,
                view: new_view,
                read: Box::new(move |permit, _| {
                    observed.store(true, Ordering::Release);
                    assert!(permit.load(Ordering::Acquire));
                    Box::pin(std::future::pending())
                }),
            });
            assert!(started.load(Ordering::Acquire) && gate.scope == Some(next_scope));
            assert!(gate.pending_watch.is_none());
            assert!(matches!(same_watch.state(&state), EmailOptionsState::Unavailable(EmailOptionsError::NotCurrent)));
            assert!(gate.flight.as_ref().is_some_and(|f| f.scope == next_scope && f.reply.is_none()));
            assert!(matches!(new_watch.state(&state), EmailOptionsState::Loading));
            // Real completion consumes only the new flight's synthetic readback.
            gate.complete(Next::Finished(Ok(Observed { since: Instant::now(), data: wire::fixture() })), Some(next_scope));
            let EmailOptionsState::Ready(new) = new_watch.state(&state) else { panic!("new readback") };
            assert!(new.is_current(&state) && !old.is_current(&state));
            assert_eq!(new.scope, next_scope);
            assert!(gate.flight.is_none());
        }
    }

    pub(in crate::session::notifications) fn pending_job(ready:bool)->Gate {
        let mut gate=Gate::default();
        let job:Job=if ready { Box::pin(async { Err(EmailOptionsError::ReadUnavailable) }) }
            else { Box::pin(std::future::pending()) };
        gate.flight=Some(Flight{scope:Scope::new(7,9,2,true).unwrap(),job,live:Arc::new(AtomicBool::new(true)),issued:Arc::new(AtomicBool::new(false)),reply:None});
        gate
    }

    #[tokio::test]
    async fn m46v_email_failed_read_and_ambiguous_write_require_explicit_recovery() {
        use prost::Message;
        use std::sync::atomic::AtomicUsize;

        let state = state();
        let scope = Scope::new(7, 9, 2, true).unwrap();
        let option = EmailOption::WishlistSales;
        let failure = EmailOptionsError::WriteUnconfirmed;
        let before = wire::fixture();
        let desired = before.change(option, true).unwrap();
        let mut bytes = desired.encode_to_vec();
        bytes.extend_from_slice(&[0xa8, 1, 1]); // Independent self readback.
        let applied = wire::decode(&bytes).unwrap();

        for actually_applied in [false, true] {
            let mut gate = Gate::default();
            let reads = Arc::new(AtomicUsize::new(0));
            let open = |gate: &mut Gate, result: Result<wire::Readback, EmailOptionsError>| {
                let (Intent::Watch(view), watch) = watch(&state).unwrap() else { unreachable!() };
                let reads = reads.clone();
                gate.submit_watch(PendingWatch {
                    scope, view,
                    read: Box::new(move |permit, view| Box::pin(async move {
                        assert!(Flight::permit(&permit, &view, None));
                        reads.fetch_add(1, Ordering::Relaxed);
                        result.map(|data| Observed { since: Instant::now(), data })
                    })),
                });
                watch
            };

            let failed = open(&mut gate, Err(EmailOptionsError::ReadUnavailable));
            assert!(matches!(failed.state(&state), EmailOptionsState::Loading));
            let next = gate.next().await;
            gate.complete(next, Some(scope));
            assert!(matches!(failed.state(&state),
                EmailOptionsState::Unavailable(EmailOptionsError::ReadUnavailable)));
            assert!(gate.current.is_none() && gate.flight.is_none() && gate.pending_watch.is_none());
            assert_eq!(reads.load(Ordering::Relaxed), 1);
            drop(failed);

            // Explicit read after the failed GET admits a new confirmation.
            let watch = open(&mut gate, Ok(before.clone()));
            assert!(matches!(watch.state(&state), EmailOptionsState::Loading));
            let next = gate.next().await;
            gate.complete(next, Some(scope));
            let EmailOptionsState::Ready(prior) = watch.state(&state) else { panic!("fresh preference") };
            assert_eq!(prior.opted_out(&state, option), Some(false));
            let confirm = prior.confirm_change(&state, option, true).unwrap();
            let (Intent::Set { confirmed, reply }, response) = set(confirm) else { unreachable!() };
            let planned = match_preflight(&confirmed.snapshot.data, &before, confirmed.snapshot.observed,
                Instant::now(), confirmed.option, confirmed.opted_out).unwrap();
            assert!(applied.confirms(&planned) && !before.confirms(&planned));

            // Replace only the I/O with an already-issued, unconfirmed result;
            // continue through the production actor and receipt mailbox.
            gate.current = None;
            gate.view.as_ref().unwrap().publish(EmailOptionsState::Applying);
            gate.flight = Some(Flight {
                scope, job: Box::pin(std::future::ready(Err(failure))),
                live: Arc::new(AtomicBool::new(true)), issued: Arc::new(AtomicBool::new(true)),
                reply: Some(reply),
            });
            assert!(matches!(watch.state(&state), EmailOptionsState::Applying));
            let next = gate.next().await;
            gate.complete(next, Some(scope));
            assert!(matches!(response.await, Ok(Err(error)) if error == failure));
            assert!(matches!(watch.state(&state), EmailOptionsState::Unavailable(error) if error == failure));
            assert!(prior.confirm_change(&state, option, true).is_none());
            assert!(gate.current.is_none() && gate.flight.is_none() && gate.pending_watch.is_none());
            assert_eq!(reads.load(Ordering::Relaxed), 2, "no automatic retry or implicit read");
            drop(watch);

            let recovered = open(&mut gate, Ok(if actually_applied { applied.clone() } else { before.clone() }));
            assert!(matches!(recovered.state(&state), EmailOptionsState::Loading));
            let next = gate.next().await;
            gate.complete(next, Some(scope));
            let EmailOptionsState::Ready(actual) = recovered.state(&state) else { panic!("explicit recovery") };
            assert_eq!(actual.opted_out(&state, option), Some(actually_applied));
            // A user can reconfirm the same intention only when it is still
            // a change. Retry itself never creates that approval or a SET.
            assert_eq!(actual.confirm_change(&state, option, true).is_some(), !actually_applied);
            assert!(!gate.current_snapshot(&prior, scope, Instant::now()));
            assert!(gate.flight.is_none() && gate.pending_watch.is_none());
            assert_eq!(reads.load(Ordering::Relaxed), 3);
        }
    }


    #[test]
    fn w52_email_packet_rejects_wrong_sender_result_method_and_service() {
        use proto::CMsgProtoBufHeader;
        let scope=Scope::new(7,9,2,true).unwrap();
        let packet=|emsg,steamid,eresult,target_job_name| Packet{emsg,header:CMsgProtoBufHeader{
            steamid,eresult,target_job_name,..Default::default()},body:vec![]};
        let response=net::emsg::SERVICE_METHOD_RESPONSE;
        assert!(accepts_reply(scope,&packet(response,Some(7),Some(eresult::OK),Some(wire::GET.into())),wire::GET));
        assert!(!accepts_reply(scope,&packet(response,Some(8),Some(eresult::OK),None),wire::GET));
        assert!(!accepts_reply(scope,&packet(response,Some(7),Some(eresult::ACCESS_DENIED),None),wire::GET));
        assert!(!accepts_reply(scope,&packet(response,Some(7),None,None),wire::GET));
        assert!(!accepts_reply(scope,&packet(response,Some(7),Some(eresult::OK),Some(wire::SET.into())),wire::GET));
        assert!(!accepts_reply(scope,&packet(0,Some(7),Some(eresult::OK),None),wire::GET));
    }
}
