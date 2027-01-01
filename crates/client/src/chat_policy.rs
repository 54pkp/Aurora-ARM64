//! Explicit current-session chat preference and optional, independently scoped word readback. No
//! moderation action, raw diagnostic, startup load, or unreviewed write.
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
    /// Steam's exclude-friends-from-text-filtering preference. This is not
    /// a Friends relationship and never grants contact or changes a block.
    pub ignore_friends: ChatPolicyField<bool>,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatPolicyFailure { Timeout, Transport, InvalidReply, ServerRejected, RateLimited, Changed, Unconfirmed }
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatPolicyStatus {
    NotRequested, Pending,
    /// The preferences container was reported; each field may still be missing/unrecognized.
    Reported(ChatPolicyValues), MissingPreferences,
    Restricted, Offline, SessionChanged, Expired, Busy, Failed(ChatPolicyFailure),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct Ticket { pub scope: ChatPolicyScope, pub sequence: u64 }

/// Only these two independently selected fields have an editable contract.
/// The historical Steam Labs opted-out value remains a readback, not a
/// manufactured fourth official editing option.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ChatPolicyEdit { Mode(ChatFilterSetting), ExcludeFriends(bool) }
impl ChatPolicyEdit {
    pub fn desired(self, prior: ChatPolicyValues) -> Option<ChatPolicyValues> {
        let ChatPolicyField::Value(mode) = prior.text_filter_setting else { return None; };
        let ChatPolicyField::Value(friends) = prior.ignore_friends else { return None; };
        match self {
            Self::Mode(new) if new != mode && new != ChatFilterSetting::SteamLabOptedOut =>
                Some(ChatPolicyValues { text_filter_setting: ChatPolicyField::Value(new), ..prior }),
            Self::ExcludeFriends(new) if new != friends =>
                Some(ChatPolicyValues { ignore_friends: ChatPolicyField::Value(new), ..prior }),
            _ => None,
        }
    }
}

/// An opaque review of one admitted readback; same values from another read,
/// session, connection or visit do not carry its one-use edit authority.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct ChatPolicyReview { ticket: Ticket, connection: u64, values: ChatPolicyValues }
impl std::fmt::Debug for ChatPolicyReview {
    fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result{
        f.write_str("ChatPolicyReview(<scoped>)")
    }
}
impl ChatPolicyReview {
    pub fn values(self) -> ChatPolicyValues { self.values }
}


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
pub(crate) struct Admission { lane: Lane, generation: u64, readback: Option<(u64,[u8;20])> }
impl Admission {
    pub(crate) fn set_readback(&mut self,connection:Option<u64>,wire:Option<[u8;20]>) {
        self.readback=connection.filter(|c|*c!=0).zip(wire);
    }
    pub(crate) fn same_wire(&self,wire:[u8;20])->bool{
        self.readback.is_some_and(|(_,digest)|digest==wire)
    }
    fn review_connection(&self)->Option<u64>{self.readback.map(|(connection,_)|connection)}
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
    pub(crate) fn admit_edit(&self, prior: &Admission, wake: &Arc<Wake>) -> Option<Permit> {
        if !Arc::ptr_eq(&self.0, &prior.lane.0) || prior.generation == 0 ||
            self.0.active.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_err() {
            return None;
        }
        let Some(next) = prior.generation.checked_add(1) else {
            self.0.active.store(false, Ordering::Release); return None;
        };
        // Atomic predecessor-to-successor admission: a changed hint, another
        // read, lost session or replacement lane cannot authorize an old edit.
        if self.0.generation.compare_exchange(prior.generation,next,Ordering::AcqRel,Ordering::Acquire).is_err() {
            self.0.active.store(false, Ordering::Release); return None;
        }
        if let Ok(mut slot) = self.0.wake.lock() { *slot = Some(Arc::downgrade(wake)); }
        Some(Permit { lane: self.clone(), admission: Admission { lane: self.clone(), generation: next, readback:None } })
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
        Some(Permit { lane: self.clone(), admission: Admission { lane: self.clone(), generation, readback:None } })
    }
}
pub(crate) struct Completion {
    ticket: Ticket,
    status: ChatPolicyStatus,
    observed: Clock,
    admission: Option<Admission>,
}
pub(crate) type Tx = oneshot::Sender<Completion>;

#[derive(Clone)]
pub(crate) struct ConfirmedEdit {
    pub(crate) prior: ChatPolicyValues,
    pub(crate) edit: ChatPolicyEdit,
    pub(crate) admission: Admission,
    pub(crate) observed: Clock,
}

/// Constructed solely by the explicit visit API below. Cloned commands can
/// claim only one reply and the weak lifetime is retired on leaving the page.
#[derive(Clone)]
pub struct ChatPolicyRequest {
    pub(crate) ticket: Ticket,
    pub(crate) started: Clock,
    pub(crate) connection: Option<u64>,
    pub(crate) edit: Option<ConfirmedEdit>,
    owner: Weak<()>,
    reply: Arc<Mutex<Option<Tx>>>,
    pub(crate) wake: Arc<Wake>,
}
impl std::fmt::Debug for ChatPolicyRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChatPolicyRequest(<scoped preference>)")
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

struct Pending { ticket: Ticket, started: Clock, is_edit:bool, _owner: Arc<()>, rx: oneshot::Receiver<Completion> }

/// Own exactly one native policy page visit. Dropping it cancels admission and
/// destroys the cached projection. Creation and polling NEVER send a request.
/// Call Client::try_read_chat_policy only on an explicit Read/Retry gesture.
pub struct ChatPolicyVisit {
    scope: ChatPolicyScope,
    sequence: u64,
    connection: Option<u64>,
    pending: Option<Pending>,
    cached: Option<Completion>,
    last: ChatPolicyStatus,
    wake: Option<Arc<Wake>>,
    retired: bool,
}
impl ChatPolicyVisit {
    pub fn new(scope: ChatPolicyScope) -> Option<Self> {
        scope.valid().then_some(Self { scope, sequence: 0, connection: None, pending: None, cached: None,
            last: ChatPolicyStatus::NotRequested, wake: None, retired: false })
    }
    pub fn scope(&self) -> ChatPolicyScope { self.scope }
    fn clear_observation(&mut self, status: ChatPolicyStatus) -> ChatPolicyStatus {
        self.connection = None;
        self.pending = None;
        self.cached = None;
        self.wake = None;
        self.last = status;
        status
    }
    pub fn revoke(&mut self) {
        self.clear_observation(ChatPolicyStatus::SessionChanged);
        self.retired = true;
    }
    pub fn status(&mut self, state: &State) -> ChatPolicyStatus { self.status_with_clock(state, Clock::now) }
    #[cfg(test)]
    fn status_at(&mut self, state: &State, now: Clock) -> ChatPolicyStatus { self.status_with_clock(state, || now) }
    fn status_with_clock(&mut self, state: &State, clock: impl Fn() -> Clock) -> ChatPolicyStatus {
        if self.retired { return ChatPolicyStatus::SessionChanged; }
        if let Err(status) = self.scope.admission(state) {
            if status == ChatPolicyStatus::SessionChanged { self.retired = true; }
            return self.clear_observation(status);
        }
        let Some(connection) = state.connection_attempt.filter(|connection| *connection != 0) else {
            return self.clear_observation(ChatPolicyStatus::Failed(ChatPolicyFailure::Transport));
        };
        // The actor can still be retiring its old lane when the state reducer
        // publishes a replacement connection. A valid ticket and lane alone
        // cannot authorize the old receipt on that new transport.
        if self.connection.is_some_and(|previous| previous != connection) {
            return self.clear_observation(ChatPolicyStatus::Expired);
        }
        if let Some(pending) = self.pending.as_mut() {
            if !clock().fresh(pending.started, REQUEST_TTL) {
                let cause=if pending.is_edit {ChatPolicyFailure::Unconfirmed}else{ChatPolicyFailure::Timeout};
                self.pending = None; self.last = ChatPolicyStatus::Failed(cause);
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
                        let cause=if pending.is_edit {ChatPolicyFailure::Unconfirmed}else{ChatPolicyFailure::Transport};
                        self.pending = None; self.last = ChatPolicyStatus::Failed(cause);
                    }
                }
            }
        }
        if let Some(reply) = self.cached.as_ref() {
            let current_ticket = reply.ticket == (Ticket { scope: self.scope, sequence: self.sequence });
            // Lack of proof can never turn an ambiguous acknowledged write
            // into success, nor hide its explicit refresh-required outcome.
            if current_ticket && reply.status==ChatPolicyStatus::Failed(ChatPolicyFailure::Unconfirmed){
                return reply.status;
            }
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
    /// Use one scoped observation for both native read-only rows and editing.
    /// Missing fields remain read-only; no failed or stale receipt yields review.
    pub fn status_and_review(&mut self, state: &State) -> (ChatPolicyStatus, Option<ChatPolicyReview>) {
        let status = self.status(state);
        let ChatPolicyStatus::Reported(values) = status else { return (status, None); };
        if !matches!(values.text_filter_setting, ChatPolicyField::Value(_))
            || !matches!(values.ignore_friends, ChatPolicyField::Value(_)) { return (status, None); }
        let Some(reply) = self.cached.as_ref() else { return (status, None); };
        let Some(connection) = reply.admission.as_ref().and_then(Admission::review_connection)
        else { return (status, None); };
        if state.connection_attempt != Some(connection) {
            self.revoke();
            return (ChatPolicyStatus::SessionChanged, None);
        }
        (status, Some(ChatPolicyReview { ticket: reply.ticket, connection, values }))
    }
    /// Keeps the published readback private to this exact native visit.
    pub fn review(&mut self, state: &State) -> Option<ChatPolicyReview> {
        self.status_and_review(state).1
    }
    /// Only a distinct explicit confirmation may consume the current review.
    /// Neither creating an offer nor editing a local draft queues a mutation.
    pub(crate) fn begin_edit(&mut self, state: &State, review: ChatPolicyReview,
        edit: ChatPolicyEdit, wake: Arc<Wake>) -> Option<ChatPolicyRequest> {
        if self.review(state) != Some(review) { return None; }
        edit.desired(review.values)?;
        let reply = self.cached.as_ref()?;
        let confirmed = ConfirmedEdit { prior: review.values, edit,
            admission: reply.admission.clone()?, observed: reply.observed };
        let now = Clock::now();
        if !confirmed.admission.current() || !now.fresh(confirmed.observed, READBACK_TTL) { return None; }
        self.begin_request(state,wake,now,ChatPolicyStatus::Reported(review.values),Some(confirmed))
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
        self.begin_request(state,wake,now,status,None)
    }
    fn begin_request(&mut self, state: &State, wake: Arc<Wake>, now: Clock,
        status: ChatPolicyStatus, edit: Option<ConfirmedEdit>) -> Option<ChatPolicyRequest> {
        if self.retired || self.scope.admission(state).is_err() || status == ChatPolicyStatus::Pending { return None; }
        let connection = state.connection_attempt.filter(|connection| *connection != 0)?;
        let sequence = self.sequence.checked_add(1)?;
        self.sequence = sequence;
        self.connection = Some(connection);
        let ticket = Ticket { scope: self.scope, sequence };
        let (tx, rx) = oneshot::channel();
        let owner = Arc::new(());
        let is_edit=edit.is_some();
        let request = ChatPolicyRequest { ticket, started: now, connection:Some(connection), edit, owner: Arc::downgrade(&owner),
            reply: Arc::new(Mutex::new(Some(tx))), wake: wake.clone() };
        self.cached = None; self.last = ChatPolicyStatus::Pending; self.wake = Some(wake);
        self.pending = Some(Pending { ticket, started: now, is_edit, _owner: owner, rx });
        Some(request)
    }
}


/// A private, memory-only readback from one explicit request. The server's
/// revision is optional; absence is not revision zero. Never derive Debug
/// over these account-specific strings or place them in global State.
pub struct TextFilterWords {
    pub(crate) banned: Vec<String>,
    pub(crate) clean: Vec<String>,
    pub(crate) revision: Option<u32>,
}
impl TextFilterWords {
    pub fn banned(&self) -> &[String] { &self.banned }
    pub fn clean(&self) -> &[String] { &self.clean }
    pub fn revision(&self) -> Option<u32> { self.revision }
}
impl std::fmt::Debug for TextFilterWords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TextFilterWords(<private>)")
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextFilterWordsStatus {
    NotRequested, Pending, Missing, Reported, NotDispatched, Unavailable(ChatPolicyStatus),
}
pub(crate) type WordsResult = Result<Option<TextFilterWords>, ChatPolicyStatus>;
enum WordsDelivery { Received(WordsResult), NotDispatched }
pub(crate) struct WordsCompletion {
    ticket: Ticket,
    connection: u64,
    observed: Clock,
    result: WordsDelivery,
    admission: Option<Admission>,
}
pub(crate) type WordsTx = oneshot::Sender<WordsCompletion>;

#[derive(Clone)]
pub struct TextFilterWordsRequest {
    pub(crate) ticket: Ticket,
    pub(crate) connection: u64,
    pub(crate) started: Clock,
    pub(crate) wake: Arc<Wake>,
    owner: Weak<()>,
    reply: Arc<Mutex<Option<WordsTx>>>,
}
impl std::fmt::Debug for TextFilterWordsRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TextFilterWordsRequest(<scoped read>)")
    }
}
impl TextFilterWordsRequest {
    pub(crate) fn current(&self, now: Clock) -> bool {
        self.ticket.scope.valid() && self.ticket.sequence != 0
            && self.owner.strong_count() != 0 && now.fresh(self.started, REQUEST_TTL)
    }
    pub(crate) fn claim(&self) -> Option<WordsTx> { self.reply.lock().ok()?.take() }
    pub(crate) fn finish(&self, tx: WordsTx, result: WordsResult, admission: Option<Admission>) {
        self.deliver(tx, WordsDelivery::Received(result), admission);
    }
    pub(crate) fn not_dispatched(&self, tx: WordsTx) { self.deliver(tx, WordsDelivery::NotDispatched, None); }
    fn deliver(&self, tx: WordsTx, result: WordsDelivery, admission: Option<Admission>) {
        if tx.send(WordsCompletion { ticket: self.ticket, connection: self.connection,
            observed: Clock::now(), result, admission }).is_ok() { (self.wake)(); }
    }
    pub(crate) fn reject(&self, status: ChatPolicyStatus) {
        if let Some(tx) = self.claim() { self.finish(tx, Err(status), None); }
    }
}

struct WordsPending { _owner: Arc<()>, rx: oneshot::Receiver<WordsCompletion>, started: Clock }

/// Explicit read only, separate from the two editable preferences. Opening
/// or polling this visit never requests words or retries a read.
pub struct TextFilterWordsVisit {
    scope: ChatPolicyScope,
    sequence: u64,
    connection: Option<u64>,
    retired: bool,
    pending: Option<WordsPending>,
    cached: Option<WordsCompletion>,
    last: TextFilterWordsStatus,
}
impl TextFilterWordsVisit {
    pub fn new(scope: ChatPolicyScope) -> Option<Self> {
        scope.valid().then_some(Self { scope, sequence: 0, connection: None, retired: false,
            pending: None, cached: None, last: TextFilterWordsStatus::NotRequested })
    }
    pub fn revoke(&mut self) { self.retired = true; self.clear(ChatPolicyStatus::SessionChanged); }
    fn clear(&mut self, reason: ChatPolicyStatus) -> TextFilterWordsStatus {
        self.clear_to(TextFilterWordsStatus::Unavailable(reason))
    }
    fn clear_to(&mut self, status: TextFilterWordsStatus) -> TextFilterWordsStatus {
        self.connection = None;
        self.pending = None;
        self.cached = None;
        self.last = status;
        self.last
    }
    pub fn status(&mut self, state: &State) -> TextFilterWordsStatus {
        self.status_impl(state, None)
    }
    fn status_impl(&mut self, state: &State, sampled: Option<Clock>) -> TextFilterWordsStatus {
        use TextFilterWordsStatus as W;
        if self.retired { return W::Unavailable(ChatPolicyStatus::SessionChanged); }
        if let Err(status) = self.scope.admission(state) {
            if status == ChatPolicyStatus::SessionChanged { self.retired = true; }
            return self.clear(status);
        }
        // UI witness is the *accepted* attempt floor after LoggedIn/LaunchEpoch.
        // The in-progress attempt is deliberately cleared on a successful login.
        let Some(connection) = state.store_preferences_connection()
            else { return self.clear(ChatPolicyStatus::Expired); };
        if self.connection.is_some_and(|old| old != connection) {
            return self.clear(ChatPolicyStatus::Expired);
        }
        if let Some(pend) = self.pending.as_mut() {
            if !sampled.unwrap_or_else(Clock::now).fresh(pend.started, REQUEST_TTL) {
                return self.clear(ChatPolicyStatus::Failed(ChatPolicyFailure::Timeout));
            }
            match pend.rx.try_recv() {
                Ok(receipt) => { self.cached = Some(receipt); self.pending = None; }
                Err(oneshot::error::TryRecvError::Empty) => return W::Pending,
                Err(oneshot::error::TryRecvError::Closed) =>
                    return self.clear(ChatPolicyStatus::Failed(ChatPolicyFailure::Transport)),
            }
        }
        if let Some(receipt) = &self.cached {
            if receipt.ticket != (Ticket { scope: self.scope, sequence: self.sequence })
                || receipt.connection != connection { return self.clear(ChatPolicyStatus::SessionChanged); }
            match &receipt.result {
                WordsDelivery::NotDispatched => return self.clear_to(W::NotDispatched),
                WordsDelivery::Received(Err(status)) => { let reason = *status; return self.clear(reason); }
                WordsDelivery::Received(Ok(_)) => {}
            }
            if !receipt.admission.as_ref().is_some_and(Admission::current)
                || !sampled.unwrap_or_else(Clock::now).fresh(receipt.observed, READBACK_TTL) { return self.clear(ChatPolicyStatus::Expired); }
            return if matches!(receipt.result, WordsDelivery::Received(Ok(Some(_)))) { W::Reported } else { W::Missing };
        }
        self.last
    }
    /// A borrowed value only, after rechecking the current account, login,
    /// connection, visit, actor generation and bounded receipt lifetime.
    pub fn words(&mut self, state: &State) -> Option<&TextFilterWords> {
        if self.status(state) != TextFilterWordsStatus::Reported { return None; }
        match &self.cached.as_ref()?.result { WordsDelivery::Received(Ok(words)) => words.as_ref(), _ => None }
    }
    pub(crate) fn begin(&mut self, state: &State, wake: Arc<Wake>) -> Option<TextFilterWordsRequest> {
        if self.status(state) == TextFilterWordsStatus::Pending || self.retired
            || self.scope.admission(state).is_err() { return None; }
        let connection = state.store_preferences_connection()?;
        self.sequence = self.sequence.checked_add(1)?;
        let ticket = Ticket { scope: self.scope, sequence: self.sequence };
        let started = Clock::now();
        let owner = Arc::new(());
        let (tx, rx) = oneshot::channel();
        let request = TextFilterWordsRequest { ticket, connection, started, wake,
            owner: Arc::downgrade(&owner), reply: Arc::new(Mutex::new(Some(tx))) };
        self.connection = Some(connection);
        self.cached = None;
        self.pending = Some(WordsPending { _owner: owner, rx, started });
        self.last = TextFilterWordsStatus::Pending;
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
        s.connection_attempt=Some(13);
        s
    }
    fn tick(at: Clock, secs: u64) -> Clock {
        Clock { monotonic: at.monotonic + Duration::from_secs(secs), wall: at.wall + Duration::from_secs(secs) }
    }
    fn authenticated_words_state(scope: ChatPolicyScope) -> State {
        let mut s = State::default();
        s.apply(&crate::Event::ConnectingScoped { attempt: 13 });
        s.apply(&crate::Event::LoggedIn { steam_id: scope.owner, account: "fixture".into() });
        s.apply(&crate::Event::LaunchEpoch { owner: scope.owner, epoch: scope.login_epoch });
        s.apply(&crate::Event::Link(crate::Link::Online));
        assert_eq!(s.connection_attempt, None);
        assert_eq!(s.store_preferences_connection(), Some(13));
        s
    }
    #[test]
    fn m42i_words_public_read_and_generic_send_reject_custom_channels() {
        let scope = ChatPolicyScope::new(7, 9, 11).unwrap();
        let s = authenticated_words_state(scope);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = crate::Client::from_sender(tx);
        let mut visit = TextFilterWordsVisit::new(scope).unwrap();
        assert!(!client.try_read_text_filter_words(&s, &mut visit, || {}));
        assert_eq!(visit.status(&s), TextFilterWordsStatus::Unavailable(ChatPolicyStatus::Restricted));
        assert!(rx.try_recv().is_err());
        let req = visit.begin(&s, Arc::new(|| {})).unwrap();
        client.send(crate::Command::ReadTextFilterWords(req));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn m42i_words_missing_snapshot_expires_and_cancel_does_not_repopulate_new_visit() {
        use TextFilterWordsStatus as W;
        let scope = ChatPolicyScope::new(7, 9, 11).unwrap();
        let s = authenticated_words_state(scope);
        let wake: Arc<Wake> = Arc::new(|| {});
        let lane = Lane::default();
        let mut visit = TextFilterWordsVisit::new(scope).unwrap();
        let req = visit.begin(&s, wake.clone()).unwrap();
        let tx = req.claim().unwrap();
        let permit = lane.admit(&wake).unwrap();
        let seen = Clock::now();
        tx.send(WordsCompletion { ticket: req.ticket, connection: 13, observed: seen,
            result: WordsDelivery::Received(Ok(None)), admission: Some(permit.admission.clone()) }).ok().unwrap();
        drop(permit);
        assert_eq!(visit.status(&s), W::Missing);
        assert!(visit.words(&s).is_none());
        assert_eq!(visit.status_impl(&s, Some(tick(seen, READBACK_TTL.as_secs()))),
            W::Unavailable(ChatPolicyStatus::Expired));
        let late = visit.begin(&s, wake.clone()).unwrap();
        let tx = late.claim().unwrap();
        drop(visit);
        let mut reopened = TextFilterWordsVisit::new(ChatPolicyScope::new(7, 9, 12).unwrap()).unwrap();
        assert!(!late.current(Clock::now()));
        late.finish(tx, Ok(None), None);
        assert_eq!(reopened.status(&s), W::NotRequested);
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
    #[test]
    fn w52_policy_transport_replacement_retires_published_and_late_readback() {
        let scope = ChatPolicyScope::new(7, 9, 11).unwrap();
        let (mut visit, mut state, lane, review) = ready_review(scope);
        let now = Clock::now();
        let wake: Arc<Wake> = Arc::new(|| {});
        state.connection_attempt = Some(14);
        assert_eq!(visit.status_at(&state, now), ChatPolicyStatus::Expired);
        assert!(visit.repaint_after_at(now).is_none());
        assert!(visit.begin_edit(&state, review, ChatPolicyEdit::ExcludeFriends(true), wake.clone()).is_none());
        state.connection_attempt = Some(13);
        assert_eq!(visit.status_at(&state, now), ChatPolicyStatus::Expired);

        let stale = visit.begin_at(&state, wake.clone(), now).unwrap();
        let stale_tx = stale.claim().unwrap();
        let permit = lane.admit(&stale.wake).unwrap();
        let mut proof = permit.admission.clone();
        proof.set_readback(stale.connection, Some([8; 20]));
        assert!(proof.current());
        drop(permit);
        // Queue the old result before the replacement is rendered, with its
        // lane still current. The receiver must discard it before polling.
        stale_tx.send(Completion { ticket: stale.ticket, status: observed(),
            observed: now, admission: Some(proof) }).ok().unwrap();
        state.connection_attempt = Some(14);
        assert_eq!(visit.status_at(&state, now), ChatPolicyStatus::Expired);
        assert!(!stale.current(now));

        let current = visit.begin_at(&state, wake.clone(), now).unwrap();
        let permit = lane.admit(&current.wake).unwrap();
        let mut proof = permit.admission.clone();
        proof.set_readback(current.connection, Some([9; 20]));
        let tx = current.claim().unwrap();
        drop(permit);
        tx.send(Completion { ticket: current.ticket, status: observed(),
            observed: now, admission: Some(proof) }).ok().unwrap();
        assert_eq!(visit.status_at(&state, now), observed());
        assert_eq!(visit.review(&state).unwrap().connection, 14);

        for no_connection in [None, Some(0)] {
            state.connection_attempt = no_connection;
            assert_eq!(visit.status_at(&state, now), ChatPolicyStatus::Failed(ChatPolicyFailure::Transport));
            assert!(visit.begin_at(&state, wake.clone(), now).is_none());
        }
        state.steam_id += 1;
        assert_eq!(visit.status_at(&state, now), ChatPolicyStatus::SessionChanged);
    }
    fn ready_review(scope:ChatPolicyScope)->(ChatPolicyVisit,State,Lane,ChatPolicyReview){
        let mut visit=ChatPolicyVisit::new(scope).unwrap();
        let state=state(scope);
        let lane=Lane::default();
        let request=visit.begin(&state,Arc::new(||{})).unwrap();
        let permit=lane.admit(&request.wake).unwrap();
        let mut admission=permit.admission.clone();
        admission.set_readback(state.connection_attempt,Some([7;20]));
        let tx=request.claim().unwrap();drop(permit);
        request.finish(tx,observed(),Some(admission));
        let review=visit.review(&state).unwrap();
        (visit,state,lane,review)
    }

    #[test]
    fn w52_chat_policy_edit_is_one_review_exact_connection_and_lane(){
        let scope=ChatPolicyScope::new(7,9,11).unwrap();
        let (mut visit,mut state,_lane,review)=ready_review(scope);
        let edit=ChatPolicyEdit::ExcludeFriends(true);
        assert!(edit.desired(review.values()).is_some());
        assert!(ChatPolicyEdit::Mode(ChatFilterSetting::Enabled).desired(review.values()).is_none());
        assert!(ChatPolicyEdit::Mode(ChatFilterSetting::SteamLabOptedOut).desired(review.values()).is_none());
        state.connection_attempt=Some(14);
        assert!(visit.review(&state).is_none());
        assert!(visit.begin_edit(&state,review,edit,Arc::new(||{})).is_none());
        state.connection_attempt=Some(13);
        assert!(visit.review(&state).is_none(),"observed replacement retires rather than reviving old proof");
        let (mut visit,state,lane,review)=ready_review(ChatPolicyScope::new(7,9,14).unwrap());
        let request=visit.begin_edit(&state,review,edit,Arc::new(||{})).unwrap();
        assert!(visit.begin_edit(&state,review,edit,Arc::new(||{})).is_none());
        let confirmed=request.edit.as_ref().unwrap();
        assert!(confirmed.admission.same_wire([7;20]));
        assert!(!confirmed.admission.same_wire([8;20]));
        assert!(Lane::default().admit_edit(&confirmed.admission,&request.wake).is_none());
        let permit=lane.admit_edit(&confirmed.admission,&request.wake).unwrap();
        assert!(!confirmed.admission.current());
        let tx=request.claim().unwrap();
        assert!(request.clone().claim().is_none());
        visit.revoke();assert!(!request.current(Clock::now()));assert!(tx.is_closed());
        drop(permit);
        assert!(lane.admit_edit(&confirmed.admission,&request.wake).is_none());
    }

    #[test]
    fn w52_chat_policy_edit_rejects_changed_hint_offline_and_untrusted_custom_sender(){
        let scope=ChatPolicyScope::new(7,9,12).unwrap();
        let (mut visit,mut state,lane,review)=ready_review(scope);
        let edit=ChatPolicyEdit::Mode(ChatFilterSetting::EnabledAllowProfanity);
        let request=visit.begin_edit(&state,review,edit,Arc::new(||{})).unwrap();
        lane.changed();
        assert!(lane.admit_edit(&request.edit.as_ref().unwrap().admission,&request.wake).is_none());
        request.reject(ChatPolicyStatus::Failed(ChatPolicyFailure::Changed));
        assert_eq!(visit.status(&state),ChatPolicyStatus::Failed(ChatPolicyFailure::Changed));
        assert!(visit.review(&state).is_none());

        let (mut visit,_,_,review)=ready_review(scope);
        state.link=crate::Link::Offline;
        assert!(visit.begin_edit(&state,review,edit,Arc::new(||{})).is_none());
        assert_eq!(visit.status(&state),ChatPolicyStatus::Offline);

        let (mut visit,state,_,review)=ready_review(scope);
        let (tx,mut rx)=tokio::sync::mpsc::unbounded_channel();
        let client=crate::Client::from_sender(tx);
        assert!(!client.try_edit_chat_policy(&state,&mut visit,review,edit,||{}));
        assert_eq!(visit.status(&state),ChatPolicyStatus::Restricted);
        assert!(rx.try_recv().is_err(),"custom output cannot issue any edit");
    }

    #[test]
    fn w52_chat_policy_edit_timeout_is_unconfirmed_and_cannot_replay(){
        let scope=ChatPolicyScope::new(7,9,13).unwrap();
        let (mut visit,state,lane,review)=ready_review(scope);
        let request=visit.begin_edit(&state,review,ChatPolicyEdit::ExcludeFriends(true),Arc::new(||{})).unwrap();
        let permit=lane.admit_edit(&request.edit.as_ref().unwrap().admission,&request.wake).unwrap();
        let tx=request.claim().unwrap();
        assert_eq!(visit.status_at(&state,tick(request.started,15)),ChatPolicyStatus::Failed(ChatPolicyFailure::Unconfirmed));
        assert!(!request.current(tick(request.started,15)));assert!(tx.is_closed());
        assert!(visit.begin_edit(&state,review,ChatPolicyEdit::ExcludeFriends(true),Arc::new(||{})).is_none());
        drop(permit);
    }

}
