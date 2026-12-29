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
pub(in crate::session) enum Opinion {
    Unset,
    Agree,
    Disagree,
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::session) struct State {
    /// This app's prompt decision, not permission or the account's global opt-in.
    /// Those global preferences have their own Store.UserPreferences field 12
    /// (provide_deck_feedback); neither feedback RPC reads or changes it.
    pub(in crate::session) prompt: Option<bool>,
    pub(in crate::session) eligible: Option<bool>,
    /// Absent is unknown, not an affirmative answer. No read RPC returns reason bits.
    pub(in crate::session) existing: Option<Opinion>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub(in crate::session) enum Reason {
    Performance = 1,
    Stability = 2,
    Legibility = 4,
    Input = 8,
    Other = 16,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(in crate::session) struct Reasons(u32);
impl Reasons {
    pub(in crate::session) fn selected(items: impl IntoIterator<Item = Reason>) -> Self {
        Self(items.into_iter().fold(0, |bits, item| bits | item as u32))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::session) enum Choice {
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
pub(in crate::session) enum Error {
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
    service: Service,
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
    ) -> Result<std::sync::Arc<Self>, Error> {
        let app = NonZeroU32::new(app).ok_or(Error::InvalidApp)?;
        let service = Service {
            auth: AuthenticatedStore::new(conn.clone(), owner),
            conn,
            owner,
        };
        let request = Self {
            service,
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
        self.lane.is_live() && self.presentation.strong_count() > 0 && self.service.auth.is_live()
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
    struct Tape {
        bodies: Mutex<VecDeque<&'static [u8]>>,
        calls: Mutex<Vec<Call>>,
        write: Result<(), Error>,
        retire_after: Option<usize>,
        lane: Mutex<QueueReadLane>,
    }
    impl Tape {
        fn new(reads: &[&'static [u8]]) -> Self {
            Self {
                bodies: Mutex::new(reads.iter().copied().collect()),
                calls: Mutex::new(Vec::new()),
                write: Ok(()),
                retire_after: None,
                lane: Mutex::new(QueueReadLane::default()),
            }
        }
        fn log(&self, app: NonZeroU32, call: Call) {
            assert_eq!(app.get(), APP);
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
}
