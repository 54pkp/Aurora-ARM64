//! Explicit native fixed-board visit. A reported policy is never a URL grant.
//! This public surface is for the privileged native UI, not generic command send.
use super::group_read_scope::{GroupReadRequest, GroupReadStatus, GroupReadVisit, Wake};
use crate::{
    State,
    hub::big_picture_topics::{Failure, Page, Read},
};
use std::sync::{Arc, Mutex};
use tokio::sync::oneshot;

/// Independently observed native local admission facts. Unknown is not Clear.
/// The caller must supply the real current visible route and all of these
/// facts on every gesture and every paint; no default "unlocked" constructor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LocalGate {
    Clear,
    Blocked,
    Unknown,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalAccess {
    pub normal_visible_entry: LocalGate,
    pub family: LocalGate,
    pub pin: LocalGate,
    pub oobe: LocalGate,
    pub kiosk: LocalGate,
    pub remote_lock: LocalGate,
}
impl LocalAccess {
    fn clear(self) -> bool {
        [
            self.normal_visible_entry,
            self.family,
            self.pin,
            self.oobe,
            self.kiosk,
            self.remote_lock,
        ]
        .into_iter()
        .all(|gate| gate == LocalGate::Clear)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BoardFailure {
    Admission(GroupReadStatus),
    Unavailable,
    Endpoint(Failure),
}
pub enum BoardStatus<'a> {
    NotRequested,
    Pending,
    Ready(&'a Page),
    Failed(BoardFailure),
}
pub(super) type Live = dyn Fn() -> bool + Send + Sync + 'static;
pub(super) struct Ready {
    pub page: Page,
    /// Admission/current connection/current exact Web generation.
    pub current: Arc<Live>,
    /// First consumption also needs the still-fresh parental read receipt.
    pub fresh: Arc<Live>,
}
pub(super) struct Reply {
    pub read: Read,
    pub result: Result<Ready, BoardFailure>,
}
type Sender = oneshot::Sender<Reply>;
#[derive(Clone)]
pub struct Request {
    pub(super) policy: GroupReadRequest,
    pub(super) read: Read,
    tx: Arc<Mutex<Option<Sender>>>,
    pub(super) wake: Arc<Wake>,
}
impl std::fmt::Debug for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GroupBoardRequest(<explicit read>)")
    }
}
impl Request {
    pub(super) fn claim(&self) -> Option<Sender> {
        self.tx.lock().ok()?.take()
    }
    pub(super) fn finish(&self, tx: Sender, result: Result<Ready, BoardFailure>) {
        if tx
            .send(Reply {
                read: self.read,
                result,
            })
            .is_ok()
        {
            (self.wake)();
        }
    }
    pub(crate) fn reject(&self, reason: GroupReadStatus) {
        if let Some(tx) = self.claim() {
            self.policy.reject(reason);
            self.finish(tx, Err(BoardFailure::Admission(reason)));
        }
    }
}

/// Source of truth for one current native visit. Never retain/copy a Page
/// outside this visit. On route/target/permission loss call revoke immediately
/// (even when no paint will occur); Drop cancels too. No polling sends a request.
pub struct GroupBoardVisit {
    policy: GroupReadVisit,
    read: Option<Read>,
    pending: Option<oneshot::Receiver<Reply>>,
    ready: Option<Ready>,
    failure: Option<BoardFailure>,
    retired: bool,
}
impl GroupBoardVisit {
    pub fn new(state: &State, visit: u64, access: LocalAccess) -> Option<Self> {
        if !access.clear() {
            return None;
        }
        Some(Self {
            policy: GroupReadVisit::new(state, visit)?,
            read: None,
            pending: None,
            ready: None,
            failure: None,
            retired: false,
        })
    }
    pub fn revoke(&mut self) {
        self.policy.revoke();
        self.pending = None;
        self.ready = None;
        self.retired = true;
        self.failure = Some(BoardFailure::Admission(GroupReadStatus::SessionChanged));
    }
    fn live(&mut self, state: &State, visit: u64, access: LocalAccess) -> bool {
        if self.retired {
            return false;
        }
        if !access.clear() || !self.policy.scope().current(state, visit) {
            self.revoke();
            return false;
        }
        true
    }
    /// The only constructor of Request. Invoked by Client on each fresh
    /// explicit root/page/topic/retry gesture. No timer, default or auto retry.
    pub(crate) fn begin(
        &mut self,
        state: &State,
        visit: u64,
        read: Read,
        access: LocalAccess,
        wake: Arc<Wake>,
    ) -> Option<Request> {
        if !self.live(state, visit, access) || self.pending.is_some() {
            return None;
        }
        let policy = self.policy.begin(state, visit, wake.clone())?;
        let (tx, rx) = oneshot::channel();
        self.read = Some(read);
        self.ready = None;
        self.failure = None;
        self.pending = Some(rx);
        Some(Request {
            policy,
            read,
            tx: Arc::new(Mutex::new(Some(tx))),
            wake,
        })
    }
    /// Exact caller current target revalidation. Changing target with no new
    /// explicit gesture invalidates the visit, never paints old content.
    pub fn poll(
        &mut self,
        state: &State,
        visit: u64,
        read: Read,
        access: LocalAccess,
    ) -> BoardStatus<'_> {
        if !self.live(state, visit, access) {
            return BoardStatus::Failed(self.failure.unwrap_or(BoardFailure::Unavailable));
        }
        if self.read.is_some_and(|current| current != read) {
            self.revoke();
            return BoardStatus::Failed(BoardFailure::Admission(GroupReadStatus::SessionChanged));
        }
        if let Some(rx) = self.pending.as_mut() {
            match rx.try_recv() {
                Ok(reply) => {
                    self.pending = None;
                    if reply.read != read {
                        self.revoke();
                        return BoardStatus::Failed(BoardFailure::Admission(
                            GroupReadStatus::SessionChanged,
                        ));
                    }
                    // Board completion follows the actual signed scope receipt.
                    let policy = self.policy.status(state, visit);
                    match reply.result {
                        Ok(ready)
                            if policy == GroupReadStatus::UnrestrictedReported
                                && (ready.current)()
                                && (ready.fresh)() =>
                        {
                            self.ready = Some(ready);
                        }
                        Ok(_) => self.failure = Some(BoardFailure::Unavailable),
                        Err(reason) => self.failure = Some(reason),
                    }
                }
                Err(oneshot::error::TryRecvError::Empty) => {
                    // Scope timeout must cancel the request lifetime, not hang
                    // forever if an actor command or transport never completes.
                    let status = self.policy.status(state, visit);
                    if status == GroupReadStatus::Pending {
                        return BoardStatus::Pending;
                    }
                    // Actor sends the scope receipt immediately before the
                    // board reply; if that is now in flight, retain this turn
                    // only when the original unrestricted receipt is current.
                    if status == GroupReadStatus::UnrestrictedReported {
                        return BoardStatus::Pending;
                    }
                    self.pending = None;
                    self.failure = Some(BoardFailure::Admission(status));
                }
                Err(oneshot::error::TryRecvError::Closed) => {
                    self.pending = None;
                    let _ = self.policy.status(state, visit);
                    self.failure = Some(BoardFailure::Unavailable);
                }
            }
        }
        if self.ready.as_ref().is_some_and(|r| !(r.current)()) {
            self.revoke();
        }
        if let Some(ready) = &self.ready {
            return BoardStatus::Ready(&ready.page);
        }
        if let Some(failure) = self.failure {
            return BoardStatus::Failed(failure);
        }
        BoardStatus::NotRequested
    }
}
impl Drop for GroupBoardVisit {
    fn drop(&mut self) {
        self.revoke();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hub::big_picture_topics as topics;
    use crate::{Event, Link};
    use topics::Language;
    fn state() -> State {
        let mut s = State::default();
        s.apply(&Event::ConnectingScoped { attempt: 8 });
        s.apply(&Event::LoggedIn {
            steam_id: 76_561_198_000_074_217,
            account: "synthetic".into(),
        });
        s.apply(&Event::LaunchEpoch {
            owner: 76_561_198_000_074_217,
            epoch: 3,
        });
        s.apply(&Event::Link(Link::Online));
        s
    }
    fn access() -> LocalAccess {
        LocalAccess {
            normal_visible_entry: LocalGate::Clear,
            family: LocalGate::Clear,
            pin: LocalGate::Clear,
            oobe: LocalGate::Clear,
            kiosk: LocalGate::Clear,
            remote_lock: LocalGate::Clear,
        }
    }
    #[test]
    fn w52_group_board_gesture_and_local_loss_are_one_shot() {
        let s = state();
        let a = access();
        let mut blocked = a;
        blocked.pin = LocalGate::Unknown;
        assert!(GroupBoardVisit::new(&s, 1, blocked).is_none());
        let read = Read::root(Language::from_steam("english").unwrap());
        let mut v = GroupBoardVisit::new(&s, 1, a).unwrap();
        assert!(matches!(v.poll(&s, 1, read, a), BoardStatus::NotRequested));
        let req = v.begin(&s, 1, read, a, Arc::new(|| {})).unwrap();
        assert!(v.begin(&s, 1, read, a, Arc::new(|| {})).is_none());
        assert!(matches!(v.poll(&s, 1, read, a), BoardStatus::Pending));
        assert!(matches!(
            v.poll(&s, 1, read, blocked),
            BoardStatus::Failed(_)
        ));
        assert!(v.begin(&s, 1, read, a, Arc::new(|| {})).is_none());
        let tx = req.claim().unwrap();
        assert!(req.clone().claim().is_none());
        assert!(tx.is_closed());
    }
    #[test]
    fn w52_group_board_target_login_change_and_rejection_do_not_replay() {
        let mut s = state();
        let a = access();
        let en = Language::from_steam("english").unwrap();
        let read = Read::root(en);
        let mut v = GroupBoardVisit::new(&s, 9, a).unwrap();
        let req = v.begin(&s, 9, read, a, Arc::new(|| {})).unwrap();
        req.reject(GroupReadStatus::Restricted);
        assert!(matches!(
            v.poll(&s, 9, read, a),
            BoardStatus::Failed(BoardFailure::Admission(GroupReadStatus::Restricted))
        ));
        let req = v
            .begin(&s, 9, Read::list(2, en).unwrap(), a, Arc::new(|| {}))
            .unwrap();
        assert!(matches!(v.poll(&s, 9, read, a), BoardStatus::Failed(_)));
        assert!(req.claim().unwrap().is_closed());
        let mut next = GroupBoardVisit::new(&s, 10, a).unwrap();
        let req = next.begin(&s, 10, read, a, Arc::new(|| {})).unwrap();
        s.apply(&Event::LoggedIn {
            steam_id: 76_561_198_000_074_217,
            account: "synthetic".into(),
        });
        assert!(matches!(next.poll(&s, 10, read, a), BoardStatus::Failed(_)));
        assert!(req.claim().unwrap().is_closed());
    }

    #[test]
    fn m44d_group_board_drop_isolates_same_page_and_reused_visit_id() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let a = access();
        let read = Read::list(2, Language::from_steam("english").unwrap()).unwrap();
        let mut s = state();
        let new_owner = 76_561_198_000_074_219;
        let wakes = Arc::new(AtomicUsize::new(0));
        let old_wakes = wakes.clone();
        let mut old = GroupBoardVisit::new(&s, 11, a).unwrap();
        let req = old
            .begin(
                &s, 11, read, a,
                Arc::new(move || { old_wakes.fetch_add(1, Ordering::Relaxed); }),
            )
            .unwrap();
        let old_tx = req.claim().unwrap();
        assert!(req.clone().claim().is_none());
        assert_ne!(old.policy.scope().owner(), new_owner);
        drop(old);
        s.apply(&Event::LoggedIn {
            steam_id: new_owner,
            account: "another-synthetic".into(),
        });
        s.apply(&Event::LaunchEpoch { owner: new_owner, epoch: 4 });
        s.apply(&Event::Link(Link::Online));

        let mut new = GroupBoardVisit::new(&s, 11, a).unwrap();
        let current = new.begin(&s, 11, read, a, Arc::new(|| {})).unwrap();
        assert_eq!(req.read.url(), current.read.url());
        assert_eq!(new.policy.scope().owner(), new_owner);
        // Deliver on the original actor's already-claimed channels, after the
        // next visit exists. Identical URL and numeric visit cannot retarget it.
        assert!(old_tx.is_closed());
        req.policy.reject(GroupReadStatus::Failed);
        req.finish(old_tx, Err(BoardFailure::Endpoint(Failure::WrongBoard)));
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
        assert!(matches!(new.poll(&s, 11, read, a), BoardStatus::Pending));

        let tx = current.claim().unwrap();
        current.policy.reject(GroupReadStatus::Failed);
        current.finish(tx, Err(BoardFailure::Endpoint(Failure::WrongPage)));
        assert!(matches!(
            new.poll(&s, 11, read, a),
            BoardStatus::Failed(BoardFailure::Endpoint(Failure::WrongPage))
        ));
    }

    #[test]
    fn m44d_group_board_busy_admission_does_not_stall_explicit_retry() {
        let s = state();
        let a = access();
        let read = Read::list(2, Language::from_steam("english").unwrap()).unwrap();
        let mut v = GroupBoardVisit::new(&s, 12, a).unwrap();
        let first = v.begin(&s, 12, read, a, Arc::new(|| {})).unwrap();
        let old_actor_copy = first.clone();
        assert!(v.begin(&s, 12, read, a, Arc::new(|| {})).is_none());
        first.reject(GroupReadStatus::Busy);
        assert!(matches!(
            v.poll(&s, 12, read, a),
            BoardStatus::Failed(BoardFailure::Admission(GroupReadStatus::Busy))
        ));
        let second = v.begin(&s, 12, read, a, Arc::new(|| {})).unwrap();
        assert!(old_actor_copy.claim().is_none());
        old_actor_copy.reject(GroupReadStatus::Restricted);
        assert!(matches!(v.poll(&s, 12, read, a), BoardStatus::Pending));
        second.reject(GroupReadStatus::Offline);
        assert!(matches!(
            v.poll(&s, 12, read, a),
            BoardStatus::Failed(BoardFailure::Admission(GroupReadStatus::Offline))
        ));
    }

}
