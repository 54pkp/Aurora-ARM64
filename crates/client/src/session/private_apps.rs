//! Explicit, single-view actor for Steam per-game privacy. No default reads,
//! writes, retry, persisted account list, or profile-wide privacy side effects.
use crate::profile_edit::private_apps as rpc;
use rpc::{PrivateAppError, PrivateAppChangeError, PrivateAppScope, PrivateAppSelection, PrivateAppSnapshot};
use model::{AppId, SteamId};
use net::Connection;
use std::{
    future::Future, pin::Pin,
    sync::{Arc, Mutex, Weak, atomic::{AtomicBool, AtomicU8, Ordering}},
};
use tokio::sync::{oneshot, watch};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrivateAppActorError {
    NotCurrent,
    Busy,
    StaleSnapshot,
    Read(PrivateAppError),
    Change(PrivateAppChangeError),
}

/// Read-only, actor-minted proof from a current Get. Retiring either the view
/// or its actor witness immediately makes every clone's values unknown.
#[derive(Clone)]
pub struct PrivateAppReadback {
    data: Arc<PrivateAppSnapshot>,
    witness: Weak<()>,
    view: Weak<()>,
}

impl std::fmt::Debug for PrivateAppReadback {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrivateAppReadback").field("current", &self.is_live()).finish_non_exhaustive()
    }
}

impl PrivateAppReadback {
    pub fn owner(&self) -> SteamId { self.data.scope().owner() }
    pub fn login_epoch(&self) -> u64 { self.data.scope().login_epoch() }
    pub fn app_id(&self) -> AppId { self.data.scope().app_id() }

    fn is_live(&self) -> bool {
        self.witness.strong_count() != 0 && self.view.strong_count() != 0
    }

    pub fn app_ids(&self) -> Option<&[AppId]> {
        self.is_live().then(|| self.data.scope().app_ids())
    }

    pub fn is_private(&self, id: AppId) -> Option<bool> {
        self.is_live().then(|| self.data.is_private(id)).flatten()
    }

    pub(crate) fn matches_selection(&self, selection: &PrivateAppSelection) -> bool {
        self.is_live() && selection.matches(self.data.scope())
    }

    /// Call only after explicit user confirmation of this exact displayed
    /// app/DLC set and desired value; this is never an inversion or default.
    pub fn confirm_change(&self, private: bool) -> Option<ConfirmedPrivateAppIntent> {
        self.is_live().then(|| ConfirmedPrivateAppIntent { readback: self.clone(), private, dlc: None })
    }

    /// A live full-selection receipt may authorize exactly one of its owned
    /// children; the parent, an unrelated ID and a no-op cannot be named.
    pub fn confirm_dlc_change(&self, id: AppId, private: bool) -> Option<ConfirmedPrivateAppIntent> {
        (id != self.app_id() && self.is_private(id) == Some(!private))
            .then(|| ConfirmedPrivateAppIntent { readback: self.clone(), private, dlc: Some(id) })
    }

    pub fn same_observation(&self, other: &Self) -> bool {
        self.is_live() && other.is_live() && Weak::ptr_eq(&self.witness, &other.witness)
            && Weak::ptr_eq(&self.view, &other.view)
    }
}

/// Owned, explicit desired intent. No public raw constructors.
pub struct ConfirmedPrivateAppIntent {
    readback: PrivateAppReadback,
    dlc: Option<AppId>,
    private: bool,
}

impl ConfirmedPrivateAppIntent {
    pub(crate) fn readback(&self) -> &PrivateAppReadback { &self.readback }
}

#[derive(Clone, Debug)]
pub enum PrivateAppViewState {
    Loading,
    Ready(PrivateAppReadback),
    Applying,
    Unavailable(PrivateAppActorError),
}

/// Keep this handle only for the active properties view. Dropping it revokes
/// the selection, including the authority of an old detached snapshot.
pub struct PrivateAppWatch {
    receiver: watch::Receiver<PrivateAppViewState>,
    _lease: Arc<()>,
}

impl PrivateAppWatch {
    pub fn state(&self) -> PrivateAppViewState {
        let state = self.receiver.borrow().clone();
        match &state {
            PrivateAppViewState::Ready(readback) if !readback.is_live() =>
                PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent),
            PrivateAppViewState::Loading | PrivateAppViewState::Applying
                if self.receiver.has_changed().is_err() =>
                PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent),
            _ => state,
        }
    }

    pub async fn changed(&mut self) -> Result<(), watch::error::RecvError> {
        self.receiver.changed().await
    }
}

pub type PrivateAppChangeResult = Result<PrivateAppReadback, PrivateAppActorError>;

#[derive(Clone)]
struct View {
    sender: watch::Sender<PrivateAppViewState>,
    lease: Weak<()>,
}

impl View {
    fn observing(&self) -> bool { !self.sender.is_closed() && self.lease.strong_count() != 0 }
    fn publish(&self, state: PrivateAppViewState) { self.sender.send_replace(state); }
}

#[derive(Clone)]
struct Reply(Arc<Mutex<Option<oneshot::Sender<PrivateAppChangeResult>>>>);

impl Reply {
    fn new() -> (Self, oneshot::Receiver<PrivateAppChangeResult>) {
        let (tx, rx) = oneshot::channel();
        (Self(Arc::new(Mutex::new(Some(tx)))), rx)
    }
    fn observing(&self) -> bool {
        self.0.lock().ok().is_some_and(|tx| tx.as_ref().is_some_and(|tx| !tx.is_closed()))
    }
    fn deliver(&self, result: PrivateAppChangeResult) -> bool {
        self.0.lock().ok().and_then(|mut slot| slot.take())
            .is_some_and(|tx| tx.send(result).is_ok())
    }
    fn finish(&self, result: PrivateAppChangeResult) { let _ = self.deliver(result); }
}

enum Intent {
    Read { expected: PrivateAppSelection, view: View },
    Change { confirmed: ConfirmedPrivateAppIntent, reply: Reply },
}

/// Internal one-use command. A cloned queued command cannot repeat a read or set.
#[doc(hidden)]
#[derive(Clone)]
pub struct PrivateAppRequest {
    app_id: AppId,
    inner: Arc<Mutex<Option<Intent>>>,
}

impl PrivateAppRequest {
    pub(crate) fn watch(expected: PrivateAppSelection) -> (Self, PrivateAppWatch) {
        let app_id = expected.app_id();
        let lease = Arc::new(());
        let (sender, receiver) = watch::channel(PrivateAppViewState::Loading);
        let view = View { sender, lease: Arc::downgrade(&lease) };
        let request = Self { app_id, inner: Arc::new(Mutex::new(Some(Intent::Read { expected, view }))) };
        (request, PrivateAppWatch { receiver, _lease: lease })
    }

    pub(crate) fn set(confirmed: ConfirmedPrivateAppIntent) -> (Self, oneshot::Receiver<PrivateAppChangeResult>) {
        let app_id = confirmed.readback.app_id();
        let (reply, receiver) = Reply::new();
        let request = Self { app_id, inner: Arc::new(Mutex::new(Some(Intent::Change { confirmed, reply }))) };
        (request, receiver)
    }

    pub(super) fn app_id(&self) -> AppId { self.app_id }
    fn take(&self) -> Option<Intent> { self.inner.lock().ok()?.take() }

    pub(super) fn reject(self) {
        if let Some(intent) = self.take() { reject(intent, PrivateAppActorError::NotCurrent); }
    }
}

fn reject(intent: Intent, reason: PrivateAppActorError) {
    match intent {
        Intent::Read { view, .. } => view.publish(PrivateAppViewState::Unavailable(reason)),
        Intent::Change { reply, .. } => reply.finish(Err(reason)),
    }
}

// Low-level native change guards occur before Toggle, after its exact ACK
// (before Get), and after Get. A push earlier than Get cannot confirm the
// write, but is not evidence against the independently fresh Get result.
// A push after Get is issued invalidates that potentially older reply.
#[derive(Default)]
struct Guard {
    live: AtomicBool,
    phase: AtomicU8,
}

impl Guard {
    fn new() -> Arc<Self> {
        Arc::new(Self { live: AtomicBool::new(true), phase: AtomicU8::new(0) })
    }
    fn current(&self) -> bool { self.live.load(Ordering::Acquire) }
    fn invalidate(&self) { self.live.store(false, Ordering::Release); }
    fn permit(&self, view: &View, reply: Option<&Reply>, change: bool) -> bool {
        if !self.current() || !view.observing() || !reply.is_none_or(Reply::observing) {
            return false;
        }
        if change { self.phase.fetch_add(1, Ordering::AcqRel); }
        true
    }
    fn waiting_toggle(&self) -> bool {
        self.current() && self.phase.load(Ordering::Acquire) == 1
    }
}

pub(super) enum WorkerResult {
    Read(Result<PrivateAppSnapshot, PrivateAppError>),
    Change(Result<PrivateAppSnapshot, PrivateAppChangeError>),
}

pub(super) enum Next {
    Finished(WorkerResult),
    ViewClosed,
}

type Job = Pin<Box<dyn Future<Output = WorkerResult> + Send>>;

struct Flight {
    job: Job,
    guard: Arc<Guard>,
    reply: Option<Reply>,
}

#[derive(Default)]
pub(super) struct Gate {
    scope: Option<PrivateAppScope>,
    view: Option<View>,
    current: Option<(Arc<()>, PrivateAppReadback)>,
    flight: Option<Flight>,
}

impl Drop for Gate {
    fn drop(&mut self) { self.retire(); }
}

impl Gate {
    pub(super) fn selected_app(&self) -> Option<AppId> {
        self.scope.as_ref().map(PrivateAppScope::app_id)
    }

    /// Revoke immediately yet drain an already-polled same-CM operation
    /// before admitting another request. A cancelled send is not undone.
    fn invalidate(&mut self, reason: PrivateAppActorError) {
        self.current = None;
        self.scope = None;
        if let Some(flight) = &self.flight {
            flight.guard.invalidate();
            if let Some(reply) = &flight.reply { reply.finish(Err(reason)); }
        }
        if let Some(view) = self.view.take() { view.publish(PrivateAppViewState::Unavailable(reason)); }
    }

    // Transport/login retirement is terminal for that connection. Any
    // in-flight result is unconfirmed; a successor starts with explicit Get.
    pub(super) fn retire(&mut self) {
        self.invalidate(PrivateAppActorError::NotCurrent);
        self.flight = None;
    }

    pub(super) fn reconcile(&mut self, live: Option<&PrivateAppScope>) {
        if self.scope.is_some() &&
            (self.scope.as_ref() != live || !self.view.as_ref().is_some_and(View::observing)
                || self.flight.as_ref().and_then(|f| f.reply.as_ref()).is_some_and(|r| !r.observing()))
        {
            self.invalidate(PrivateAppActorError::NotCurrent);
        }
    }

    fn current_snapshot(&self, offered: &PrivateAppReadback, live: &PrivateAppScope) -> bool {
        let Some((witness, readback)) = &self.current else { return false };
        offered.is_live() && offered.data.scope() == live && readback.data.scope() == live
            && Weak::ptr_eq(&offered.witness, &Arc::downgrade(witness))
    }

    pub(super) fn submit(&mut self, request: PrivateAppRequest, live: Option<PrivateAppScope>, conn: &Connection) {
        use PrivateAppActorError::{NotCurrent, Busy, StaleSnapshot};
        let Some(intent) = request.take() else { return };
        let Some(scope) = live.filter(|s| s.owner() == conn.steam_id() && conn.is_logged_on() && !conn.is_closed())
        else { reject(intent, NotCurrent); return };
        if self.flight.is_some() { reject(intent, Busy); return; }
        match intent {
            Intent::Read { expected, view } => {
                if !expected.matches(&scope) || !view.observing() {
                    view.publish(PrivateAppViewState::Unavailable(NotCurrent));
                    return;
                }
                self.invalidate(NotCurrent);
                self.scope = Some(scope.clone());
                self.view = Some(view.clone());
                let expected = scope.clone();
                let guard = Guard::new();
                let permit = guard.clone();
                let conn = conn.clone();
                let job = Box::pin(async move {
                    let read = rpc::read(&conn, scope, |candidate|
                        candidate == &expected && permit.permit(&view, None, false)).await;
                    WorkerResult::Read(read)
                });
                self.flight = Some(Flight { job, guard, reply: None });
            }
            Intent::Change { confirmed, reply } => {
                if !reply.observing() || self.scope.as_ref() != Some(&scope)
                    || !self.view.as_ref().is_some_and(View::observing)
                { reply.finish(Err(NotCurrent)); return; }
                if !self.current_snapshot(&confirmed.readback, &scope) {
                    reply.finish(Err(StaleSnapshot)); return;
                }
                let snapshot = (*confirmed.readback.data).clone();
                let change = match confirmed.dlc {
                    Some(id) => match snapshot.confirm_dlc_change(id, confirmed.private) {
                        Some(change) => change,
                        None => { reply.finish(Err(StaleSnapshot)); return; }
                    },
                    None => snapshot.confirm_change(confirmed.private),
                };
                let view = self.view.as_ref().expect("observing view").clone();
                self.current = None; // retire even clones before any send
                view.publish(PrivateAppViewState::Applying);
                let expected = scope;
                let guard = Guard::new();
                let permit = guard.clone();
                let pending_reply = reply.clone();
                let conn = conn.clone();
                let job = Box::pin(async move {
                    let result = rpc::set_confirmed_and_read_back(&conn, change, |candidate|
                        candidate == &expected && permit.permit(&view, Some(&pending_reply), true)).await;
                    WorkerResult::Change(result)
                });
                self.flight = Some(Flight { job, guard, reply: Some(reply) });
            }
        }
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

    pub(super) fn complete(&mut self, next: Next, live: Option<&PrivateAppScope>) {
        use PrivateAppActorError::NotCurrent;
        let Next::Finished(result) = next else { self.invalidate(NotCurrent); return };
        let Some(flight) = self.flight.take() else { return };
        if !flight.guard.current() || self.scope.is_none() || self.scope.as_ref() != live
            || !self.view.as_ref().is_some_and(View::observing)
            || flight.reply.as_ref().is_some_and(|r| !r.observing())
        {
            if let Some(reply) = flight.reply { reply.finish(Err(NotCurrent)); }
            self.invalidate(NotCurrent);
            return;
        }
        let result = match result {
            WorkerResult::Read(result) => result.map_err(PrivateAppActorError::Read),
            WorkerResult::Change(result) => result.map_err(PrivateAppActorError::Change),
        };
        let result = result.and_then(|snapshot| {
            if Some(snapshot.scope()) != live { return Err(NotCurrent); }
            let view = self.view.as_ref().ok_or(NotCurrent)?;
            let token = Arc::new(());
            let readback = PrivateAppReadback { data: Arc::new(snapshot), witness: Arc::downgrade(&token),
                view: view.lease.clone() };
            Ok((token, readback))
        });
        match result {
            Ok((token, readback)) => {
                // A dropped confirmation receiver must not turn a cancelled
                // send into a successful visible result. Deliver the actual
                // readback first; a closed view invalidates even its clones.
                if flight.reply.is_some_and(|reply| !reply.deliver(Ok(readback.clone()))) {
                    self.invalidate(NotCurrent);
                    return;
                }
                if !self.view.as_ref().is_some_and(View::observing) {
                    self.invalidate(NotCurrent);
                    return;
                }
                self.current = Some((token, readback.clone()));
                if let Some(view) = &self.view { view.publish(PrivateAppViewState::Ready(readback)); }
            }
            Err(reason) => {
                if let Some(reply) = flight.reply { reply.finish(Err(reason)); }
                self.invalidate(reason);
            }
        }
    }

    pub(super) fn changed_hint(&mut self) {
        if self.scope.is_none() { return; }
        if self.flight.as_ref().is_some_and(|f| f.reply.is_some() && f.guard.waiting_toggle()) {
            // An acknowledged independent fresh Get is still required; this
            // hint did not confirm anything and cannot populate the view.
            self.current = None;
        } else {
            // Unknown, cancelled-before-send, or a Get already issued:
            // require another explicit read, never refresh or retry here.
            self.invalidate(PrivateAppActorError::StaleSnapshot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};

    fn selection(owner: SteamId, epoch: u64, turn: u64) -> PrivateAppSelection {
        let catalog = BTreeMap::from([
            (42, model::OwnedApp { app_id: 42, kind: "game".into(), ..Default::default() }),
            (100, model::OwnedApp { app_id: 100, kind: "dlc".into(), parent: Some(42), ..Default::default() }),
        ]);
        PrivateAppSelection::from_catalog(owner, epoch, turn, 42, &BTreeSet::from([42, 100]),
            |id| catalog.get(&id)).unwrap()
    }

    // Synthetic replies pass the real actor completion gate and native
    // projection. These tests never create a Connection or issue an RPC.
    fn pending(reply: Option<Reply>) -> Flight {
        Flight { job: Box::pin(std::future::pending()), guard: Guard::new(), reply }
    }

    fn read_fixture() -> (Gate, PrivateAppWatch, PrivateAppScope) {
        let selected = selection(7, 10, 12);
        let scope = selected.scope(11).unwrap();
        let (request, watch) = PrivateAppRequest::watch(selected);
        let duplicate = request.clone();
        let Intent::Read { view, .. } = request.take().unwrap() else { panic!("read expected") };
        assert!(duplicate.take().is_none());
        let gate = Gate { scope: Some(scope.clone()), view: Some(view), current: None, flight: Some(pending(None)) };
        (gate, watch, scope)
    }

    fn ready_fixture() -> (Gate, PrivateAppWatch, PrivateAppScope, PrivateAppReadback) {
        let (mut gate, watch, scope) = read_fixture();
        gate.complete(Next::Finished(WorkerResult::Read(Ok(rpc::fixture_snapshot(scope.clone(), &[42, 999])))), Some(&scope));
        let PrivateAppViewState::Ready(readback) = watch.state() else { panic!("current Get readback expected") };
        assert_eq!(readback.is_private(42), Some(true));
        assert_eq!(readback.is_private(100), Some(false));
        assert_eq!(readback.is_private(999), None);
        assert!(gate.current_snapshot(&readback, &scope));
        (gate, watch, scope, readback)
    }

    #[test]
    fn m45l_one_dlc_never_reuses_a_closed_view_or_changed_authority() {
        for successor in [selection(8, 10, 12).scope(11), selection(7, 11, 12).scope(11),
            selection(7, 10, 13).scope(11), selection(7, 10, 12).scope(99), None] {
            let (mut gate, _watch, _, read) = ready_fixture();
            assert!(read.confirm_dlc_change(42, false).is_none());
            assert!(read.confirm_dlc_change(999, true).is_none());
            assert!(read.confirm_dlc_change(100, false).is_none());
            let intent = read.confirm_dlc_change(100, true).unwrap();
            assert_eq!(intent.dlc, Some(100));
            gate.reconcile(successor.as_ref());
            assert!(!read.same_observation(intent.readback()));
            assert!(read.confirm_dlc_change(100, true).is_none());
        }
        let (_gate, watch, _, read) = ready_fixture();
        drop(watch);
        let (_next_gate, _next_watch, _, next) = ready_fixture();
        assert!(!read.same_observation(&next));
        assert!(read.confirm_dlc_change(100, true).is_none());
    }

    #[test]
    fn private_app_actor_drops_cancelled_and_stale_readbacks() {
        let (mut gate, watch, scope, old) = ready_fixture();
        let wrong_transport = selection(7, 10, 12).scope(12).unwrap();
        gate.reconcile(Some(&wrong_transport));
        assert_eq!(old.is_private(42), None);
        assert!(old.confirm_change(false).is_none());
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent)));
        assert!(!gate.current_snapshot(&old, &scope));

        let (mut gate, watch, scope) = read_fixture();
        gate.complete(Next::Finished(WorkerResult::Read(Ok(rpc::fixture_snapshot(scope.clone(), &[42])))), Some(&wrong_transport));
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent)));

        let (mut gate, watch, scope, old) = ready_fixture();
        drop(watch);
        assert!(old.app_ids().is_none());
        gate.reconcile(Some(&scope));
        assert!(gate.scope.is_none());
        assert!(!gate.current_snapshot(&old, &scope));

        let (mut gate, watch, _, old) = ready_fixture();
        gate.retire();
        assert!(old.confirm_change(true).is_none());
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent)));
    }

    #[test]
    fn private_app_actor_confirmed_change_requires_fresh_exact_delivery() {
        let (mut gate, watch, scope, old) = ready_fixture();
        let confirmed = old.confirm_change(true).unwrap();
        let (request, mut rx) = PrivateAppRequest::set(confirmed);
        let copy = request.clone();
        let Intent::Change { confirmed, reply } = request.take().unwrap() else { panic!("change expected") };
        assert!(copy.take().is_none());
        assert!(confirmed.private);
        assert!(gate.current_snapshot(confirmed.readback(), &scope));
        gate.current = None; // the same path as submit retires old authority
        let view = gate.view.as_ref().unwrap();
        view.publish(PrivateAppViewState::Applying);
        let flight = pending(Some(reply));
        for _ in 0..3 { assert!(flight.guard.permit(view, flight.reply.as_ref(), true)); }
        gate.flight = Some(flight);
        assert!(old.confirm_change(true).is_none());
        assert!(matches!(watch.state(), PrivateAppViewState::Applying));
        gate.complete(Next::Finished(WorkerResult::Change(Ok(rpc::fixture_snapshot(scope.clone(), &[42, 100])))), Some(&scope));
        let fresh = rx.try_recv().unwrap().unwrap();
        assert_eq!(fresh.is_private(42), Some(true));
        assert_eq!(fresh.is_private(100), Some(true));
        assert!(gate.current_snapshot(&fresh, &scope));
        assert!(matches!(watch.state(), PrivateAppViewState::Ready(_)));

        let (mut gate, watch, scope, _) = ready_fixture();
        gate.current = None;
        let (reply, rx) = Reply::new();
        gate.flight = Some(pending(Some(reply)));
        drop(rx);
        gate.complete(Next::Finished(WorkerResult::Change(Ok(rpc::fixture_snapshot(scope.clone(), &[42, 100])))), Some(&scope));
        assert!(gate.current.is_none());
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent)));

        let (mut gate, watch, scope, _) = ready_fixture();
        let (reply, mut rx) = Reply::new();
        gate.flight = Some(pending(Some(reply)));
        gate.current = None;
        gate.complete(Next::Finished(WorkerResult::Change(Err(PrivateAppChangeError::ReadbackMismatch))), Some(&scope));
        assert!(matches!(rx.try_recv().unwrap(), Err(PrivateAppActorError::Change(PrivateAppChangeError::ReadbackMismatch))));
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::Change(PrivateAppChangeError::ReadbackMismatch))));
    }

    #[test]
    fn private_app_actor_push_cannot_confirm_or_automatically_retry() {
        let (mut gate, watch, scope, old) = ready_fixture();
        gate.changed_hint();
        assert!(old.is_private(42).is_none());
        assert!(gate.flight.is_none());
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::StaleSnapshot)));

        let (mut gate, watch, scope2, _) = ready_fixture();
        assert!(scope2 == scope);
        gate.current = None;
        let (reply, mut rx) = Reply::new();
        let flight = pending(Some(reply));
        assert!(flight.guard.permit(gate.view.as_ref().unwrap(), flight.reply.as_ref(), true));
        let guard = flight.guard.clone();
        gate.flight = Some(flight);
        gate.changed_hint(); // push while Toggle awaits ACK: only later Get can prove
        assert!(gate.current.is_none());
        assert!(guard.current());
        assert!(guard.permit(gate.view.as_ref().unwrap(), gate.flight.as_ref().unwrap().reply.as_ref(), true));
        gate.changed_hint(); // push after fresh Get was issued: ambiguous readback
        assert!(!guard.current());
        assert!(gate.flight.is_some()); // drain original job, never admit overlapping operation
        assert!(matches!(rx.try_recv().unwrap(), Err(PrivateAppActorError::StaleSnapshot)));
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::StaleSnapshot)));
        gate.complete(Next::Finished(WorkerResult::Change(Ok(rpc::fixture_snapshot(scope.clone(), &[42, 100])))), Some(&scope));
        assert!(gate.flight.is_none());
        assert!(gate.current.is_none());
    }

    #[test]
    fn m28z_private_app_actor_view_close_network_failure_and_account_switch_recovery() {
        // 1. Tab/page switch cancellation while in-flight drains flight without leaking result.
        let (mut gate, watch, scope) = read_fixture();
        gate.complete(Next::ViewClosed, Some(&scope));
        assert!(gate.scope.is_none());
        assert!(gate.flight.is_some()); // keeps draining in-flight job
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent)));
        gate.complete(
            Next::Finished(WorkerResult::Read(Ok(rpc::fixture_snapshot(scope.clone(), &[42, 100])))),
            Some(&scope),
        );
        assert!(gate.flight.is_none());
        assert!(gate.current.is_none());

        // 2. Network failure (Timeout / Transport) clears flight/current and allows fresh explicit recovery.
        let (mut gate, watch, scope) = read_fixture();
        gate.complete(Next::Finished(WorkerResult::Read(Err(PrivateAppError::Timeout))), Some(&scope));
        assert!(gate.flight.is_none() && gate.current.is_none() && gate.scope.is_none());
        assert!(matches!(
            watch.state(),
            PrivateAppViewState::Unavailable(PrivateAppActorError::Read(PrivateAppError::Timeout))
        ));
        let (req, watch2) = PrivateAppRequest::watch(selection(7, 10, 12));
        let Intent::Read { view, .. } = req.take().unwrap() else { panic!("read expected") };
        gate.scope = Some(scope.clone());
        gate.view = Some(view);
        gate.flight = Some(pending(None));
        gate.complete(
            Next::Finished(WorkerResult::Read(Ok(rpc::fixture_snapshot(scope.clone(), &[42])))),
            Some(&scope),
        );
        let PrivateAppViewState::Ready(recovered) = watch2.state() else { panic!("recovered Ready expected") };
        assert_eq!(recovered.is_private(42), Some(true));
        assert_eq!(recovered.is_private(100), Some(false));

        // 3. Toggle transport failure revokes old readback and leaves gate clean for refresh.
        let (mut gate, watch, scope, old) = ready_fixture();
        let (reply, mut rx) = Reply::new();
        gate.current = None;
        gate.flight = Some(pending(Some(reply)));
        gate.complete(
            Next::Finished(WorkerResult::Change(Err(PrivateAppChangeError::ToggleUnconfirmed(PrivateAppError::Transport)))),
            Some(&scope),
        );
        assert!(gate.flight.is_none() && gate.current.is_none());
        assert_eq!(old.is_private(42), None);
        assert!(matches!(
            rx.try_recv().unwrap(),
            Err(PrivateAppActorError::Change(PrivateAppChangeError::ToggleUnconfirmed(PrivateAppError::Transport)))
        ));
        assert!(matches!(
            watch.state(),
            PrivateAppViewState::Unavailable(PrivateAppActorError::Change(PrivateAppChangeError::ToggleUnconfirmed(PrivateAppError::Transport)))
        ));

        // 4. Account switch and permission/ownership revision change revoke old list and block cross-account leak.
        let (mut gate, watch, _scope_a, old_a) = ready_fixture();
        let scope_b = selection(8, 10, 12).scope(11).unwrap();
        gate.reconcile(Some(&scope_b));
        assert_eq!(old_a.is_private(42), None);
        assert!(old_a.confirm_change(false).is_none());
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent)));

        let (mut gate, watch, _scope_turn12, old_turn12) = ready_fixture();
        let scope_turn13 = selection(7, 10, 13).scope(11).unwrap();
        gate.reconcile(Some(&scope_turn13));
        assert_eq!(old_turn12.is_private(42), None);
        assert!(old_turn12.confirm_change(true).is_none());
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent)));

        let (mut gate, watch, scope_a) = read_fixture();
        gate.complete(
            Next::Finished(WorkerResult::Read(Ok(rpc::fixture_snapshot(scope_a, &[42, 100])))),
            Some(&scope_b),
        );
        assert!(gate.current.is_none() && gate.scope.is_none());
        assert!(matches!(watch.state(), PrivateAppViewState::Unavailable(PrivateAppActorError::NotCurrent)));
    }

    #[tokio::test]
    async fn m54w_closed_view_wins_over_ready_group_readback_before_reconnect() {
        let (mut gate, watch, scope, old) = ready_fixture();
        let (request, mut rx) = PrivateAppRequest::set(old.confirm_change(false).unwrap());
        let Intent::Change { confirmed, reply } = request.take().unwrap() else {
            panic!("an explicit whole-selection intent is required");
        };
        assert!(confirmed.dlc.is_none());
        assert!(!confirmed.private);
        assert!(gate.current_snapshot(confirmed.readback(), &scope));

        // Inject only the worker response; no Connection or account service.
        gate.current = None;
        let view = gate.view.as_ref().unwrap();
        view.publish(PrivateAppViewState::Applying);
        let guard = Guard::new();
        for _ in 0..3 {
            assert!(guard.permit(view, Some(&reply), true));
        }
        let all_public = rpc::fixture_snapshot(scope.clone(), &[]);
        gate.flight = Some(Flight {
            guard,
            reply: Some(reply),
            job: Box::pin(std::future::ready(WorkerResult::Change(Ok(all_public)))),
        });

        // A successful Get response and the view closing are both ready in
        // the same poll, not sequential completions synthesized after close.
        drop(watch);
        let next = gate.next().await;
        assert!(matches!(next, Next::ViewClosed), "close must win the ready tie");
        gate.complete(next, Some(&scope));
        assert!(matches!(rx.try_recv().unwrap(), Err(PrivateAppActorError::NotCurrent)));
        assert!(gate.current.is_none());
        assert!(old.confirm_change(false).is_none());

        let late = gate.next().await;
        assert!(matches!(late, Next::Finished(WorkerResult::Change(Ok(_)))));
        let new_selection = selection(8, 20, 22);
        let new_scope = new_selection.scope(21).unwrap();
        gate.complete(late, Some(&new_scope));
        assert!(gate.current.is_none());
        assert!(gate.flight.is_none());

        // The successor has the same IDs, but only a new explicit Get can
        // make its distinct owner and mixed result visible.
        let (read, new_watch) = PrivateAppRequest::watch(new_selection);
        let Intent::Read { view, .. } = read.take().unwrap() else {
            panic!("the new view must explicitly read");
        };
        gate.scope = Some(new_scope.clone());
        gate.view = Some(view);
        gate.flight = Some(pending(None));
        assert!(matches!(new_watch.state(), PrivateAppViewState::Loading));
        gate.complete(
            Next::Finished(WorkerResult::Read(Ok(rpc::fixture_snapshot(new_scope.clone(), &[100])))),
            Some(&new_scope),
        );
        let PrivateAppViewState::Ready(fresh) = new_watch.state() else {
            panic!("only the current explicit Get may become Ready");
        };
        assert_eq!(fresh.owner(), 8);
        assert_eq!(fresh.app_ids(), Some(&[42, 100][..]));
        assert_eq!(fresh.is_private(42), Some(false));
        assert_eq!(fresh.is_private(100), Some(true));
        assert!(!old.same_observation(&fresh));
    }

    #[test]
    fn m54w_matching_scope_and_values_do_not_transfer_row_or_group_approval() {
        let (mut old_gate, _old_watch, scope, old) = ready_fixture();
        let (new_gate, _new_watch, successor, fresh) = ready_fixture();
        assert!(scope == successor);
        assert_eq!(old.app_ids(), fresh.app_ids());
        assert_eq!(old.is_private(100), fresh.is_private(100));
        assert!(!old.same_observation(&fresh));

        // Even a still-observed proof with the same owner, generation, IDs
        // and displayed values cannot authorize a distinct gate. Exercise
        // each arm of the real one-use queue with conflicting desired values.
        for intent in [old.confirm_dlc_change(100, true), old.confirm_change(false)] {
            let (request, mut reply) = PrivateAppRequest::set(intent.unwrap());
            let queued_duplicate = request.clone();
            let Intent::Change { confirmed, reply: sender } = request.take().unwrap() else {
                panic!("a confirmed edit should enter the queue");
            };
            assert!(old_gate.current_snapshot(confirmed.readback(), &scope));
            assert!(!new_gate.current_snapshot(confirmed.readback(), &successor),
                "a different live witness must not inherit either confirmation");
            sender.finish(Err(PrivateAppActorError::StaleSnapshot));
            assert!(queued_duplicate.take().is_none(), "a cloned command has one use");
            assert!(matches!(reply.try_recv().unwrap(), Err(PrivateAppActorError::StaleSnapshot)));
        }

        old_gate.retire();
        assert!(old.is_private(100).is_none());
        assert!(old.confirm_dlc_change(100, true).is_none());
        assert!(old.confirm_change(false).is_none());
        let current = fresh.confirm_dlc_change(100, true).unwrap();
        assert!(new_gate.current_snapshot(current.readback(), &successor));
        assert_eq!(current.dlc, Some(100));
        assert!(current.private);
    }

}
