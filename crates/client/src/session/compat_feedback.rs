//! Per-app compatibility feedback. The CM, request lifetime and app are bound
//! when the session opens a visit; finishing consumes that visit. No Web fallback.
use super::super::discovery_preferences::AuthenticatedStore;
use crate::discovery::QueueReadLane;
use model::{AppId, SteamId};
use net::{Connection, Packet, emsg};
use prost::Message;
use std::{future::Future, num::NonZeroU32, sync::Weak, time::Duration};

const READ: &str = "Store.ShouldPromptForCompatibilityFeedback#1";
const SET: &str = "Store.SetCompatibilityFeedback#1";
const LIMIT: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opinion {
    Unset,
    Agree,
    Disagree,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct State {
    /// This app's prompt decision, not permission or the account's global opt-in.
    /// Those global preferences have their own Store.UserPreferences field 12
    /// (provide_deck_feedback); neither feedback RPC reads or changes it.
    pub prompt: Option<bool>,
    pub eligible: Option<bool>,
    /// Absent is unknown, not an affirmative answer. No read RPC returns reason bits.
    pub existing: Option<Opinion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum Reason {
    Performance = 1,
    Stability = 2,
    Legibility = 4,
    Input = 8,
    Other = 16,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Reasons(u32);
impl Reasons {
    pub fn selected(items: impl IntoIterator<Item = Reason>) -> Self {
        Self(items.into_iter().fold(0, |bits, item| bits | item as u32))
    }
    /// Only the explicitly selected local reasons, never a server readback.
    pub fn contains(self, reason: Reason) -> bool {
        self.0 & reason as u32 != 0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Agree,
    Disagree(Reasons),
    Ignore,
}
impl Choice {
    fn fields(self) -> (Opinion, i32, Option<u32>) {
        match self {
            Self::Agree => (Opinion::Agree, 1, None),
            Self::Disagree(bits) => (Opinion::Disagree, 2, Some(bits.0)),
            Self::Ignore => (Opinion::Ignore, 3, None),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(in crate::session) enum Decision {
    Cancel,
    Confirm(Choice),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::session) enum Outcome {
    Cancelled,
    /// No new submission was made. Reason bits cannot be inferred.
    AlreadyRecordedOpinion(State),
    /// The service accepted SET and separately returned this opinion; not a reasons readback.
    ConfirmedOpinion(State),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidApp,
    AlreadyHandled,
    Expired,
    Busy,
    NotEligible,
    Changed,
    InvalidResponse,
    Unavailable,
    Rejected(i32),
    /// A write may have taken effect. Never repeat it automatically.
    Unverified,
}

fn decode_state(body: &[u8]) -> Result<State, Error> {
    if body.is_empty() || body.len() > LIMIT {
        return Err(Error::InvalidResponse);
    }
    // Prost's bool decoder treats any nonzero integer as true and uses
    // last-value-wins for duplicate scalars. Neither is admissible consent
    // evidence. Unknown forward-compatible fields alone are not a readback.
    use prost::encoding::{self, DecodeContext, WireType};
    let mut raw = body;
    let mut seen = 0u8;
    while !raw.is_empty() {
        let (tag, ty) = encoding::decode_key(&mut raw).map_err(|_| Error::InvalidResponse)?;
        if (1..=3).contains(&tag) {
            let bit = 1u8 << (tag - 1);
            if ty != WireType::Varint || seen & bit != 0 {
                return Err(Error::InvalidResponse);
            }
            let value = encoding::decode_varint(&mut raw).map_err(|_| Error::InvalidResponse)?;
            if value > if tag == 3 { 3 } else { 1 } {
                return Err(Error::InvalidResponse);
            }
            seen |= bit;
        } else {
            encoding::skip_field(ty, tag, &mut raw, DecodeContext::default())
                .map_err(|_| Error::InvalidResponse)?;
        }
    }
    if seen == 0 {
        return Err(Error::InvalidResponse);
    }
    let v = proto::CSteamDeckCompatibilityShouldPromptResponse::decode(body)
        .map_err(|_| Error::InvalidResponse)?;
    let existing = match v.existing_feedback {
        None => None,
        Some(0) => Some(Opinion::Unset),
        Some(1) => Some(Opinion::Agree),
        Some(2) => Some(Opinion::Disagree),
        Some(3) => Some(Opinion::Ignore),
        _ => return Err(Error::InvalidResponse),
    };
    Ok(State {
        prompt: v.prompt,
        eligible: v.feedback_eligible,
        existing,
    })
}

// request_with on this very Connection registers a fresh job and only yields a
// packet addressed to its jobid_source. Also verify the service envelope and
// explicit EResult; the empty SetFeedback response *body* alone proves nothing.
fn service_result(owner: SteamId, name: &str, p: &Packet) -> Result<(), Error> {
    if p.emsg != emsg::SERVICE_METHOD_RESPONSE
        || !p
            .header
            .jobid_target
            .is_some_and(|id| id != 0 && id != proto::NO_JOB)
        || p.header.steamid.is_some_and(|id| id != owner)
        || p.header
            .target_job_name
            .as_deref()
            .is_some_and(|n| n != name)
        || p.body.len() > LIMIT
    {
        return Err(Error::InvalidResponse);
    }
    match p.header.eresult {
        Some(net::eresult::OK) => Ok(()),
        Some(code) => Err(Error::Rejected(code)),
        None => Err(Error::InvalidResponse),
    }
}

trait Wire {
    fn read(&self, app: NonZeroU32) -> impl Future<Output = Result<State, Error>> + Send;
    fn set(
        &self,
        app: NonZeroU32,
        choice: Choice,
    ) -> impl Future<Output = Result<(), Error>> + Send;
}

struct Service {
    // The existing AuthenticatedStore guard and exact same Connection, not an
    // anonymous Store client. Its generic RPC is intentionally private.
    auth: AuthenticatedStore,
    conn: Connection,
    owner: SteamId,
}
impl Service {
    async fn call(&self, name: &'static str, body: &impl Message) -> Result<Packet, Error> {
        if !self.auth.is_live() {
            return Err(Error::Expired);
        }
        let header = proto::CMsgProtoBufHeader {
            steamid: Some(self.owner),
            target_job_name: Some(name.to_owned()),
            ..Default::default()
        };
        let p = self
            .conn
            .request_with(emsg::SERVICE_METHOD_CALL_FROM_CLIENT, header, body)
            .await
            .map_err(|_| Error::Unavailable)?;
        if !self.auth.is_live() {
            return Err(Error::Expired);
        }
        service_result(self.owner, name, &p)?;
        Ok(p)
    }
}
fn set_body(app: NonZeroU32, choice: Choice) -> proto::CSteamDeckCompatibilitySetFeedbackRequest {
    let (_, feedback, feedback_details) = choice.fields();
    proto::CSteamDeckCompatibilitySetFeedbackRequest {
        appid: Some(app.get()),
        feedback: Some(feedback),
        feedback_details,
    }
}
impl Wire for Service {
    async fn read(&self, app: NonZeroU32) -> Result<State, Error> {
        let req = proto::CSteamDeckCompatibilityShouldPromptRequest {
            appid: Some(app.get()),
        };
        let p = self.call(READ, &req).await?;
        decode_state(&p.body)
    }
    async fn set(&self, app: NonZeroU32, choice: Choice) -> Result<(), Error> {
        let p = self.call(SET, &set_body(app, choice)).await?;
        proto::CSteamDeckCompatibilitySetFeedbackResponse::decode(p.body.as_slice())
            .map_err(|_| Error::InvalidResponse)?;
        Ok(())
    }
}

// Production constructs only the authenticated Steam transport. The synthetic
// tape is compiled exclusively into offline tests and cannot be selected by UI.
enum Transport {
    Steam(Service),
    #[cfg(test)]
    Fixture(std::sync::Arc<tests::Tape>),
}
impl Transport {
    fn live(&self) -> bool {
        match self {
            Self::Steam(s) => s.auth.is_live(),
            #[cfg(test)]
            Self::Fixture(_) => true,
        }
    }
}
impl Wire for Transport {
    async fn read(&self, app: NonZeroU32) -> Result<State, Error> {
        match self {
            Self::Steam(s) => s.read(app).await,
            #[cfg(test)]
            Self::Fixture(t) => t.read(app).await,
        }
    }
    async fn set(&self, app: NonZeroU32, choice: Choice) -> Result<(), Error> {
        match self {
            Self::Steam(s) => s.set(app, choice).await,
            #[cfg(test)]
            Self::Fixture(t) => t.set(app, choice).await,
        }
    }
}

fn live(current: &impl Fn() -> bool) -> Result<(), Error> {
    if current() {
        Ok(())
    } else {
        Err(Error::Expired)
    }
}
async fn read_current(
    wire: &impl Wire,
    app: NonZeroU32,
    current: &impl Fn() -> bool,
) -> Result<State, Error> {
    live(current)?;
    let state = wire.read(app).await;
    live(current)?;
    state
}
// One guard per request, not per RPC or refresh. An explicit cancellation is
// allowed up to the write boundary, but a late cancellation cannot retract it.
#[derive(Default)]
struct Attempt(std::sync::atomic::AtomicU8);
impl Attempt {
    const OPEN: u8 = 0;
    const CHECKING: u8 = 1;
    const SENT: u8 = 2;
    const CANCELLED: u8 = 3;

    fn enter(&self) -> Result<bool, Error> {
        use std::sync::atomic::Ordering::*;
        match self
            .0
            .compare_exchange(Self::OPEN, Self::CHECKING, AcqRel, Acquire)
        {
            Ok(_) => Ok(true),
            Err(Self::CANCELLED) => Ok(false),
            Err(_) => Err(Error::AlreadyHandled),
        }
    }
    fn send_once(&self) -> bool {
        use std::sync::atomic::Ordering::*;
        self.0
            .compare_exchange(Self::CHECKING, Self::SENT, AcqRel, Acquire)
            .is_ok()
    }
    fn cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire) == Self::CANCELLED
    }
    fn cancel(&self) -> Result<Outcome, Error> {
        use std::sync::atomic::Ordering::*;
        match self.0.fetch_update(AcqRel, Acquire, |v| {
            matches!(v, Self::OPEN | Self::CHECKING).then_some(Self::CANCELLED)
        }) {
            Ok(_) | Err(Self::CANCELLED) => Ok(Outcome::Cancelled),
            Err(_) => Err(Error::AlreadyHandled),
        }
    }
}
async fn finish_once(
    wire: &impl Wire,
    app: NonZeroU32,
    seen: State,
    decision: Decision,
    attempt: &Attempt,
    current: &impl Fn() -> bool,
) -> Result<Outcome, Error> {
    let Decision::Confirm(choice) = decision else {
        return attempt.cancel();
    };
    if !attempt.enter()? {
        return Ok(Outcome::Cancelled);
    }
    live(current)?;
    if seen.eligible != Some(true) {
        return Err(Error::NotEligible);
    }
    let fresh = read_current(wire, app, current).await?;
    if attempt.cancelled() {
        return Ok(Outcome::Cancelled);
    }
    if fresh.eligible != Some(true) {
        return Err(Error::NotEligible);
    }
    let wanted = Some(choice.fields().0);
    if fresh.existing == wanted {
        return Ok(Outcome::AlreadyRecordedOpinion(fresh));
    }
    if fresh.existing != seen.existing {
        return Err(Error::Changed);
    }
    live(current)?;
    // From this point on, timeout, cancellation, malformed ACK and a stale
    // connection mean "not verified", not "the write did not happen".
    if !attempt.send_once() {
        return Ok(Outcome::Cancelled);
    }
    let ack = wire.set(app, choice).await;
    if !current() {
        return Err(Error::Unverified);
    }
    match ack {
        Err(Error::Rejected(code)) => return Err(Error::Rejected(code)),
        Err(_) => return Err(Error::Unverified),
        Ok(()) => {}
    }
    let after = read_current(wire, app, current)
        .await
        .map_err(|_| Error::Unverified)?;
    // Fresh eligibility authorized the write, not its readback. Keep the
    // independently returned post-write eligibility/prompt exactly as sent.
    if after.existing != wanted {
        return Err(Error::Unverified);
    }
    Ok(Outcome::ConfirmedOpinion(after))
}

/// Bind once per UI request identity. All refreshes, including separately
/// delivered dispatch commands, must use this same request. Its gate is not
/// reset by a new read, an ambiguous ACK, or another copy of the handle.
pub(in crate::session) struct Request {
    service: Transport,
    deadline: std::time::Instant,
    lane: QueueReadLane,
    presentation: Weak<()>,
    app: NonZeroU32,
    attempt: Attempt,
}
impl Request {
    pub(in crate::session) fn bind(
        conn: Connection,
        lane: QueueReadLane,
        owner: SteamId,
        app: AppId,
        presentation: Weak<()>,
        deadline: std::time::Instant,
    ) -> Result<std::sync::Arc<Self>, Error> {
        let app = NonZeroU32::new(app).ok_or(Error::InvalidApp)?;
        let service = Service {
            auth: AuthenticatedStore::new(conn.clone(), owner),
            conn,
            owner,
        };
        let request = Self {
            service: Transport::Steam(service),
            deadline,
            lane,
            presentation,
            app,
            attempt: Attempt::default(),
        };
        live(&|| request.current())?;
        Ok(std::sync::Arc::new(request))
    }
    pub(in crate::session) fn app_id(&self) -> AppId {
        self.app.get()
    }
    fn current(&self) -> bool {
        self.lane.is_live()
            && self.presentation.strong_count() > 0
            && self.service.live()
            && std::time::Instant::now() < self.deadline
    }
    pub(in crate::session) async fn read(self: &std::sync::Arc<Self>) -> Result<Visit, Error> {
        live(&|| self.current())?;
        let _guard = tokio::time::timeout(Duration::from_secs(12), self.lane.serial())
            .await
            .map_err(|_| Error::Busy)?;
        let seen = read_current(&self.service, self.app, &|| self.current()).await?;
        Ok(Visit {
            request: self.clone(),
            seen,
        })
    }
    /// Cancellation can beat a pending recheck. Once SET is in flight it
    /// cannot be withdrawn, and this does not pretend otherwise.
    pub(in crate::session) fn cancel(&self) -> Result<Outcome, Error> {
        self.attempt.cancel()
    }
}

/// A non-cloneable observation bound to its original session, app and request.
pub(in crate::session) struct Visit {
    request: std::sync::Arc<Request>,
    seen: State,
}
impl Visit {
    /// Cached observation for this still-current visit only. Never use it to
    /// authorize a write; finish always makes a fresh authenticated read.
    pub(in crate::session) fn state(&self) -> Result<State, Error> {
        live(&|| self.request.current())?;
        Ok(self.seen)
    }
    pub(in crate::session) async fn finish(self, decision: Decision) -> Result<Outcome, Error> {
        let r = &self.request;
        if matches!(decision, Decision::Cancel) {
            return r.cancel();
        }
        let current = || r.current();
        live(&current)?;
        // Serialize revalidation, the sole write, and independent readback.
        let _guard = tokio::time::timeout(Duration::from_secs(12), r.lane.serial())
            .await
            .map_err(|_| Error::Busy)?;
        finish_once(&r.service, r.app, self.seen, decision, &r.attempt, &current).await
    }
}

// Presentation-only state. This never enters the global event broadcast,
// a disk cache, tracing, or an extension's cross-account event stream.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Event {
    Loading,
    Ready(State),
    /// A local draft. This state never invokes either service.
    Reviewing {
        observed: State,
        choice: Choice,
    },
    Submitting,
    Cancelled,
    /// No SET was sent; Steam reported the same opinion before submission.
    AlreadyRecordedOpinion(State),
    /// A separate, current read matched the accepted SET. Reasons are not echoed.
    ConfirmedOpinion(State),
    /// Unverified means a write may have taken effect. Do not retry.
    Failed(Error),
}

// Diagnostics must not expose a person's answer, draft, reason bits or flags.
impl std::fmt::Debug for Event {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Loading => "Loading",
            Self::Ready(_) => "Ready",
            Self::Reviewing { .. } => "Reviewing",
            Self::Submitting => "Submitting",
            Self::Cancelled => "Cancelled",
            Self::AlreadyRecordedOpinion(_) => "AlreadyRecordedOpinion",
            Self::ConfirmedOpinion(_) => "ConfirmedOpinion",
            Self::Failed(_) => "Failed",
        })
    }
}

#[derive(Clone, Copy)]
struct Scope {
    owner: SteamId,
    epoch: u64,
    app: AppId,
}
impl Scope {
    fn allows(self, owner: SteamId, epoch: u64, online: bool) -> bool {
        online
            && self.owner != 0
            && self.epoch != 0
            && self.app != 0
            && self.owner == owner
            && self.epoch == epoch
    }
    fn on(self, state: &crate::State, app: AppId) -> bool {
        self.app == app
            && state.phase == crate::state::Phase::LoggedIn
            && self.allows(
                state.steam_id,
                state.launch_epoch,
                state.link == crate::Link::Online,
            )
    }
}

const VISIT_LIFETIME: Duration = Duration::from_secs(120);
type Inbox = tokio::sync::mpsc::UnboundedReceiver<Reply>;
type Outbox = tokio::sync::mpsc::UnboundedSender<Reply>;

/// Proof of the precise option shown at this visit's confirmation step.
/// Replaced by every new review (even the same choice); not serializable
/// or constructible by a consumer and cannot be used on a different page.
pub struct Review {
    id: std::sync::Arc<()>,
    choice: Choice,
}
impl Review {
    pub fn choice(&self) -> Choice {
        self.choice
    }
}

/// Non-cloneable page lifetime. Open once on entry to game Properties or
/// Detail; keep it across frames, and drop on exit. Two pages get independent
/// inboxes, cancellation gates and visit authority, even for the same app.
pub struct View {
    scope: Scope,
    life: Option<std::sync::Arc<()>>,
    deadline: std::time::Instant,
    inbox: Inbox,
    outbox: Outbox,
    event: Event,
    review_id: Option<Weak<()>>,
    observed: Option<Visit>,
    bound: Option<std::sync::Arc<Request>>,
}
/// Opaque, non-owning test witness for the exact still-live View that
/// minted an Open. Available only to native unit/desktop test fixtures.
/// No command contents, ownership, action constructor or claim escapes.
#[cfg(any(test, feature = "desktop-chat-roster-test"))]
#[doc(hidden)]
pub struct TestOpenProof {
    scope: Scope,
    life: Weak<()>,
    deadline: std::time::Instant,
}

#[cfg(any(test, feature = "desktop-chat-roster-test"))]
impl TestOpenProof {
    pub fn matches(&self, command: &crate::Command) -> bool {
        self.matches_at(command, std::time::Instant::now)
    }

    fn matches_at(&self, command: &crate::Command, now: impl FnOnce() -> std::time::Instant) -> bool {
        self.inspect_open(command, |work| work.life.strong_count() != 0
            && now() < work.deadline && !work.outbox.is_closed())
    }

    // Identity and the one-claim cell are common to both test verdicts.
    // This helper is never exposed as an independent payload accessor.
    fn inspect_open(&self, command: &crate::Command, inspect: impl FnOnce(&Work) -> bool) -> bool {
        let crate::Command::CompatibilityFeedback(dispatch) = command else { return false; };
        // The same mutex used by the actor's sole claim. No take, upgrade,
        // payload, or retained guard escapes either observation.
        dispatch.0.lock().ok().is_some_and(|slot| slot.as_ref().is_some_and(|work|
            matches!(&work.action, Action::Open)
                && (work.scope.owner, work.scope.epoch, work.scope.app)
                    == (self.scope.owner, self.scope.epoch, self.scope.app)
                && Weak::ptr_eq(&self.life, &work.life)
                && work.deadline == self.deadline && inspect(work)))
    }

    /// Historical exact still-unclaimed Open, already retired by its
    /// original View. Test telemetry only: it is never a live match.
    /// Caller must independently witness the original live enqueue and
    /// the same-frame competing retirement. Expiry alone does not qualify.
    pub fn matches_retired(&self, command: &crate::Command) -> bool {
        self.matches_retired_at(command, std::time::Instant::now)
    }

    fn matches_retired_at(&self, command: &crate::Command, now: impl FnOnce() -> std::time::Instant) -> bool {
        self.inspect_open(command, |work| work.life.strong_count() == 0
            && work.outbox.is_closed() && now() < work.deadline)
    }

    /// Non-owning identity check for the live View about to be retired.
    /// No access to the command or private payload is returned.
    pub fn matches_live_view(&self, view: &View) -> bool {
        view.test_open_proof(self.scope.owner, self.scope.epoch, self.scope.app)
            .is_some_and(|other| Weak::ptr_eq(&self.life, &other.life)
                && self.deadline == other.deadline)
    }
}

impl View {
    #[cfg(any(test, feature = "desktop-chat-roster-test"))]
    #[doc(hidden)]
    pub fn test_open_proof(&self, owner: SteamId, epoch: u64, app: AppId) -> Option<TestOpenProof> {
        if (owner, epoch, app) != (self.scope.owner, self.scope.epoch, self.scope.app) || !matches!(self.event, Event::Loading) || std::time::Instant::now() >= self.deadline {
            return None;
        }
        Some(TestOpenProof {
            scope: self.scope,
            life: std::sync::Arc::downgrade(self.life.as_ref()?),
            deadline: self.deadline,
        })
    }

    pub(crate) fn open(state: &crate::State, app: AppId) -> Option<(Self, crate::Command)> {
        let scope = Scope {
            owner: state.steam_id,
            epoch: state.launch_epoch,
            app,
        };
        if !scope.on(state, app) {
            return None;
        }
        let (outbox, inbox) = tokio::sync::mpsc::unbounded_channel();
        let view = Self {
            scope,
            life: Some(std::sync::Arc::new(())),
            deadline: std::time::Instant::now() + VISIT_LIFETIME,
            inbox,
            outbox,
            event: Event::Loading,
            review_id: None,
            observed: None,
            bound: None,
        };
        let command = view.command(Action::Open)?;
        Some((view, command))
    }
    fn command(&self, action: Action) -> Option<crate::Command> {
        let work = Work {
            scope: self.scope,
            life: std::sync::Arc::downgrade(self.life.as_ref()?),
            deadline: self.deadline,
            outbox: self.outbox.clone(),
            action,
        };
        Some(crate::Command::CompatibilityFeedback(Dispatch(
            std::sync::Arc::new(std::sync::Mutex::new(Some(work))),
        )))
    }
    /// Poll a private typed event for this page only. All projections, even
    /// cached readbacks, require the currently displayed game and login.
    pub fn poll(&mut self, state: &crate::State, app: AppId) -> Event {
        if !self.scope.on(state, app) {
            // Foreign scope sees only Expired. Do not close an already retired
            // non-opinion outcome again: this would erase a possible SET or
            // explicit cancellation before the old host can withdraw it.
            if self.life.is_some()
                || !matches!(self.event, Event::Cancelled | Event::Failed(Error::Unverified))
            {
                self.close(Event::Failed(Error::Expired));
            }
            return Event::Failed(Error::Expired);
        }
        if let Some(r) = &self.bound {
            if !r.lane.is_live() || !r.service.live() {
                return self.close(Event::Failed(Error::Expired));
            }
        }
        if self.life.is_none() {
            return self.event;
        }
        if std::time::Instant::now() >= self.deadline
            && matches!(
                self.event,
                Event::Loading | Event::Ready(_) | Event::Reviewing { .. } | Event::Submitting
            )
        {
            return self.close(Event::Failed(Error::Expired));
        }
        while let Ok(reply) = self.inbox.try_recv() {
            match (self.event, reply) {
                (Event::Loading, Reply::Read(Ok(visit))) => match visit.state() {
                    Ok(seen) => {
                        self.bound = Some(visit.request.clone());
                        self.observed = Some(visit);
                        self.event = Event::Ready(seen);
                    }
                    Err(e) => self.event = Event::Failed(e),
                },
                (Event::Loading, Reply::Read(Err(e))) => self.event = Event::Failed(e),
                (Event::Submitting, Reply::Finished(result)) => {
                    self.event = match result {
                        Ok(Outcome::ConfirmedOpinion(s)) => Event::ConfirmedOpinion(s),
                        Ok(Outcome::AlreadyRecordedOpinion(s)) => Event::AlreadyRecordedOpinion(s),
                        Ok(Outcome::Cancelled) => Event::Cancelled,
                        Err(e) => Event::Failed(e),
                    }
                }
                _ => {} // A closed page/consumed operation never accepts another receipt.
            }
        }
        self.event
    }
    /// Select or revise a draft, without sending a command. Eligibility,
    /// whether Steam recommends asking, and any recorded opinion stay distinct.
    pub fn review(&mut self, state: &crate::State, app: AppId, choice: Choice) -> Option<Review> {
        let seen = match self.poll(state, app) {
            Event::Ready(s) | Event::Reviewing { observed: s, .. } => s,
            _ => return None,
        };
        if seen.eligible != Some(true) {
            return None;
        }
        let proof = Review {
            id: std::sync::Arc::new(()),
            choice,
        };
        self.review_id = Some(std::sync::Arc::downgrade(&proof.id));
        self.event = Event::Reviewing {
            observed: seen,
            choice,
        };
        Some(proof)
    }
    /// Invoke only for an explicit affirmative UI action on the reviewed
    /// option. The same slot, login, app, visit and exact reason set must match.
    pub fn confirm(
        &mut self,
        state: &crate::State,
        app: AppId,
        review: Review,
    ) -> Option<crate::Command> {
        let expected = review.choice;
        if !matches!(self.poll(state, app), Event::Reviewing { choice, .. } if choice == expected)
            || !self
                .review_id
                .as_ref()
                .is_some_and(|id| Weak::ptr_eq(id, &std::sync::Arc::downgrade(&review.id)))
        {
            return None;
        }
        let visit = self.observed.take()?;
        let command = self.command(Action::Confirm(visit, expected))?;
        self.review_id.take();
        self.event = Event::Submitting;
        Some(command)
    }
    fn close(&mut self, reason: Event) -> Event {
        let sent_or_uncertain = self
            .bound
            .as_ref()
            .is_some_and(|r| matches!(r.cancel(), Err(Error::AlreadyHandled)));
        let old = self.event;
        self.life.take();
        self.inbox.close();
        while self.inbox.try_recv().is_ok() {} // drop buffered private receipts and their leases
        self.review_id.take();
        self.observed.take();
        self.bound.take();
        self.event = if old == Event::Submitting && sent_or_uncertain {
            Event::Failed(Error::Unverified)
        } else {
            reason
        };
        self.event
    }
    /// Dismiss/withdraw. A SET already on the wire cannot be retracted.
    pub fn withdraw(&mut self) -> Event {
        if self.life.is_none() {
            return self.event;
        }
        let reason = match self.event {
            Event::Loading | Event::Ready(_) | Event::Reviewing { .. } | Event::Submitting => {
                Event::Cancelled
            }
            terminal => terminal, // Closing a known success/rejection is not a retroactive cancellation.
        };
        self.close(reason)
    }
}
impl Drop for View {
    fn drop(&mut self) {
        self.withdraw();
    }
}

enum Reply {
    Read(Result<Visit, Error>),
    Finished(Result<Outcome, Error>),
}
enum Action {
    Open,
    Confirm(Visit, Choice),
}
struct Work {
    scope: Scope,
    life: Weak<()>,
    deadline: std::time::Instant,
    outbox: Outbox,
    action: Action,
}
impl Work {
    fn reject(self) {
        let _ = self.outbox.send(match self.action {
            Action::Open => Reply::Read(Err(Error::Expired)),
            Action::Confirm(v, _) => {
                // Never reinterpret a previously granted/sent attempt as a retry.
                let _ = v.request.cancel();
                Reply::Finished(Err(Error::Expired))
            }
        });
    }
    async fn perform(
        self,
        bind: impl FnOnce(Scope, Weak<()>, std::time::Instant) -> Result<std::sync::Arc<Request>, Error>,
    ) {
        let Self {
            scope,
            life,
            deadline,
            outbox,
            action,
        } = self;
        let current = || {
            life.strong_count() != 0 && !outbox.is_closed() && std::time::Instant::now() < deadline
        };
        let result = match action {
            Action::Open => {
                let read = async {
                    if !current() {
                        return Err(Error::Expired);
                    }
                    let r = bind(scope, life.clone(), deadline)?;
                    let v = r.read().await?;
                    if !current() || !r.current() {
                        return Err(Error::Expired);
                    }
                    Ok(v)
                };
                Reply::Read(
                    tokio::time::timeout_at(deadline.into(), read)
                        .await
                        .unwrap_or(Err(Error::Expired)),
                )
            }
            Action::Confirm(v, choice) => {
                let r = v.request.clone();
                // This visit holds its original authenticated Connection and
                // transport lease. Never re-bind a confirm to today's connection.
                if !current()
                    || r.app_id() != scope.app
                    || !Weak::ptr_eq(&life, &r.presentation)
                    || !r.current()
                {
                    let _ = r.cancel();
                    Reply::Finished(Err(Error::Expired))
                } else {
                    let finish = v.finish(Decision::Confirm(choice));
                    let result = match tokio::time::timeout_at(deadline.into(), finish).await {
                        Ok(Ok(Outcome::ConfirmedOpinion(_))) if !current() || !r.current() => {
                            Err(Error::Unverified)
                        }
                        Ok(Ok(_)) if !current() || !r.current() => Err(Error::Expired),
                        Ok(result) => result,
                        Err(_) => {
                            if matches!(r.cancel(), Err(Error::AlreadyHandled)) {
                                Err(Error::Unverified)
                            } else {
                                Err(Error::Expired)
                            }
                        }
                    };
                    Reply::Finished(result)
                }
            }
        };
        let _ = outbox.send(result);
    }
}

/// A clone of a public Command shares this same single claim. No public
/// constructor exists: only a View can open or explicitly confirm its visit.
#[derive(Clone)]
pub struct Dispatch(std::sync::Arc<std::sync::Mutex<Option<Work>>>);
impl Dispatch {
    fn take(&self) -> Option<Work> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
    pub(in crate::session) fn reject(self) {
        if let Some(work) = self.take() {
            work.reject();
        }
    }
    fn admit(self, owner: SteamId, epoch: u64, online: bool) -> Option<Work> {
        let work = self.take()?;
        if !work.scope.allows(owner, epoch, online)
            || work.life.strong_count() == 0
            || work.outbox.is_closed()
            || std::time::Instant::now() >= work.deadline
        {
            work.reject();
            return None;
        }
        Some(work)
    }
    pub(in crate::session) fn dispatch(
        self,
        conn: Connection,
        lane: QueueReadLane,
        owner: SteamId,
        epoch: u64,
        online: bool,
    ) {
        let Some(work) = self.admit(owner, epoch, online) else {
            return;
        };
        tokio::spawn(work.perform(move |scope, life, deadline| {
            Request::bind(conn, lane, scope.owner, scope.app, life, deadline)
        }));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex},
    };

    const APP: u32 = 42;
    const OWNER: u64 = 7;
    const FRESH: &[u8] = &[8, 0, 16, 1, 24, 0]; // not prompted, eligible, explicitly unset
    const AGREE: &[u8] = &[16, 1, 24, 1];
    const DISAGREE: &[u8] = &[16, 1, 24, 2];
    fn app() -> NonZeroU32 {
        NonZeroU32::new(APP).unwrap()
    }
    fn packet(name: &str, body: &[u8]) -> Packet {
        Packet {
            emsg: emsg::SERVICE_METHOD_RESPONSE,
            header: proto::CMsgProtoBufHeader {
                steamid: Some(OWNER),
                jobid_target: Some(91),
                target_job_name: Some(name.into()),
                eresult: Some(net::eresult::OK),
                ..Default::default()
            },
            body: body.to_vec(),
        }
    }
    #[test]
    fn w52_store_feedback_wire_fields_and_reason_masks() {
        let state = decode_state(&[8, 1, 16, 0, 24, 3]).unwrap();
        assert_eq!(
            state,
            State {
                prompt: Some(true),
                eligible: Some(false),
                existing: Some(Opinion::Ignore)
            }
        );
        assert_eq!(
            decode_state(&[8, 0]).unwrap(),
            State {
                prompt: Some(false),
                eligible: None,
                existing: None
            }
        );
        assert_eq!(decode_state(FRESH).unwrap().existing, Some(Opinion::Unset));
        for bad in [
            &[][..],
            &[48, 1],
            &[16, 1, 16, 0],
            &[16],
            &[24, 7],
            &[8, 2],
            &[16, 2],
        ] {
            assert_eq!(decode_state(bad), Err(Error::InvalidResponse));
        }
        for (r, mask) in [
            (Reason::Performance, 1),
            (Reason::Stability, 2),
            (Reason::Legibility, 4),
            (Reason::Input, 8),
            (Reason::Other, 16),
        ] {
            assert_eq!(
                set_body(app(), Choice::Disagree(Reasons::selected([r, r]))).feedback_details,
                Some(mask)
            );
        }
        let multi = Choice::Disagree(Reasons::selected([
            Reason::Other,
            Reason::Legibility,
            Reason::Input,
        ]));
        assert_eq!(
            set_body(app(), multi).encode_to_vec(),
            [8, APP as u8, 16, 2, 24, 28]
        );
        assert_eq!(
            set_body(app(), Choice::Disagree(Reasons::default())).feedback_details,
            Some(0)
        );
        assert_eq!(
            set_body(app(), Choice::Agree).encode_to_vec(),
            [8, APP as u8, 16, 1]
        );
        assert_eq!(
            set_body(app(), Choice::Ignore).encode_to_vec(),
            [8, APP as u8, 16, 3]
        );
    }

    #[test]
    fn w52_store_feedback_matches_service_account_job_and_explicit_result() {
        // A correlated empty ACK may advance to a readback, never straight to success.
        let valid = packet(SET, &[]);
        assert_eq!(service_result(OWNER, SET, &valid), Ok(()));
        assert_eq!(
            service_result(OWNER + 1, SET, &valid),
            Err(Error::InvalidResponse)
        );
        assert_eq!(
            service_result(OWNER, READ, &valid),
            Err(Error::InvalidResponse)
        );
        let mut p = valid.clone();
        p.header.eresult = None;
        assert_eq!(service_result(OWNER, SET, &p), Err(Error::InvalidResponse));
        p.header.eresult = Some(15);
        assert_eq!(service_result(OWNER, SET, &p), Err(Error::Rejected(15)));
        for job in [None, Some(0), Some(proto::NO_JOB)] {
            let mut wrong = valid.clone();
            wrong.header.jobid_target = job;
            assert_eq!(
                service_result(OWNER, SET, &wrong),
                Err(Error::InvalidResponse)
            );
        }
        let mut wrong = valid;
        wrong.emsg = emsg::SERVICE_METHOD_CALL_FROM_CLIENT;
        assert_eq!(
            service_result(OWNER, SET, &wrong),
            Err(Error::InvalidResponse)
        );
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Call {
        Read,
        Set(Choice),
    }
    // Scripted CM result/body only; neither a Connection nor any credentials
    // are constructed. Read fixtures run the production decoder.
    pub(super) struct Tape {
        app: AppId,
        bodies: Mutex<VecDeque<&'static [u8]>>,
        calls: Mutex<Vec<Call>>,
        write: Result<(), Error>,
        retire_after: Option<usize>,
        lane: Mutex<QueueReadLane>,
    }
    impl Tape {
        fn new(reads: &[&'static [u8]]) -> Self {
            Self::for_app(APP, reads)
        }
        fn for_app(app: AppId, reads: &[&'static [u8]]) -> Self {
            Self {
                app,
                bodies: Mutex::new(reads.iter().copied().collect()),
                calls: Mutex::new(Vec::new()),
                write: Ok(()),
                retire_after: None,
                lane: Mutex::new(QueueReadLane::default()),
            }
        }
        fn log(&self, app: NonZeroU32, call: Call) {
            assert_eq!(app.get(), self.app);
            let mut calls = self.calls.lock().unwrap();
            calls.push(call);
            if Some(calls.len()) == self.retire_after {
                self.lane.lock().unwrap().retire();
            }
        }
        fn check(&self, expected: &[Call]) {
            assert_eq!(self.calls.lock().unwrap().as_slice(), expected);
        }
        async fn action(&self, seen: State, decision: Decision) -> Result<Outcome, Error> {
            let original = self.lane.lock().unwrap().clone();
            finish_once(self, app(), seen, decision, &Attempt::default(), &|| {
                original.is_live()
            })
            .await
        }
    }

    fn page_state(owner: SteamId, epoch: u64) -> crate::State {
        let mut state = crate::State::default();
        state.phase = crate::state::Phase::LoggedIn;
        state.steam_id = owner;
        state.launch_epoch = epoch;
        state.link = crate::Link::Online;
        state
    }
    fn dispatch_of(cmd: crate::Command) -> Dispatch {
        match cmd {
            crate::Command::CompatibilityFeedback(work) => work,
            _ => panic!("wrong route"),
        }
    }
    async fn drive(
        cmd: crate::Command,
        owner: SteamId,
        epoch: u64,
        online: bool,
        tape: &Arc<Tape>,
    ) {
        let Some(work) = dispatch_of(cmd).admit(owner, epoch, online) else {
            return;
        };
        work.perform(|scope, life, deadline| {
            assert_eq!(scope.owner, OWNER);
            assert_eq!(scope.app, tape.app);
            Ok(Arc::new(Request {
                service: Transport::Fixture(tape.clone()),
                deadline,
                lane: tape.lane.lock().unwrap().clone(),
                presentation: life,
                app: NonZeroU32::new(scope.app).unwrap(),
                attempt: Default::default(),
            }))
        })
        .await;
    }

    #[tokio::test]
    async fn w53_open_proof_rejects_same_slot_confirm_claimed_expired_and_other_view() {
        let s = page_state(OWNER, 11);
        let (mut view, opening) = s.open_compatibility_feedback(APP).unwrap();
        let (mut other, foreign) = s.open_compatibility_feedback(APP).unwrap();
        let proof = view.test_open_proof(OWNER, 11, APP).unwrap();
        assert!(view.test_open_proof(OWNER + 1, 11, APP).is_none());
        assert!(view.test_open_proof(OWNER, 12, APP).is_none());
        assert!(view.test_open_proof(OWNER, 11, APP + 1).is_none());

        // Same original synthetic slot/outer enum/length, no second command
        // appended. Inspect its sealed payload through the very same helper
        // used by the desktop actor queue. Neither proof nor queue inspection
        // claims the command, even after repeated positive checks.
        let at_slot = |cmd: &crate::Command, now| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            tx.send(cmd.clone()).unwrap();
            assert_eq!(rx.len(), 1);
            let cmd = rx.try_recv().unwrap();
            let matches = proof.matches_at(&cmd, || now);
            assert!(rx.is_empty());
            matches
        };
        let now = std::time::Instant::now();
        assert!(at_slot(&opening, now));
        assert!(at_slot(&opening, now));
        assert!(proof.matches(&opening));
        assert!(other.test_open_proof(OWNER, 11, APP).unwrap().matches(&foreign));
        assert!(!at_slot(&foreign, now)); // still live, same app/login, different View
        let deadline = view.deadline;
        assert!(!at_slot(&opening, deadline)); // exact payload, deterministic expiry boundary
        assert!(proof.matches(&opening)); // time-bound observation has not spent it
        let (_unrelated_view, unrelated) = s.open_compatibility_feedback(APP + 1).unwrap();
        assert!(!at_slot(&unrelated, now));
        assert_eq!(other.withdraw(), Event::Cancelled);
        assert!(!at_slot(&foreign, now));

        // Claim through the genuine actor-side fake transport and keep
        // the old clone in that same input slot: the outer enum is intact,
        // but the single-claim cell is empty. Produce a legitimate Confirm
        // from this exact View only after a real read and explicit review.
        let tape = Arc::new(Tape::new(&[FRESH]));
        drive(opening.clone(), OWNER, 11, true, &tape).await;
        assert!(matches!(view.poll(&s, APP), Event::Ready(_)));
        assert!(!at_slot(&opening, now));
        let review = view.review(&s, APP, Choice::Agree).unwrap();
        let confirmed = view.confirm(&s, APP, review).unwrap();
        assert!(matches!(&confirmed, crate::Command::CompatibilityFeedback(_)));
        assert!(!at_slot(&confirmed, std::time::Instant::now()));
        assert!(view.test_open_proof(OWNER, 11, APP).is_none());
        // Reject a legitimate queued Confirm without dispatching it, no SET.
        assert_eq!(view.poll(&s, APP), Event::Submitting);
        tape.check(&[Call::Read]);

        let (mut withdrawn, stale) = s.open_compatibility_feedback(APP).unwrap();
        let stale_proof = withdrawn.test_open_proof(OWNER, 11, APP).unwrap();
        assert!(stale_proof.matches(&stale));
        withdrawn.withdraw();
        assert!(!stale_proof.matches(&stale));
        assert!(withdrawn.test_open_proof(OWNER, 11, APP).is_none());
    }

    #[tokio::test]
    async fn w53_retired_open_proof_is_history_not_a_live_admission() {
        let s = page_state(OWNER, 11);
        let (mut original, open) = s.open_compatibility_feedback(APP).unwrap();
        let (mut other, foreign) = s.open_compatibility_feedback(APP).unwrap();
        let proof = original.test_open_proof(OWNER, 11, APP).unwrap();
        assert!(proof.matches_live_view(&original));
        assert!(!proof.matches_live_view(&other));
        assert!(proof.matches(&open));
        assert!(!proof.matches_retired(&open));
        assert!(!proof.matches_retired(&foreign));
        let deadline = original.deadline;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tx.send(open.clone()).unwrap();
        assert_eq!(rx.len(), 1);
        assert_eq!(original.withdraw(), Event::Cancelled);
        assert!(!proof.matches_live_view(&original));
        other.withdraw();
        let queued = rx.try_recv().unwrap();
        assert!(rx.is_empty());
        assert!(proof.matches_retired(&queued) && proof.matches_retired(&queued));
        assert!(!proof.matches(&queued));
        assert!(!proof.matches_retired(&foreign));
        assert!(!proof.matches_retired_at(&queued, || deadline));
        // Actual actor admission rejects this exact retired, still-queued
        // Open, then its single claim is gone. No RPC is performed.
        assert!(dispatch_of(queued).admit(OWNER, 11, true).is_none());
        assert!(!proof.matches_retired(&open));
        assert!(!proof.matches(&open));

        let (mut reviewed, opening) = s.open_compatibility_feedback(APP).unwrap();
        let reviewed_proof = reviewed.test_open_proof(OWNER, 11, APP).unwrap();
        let tape = Arc::new(Tape::new(&[FRESH]));
        drive(opening.clone(), OWNER, 11, true, &tape).await;
        let review = reviewed.review(&s, APP, Choice::Agree).unwrap();
        let confirmed = reviewed.confirm(&s, APP, review).unwrap();
        reviewed.withdraw();
        assert!(!reviewed_proof.matches_retired(&confirmed)); // same View's real sealed Confirm is never Open
        assert!(!reviewed_proof.matches_retired(&opening)); // prior claim
        assert!(!reviewed_proof.matches(&confirmed));
        tape.check(&[Call::Read]); // zero SET
    }

    #[tokio::test]
    async fn w52_store_feedback_session_open_review_confirm_verified_exact_once() {
        let s = page_state(OWNER, 11);
        let (mut view, open) = s.open_compatibility_feedback(APP).unwrap();
        let tape = Arc::new(Tape::new(&[FRESH, FRESH, DISAGREE]));
        assert_eq!(view.poll(&s, APP), Event::Loading);
        assert!(view.review(&s, APP, Choice::Agree).is_none());
        drive(open.clone(), OWNER, 11, true, &tape).await;
        drive(open, OWNER, 11, true, &tape).await;
        let observed = decode_state(FRESH).unwrap();
        assert_eq!(view.poll(&s, APP), Event::Ready(observed));
        assert_eq!(
            (observed.prompt, observed.eligible, observed.existing),
            (Some(false), Some(true), Some(Opinion::Unset))
        );
        let old = view
            .review(
                &s,
                APP,
                Choice::Disagree(Reasons::selected([Reason::Other])),
            )
            .unwrap();
        let choice = Choice::Disagree(Reasons::selected([Reason::Input, Reason::Legibility]));
        let review = view.review(&s, APP, choice).unwrap();
        assert_eq!(review.choice(), choice);
        assert_eq!(format!("{:?}", view.poll(&s, APP)), "Reviewing");
        assert!(view.confirm(&s, APP, old).is_none()); // same opinion, different reasons
        tape.check(&[Call::Read]); // viewing, selecting and revising never write
        let confirmed = view.confirm(&s, APP, review).unwrap();
        assert!(view.review(&s, APP, choice).is_none());
        assert_eq!(view.poll(&s, APP), Event::Submitting);
        assert_eq!(format!("{confirmed:?}"), "CompatibilityFeedback"); // no private detail in debug
        drive(confirmed.clone(), OWNER, 11, true, &tape).await;
        drive(confirmed, OWNER, 11, true, &tape).await;
        let expected = Event::ConfirmedOpinion(decode_state(DISAGREE).unwrap());
        assert_eq!(view.poll(&s, APP), expected);
        assert_eq!(view.withdraw(), expected);
        tape.check(&[Call::Read, Call::Read, Call::Set(choice), Call::Read]);
    }

    #[tokio::test]
    async fn w52_store_feedback_session_independent_visits_nontransferable_and_revocable() {
        let s = page_state(OWNER, 11);
        let (mut properties, first) = s.open_compatibility_feedback(APP).unwrap();
        let (mut detail, second) = s.open_compatibility_feedback(APP).unwrap();
        let tape = Arc::new(Tape::new(&[FRESH, FRESH]));
        drive(first, OWNER, 11, true, &tape).await;
        drive(second, OWNER, 11, true, &tape).await;
        let a = properties.review(&s, APP, Choice::Ignore).unwrap();
        let b = detail.review(&s, APP, Choice::Ignore).unwrap();
        assert!(detail.confirm(&s, APP, a).is_none()); // same login/app/choice, other private visit
        let queued = detail.confirm(&s, APP, b).unwrap();
        assert_eq!(detail.withdraw(), Event::Cancelled);
        drive(queued, OWNER, 11, true, &tape).await;
        assert_eq!(detail.poll(&s, APP), Event::Cancelled);
        assert_eq!(properties.poll(&s, APP + 1), Event::Failed(Error::Expired));
        assert!(properties.review(&s, APP, Choice::Ignore).is_none());
        tape.check(&[Call::Read, Call::Read]);
    }

    #[tokio::test]
    async fn w52_store_feedback_session_relogin_offline_expiry_and_late_read_drop() {
        let s = page_state(OWNER, 11);
        let tape = Arc::new(Tape::new(&[FRESH, FRESH]));
        assert!(s.open_compatibility_feedback(0).is_none());
        for (owner, epoch, online) in [(OWNER + 1, 11, true), (OWNER, 12, true), (OWNER, 11, false)]
        {
            let (mut v, c) = s.open_compatibility_feedback(APP).unwrap();
            drive(c.clone(), owner, epoch, online, &tape).await;
            drive(c, OWNER, 11, true, &tape).await; // rejected command cannot be revived
            assert_eq!(v.poll(&s, APP), Event::Failed(Error::Expired));
        }
        let (mut closed, c) = s.open_compatibility_feedback(APP).unwrap();
        dispatch_of(c).reject(); // signed out / authenticating path
        assert_eq!(closed.poll(&s, APP), Event::Failed(Error::Expired));
        tape.check(&[]);
        let (mut old, c) = s.open_compatibility_feedback(APP).unwrap();
        drive(c, OWNER, 11, true, &tape).await;
        // Same account's new login before the old receipt reaches the page.
        assert_eq!(
            old.poll(&page_state(OWNER, 12), APP),
            Event::Failed(Error::Expired)
        );
        let (mut timed, c) = s.open_compatibility_feedback(APP).unwrap();
        drive(c, OWNER, 11, true, &tape).await;
        timed.deadline = std::time::Instant::now();
        assert_eq!(timed.poll(&s, APP), Event::Failed(Error::Expired));
        assert!(timed.review(&s, APP, Choice::Ignore).is_none());
        tape.check(&[Call::Read, Call::Read]);
    }

    #[tokio::test]
    async fn w52_store_feedback_session_denial_ack_and_readback_not_interchangeable() {
        let s = page_state(OWNER, 11);
        for (reads, write, expected, calls) in [
            (
                vec![FRESH, FRESH, FRESH],
                Ok(()),
                Event::Failed(Error::Unverified),
                vec![Call::Read, Call::Read, Call::Set(Choice::Agree), Call::Read],
            ),
            (
                vec![FRESH, FRESH],
                Err(Error::Rejected(15)),
                Event::Failed(Error::Rejected(15)),
                vec![Call::Read, Call::Read, Call::Set(Choice::Agree)],
            ),
            (
                vec![FRESH, FRESH],
                Err(Error::Unavailable),
                Event::Failed(Error::Unverified),
                vec![Call::Read, Call::Read, Call::Set(Choice::Agree)],
            ),
            (
                vec![AGREE, AGREE],
                Ok(()),
                Event::AlreadyRecordedOpinion(decode_state(AGREE).unwrap()),
                vec![Call::Read, Call::Read],
            ),
        ] {
            let mut t = Tape::new(&reads);
            t.write = write;
            let t = Arc::new(t);
            let (mut v, c) = s.open_compatibility_feedback(APP).unwrap();
            drive(c, OWNER, 11, true, &t).await;
            let review = v.review(&s, APP, Choice::Agree).unwrap();
            let one = v.confirm(&s, APP, review).unwrap();
            drive(one.clone(), OWNER, 11, true, &t).await;
            assert_eq!(v.poll(&s, APP), expected);
            assert_eq!(v.withdraw(), expected);
            drive(one, OWNER, 11, true, &t).await;
            assert!(v.review(&s, APP, Choice::Agree).is_none());
            t.check(&calls);
        }
        // The prompt bit is not write permission. Unknown and No both preserve
        // the exact source state; no confirmable draft is made.
        for frame in [&[8, 1][..], &[8, 1, 16, 0, 24, 3][..]] {
            let t = Arc::new(Tape::new(&[frame]));
            let (mut v, c) = s.open_compatibility_feedback(APP).unwrap();
            drive(c, OWNER, 11, true, &t).await;
            let seen = decode_state(frame).unwrap();
            assert_eq!(v.poll(&s, APP), Event::Ready(seen));
            assert_eq!(seen.prompt, Some(true));
            assert!(v.review(&s, APP, Choice::Ignore).is_none());
            t.check(&[Call::Read]);
        }
    }

    #[tokio::test]
    async fn w52_store_feedback_session_retired_transport_and_queued_confirmation_never_rebind() {
        let s = page_state(OWNER, 11);
        for (owner, epoch, online, retire_lane) in [
            (OWNER + 1, 11, true, false),
            (OWNER, 12, true, false),
            (OWNER, 11, false, false),
            (OWNER, 11, true, true),
        ] {
            let t = Arc::new(Tape::new(&[FRESH]));
            let (mut v, c) = s.open_compatibility_feedback(APP).unwrap();
            drive(c, OWNER, 11, true, &t).await;
            let r = v.review(&s, APP, Choice::Ignore).unwrap();
            let cmd = v.confirm(&s, APP, r).unwrap();
            if retire_lane {
                t.lane.lock().unwrap().retire();
            }
            drive(cmd.clone(), owner, epoch, online, &t).await;
            drive(cmd, OWNER, 11, true, &t).await;
            assert_eq!(v.poll(&s, APP), Event::Failed(Error::Expired));
            t.check(&[Call::Read]);
        }
        let t = Arc::new(Tape::new(&[FRESH, FRESH, AGREE]));
        let (mut v, c) = s.open_compatibility_feedback(APP).unwrap();
        drive(c, OWNER, 11, true, &t).await;
        let review = v.review(&s, APP, Choice::Agree).unwrap();
        let c = v.confirm(&s, APP, review).unwrap();
        drive(c.clone(), OWNER, 11, true, &t).await;
        // Even a successful receipt arriving after withdrawal cannot be shown,
        // and an already-issued SET cannot be described as retracted.
        assert_eq!(v.withdraw(), Event::Failed(Error::Unverified));
        assert_eq!(v.poll(&s, APP), Event::Failed(Error::Unverified));
        drive(c, OWNER, 11, true, &t).await;
        t.check(&[Call::Read, Call::Read, Call::Set(Choice::Agree), Call::Read]);
    }

    impl Wire for Tape {
        async fn read(&self, app: NonZeroU32) -> Result<State, Error> {
            self.log(app, Call::Read);
            let frame = packet(
                READ,
                self.bodies
                    .lock()
                    .unwrap()
                    .pop_front()
                    .expect("unexpected read"),
            );
            service_result(OWNER, READ, &frame)?;
            decode_state(&frame.body)
        }
        async fn set(&self, app: NonZeroU32, choice: Choice) -> Result<(), Error> {
            self.log(app, Call::Set(choice));
            self.write?;
            service_result(OWNER, SET, &packet(SET, &[]))
        }
    }

    #[tokio::test]
    async fn w52_store_feedback_denied_cancelled_and_missing_eligibility_send_nothing() {
        let t = Tape::new(&[]);
        let seen = decode_state(FRESH).unwrap();
        let consent = Decision::Confirm(Choice::Agree);
        assert_eq!(
            t.action(seen, Decision::Cancel).await,
            Ok(Outcome::Cancelled)
        );
        for eligible in [Some(false), None] {
            assert_eq!(
                t.action(State { eligible, ..seen }, consent).await,
                Err(Error::NotEligible)
            );
        }
        let token = Arc::new(());
        let weak = Arc::downgrade(&token);
        drop(token);
        assert_eq!(
            finish_once(&t, app(), seen, consent, &Attempt::default(), &|| weak
                .strong_count()
                > 0)
            .await,
            Err(Error::Expired)
        );
        t.check(&[]);
        for body in [&[8, 1, 16, 0][..], &[8, 1]] {
            let t = Tape::new(&[body]);
            assert_eq!(t.action(seen, consent).await, Err(Error::NotEligible));
            t.check(&[Call::Read]);
        }
        let t = Tape::new(&[DISAGREE]);
        assert_eq!(t.action(seen, consent).await, Err(Error::Changed));
        t.check(&[Call::Read]);
    }

    #[tokio::test]
    async fn w52_store_feedback_single_write_readback_and_duplicate() {
        let seen = decode_state(FRESH).unwrap();
        let wish = Choice::Disagree(Reasons::selected([Reason::Input, Reason::Stability]));
        let confirmed = decode_state(DISAGREE).unwrap();
        let t = Tape::new(&[FRESH, DISAGREE, DISAGREE]);
        assert_eq!(
            t.action(seen, Decision::Confirm(wish)).await,
            Ok(Outcome::ConfirmedOpinion(confirmed))
        );
        // A second separately opened view cannot replay an already-observed opinion.
        assert_eq!(
            t.action(seen, Decision::Confirm(wish)).await,
            Ok(Outcome::AlreadyRecordedOpinion(confirmed))
        );
        t.check(&[Call::Read, Call::Set(wish), Call::Read, Call::Read]);
    }

    #[tokio::test]
    async fn w52_store_feedback_rejected_or_empty_mismatched_readback_never_retries() {
        let seen = decode_state(FRESH).unwrap();
        let choice = Choice::Agree;
        for (write, err) in [
            (Error::Rejected(15), Error::Rejected(15)),
            (Error::Unavailable, Error::Unverified),
        ] {
            let mut t = Tape::new(&[FRESH]);
            t.write = Err(write);
            assert_eq!(t.action(seen, Decision::Confirm(choice)).await, Err(err));
            t.check(&[Call::Read, Call::Set(choice)]);
        }
        for after in [&[][..], FRESH, DISAGREE, &[16, 1]] {
            let t = Tape::new(&[FRESH, after]);
            assert_eq!(
                t.action(seen, Decision::Confirm(choice)).await,
                Err(Error::Unverified)
            );
            t.check(&[Call::Read, Call::Set(choice), Call::Read]);
        }
    }

    #[tokio::test]
    async fn w52_store_feedback_verified_opinion_does_not_grant_prompt_or_future_eligibility() {
        let seen = decode_state(FRESH).unwrap();
        // The service can cease prompting or withdraw eligibility after accepting
        // a vote. Neither gives or takes away an explicitly observed opinion.
        for raw in [&[8, 0, 16, 0, 24, 1][..], &[24, 1]] {
            let after = decode_state(raw).unwrap();
            let t = Tape::new(&[FRESH, raw]);
            assert_eq!(
                t.action(seen, Decision::Confirm(Choice::Agree)).await,
                Ok(Outcome::ConfirmedOpinion(after))
            );
            t.check(&[Call::Read, Call::Set(Choice::Agree), Call::Read]);
            let next = Tape::new(&[]);
            assert_eq!(
                next.action(after, Decision::Confirm(Choice::Ignore)).await,
                Err(Error::NotEligible)
            );
            next.check(&[]);
        }
    }

    #[tokio::test]
    async fn w52_store_feedback_same_request_blocks_replay_even_after_lost_ack() {
        let seen = decode_state(FRESH).unwrap();
        let consent = Decision::Confirm(Choice::Agree);
        let attempt = Attempt::default();
        let mut t = Tape::new(&[FRESH]);
        t.write = Err(Error::Unavailable);
        assert_eq!(
            finish_once(&t, app(), seen, consent, &attempt, &|| true).await,
            Err(Error::Unverified)
        );
        assert_eq!(
            finish_once(&t, app(), seen, consent, &attempt, &|| true).await,
            Err(Error::AlreadyHandled)
        );
        assert_eq!(attempt.cancel(), Err(Error::AlreadyHandled));
        t.check(&[Call::Read, Call::Set(Choice::Agree)]);

        let cancelled = Attempt::default();
        let none = Tape::new(&[]);
        assert_eq!(cancelled.cancel(), Ok(Outcome::Cancelled));
        assert_eq!(
            finish_once(&none, app(), seen, consent, &cancelled, &|| true).await,
            Ok(Outcome::Cancelled)
        );
        none.check(&[]);
    }

    #[tokio::test]
    async fn w52_store_feedback_cancel_during_preflight_prevents_write() {
        struct CancelWhileReading<'a>(&'a Attempt, &'a Tape);
        impl Wire for CancelWhileReading<'_> {
            async fn read(&self, app: NonZeroU32) -> Result<State, Error> {
                let state = self.1.read(app).await?;
                assert_eq!(self.0.cancel(), Ok(Outcome::Cancelled));
                Ok(state)
            }
            async fn set(&self, _: NonZeroU32, _: Choice) -> Result<(), Error> {
                panic!("cancelled visit wrote")
            }
        }
        let seen = decode_state(FRESH).unwrap();
        let gate = Attempt::default();
        let tape = Tape::new(&[FRESH]);
        let c = CancelWhileReading(&gate, &tape);
        assert_eq!(
            finish_once(
                &c,
                app(),
                seen,
                Decision::Confirm(Choice::Ignore),
                &gate,
                &|| true
            )
            .await,
            Ok(Outcome::Cancelled)
        );
        tape.check(&[Call::Read]);
    }

    #[tokio::test]
    async fn w52_store_feedback_same_owner_reconnect_retires_old_attempt_at_each_await() {
        let seen = decode_state(FRESH).unwrap();
        let choice = Choice::Agree;
        let calls = [Call::Read, Call::Set(choice), Call::Read];
        for step in 1..=3 {
            let mut t = Tape::new(&[FRESH, AGREE]);
            t.retire_after = Some(step);
            let err = if step == 1 {
                Error::Expired
            } else {
                Error::Unverified
            };
            assert_eq!(t.action(seen, Decision::Confirm(choice)).await, Err(err));
            t.check(&calls[..step]);
            assert!(t.lane.lock().unwrap().is_live()); // new generation only
        }
    }

    #[tokio::test]
    async fn m46t_feedback_closed_success_cannot_replace_reopened_draft_or_cancel() {
        let s = page_state(OWNER, 11);
        let tape = Arc::new(Tape::new(&[FRESH, FRESH, AGREE, AGREE]));
        let (mut old, opening) = s.open_compatibility_feedback(APP).unwrap();
        drive(opening, OWNER, 11, true, &tape).await;
        let review = old.review(&s, APP, Choice::Agree).unwrap();
        let sent = old.confirm(&s, APP, review).unwrap();
        drive(sent.clone(), OWNER, 11, true, &tape).await;
        // Real Work::perform produced a successful reply, but the caller
        // closes before painting it. A write is never claimed retracted.
        assert_eq!(old.inbox.len(), 1);
        assert_eq!(old.withdraw(), Event::Failed(Error::Unverified));
        assert!(old.inbox.is_empty());

        let (mut reopened, read) = s.open_compatibility_feedback(APP).unwrap();
        assert_eq!(reopened.poll(&s, APP), Event::Loading);
        drive(read, OWNER, 11, true, &tape).await;
        let observed = decode_state(AGREE).unwrap();
        assert_eq!(reopened.poll(&s, APP), Event::Ready(observed));
        let choice = Choice::Disagree(Reasons::selected([Reason::Input]));
        let review = reopened.review(&s, APP, choice).unwrap();
        drive(sent, OWNER, 11, true, &tape).await;
        assert!(reopened.poll(&s, APP) == (Event::Reviewing { observed, choice }));
        assert_eq!(old.poll(&s, APP), Event::Failed(Error::Unverified));

        let queued = reopened.confirm(&s, APP, review).unwrap();
        assert_eq!(reopened.withdraw(), Event::Cancelled);
        drive(queued, OWNER, 11, true, &tape).await;
        assert_eq!(reopened.poll(&s, APP), Event::Cancelled);
        tape.check(&[Call::Read, Call::Read, Call::Set(Choice::Agree), Call::Read, Call::Read]);
    }

    #[tokio::test]
    async fn m46t_feedback_rejection_recheck_requires_new_same_choice_review() {
        let s = page_state(OWNER, 11);
        let choice = Choice::Disagree(Reasons::selected([Reason::Legibility]));
        let mut denied = Tape::new(&[FRESH, FRESH]);
        denied.write = Err(Error::Rejected(15));
        let denied = Arc::new(denied);
        let (mut old, open) = s.open_compatibility_feedback(APP).unwrap();
        drive(open, OWNER, 11, true, &denied).await;
        let stale = old.review(&s, APP, choice).unwrap();
        let approved = old.review(&s, APP, choice).unwrap();
        let sent = old.confirm(&s, APP, approved).unwrap();
        drive(sent.clone(), OWNER, 11, true, &denied).await;
        assert_eq!(old.poll(&s, APP), Event::Failed(Error::Rejected(15)));
        assert_eq!(old.withdraw(), Event::Failed(Error::Rejected(15)));

        // Same login, app and transport lane. Only a fresh, explicit review
        // can turn this read-only recheck into a new submission.
        let mut recovered = Tape::new(&[FRESH, FRESH, DISAGREE]);
        *recovered.lane.get_mut().unwrap() = denied.lane.lock().unwrap().clone();
        let recovered = Arc::new(recovered);
        let (mut reopened, read) = s.open_compatibility_feedback(APP).unwrap();
        drive(read, OWNER, 11, true, &recovered).await;
        let observed = decode_state(FRESH).unwrap();
        assert_eq!(reopened.poll(&s, APP), Event::Ready(observed));
        recovered.check(&[Call::Read]);
        let fresh = reopened.review(&s, APP, choice).unwrap();
        drive(sent, OWNER, 11, true, &denied).await;
        assert!(reopened.confirm(&s, APP, stale).is_none());
        assert!(reopened.poll(&s, APP) == (Event::Reviewing { observed, choice }));
        recovered.check(&[Call::Read]);

        let retry = reopened.confirm(&s, APP, fresh).unwrap();
        drive(retry.clone(), OWNER, 11, true, &recovered).await;
        drive(retry, OWNER, 11, true, &recovered).await;
        assert_eq!(reopened.poll(&s, APP), Event::ConfirmedOpinion(decode_state(DISAGREE).unwrap()));
        denied.check(&[Call::Read, Call::Read, Call::Set(choice)]);
        recovered.check(&[Call::Read, Call::Read, Call::Set(choice), Call::Read]);
    }

    #[tokio::test]
    async fn m49c_switching_app_cancels_old_confirmation_without_spending_new_review() {
        const NEXT: AppId = APP + 1;
        let s = page_state(OWNER, 11);
        let old_tape = Arc::new(Tape::new(&[FRESH]));
        let mut next_tape = Tape::for_app(NEXT, &[FRESH, FRESH, DISAGREE]);
        *next_tape.lane.get_mut().unwrap() = old_tape.lane.lock().unwrap().clone();
        let next_tape = Arc::new(next_tape);
        let choice = Choice::Disagree(Reasons::selected([Reason::Stability, Reason::Input]));

        let (mut old, read) = s.open_compatibility_feedback(APP).unwrap();
        drive(read, OWNER, 11, true, &old_tape).await;
        let foreign = old.review(&s, APP, choice).unwrap();
        let old_review = old.review(&s, APP, choice).unwrap();
        let old_confirm = old.confirm(&s, APP, old_review).unwrap();

        // The first poll on another card revokes the queued old action. The
        // client has not called the service for an explicit confirmation yet.
        assert_eq!(old.poll(&s, NEXT), Event::Failed(Error::Expired));
        let (mut next, read) = s.open_compatibility_feedback(NEXT).unwrap();
        drive(read, OWNER, 11, true, &next_tape).await;
        let seen = decode_state(FRESH).unwrap();
        assert_eq!(next.poll(&s, NEXT), Event::Ready(seen));
        let next_review = next.review(&s, NEXT, choice).unwrap();
        assert!(next.confirm(&s, NEXT, foreign).is_none());
        assert_eq!(next.poll(&s, NEXT), Event::Reviewing { observed: seen, choice });

        drive(old_confirm.clone(), OWNER, 11, true, &old_tape).await;
        drive(old_confirm, OWNER, 11, true, &old_tape).await;
        old_tape.check(&[Call::Read]);
        next_tape.check(&[Call::Read]);
        assert!(old.review(&s, APP, Choice::Agree).is_none());
        assert_eq!(next.poll(&s, NEXT), Event::Reviewing { observed: seen, choice });

        let next_confirm = next.confirm(&s, NEXT, next_review).unwrap();
        drive(next_confirm.clone(), OWNER, 11, true, &next_tape).await;
        drive(next_confirm, OWNER, 11, true, &next_tape).await;
        assert_eq!(next.poll(&s, NEXT), Event::ConfirmedOpinion(decode_state(DISAGREE).unwrap()));
        next_tape.check(&[Call::Read, Call::Read, Call::Set(choice), Call::Read]);
    }

    #[tokio::test]
    async fn m49c_buffered_failure_does_not_migrate_to_reentered_game() {
        const NEXT: AppId = APP + 1;
        let s = page_state(OWNER, 11);
        let mut previous = Tape::new(&[FRESH, FRESH]);
        previous.write = Err(Error::Rejected(15));
        let previous = Arc::new(previous);
        let (mut old, read) = s.open_compatibility_feedback(APP).unwrap();
        drive(read, OWNER, 11, true, &previous).await;
        let old_review = old.review(&s, APP, Choice::Ignore).unwrap();
        let old_confirm = old.confirm(&s, APP, old_review).unwrap();
        drive(old_confirm.clone(), OWNER, 11, true, &previous).await;
        assert_eq!(old.inbox.len(), 1);

        let mut other = Tape::for_app(NEXT, &[AGREE]);
        *other.lane.get_mut().unwrap() = previous.lane.lock().unwrap().clone();
        let other = Arc::new(other);
        let (mut next, read) = s.open_compatibility_feedback(NEXT).unwrap();
        assert_eq!(old.poll(&s, NEXT), Event::Failed(Error::Expired));
        assert!(old.inbox.is_empty());
        assert_eq!(next.poll(&s, NEXT), Event::Loading);
        drive(read, OWNER, 11, true, &other).await;
        assert_eq!(next.poll(&s, NEXT), Event::Ready(decode_state(AGREE).unwrap()));
        assert_eq!(next.withdraw(), Event::Cancelled);
        other.check(&[Call::Read]);

        let mut reopened = Tape::new(&[FRESH, FRESH, AGREE]);
        *reopened.lane.get_mut().unwrap() = previous.lane.lock().unwrap().clone();
        let reopened = Arc::new(reopened);
        let (mut fresh, read) = s.open_compatibility_feedback(APP).unwrap();
        drive(read, OWNER, 11, true, &reopened).await;
        drive(old_confirm, OWNER, 11, true, &previous).await;
        let seen = decode_state(FRESH).unwrap();
        assert_eq!(fresh.poll(&s, APP), Event::Ready(seen));
        reopened.check(&[Call::Read]);
        let review = fresh.review(&s, APP, Choice::Agree).unwrap();
        let confirmed = fresh.confirm(&s, APP, review).unwrap();
        drive(confirmed.clone(), OWNER, 11, true, &reopened).await;
        drive(confirmed, OWNER, 11, true, &reopened).await;
        assert_eq!(fresh.poll(&s, APP), Event::ConfirmedOpinion(decode_state(AGREE).unwrap()));
        previous.check(&[Call::Read, Call::Read, Call::Set(Choice::Ignore)]);
        reopened.check(&[Call::Read, Call::Read, Call::Set(Choice::Agree), Call::Read]);
    }


    #[tokio::test]
    async fn m50q_foreign_polls_keep_only_retired_local_outcome_and_new_view_independent() {
        const NEXT: AppId = APP + 1;
        let s = page_state(OWNER, 11);
        for sent in [false, true] {
            let tape = Arc::new(Tape::new(if sent { &[FRESH, FRESH, AGREE] } else { &[FRESH] }));
            let (mut old, opening) = s.open_compatibility_feedback(APP).unwrap();
            drive(opening, OWNER, 11, true, &tape).await;
            let review = old.review(&s, APP, Choice::Agree).unwrap();
            let confirm = old.confirm(&s, APP, review).unwrap();
            if sent {
                drive(confirm.clone(), OWNER, 11, true, &tape).await;
                assert_eq!(old.inbox.len(), 1); // real success, not yet consumed
                // First foreign poll retires the receipt but must not disclose it.
                assert_eq!(old.poll(&s, NEXT), Event::Failed(Error::Expired));
                assert!(old.inbox.is_empty());
            } else {
                assert_eq!(old.withdraw(), Event::Cancelled);
            }
            let local = if sent { Event::Failed(Error::Unverified) } else { Event::Cancelled };
            // More stale polls cannot turn an uncertain SET into expiry or
            // erase an explicit local cancellation. Foreign page gets no opinion.
            for _ in 0..2 {
                assert_eq!(old.poll(&s, NEXT), Event::Failed(Error::Expired));
            }
            assert_eq!(old.withdraw(), local);
            assert_eq!(old.poll(&s, APP), local);
            assert!(old.review(&s, APP, Choice::Ignore).is_none());
            drive(confirm, OWNER, 11, true, &tape).await;
            if sent {
                tape.check(&[Call::Read, Call::Read, Call::Set(Choice::Agree), Call::Read]);
            } else {
                tape.check(&[Call::Read]);
            }

            let mut other = Tape::for_app(NEXT, &[DISAGREE]);
            *other.lane.get_mut().unwrap() = tape.lane.lock().unwrap().clone();
            let other = Arc::new(other);
            let (mut next, opening) = s.open_compatibility_feedback(NEXT).unwrap();
            assert_eq!(next.poll(&s, NEXT), Event::Loading);
            drive(opening, OWNER, 11, true, &other).await;
            assert_eq!(next.poll(&s, NEXT), Event::Ready(decode_state(DISAGREE).unwrap()));
            assert_eq!(next.withdraw(), Event::Cancelled);
            other.check(&[Call::Read]);
        }

        // An actual cached opinion is not a non-sensitive local outcome.
        // Retiring its own same-scope view must never allow foreign polling
        // to preserve the previous opinion when the old page is visited again.
        let tape = Arc::new(Tape::new(&[FRESH, FRESH, AGREE]));
        let (mut old, open) = s.open_compatibility_feedback(APP).unwrap();
        drive(open, OWNER, 11, true, &tape).await;
        let review = old.review(&s, APP, Choice::Agree).unwrap();
        let confirm = old.confirm(&s, APP, review).unwrap();
        drive(confirm, OWNER, 11, true, &tape).await;
        let confirmed = Event::ConfirmedOpinion(decode_state(AGREE).unwrap());
        assert_eq!(old.poll(&s, APP), confirmed);
        assert_eq!(old.withdraw(), confirmed);
        assert_eq!(old.poll(&s, NEXT), Event::Failed(Error::Expired));
        assert_eq!(old.poll(&s, APP), Event::Failed(Error::Expired));
        tape.check(&[Call::Read, Call::Read, Call::Set(Choice::Agree), Call::Read]);
    }
}
