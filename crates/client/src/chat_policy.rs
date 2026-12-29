//! Explicit current-session read-only chat filtering preference. No word list,
//! moderation action, write method, raw diagnostic, or startup load.
use crate::{State, state::Phase};
use model::SteamId;
use std::{sync::{Arc, Mutex, Weak, atomic::{AtomicBool, AtomicU64, Ordering}},
    time::{Duration, Instant, SystemTime}};
use tokio::sync::oneshot;

pub const REQUEST_TTL: Duration = Duration::from_secs(15);
pub const READBACK_TTL: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChatPolicyScope { pub owner: SteamId, pub login_epoch: u64, pub visit: u64 }
impl ChatPolicyScope {
    pub fn new(owner: SteamId, login_epoch: u64, visit: u64) -> Option<Self> {
        if owner == 0 || login_epoch == 0 || visit == 0 { return None; }
        Some(Self { owner, login_epoch, visit })
    }
    pub(crate) fn valid(self) -> bool { Self::new(self.owner, self.login_epoch, self.visit).is_some() }
    fn admission(self, state: &State) -> Result<(), ChatPolicyStatus> {
        if !self.valid() || state.steam_id != self.owner || state.launch_epoch != self.login_epoch {
            return Err(ChatPolicyStatus::SessionChanged);
        }
        if state.account == "demo" || state.phase != Phase::LoggedIn { return Err(ChatPolicyStatus::Restricted); }
        if !state.online() { return Err(ChatPolicyStatus::Offline); }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatFilterSetting {
    SteamLabOptedOut, Enabled, EnabledAllowProfanity, Disabled,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatPolicyField<T> { Missing, Unrecognized, Value(T) }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChatPolicyValues {
    pub text_filter_setting: ChatPolicyField<ChatFilterSetting>,
    pub ignore_friends: ChatPolicyField<bool>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatPolicyFailure { Timeout, Transport, InvalidReply, ServerRejected, RateLimited }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatPolicyStatus {
    NotRequested, Pending,
    /// The preferences container was reported; each field may still be missing/unrecognized.
    Reported(ChatPolicyValues), MissingPreferences,
    Restricted, Offline, SessionChanged, Expired, Busy, Failed(ChatPolicyFailure),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Ticket { pub scope: ChatPolicyScope, pub sequence: u64 }

#[derive(Clone, Copy)]
pub(crate) struct Clock { monotonic: Instant, wall: SystemTime }
impl Clock {
    pub(crate) fn now() -> Self { Self { monotonic: Instant::now(), wall: SystemTime::now() } }
    fn elapsed(self, earlier: Self) -> Option<Duration> {
        let mono = self.monotonic.checked_duration_since(earlier.monotonic)?;
        let wall = self.wall.duration_since(earlier.wall).ok()?;
        Some(mono.max(wall))
    }
    pub(crate) fn remaining(self, earlier: Self, ttl: Duration) -> Option<Duration> {
        ttl.checked_sub(self.elapsed(earlier)?).filter(|left| !left.is_zero())
    }
    pub(crate) fn fresh(self, earlier: Self, ttl: Duration) -> bool {
        self.remaining(earlier, ttl).is_some()
    }
}

pub(crate) type Wake = dyn Fn() + Send + Sync + 'static;
#[derive(Clone)]
pub(crate) struct Lane(Arc<LaneInner>);
struct LaneInner {
    generation: AtomicU64,
    active: AtomicBool,
    wake: Mutex<Option<Weak<Wake>>>,
}
impl Default for Lane {
    fn default() -> Self {
        Self(Arc::new(LaneInner { generation: AtomicU64::new(1), active: AtomicBool::new(false), wake: Mutex::new(None) }))
    }
}
#[derive(Clone)]
pub(crate) struct Admission { lane: Lane, generation: u64 }
impl Admission {
    pub(crate) fn current(&self) -> bool {
        self.generation != 0 && self.lane.0.generation.load(Ordering::Acquire) == self.generation
    }
}
pub(crate) struct Permit { lane: Lane, pub admission: Admission }
impl Drop for Permit {
    fn drop(&mut self) { self.lane.0.active.store(false, Ordering::Release); }
}
impl Lane {
    fn notify(&self) {
        let wake = self.0.wake.lock().ok().and_then(|slot| slot.as_ref().and_then(Weak::upgrade));
        if let Some(wake) = wake { wake(); }
    }
    pub(crate) fn changed(&self) {
        let _ = self.0.generation.fetch_update(Ordering::AcqRel, Ordering::Acquire,
            |old| if old == 0 { None } else { Some(old.checked_add(1).unwrap_or(0)) });
        self.notify();
    }
    pub(crate) fn retire(&mut self) {
        self.0.generation.store(0, Ordering::Release);
        self.notify();
        *self = Self::default();
    }
    pub(crate) fn admit(&self, wake: &Arc<Wake>) -> Option<Permit> {
        if self.0.active.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return None;
        }
        // A new explicit read retires the previous observation, including
        // a previous visit. Never wait on the existing in-flight transport.
        self.changed();
        let generation = self.0.generation.load(Ordering::Acquire);
        if generation == 0 {
            self.0.active.store(false, Ordering::Release);
            return None;
        }
        if let Ok(mut slot) = self.0.wake.lock() { *slot = Some(Arc::downgrade(wake)); }
        Some(Permit { lane: self.clone(), admission: Admission { lane: self.clone(), generation } })
    }
}
pub(crate) struct Completion {
    ticket: Ticket,
    status: ChatPolicyStatus,
    observed: Clock,
    admission: Option<Admission>,
}
pub(crate) type Tx = oneshot::Sender<Completion>;

/// Constructed solely by the explicit visit API below. Cloned commands can
/// claim only one reply and the weak lifetime is retired on leaving the page.
#[derive(Clone)]
pub struct ChatPolicyRequest {
    pub(crate) ticket: Ticket,
    pub(crate) started: Clock,
    owner: Weak<()>,
    reply: Arc<Mutex<Option<Tx>>>,
    pub(crate) wake: Arc<Wake>,
}
impl std::fmt::Debug for ChatPolicyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChatPolicyRequest(<scoped read>)")
    }
}
impl ChatPolicyRequest {
    pub(crate) fn claim(&self) -> Option<Tx> { self.reply.lock().ok()?.take() }
    pub(crate) fn current(&self, now: Clock) -> bool {
        self.ticket.scope.valid() && self.ticket.sequence != 0 && self.owner.strong_count() != 0
            && now.fresh(self.started, REQUEST_TTL)
    }
    pub(crate) fn finish(&self, tx: Tx, status: ChatPolicyStatus, admission: Option<Admission>) {
        if tx.send(Completion { ticket: self.ticket, status, observed: Clock::now(), admission }).is_ok() {
            (self.wake)();
        }
    }
    pub(crate) fn reject(&self, status: ChatPolicyStatus) {
        if let Some(tx) = self.claim() { self.finish(tx, status, None); }
    }
}

struct Pending { ticket: Ticket, started: Clock, _owner: Arc<()>, rx: oneshot::Receiver<Completion> }

/// Own exactly one native policy page visit. Dropping it cancels admission and
/// destroys the cached projection. Creation and polling NEVER send a request.
/// Call Client::try_read_chat_policy only on an explicit Read/Retry gesture.
pub struct ChatPolicyVisit {
    scope: ChatPolicyScope,
    sequence: u64,
    pending: Option<Pending>,
    cached: Option<Completion>,
    last: ChatPolicyStatus,
    wake: Option<Arc<Wake>>,
    retired: bool,
}
impl ChatPolicyVisit {
    pub fn new(scope: ChatPolicyScope) -> Option<Self> {
        scope.valid().then_some(Self { scope, sequence: 0, pending: None, cached: None,
            last: ChatPolicyStatus::NotRequested, wake: None, retired: false })
    }
    pub fn scope(&self) -> ChatPolicyScope { self.scope }
    pub fn revoke(&mut self) {
        self.pending = None; self.cached = None; self.wake = None;
        self.retired = true; self.last = ChatPolicyStatus::SessionChanged;
    }
    pub fn status(&mut self, state: &State) -> ChatPolicyStatus { self.status_with_clock(state, Clock::now) }
    #[cfg(test)]
    fn status_at(&mut self, state: &State, now: Clock) -> ChatPolicyStatus { self.status_with_clock(state, || now) }
    fn status_with_clock(&mut self, state: &State, clock: impl Fn() -> Clock) -> ChatPolicyStatus {
        if self.retired { return ChatPolicyStatus::SessionChanged; }
        if let Err(status) = self.scope.admission(state) {
            self.pending = None; self.cached = None; self.wake = None; self.last = status;
            if status == ChatPolicyStatus::SessionChanged { self.retired = true; }
            return status;
        }
        if let Some(pending) = self.pending.as_mut() {
            if !clock().fresh(pending.started, REQUEST_TTL) {
                self.pending = None; self.last = ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout);
            } else {
                match pending.rx.try_recv() {
                    Ok(reply) => {
                        let matches = reply.ticket == pending.ticket;
                        self.pending = None;
                        if matches { self.cached = Some(reply); }
                        else { self.last = ChatPolicyStatus::SessionChanged; }
                    }
                    Err(oneshot::error::TryRecvError::Empty) => return ChatPolicyStatus::Pending,
                    Err(oneshot::error::TryRecvError::Closed) => {
                        self.pending = None; self.last = ChatPolicyStatus::Failed(ChatPolicyFailure::Transport);
                    }
                }
            }
        }
        if let Some(reply) = self.cached.as_ref() {
            let current_ticket = reply.ticket == (Ticket { scope: self.scope, sequence: self.sequence });
            let requires_proof = matches!(reply.status, ChatPolicyStatus::Reported(_) | ChatPolicyStatus::MissingPreferences);
            let proof = reply.admission.as_ref().is_some_and(Admission::current);
            if !current_ticket || (reply.admission.is_some() && !proof)
                || (requires_proof && (!proof || !clock().fresh(reply.observed, READBACK_TTL))) {
                self.cached = None; self.last = ChatPolicyStatus::Expired;
            } else { return reply.status; }
        }
        if self.last == ChatPolicyStatus::Offline || self.last == ChatPolicyStatus::Restricted {
            self.last = ChatPolicyStatus::NotRequested;
        }
        self.last
    }
    /// After status(), the UI may schedule a local repaint of the next expiry.
    /// This is never a request timer; only a new explicit Read/Retry sends.
    pub fn repaint_after(&self) -> Option<Duration> { self.repaint_after_at(Clock::now()) }
    fn repaint_after_at(&self, now: Clock) -> Option<Duration> {
        if let Some(pending) = self.pending.as_ref() {
            return Some(now.remaining(pending.started, REQUEST_TTL).unwrap_or_default());
        }
        self.cached.as_ref().filter(|reply| matches!(reply.status,
            ChatPolicyStatus::Reported(_) | ChatPolicyStatus::MissingPreferences)).map(|reply|
                if reply.admission.as_ref().is_some_and(Admission::current) {
                    now.remaining(reply.observed, READBACK_TTL).unwrap_or_default()
                } else { Duration::ZERO })
    }
    pub(crate) fn begin(&mut self, state: &State, wake: Arc<Wake>) -> Option<ChatPolicyRequest> {
        let status = self.status(state);
        self.begin_checked(state, wake, Clock::now(), status)
    }
    #[cfg(test)]
    fn begin_at(&mut self, state: &State, wake: Arc<Wake>, now: Clock) -> Option<ChatPolicyRequest> {
        let status = self.status_at(state, now);
        self.begin_checked(state, wake, now, status)
    }
    fn begin_checked(&mut self, state: &State, wake: Arc<Wake>, now: Clock, status: ChatPolicyStatus) -> Option<ChatPolicyRequest> {
        if self.retired || self.scope.admission(state).is_err() || status == ChatPolicyStatus::Pending { return None; }
        let sequence = self.sequence.checked_add(1)?;
        self.sequence = sequence;
        let ticket = Ticket { scope: self.scope, sequence };
        let (tx, rx) = oneshot::channel();
        let owner = Arc::new(());
        let request = ChatPolicyRequest { ticket, started: now, owner: Arc::downgrade(&owner),
            reply: Arc::new(Mutex::new(Some(tx))), wake: wake.clone() };
        self.cached = None; self.last = ChatPolicyStatus::Pending; self.wake = Some(wake);
        self.pending = Some(Pending { ticket, started: now, _owner: owner, rx });
        Some(request)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn state(scope: ChatPolicyScope) -> State {
        let mut s = State::default();
        s.phase = Phase::LoggedIn;
        s.link = crate::Link::Online;
        s.steam_id = scope.owner;
        s.account = "fixture".into();
        s.launch_epoch = scope.login_epoch;
        s
    }
    fn tick(at: Clock, secs: u64) -> Clock {
        Clock { monotonic: at.monotonic + Duration::from_secs(secs), wall: at.wall + Duration::from_secs(secs) }
    }
    fn observed() -> ChatPolicyStatus {
        ChatPolicyStatus::Reported(ChatPolicyValues { text_filter_setting: ChatPolicyField::Value(ChatFilterSetting::Enabled),
            ignore_friends: ChatPolicyField::Value(false) })
    }

    #[test]
    fn w52_chat_policy_only_explicit_visit_and_once_claim_same_session_proof() {
        let scope = ChatPolicyScope::new(7, 9, 11).unwrap();
        assert!(ChatPolicyScope::new(0, 9, 11).is_none());
        let mut visit = ChatPolicyVisit::new(scope).unwrap();
        let mut state = state(scope);
        let now = Clock::now();
        let wake: Arc<Wake> = Arc::new(|| {});
        let mut lane = Lane::default();
        assert_eq!(visit.status_at(&state, now), ChatPolicyStatus::NotRequested);
        let request = visit.begin_at(&state, wake.clone(), now).unwrap();
        assert_eq!(request.ticket.scope, scope);
        assert_eq!(request.ticket.sequence, 1);
        assert_eq!(visit.status_at(&state, now), ChatPolicyStatus::Pending);
        assert!(visit.begin_at(&state, wake.clone(), now).is_none());
        let tx = request.claim().unwrap();
        assert!(request.clone().claim().is_none());
        let permit = lane.admit(&request.wake).unwrap();
        let current = permit.admission.clone();
        assert!(lane.admit(&request.wake).is_none());
        assert!(request.current(now));
        drop(permit);
        tx.send(Completion { ticket: request.ticket, status: observed(), observed: now,
            admission: Some(current.clone()) }).ok().unwrap();
        assert_eq!(visit.status_at(&state, tick(now, 1)), observed());
        assert_eq!(visit.repaint_after_at(tick(now, 1)), Some(Duration::from_secs(29)));
        assert!(current.current());
        lane.changed();
        assert!(!current.current());
        assert_eq!(visit.status_at(&state, tick(now, 1)), ChatPolicyStatus::Expired);

        // Explicit retry only; delayed old reply is no longer claimable, and
        // a real same-account replacement epoch invalidates this visit.
        let retry = visit.begin_at(&state, wake, tick(now, 2)).unwrap();
        assert_eq!(retry.ticket.sequence, 2);
        let tx = retry.claim().unwrap();
        let permit = lane.admit(&retry.wake).unwrap();
        let new_admission = permit.admission.clone();
        lane.retire();
        assert!(!new_admission.current());
        drop(permit);
        state.launch_epoch += 1;
        assert_eq!(visit.status_at(&state, tick(now, 3)), ChatPolicyStatus::SessionChanged);
        assert!(!retry.current(tick(now, 3)));
        assert!(tx.send(Completion { ticket: retry.ticket, status: observed(), observed: tick(now, 3),
            admission: Some(new_admission) }).is_err());
        assert_eq!(visit.status_at(&state, tick(now, 4)), ChatPolicyStatus::SessionChanged);
    }

    #[test]
    fn w52_chat_policy_expiry_retry_wrong_ticket_offline_and_no_custom_channel() {
        let scope = ChatPolicyScope::new(7, 9, 11).unwrap();
        let mut state = state(scope);
        let mut visit = ChatPolicyVisit::new(scope).unwrap();
        let now = Clock::now();
        let wake: Arc<Wake> = Arc::new(|| {});
        let request = visit.begin_at(&state, wake.clone(), now).unwrap();
        let tx = request.claim().unwrap();
        assert_eq!(visit.status_at(&state, tick(now, 15)), ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout));
        assert!(!request.current(tick(now, 15)));
        assert!(tx.send(Completion { ticket: request.ticket, status: observed(), observed: tick(now, 15), admission: None }).is_err());
        let retry = visit.begin_at(&state, wake.clone(), tick(now, 16)).unwrap();
        let tx = retry.claim().unwrap();
        let lane = Lane::default();
        let permit = lane.admit(&retry.wake).unwrap();
        let wrong = Ticket { scope: ChatPolicyScope { visit: 12, ..scope }, sequence: retry.ticket.sequence };
        tx.send(Completion { ticket: wrong, status: observed(), observed: tick(now, 17), admission: Some(permit.admission.clone()) }).ok().unwrap();
        assert_eq!(visit.status_at(&state, tick(now, 17)), ChatPolicyStatus::SessionChanged);
        drop(permit);

        let request = visit.begin_at(&state, wake.clone(), tick(now, 18)).unwrap();
        let tx = request.claim().unwrap();
        let permit = lane.admit(&request.wake).unwrap();
        tx.send(Completion { ticket: request.ticket, status: observed(), observed: tick(now, 18), admission: Some(permit.admission.clone()) }).ok().unwrap();
        drop(permit);
        assert_eq!(visit.status_at(&state, tick(now, 19)), observed());
        assert_eq!(visit.status_at(&state, tick(now, 48)), ChatPolicyStatus::Expired);
        assert!(!Clock { monotonic: now.monotonic, wall: now.wall - Duration::from_secs(1) }.fresh(now, READBACK_TTL));

        state.link = crate::Link::Offline;
        assert_eq!(visit.status_at(&state, tick(now, 49)), ChatPolicyStatus::Offline);
        assert!(visit.begin_at(&state, wake, tick(now, 49)).is_none());
        state.link = crate::Link::Online;
        assert_eq!(visit.status_at(&state, tick(now, 50)), ChatPolicyStatus::NotRequested);

        // UI/demo custom command channels cannot accidentally emit even a
        // read. Actual sender is never instantiated and no network is used.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = crate::Client::from_sender(tx);
        assert!(!client.try_read_chat_policy(&state, &mut visit, || {}));
        assert_eq!(visit.status(&state), ChatPolicyStatus::Restricted);
        assert!(rx.try_recv().is_err());
        let request = visit.begin_at(&state, Arc::new(|| {}), Clock::now()).unwrap();
        client.send(crate::Command::ReadChatPolicy(request));
        assert!(rx.try_recv().is_err());
        visit.revoke();
        assert_eq!(visit.status(&state), ChatPolicyStatus::SessionChanged);
    }
}
