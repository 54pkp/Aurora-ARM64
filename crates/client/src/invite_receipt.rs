// SPDX-License-Identifier: MIT
//! Local admission and transport submission, NOT a server delivery receipt.
//! The same managed game and lobby must survive from review to confirmation.
use crate::{State, StopReviewTicket};
use model::{AppId, SteamId};
use std::{
    sync::{
        Arc, Mutex, TryLockError, Weak,
        atomic::{AtomicBool, AtomicU8, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

const COMMAND_TTL: Duration = Duration::from_secs(5);
const OFFER_TTL: Duration = Duration::from_secs(15);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Scope {
    pub(crate) owner: SteamId,
    pub(crate) login: u64,
    ui_revision: u64,
    connection: u64,
    pub(crate) app: AppId,
    pub(crate) lobby: u64,
    pub(crate) friend: SteamId,
    pub(crate) launch: StopReviewTicket,
}
impl Scope {
    pub(crate) fn from_state(state: &State, friend: SteamId) -> Option<Self> {
        let app = state.playing.filter(|id| *id != 0)?;
        let lobby = state.game_lobby.filter(|id| *id != 0)?;
        let launch = state.stop_review_ticket(app)?;
        let scope = Self {
            owner: state.steam_id,
            login: state.launch_epoch,
            ui_revision: state.playing_revision,
            connection: state.connection_attempt_floor,
            app,
            lobby,
            friend,
            launch,
        };
        scope.current(state).then_some(scope)
    }
    pub(crate) fn current(&self, state: &State) -> bool {
        state.online()
            && state.phase == crate::state::Phase::LoggedIn
            && state.account != "demo"
            && self.login != 0
            && self.owner == state.steam_id
            && self.login == state.launch_epoch
            && self.ui_revision == state.playing_revision
            && self.connection == state.connection_attempt_floor
            && state.playing == Some(self.app)
            && state.game_lobby == Some(self.lobby)
            && state.stop_review_ticket(self.app) == Some(self.launch)
            && crate::chat_delivery::may_invite(
                state.steam_id,
                self.owner,
                self.friend,
                state.friends.get(&self.friend).copied(),
            )
    }
}

/// Actor + current real game context, never a persisted or external token.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct LobbyContext {
    pub(crate) owner: SteamId,
    pub(crate) login: u64,
    pub(crate) transport: u64,
    pub(crate) app: AppId,
}
struct LobbyState {
    revision: u64,
    confirmed: Option<(LobbyContext, u64)>,
    retired: bool,
}
impl LobbyState {
    fn cut(&mut self) -> Option<u64> {
        self.confirmed = None;
        if self.retired {
            return None;
        }
        let Some(next) = self.revision.checked_add(1) else {
            self.retired = true;
            return None;
        };
        self.revision = next;
        Some(next)
    }
}

/// A private, volatile subobject of the existing IPC Slot. The raw launch
/// token never enters the receipt, the GUI, logs, or persistent storage.
pub(crate) struct LobbySeat(Arc<Mutex<LobbyState>>);
impl Default for LobbySeat {
    fn default() -> Self {
        Self(Arc::new(Mutex::new(LobbyState {
            revision: 0,
            confirmed: None,
            retired: false,
        })))
    }
}
impl LobbySeat {
    pub(crate) fn begin(&self, context: LobbyContext) -> Option<LobbyChange> {
        let mut state = self.0.lock().ok()?;
        let revision = state.cut()?;
        if context.owner == 0 || context.login == 0 || context.app == 0 {
            return None;
        }
        Some(LobbyChange {
            seat: Arc::downgrade(&self.0),
            revision,
            context,
        })
    }
    pub(crate) fn revoke(&self) {
        if let Ok(mut state) = self.0.lock() {
            state.cut();
        }
    }
    pub(crate) fn revoke_matching(&self, context: LobbyContext, lobby: u64) {
        if let Ok(mut state) = self.0.lock() {
            if state.confirmed == Some((context, lobby)) {
                state.cut();
            }
            // A self-left push while create/join is in flight is ambiguous;
            // retire that pending receipt, not resurrect an old membership.
            else if state.confirmed.is_none() {
                state.cut();
            }
        }
    }
    pub(crate) fn witness(&self, context: LobbyContext, lobby: u64) -> Option<LobbyWitness> {
        let state = self.0.lock().ok()?;
        (!state.retired
            && state.revision != 0
            && lobby != 0
            && state.confirmed == Some((context, lobby)))
        .then(|| LobbyWitness {
            seat: Arc::downgrade(&self.0),
            revision: state.revision,
            context,
            lobby,
        })
    }
}
pub(crate) struct LobbyChange {
    seat: Weak<Mutex<LobbyState>>,
    revision: u64,
    context: LobbyContext,
}
impl LobbyChange {
    /// Called only after existing actual create/join success. A newer change
    /// or removed IPC seat permanently invalidates this delayed response.
    pub(crate) fn confirm(self, lobby: u64) -> bool {
        if lobby == 0 {
            return false;
        }
        let Some(seat) = self.seat.upgrade() else {
            return false;
        };
        let Ok(mut state) = seat.lock() else {
            return false;
        };
        if state.retired || state.revision != self.revision || state.confirmed.is_some() {
            return false;
        }
        state.confirmed = Some((self.context, lobby));
        true
    }
}
#[derive(Clone)]
pub(crate) struct LobbyWitness {
    seat: Weak<Mutex<LobbyState>>,
    revision: u64,
    context: LobbyContext,
    lobby: u64,
}
enum WitnessRead<T> {
    Current(T),
    Busy,
    Retired,
}

impl LobbyWitness {
    fn current(&self) -> bool {
        self.with_current(|| ()).is_some()
    }

    /// Serialize final local handoff with a lobby revision cut. This guard
    /// never waits for the seat and must span only synchronous local work,
    /// never a network response. Contention or stale proof fails closed.
    fn with_current<T>(&self, handoff: impl FnOnce() -> T) -> Option<T> {
        match self.read_current(handoff) {
            WitnessRead::Current(result) => Some(result),
            WitnessRead::Busy | WitnessRead::Retired => None,
        }
    }

    fn read_current<T>(&self, read: impl FnOnce() -> T) -> WitnessRead<T> {
        let Some(seat) = self.seat.upgrade() else {
            return WitnessRead::Retired;
        };
        let state = match seat.try_lock() {
            Ok(state) => state,
            Err(TryLockError::WouldBlock) => return WitnessRead::Busy,
            Err(TryLockError::Poisoned(_)) => return WitnessRead::Retired,
        };
        if state.retired
            || state.revision != self.revision
            || state.confirmed != Some((self.context, self.lobby))
        {
            return WitnessRead::Retired;
        }
        WitnessRead::Current(read())
    }

    pub(crate) fn same_current(&self, current: &Self) -> bool {
        self.seat.ptr_eq(&current.seat)
            && self.revision == current.revision
            && self.context == current.context
            && self.lobby == current.lobby
            && self.current()
    }
}

/// No status says "Delivered". TransportSubmitted is solely a successful
/// enqueue into the existing CM transport; there is no server ACK here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LobbyInviteStatus {
    QueueRejected,
    Denied,
    Expired,
    TransportSubmitted,
    TransportFailed,
    Unknown,
}

pub struct LobbyInviteOffer {
    scope: Scope,
    witness: LobbyWitness,
    expires: Instant,
    live: Weak<AtomicBool>,
}
impl LobbyInviteOffer {
    pub fn recipient(&self) -> SteamId {
        self.scope.friend
    }
    pub fn app_id(&self) -> AppId {
        self.scope.app
    }
    pub fn lobby_id(&self) -> u64 {
        self.scope.lobby
    }
    pub fn is_live(&self) -> bool {
        Instant::now() < self.expires
            && self.witness.current()
            && self
                .live
                .upgrade()
                .is_some_and(|live| live.load(Ordering::Acquire))
    }
    pub(crate) fn scope(&self) -> Scope {
        self.scope
    }
}

pub enum LobbyInviteResult {
    Ready(LobbyInviteOffer), // read-only; no invite yet
    Finished(LobbyInviteStatus),
}

/// Exactly one review on the live Online actor. Revoke on observed actual
/// friend/session/game/lobby change; do not rearm a prior equal-looking row.
pub(crate) struct ActorReview {
    pub(crate) scope: Scope,
    pub(crate) witness: LobbyWitness,
    expires: Instant,
    live: Arc<AtomicBool>,
}
impl ActorReview {
    pub(crate) fn new(scope: Scope, witness: LobbyWitness) -> (Self, LobbyInviteOffer) {
        let expires = Instant::now() + OFFER_TTL;
        let live = Arc::new(AtomicBool::new(true));
        let offer = LobbyInviteOffer {
            scope,
            witness: witness.clone(),
            expires,
            live: Arc::downgrade(&live),
        };
        (
            Self {
                scope,
                witness,
                expires,
                live,
            },
            offer,
        )
    }
    pub(crate) fn current(&self, proof: &LobbyWitness) -> bool {
        Instant::now() < self.expires
            && self.live.load(Ordering::Acquire)
            && self.witness.same_current(proof)
    }
    pub(crate) fn admits(&self, offer: &LobbyInviteOffer, proof: &LobbyWitness) -> bool {
        self.scope == offer.scope
            && offer.live.ptr_eq(&Arc::downgrade(&self.live))
            && offer.is_live()
            && self.current(proof)
            && offer.witness.same_current(proof)
    }
}
impl Drop for ActorReview {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}

/// A bounded own lane, not a new message transport. Shared across Client
/// clones; a cancelled queued item keeps its permit until the actor drops it.
#[derive(Clone, Default)]
pub(crate) struct InviteLane(Arc<AtomicBool>);
struct Permit(Arc<AtomicBool>);
impl Drop for Permit {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}
impl InviteLane {
    fn acquire(&self) -> Option<Arc<Permit>> {
        self.0
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()?;
        Some(Arc::new(Permit(self.0.clone())))
    }
}

// The UI may retire up to the single actor transport handoff. After
// handoff it may stop displaying the receipt, but cannot undo submission.
// A shared CAS closes the gap between the old final load and transport.
#[derive(Default)]
struct Admission(AtomicU8);
impl Admission {
    const QUEUED: u8 = 0;
    const RETIRED: u8 = 1;
    const HANDED_OFF: u8 = 2;

    fn queued(&self) -> bool {
        self.0.load(Ordering::Acquire) == Self::QUEUED
    }
    fn retire_before_handoff(&self) -> bool {
        !matches!(
            self.0.compare_exchange(Self::QUEUED, Self::RETIRED, Ordering::AcqRel, Ordering::Acquire),
            Err(Self::HANDED_OFF),
        )
    }
    fn handoff(&self) -> bool {
        self.0.compare_exchange(Self::QUEUED, Self::HANDED_OFF, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
    }
}

pub(crate) enum Phase {
    Prepare,
    Confirm(LobbyInviteOffer),
}
#[derive(Clone)]
pub struct LobbyInviteRequest(Arc<Mutex<Option<Work>>>);
pub(crate) struct Work {
    pub(crate) scope: Scope,
    pub(crate) phase: Phase,
    expires: Instant,
    admission: Arc<Admission>,
    _permit: Arc<Permit>,
    reply: oneshot::Sender<LobbyInviteResult>,
    wake: Arc<dyn Fn() + Send + Sync>,
}
impl LobbyInviteRequest {
    pub(crate) fn new(
        lane: &InviteLane,
        scope: Scope,
        phase: Phase,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<(Self, LobbyInvitePending), LobbyInviteStatus> {
        let permit = lane.acquire().ok_or(LobbyInviteStatus::QueueRejected)?;
        let admission = Arc::new(Admission::default());
        let (reply, recv) = oneshot::channel();
        let expires = Instant::now() + COMMAND_TTL;
        let pending = LobbyInvitePending {
            scope,
            confirm_witness: match &phase {
                Phase::Prepare => None,
                Phase::Confirm(offer) => Some(offer.witness.clone()),
            },
            expires,
            admission: admission.clone(),
            permit: Some(permit.clone()),
            recv,
            finished: false,
        };
        let work = Work {
            scope,
            phase,
            expires,
            admission,
            _permit: permit,
            reply,
            wake: Arc::new(wake),
        };
        Ok((Self(Arc::new(Mutex::new(Some(work)))), pending))
    }
    pub(crate) fn claim(self) -> Option<Work> {
        self.0.lock().ok()?.take()
    }
}
impl Work {
    pub(crate) fn current(&self) -> bool {
        self.admission.queued() && Instant::now() < self.expires
    }
    pub(crate) fn commit_submission(&self) -> bool {
        Instant::now() < self.expires && self.admission.handoff()
    }
    pub(crate) fn finish(self, result: LobbyInviteResult) {
        if self.reply.send(result).is_ok() {
            (self.wake)();
        }
    }
}

pub struct LobbyInvitePending {
    scope: Scope,
    confirm_witness: Option<LobbyWitness>,
    expires: Instant,
    admission: Arc<Admission>,
    permit: Option<Arc<Permit>>,
    recv: oneshot::Receiver<LobbyInviteResult>,
    finished: bool,
}
impl LobbyInvitePending {
    fn retire(&mut self) {
        self.admission.retire_before_handoff();
        self.finished = true;
        self.permit.take();
    }
    /// True means this request never crossed the local transport handoff.
    /// False leaves the receiver available for the actual actor result.
    pub fn cancel_before_submission(&mut self) -> bool {
        if !self.admission.retire_before_handoff() {
            return false;
        }
        self.retire();
        true
    }
    pub fn is_finished(&self) -> bool {
        self.finished
    }
    /// Same visible actor/launch/lobby/recipient and, for confirmation, the
    /// same authoritative lobby revision only. A retired result is
    /// never applied to a newly opened picker. A timeout with no actor
    /// receipt is Unknown, not a promise that nothing was sent.
    pub fn poll_current(&mut self, state: &State) -> Option<LobbyInviteResult> {
        if self.finished {
            return None;
        }
        if !self.scope.current(state) {
            self.retire();
            return None;
        }
        self.poll()
    }
    fn poll(&mut self) -> Option<LobbyInviteResult> {
        use oneshot::error::TryRecvError;
        // The projected State can still have the same AppId and lobby ID
        // after the actor retires or replaces that lobby. Consume a confirm
        // reply under its original revision, not a freshly sampled proof.
        let receipt = match &self.confirm_witness {
            Some(witness) => match witness.read_current(|| self.recv.try_recv()) {
                WitnessRead::Current(receipt) => receipt,
                WitnessRead::Busy => Err(TryRecvError::Empty),
                WitnessRead::Retired => {
                    self.retire();
                    return None;
                }
            },
            None => self.recv.try_recv(),
        };
        let result = match receipt {
            Ok(LobbyInviteResult::Ready(offer)) if !offer.is_live() => {
                LobbyInviteResult::Finished(LobbyInviteStatus::Expired)
            }
            Ok(result) => result,
            Err(TryRecvError::Empty) if Instant::now() < self.expires => return None,
            Err(_) => LobbyInviteResult::Finished(LobbyInviteStatus::Unknown),
        };
        self.retire();
        Some(result)
    }
}
impl Drop for LobbyInvitePending {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Consume the sole actor review before consulting the original transport.
/// The caller's final live admission is checked in that same actor turn.
/// A duplicate/expired offer never calls the one-shot submit closure.
pub(crate) fn submit_once(
    review: &mut Option<ActorReview>,
    offer: &LobbyInviteOffer,
    proof: &LobbyWitness,
    commit_submission: impl FnOnce() -> bool,
    submit: impl FnOnce() -> bool,
) -> LobbyInviteStatus {
    if !review.as_ref().is_some_and(|r| r.admits(offer, proof)) {
        return LobbyInviteStatus::Expired;
    }
    *review = None;
    // A concurrent IPC leave/replacement may retire the lobby after admits()
    // but before the UI's irreversible CAS. Keep the authoritative seat
    // current until the existing synchronous CM enqueue returns. Check offer
    // expiry again at this final boundary; cancellation still wins via CAS.
    proof.with_current(|| {
        if Instant::now() >= offer.expires || !commit_submission() {
            return LobbyInviteStatus::Expired;
        }
        if submit() {
            LobbyInviteStatus::TransportSubmitted
        } else {
            LobbyInviteStatus::TransportFailed
        }
    }).unwrap_or(LobbyInviteStatus::Expired)
}

impl crate::Client {
    /// Read-only preflight for one *actual currently displayed native game*,
    /// lobby, and recipient. May run when selection changes. No invite sent.
    pub fn try_prepare_lobby_invite(
        &self,
        state: &State,
        recipient: SteamId,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<LobbyInvitePending, LobbyInviteStatus> {
        let scope = Scope::from_state(state, recipient).ok_or(LobbyInviteStatus::Denied)?;
        self.enqueue_scoped_lobby_invite(scope, Phase::Prepare, wake)
    }

    /// Explicit fresh user click. Consume the original opaque review rather
    /// than sampling a new game/lobby/recipient at activation.
    pub fn try_confirm_lobby_invite(
        &self,
        state: &State,
        offer: LobbyInviteOffer,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<LobbyInvitePending, LobbyInviteStatus> {
        let scope = offer.scope();
        if !scope.current(state) || !offer.is_live() {
            return Err(LobbyInviteStatus::Expired);
        }
        self.enqueue_scoped_lobby_invite(scope, Phase::Confirm(offer), wake)
    }

    fn enqueue_scoped_lobby_invite(
        &self,
        scope: Scope,
        phase: Phase,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Result<LobbyInvitePending, LobbyInviteStatus> {
        let crate::ClientTx::Engine(tx, inbox) = &self.tx else {
            return Err(LobbyInviteStatus::QueueRejected);
        };
        let (request, pending) = LobbyInviteRequest::new(&self.invite_lane, scope, phase, wake)?;
        let command = crate::Command::InviteToLobbyScoped(request);
        tx.send(crate::session::Queued::new(command, inbox))
            .map_err(|_| LobbyInviteStatus::QueueRejected)?;
        Ok(pending)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn context() -> LobbyContext {
        LobbyContext {
            owner: 7,
            login: 9,
            transport: 0,
            app: 42,
        }
    }
    fn ticket() -> StopReviewTicket {
        StopReviewTicket {
            owner: 7,
            launch_epoch: 9,
            app_id: 42,
            route_nonce: 11,
            worker_nonce: 12,
        }
    }
    fn state() -> State {
        let mut state = State::default();
        state.phase = crate::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.steam_id = 7;
        state.launch_epoch = 9;
        state.link = crate::Link::Online;
        state.playing = Some(42);
        state.playing_revision = 3;
        state.game_lobby = Some(55);
        state.stop_review_binding = Some((ticket(), 3));
        state.friends.insert(8, model::Relationship::Friend);
        state
    }
    fn proof(seat: &LobbySeat) -> LobbyWitness {
        assert!(seat.begin(context()).unwrap().confirm(55));
        seat.witness(context(), 55).unwrap()
    }

    #[test]
    fn w52_invite_scope_lobby_launch_friend_and_login_are_exact() {
        let original = state();
        let scope = Scope::from_state(&original, 8).unwrap();
        assert!(scope.current(&original));
        for mode in 0..8 {
            let mut changed = state();
            match mode {
                0 => changed.game_lobby = Some(56),
                1 => {
                    changed.playing_revision = 4;
                    changed.stop_review_binding = Some((ticket(), 4));
                }
                2 => changed.launch_epoch = 10,
                3 => changed.steam_id = 10,
                4 => {
                    changed.friends.insert(8, model::Relationship::Blocked);
                }
                5 => changed.playing = Some(43),
                6 => changed.link = crate::Link::Offline,
                7 => changed.connection_attempt_floor += 1,
                _ => unreachable!(),
            }
            assert!(!scope.current(&changed), "mode {mode}");
        }
        assert!(Scope::from_state(&original, 7).is_none());
        let mut replacement = state();
        let mut new = ticket();
        new.worker_nonce = 99;
        replacement.stop_review_binding = Some((new, 3));
        assert!(!scope.current(&replacement)); // even if all display values match
    }

    #[test]
    fn w52_invite_lobby_seat_rejects_aba_out_of_order_reconnect_and_old_slot() {
        let seat = LobbySeat::default();
        let old = proof(&seat);
        let late = seat.begin(context()).unwrap();
        assert!(!old.current());
        assert!(seat.begin(context()).unwrap().confirm(55)); // equal-looking ABA
        assert!(!late.confirm(56));
        let new = seat.witness(context(), 55).unwrap();
        assert!(!old.same_current(&new));
        // Wrong login / transport cannot borrow even the same slot/lobby.
        assert!(
            seat.witness(
                LobbyContext {
                    login: 10,
                    ..context()
                },
                55
            )
            .is_none()
        );
        assert!(
            seat.witness(
                LobbyContext {
                    transport: 1,
                    ..context()
                },
                55
            )
            .is_none()
        );
        let later = seat.begin(context()).unwrap();
        seat.revoke();
        assert!(!later.confirm(55));
        assert!(seat.witness(context(), 55).is_none());
        let other = LobbySeat::default();
        let fresh = proof(&other);
        assert!(!new.same_current(&fresh));
        drop(seat);
        assert!(!old.current());
        other.revoke_matching(context(), 55);
        assert!(!fresh.current());
    }

    #[test]
    fn w52_invite_submit_once_actual_transport_result_not_delivery() {
        let seat = LobbySeat::default();
        let scope = Scope::from_state(&state(), 8).unwrap();
        let proof = proof(&seat);
        let (review, offer) = ActorReview::new(scope, proof.clone());
        let mut review = Some(review);
        let sends = Cell::new(0);
        assert_eq!(
            submit_once(
                &mut review,
                &offer,
                &proof,
                || true,
                || {
                    sends.set(sends.get() + 1);
                    true
                }
            ),
            LobbyInviteStatus::TransportSubmitted
        );
        assert_eq!(
            submit_once(
                &mut review,
                &offer,
                &proof,
                || true,
                || {
                    sends.set(sends.get() + 1);
                    true
                }
            ),
            LobbyInviteStatus::Expired
        );
        assert_eq!(sends.get(), 1);
        let (new, offer) = ActorReview::new(scope, proof.clone());
        review = Some(new);
        assert_eq!(
            submit_once(&mut review, &offer, &proof, || true, || false),
            LobbyInviteStatus::TransportFailed
        );
        assert!(!offer.is_live());
        let (new, offer) = ActorReview::new(scope, proof.clone());
        review = Some(new);
        assert_eq!(
            submit_once(
                &mut review,
                &offer,
                &proof,
                || false,
                || panic!("retired command must not submit")
            ),
            LobbyInviteStatus::Expired
        );
        let (new, offer) = ActorReview::new(scope, proof.clone());
        review = Some(new);
        seat.revoke();
        assert_eq!(
            submit_once(
                &mut review,
                &offer,
                &proof,
                || true,
                || panic!("stale lobby must not submit")
            ),
            LobbyInviteStatus::Expired
        );
    }

    #[test]
    fn m28z_invite_final_handoff_is_guarded_by_current_lobby_and_expiry() {
        let seat = LobbySeat::default();
        let proof = proof(&seat);
        let scope = Scope::from_state(&state(), 8).unwrap();
        let (review, offer) = ActorReview::new(scope, proof.clone());
        let mut review = Some(review);
        let calls = Cell::new(0);
        assert_eq!(submit_once(&mut review, &offer, &proof, || {
            assert!(seat.0.try_lock().is_err()); // revision cannot be cut here
            true
        }, || {
            assert!(seat.0.try_lock().is_err()); // local enqueue under same guard
            calls.set(calls.get() + 1);
            true
        }), LobbyInviteStatus::TransportSubmitted);
        assert_eq!(calls.get(), 1);
        assert!(seat.0.try_lock().is_ok()); // no retained lock after return
        let (new, mut expired) = ActorReview::new(scope, proof.clone());
        review = Some(new);
        expired.expires = Instant::now();
        assert_eq!(submit_once(&mut review, &expired, &proof,
            || panic!("expired review must not hand off"),
            || panic!("expired review must not enqueue")), LobbyInviteStatus::Expired);
        let (new, offer) = ActorReview::new(scope, proof.clone());
        review = Some(new);
        let guard = seat.0.lock().unwrap();
        assert_eq!(submit_once(&mut review, &offer, &proof,
            || panic!("unknown current lobby must not hand off"),
            || panic!("unknown current lobby must not enqueue")), LobbyInviteStatus::Expired);
        drop(guard);
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn w52_invite_bounded_local_queue_single_claim_refusal_and_unknown_timeout() {
        let lane = InviteLane::default();
        let scope = Scope::from_state(&state(), 8).unwrap();
        let (request, mut pending) =
            LobbyInviteRequest::new(&lane, scope, Phase::Prepare, || {}).unwrap();
        assert!(matches!(
            LobbyInviteRequest::new(&lane, scope, Phase::Prepare, || {}),
            Err(LobbyInviteStatus::QueueRejected)
        ));
        let duplicate = request.clone();
        let work = request.claim().unwrap();
        assert!(duplicate.claim().is_none());
        // Fake explicit final actor rejection: not submitted/delivered.
        work.finish(LobbyInviteResult::Finished(LobbyInviteStatus::Denied));
        assert!(matches!(
            pending.poll_current(&state()),
            Some(LobbyInviteResult::Finished(LobbyInviteStatus::Denied))
        ));
        assert!(pending.is_finished());
        let (req, mut pending) =
            LobbyInviteRequest::new(&lane, scope, Phase::Prepare, || {}).unwrap();
        let work = req.claim().unwrap();
        pending.expires = Instant::now();
        assert!(matches!(
            pending.poll_current(&state()),
            Some(LobbyInviteResult::Finished(LobbyInviteStatus::Unknown))
        ));
        assert!(!work.current());
        // Cancelled UI cannot refill lane while the queued item is retained.
        assert!(matches!(
            LobbyInviteRequest::new(&lane, scope, Phase::Prepare, || {}),
            Err(LobbyInviteStatus::QueueRejected)
        ));
        drop(work);
        let (req, pending) = LobbyInviteRequest::new(&lane, scope, Phase::Prepare, || {}).unwrap();
        drop(pending);
        assert!(!req.claim().unwrap().current());
    }

    #[test]
    fn m26e_invite_cancel_or_transport_handoff_is_single_winner() {
        let seat = LobbySeat::default();
        let proof = proof(&seat);
        let scope = Scope::from_state(&state(), 8).unwrap();
        let lane = InviteLane::default();
        for cancel_first in [true, false] {
            let (review, offer) = ActorReview::new(scope, proof.clone());
            let mut review = Some(review);
            let (request, mut pending) =
                LobbyInviteRequest::new(&lane, scope, Phase::Confirm(offer), || {}).unwrap();
            let work = request.claim().unwrap();
            let Phase::Confirm(offer) = &work.phase else { panic!("wrong phase") };
            let sends = Cell::new(0);
            if cancel_first {
                assert!(pending.cancel_before_submission());
            }
            let result = submit_once(&mut review, offer, &proof, || work.commit_submission(), || {
                assert!(!pending.cancel_before_submission());
                sends.set(sends.get() + 1);
                true
            });
            assert!(!work.commit_submission());
            if cancel_first {
                assert_eq!(result, LobbyInviteStatus::Expired);
                assert!(pending.is_finished());
                assert_eq!(sends.get(), 0);
            } else {
                assert_eq!(result, LobbyInviteStatus::TransportSubmitted);
                assert_eq!(sends.get(), 1);
                assert!(!pending.is_finished());
                work.finish(LobbyInviteResult::Finished(result));
                assert!(matches!(pending.poll_current(&state()),
                    Some(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted))));
            }
        }
    }

    #[test]
    fn m45g_invite_replaced_lobby_retires_late_failure_and_accepts_new_confirmation() {
        let seat = LobbySeat::default();
        let snapshot = state();
        let scope = Scope::from_state(&snapshot, 8).unwrap();
        let old_proof = proof(&seat);
        let lane = InviteLane::default();
        let (review, offer) = ActorReview::new(scope, old_proof.clone());
        let mut review = Some(review);
        let (req, mut old_pending) =
            LobbyInviteRequest::new(&lane, scope, Phase::Confirm(offer), || {}).unwrap();
        let old_work = req.claim().unwrap();
        let Phase::Confirm(offer) = &old_work.phase else { panic!("wrong phase") };
        let status = submit_once(
            &mut review, offer, &old_proof, || old_work.commit_submission(), || false,
        );
        assert_eq!(status, LobbyInviteStatus::TransportFailed);

        // The CM enqueue was already attempted when a self-leave/rejoin
        // replaced the lobby. Even the exact same projected IDs are stale.
        seat.revoke_matching(context(), 55);
        let new_proof = proof(&seat);
        assert!(scope.current(&snapshot));
        assert!(!old_proof.same_current(&new_proof));
        old_work.finish(LobbyInviteResult::Finished(status));
        assert!(old_pending.poll_current(&snapshot).is_none(), "old failure became visible");
        assert!(old_pending.is_finished());

        let (review, offer) = ActorReview::new(scope, new_proof.clone());
        let mut review = Some(review);
        let (req, mut new_pending) =
            LobbyInviteRequest::new(&lane, scope, Phase::Confirm(offer), || {}).unwrap();
        let new_work = req.claim().unwrap();
        let Phase::Confirm(offer) = &new_work.phase else { panic!("wrong phase") };
        let submissions = Cell::new(0);
        let status = submit_once(
            &mut review, offer, &new_proof, || new_work.commit_submission(), || {
                submissions.set(submissions.get() + 1);
                true
            },
        );
        assert_eq!(status, LobbyInviteStatus::TransportSubmitted);
        assert_eq!(submissions.get(), 1);
        new_work.finish(LobbyInviteResult::Finished(status));
        assert!(matches!(new_pending.poll_current(&snapshot),
            Some(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted))));
        assert!(new_pending.poll_current(&snapshot).is_none());
    }

    #[test]
    fn m45g_invite_reply_waits_on_busy_seat_without_losing_current_failure() {
        let seat = LobbySeat::default();
        let snapshot = state();
        let scope = Scope::from_state(&snapshot, 8).unwrap();
        let proof = proof(&seat);
        let lane = InviteLane::default();
        let (review, offer) = ActorReview::new(scope, proof.clone());
        let mut review = Some(review);
        let (req, mut pending) =
            LobbyInviteRequest::new(&lane, scope, Phase::Confirm(offer), || {}).unwrap();
        let work = req.claim().unwrap();
        let Phase::Confirm(offer) = &work.phase else { panic!("wrong phase") };
        let status = submit_once(
            &mut review, offer, &proof, || work.commit_submission(), || false,
        );
        assert_eq!(status, LobbyInviteStatus::TransportFailed);
        work.finish(LobbyInviteResult::Finished(status));
        let guard = seat.0.lock().unwrap();
        assert!(pending.poll_current(&snapshot).is_none());
        assert!(!pending.is_finished(), "a busy live seat is not retired");
        drop(guard);
        assert!(matches!(pending.poll_current(&snapshot),
            Some(LobbyInviteResult::Finished(LobbyInviteStatus::TransportFailed))));
        assert!(pending.is_finished());
    }

    #[test]
    fn w52_invite_client_closed_or_custom_queue_and_current_only_poll() {
        let (custom_tx, mut custom_rx) = tokio::sync::mpsc::unbounded_channel();
        let custom = crate::Client::from_sender(custom_tx);
        assert!(matches!(
            custom.try_prepare_lobby_invite(&state(), 8, || {}),
            Err(LobbyInviteStatus::QueueRejected)
        ));
        assert!(custom_rx.try_recv().is_err());
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = crate::Client {
            tx: crate::ClientTx::Engine(tx, crate::session::CloudInbox::default()),
            ..custom
        };
        let mut pending = client.try_prepare_lobby_invite(&state(), 8, || {}).unwrap();
        let queued = rx.try_recv().unwrap();
        let crate::Command::InviteToLobbyScoped(request) =
            crate::Command::clone(queued.transfer_parts().0)
        else {
            panic!("wrong scoped command")
        };
        assert!(matches!(
            client.try_prepare_lobby_invite(&state(), 8, || {}),
            Err(LobbyInviteStatus::QueueRejected)
        ));
        let work = request.claim().unwrap();
        let mut moved = state();
        moved.playing_revision = 4;
        assert!(pending.poll_current(&moved).is_none());
        assert!(pending.is_finished());
        assert!(!work.current());
        drop(work);
        drop(queued);
        drop(rx);
        assert!(matches!(
            client.try_prepare_lobby_invite(&state(), 8, || {}),
            Err(LobbyInviteStatus::QueueRejected)
        ));
    }

    #[test]
    fn m48x_invite_old_submission_never_returns_after_account_reconnect_or_revoke() {
        // All three transitions keep the visible app/lobby/recipient values.
        // Only the current owner, transport epoch or authoritative seat changes.
        for scenario in 0..3 {
            let seat = LobbySeat::default();
            let lane = InviteLane::default();
            let original = state();
            let original_scope = Scope::from_state(&original, 8).unwrap();
            let original_proof = proof(&seat);
            let (review, offer) = ActorReview::new(original_scope, original_proof.clone());
            let mut review = Some(review);
            let (request, mut stale) =
                LobbyInviteRequest::new(&lane, original_scope, Phase::Confirm(offer), || {}).unwrap();
            let duplicate = request.clone();
            let old_work = request.claim().unwrap();
            assert!(duplicate.claim().is_none());
            let Phase::Confirm(offer) = &old_work.phase else { panic!("wrong phase") };
            let calls = Cell::new(0);
            let result = submit_once(
                &mut review,
                offer,
                &original_proof,
                || old_work.commit_submission(),
                || {
                    calls.set(calls.get() + 1);
                    true
                },
            );
            assert_eq!(result, LobbyInviteStatus::TransportSubmitted);
            assert!(!stale.cancel_before_submission());
            assert_eq!(
                submit_once(
                    &mut review, offer, &original_proof,
                    || panic!("old handoff repeated"),
                    || panic!("old transport submission repeated"),
                ),
                LobbyInviteStatus::Expired,
            );

            let mut next = state();
            let mut ctx = context();
            match scenario {
                0 => {
                    next.steam_id = 10;
                    next.launch_epoch += 1;
                    ctx.owner = next.steam_id;
                    ctx.login = next.launch_epoch;
                    next.stop_review_binding = Some((
                        StopReviewTicket {
                            owner: next.steam_id,
                            launch_epoch: next.launch_epoch,
                            ..ticket()
                        },
                        next.playing_revision,
                    ));
                    assert!(original_proof.current(), "exercise UI owner fence");
                }
                1 => {
                    next.connection_attempt_floor += 1;
                    ctx.transport = next.connection_attempt_floor;
                    assert!(original_proof.current(), "exercise UI transport fence");
                }
                2 => {
                    seat.revoke_matching(context(), 55);
                    assert!(seat.begin(ctx).unwrap().confirm(55));
                    assert!(!original_proof.current());
                    assert!(original_scope.current(&next), "exercise witness fence");
                }
                _ => unreachable!(),
            }
            let next_scope = Scope::from_state(&next, 8).unwrap();
            // Deliver the late successful local receipt before the next render:
            // it still must not become a result for the new presentation.
            old_work.finish(LobbyInviteResult::Finished(result));
            assert!(stale.poll_current(&next).is_none(), "scenario {scenario}");
            assert!(stale.is_finished());
            assert!(stale.poll_current(&original).is_none(), "cannot rearm old UI");
            assert_eq!(calls.get(), 1);

            if scenario != 2 {
                assert!(seat.begin(ctx).unwrap().confirm(55));
            }
            let winner = seat.witness(ctx, 55).unwrap();
            let (review, offer) = ActorReview::new(next_scope, winner.clone());
            let mut review = Some(review);
            let (request, mut current) =
                LobbyInviteRequest::new(&lane, next_scope, Phase::Confirm(offer), || {}).unwrap();
            let work = request.claim().unwrap();
            let Phase::Confirm(offer) = &work.phase else { panic!("wrong phase") };
            let result = submit_once(
                &mut review,
                offer,
                &winner,
                || work.commit_submission(),
                || {
                    calls.set(calls.get() + 1);
                    true
                },
            );
            work.finish(LobbyInviteResult::Finished(result));
            assert!(matches!(
                current.poll_current(&next),
                Some(LobbyInviteResult::Finished(LobbyInviteStatus::TransportSubmitted))
            ));
            assert!(current.is_finished());
            assert!(current.poll_current(&next).is_none());
            assert_eq!(calls.get(), 2);
        }
    }

    #[test]
    fn m49v_recent_refresh_keeps_the_current_game_receipt_independent() {
        use crate::{Event, RecentPlayersReadTicket};

        let mut snapshot = State::default();
        snapshot.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        snapshot.apply(&Event::LaunchEpoch { owner: 7, epoch: 9 });
        snapshot.apply(&Event::Link(crate::Link::Online));
        snapshot.playing = Some(42);
        snapshot.playing_revision = 3;
        snapshot.game_lobby = Some(55);
        snapshot.stop_review_binding = Some((ticket(), 3));
        snapshot.friends.insert(8, model::Relationship::Friend);

        let first = RecentPlayersReadTicket { owner: 7, epoch: 9, ordinal: 1 };
        let overtaken = RecentPlayersReadTicket { ordinal: 2, ..first };
        let latest = RecentPlayersReadTicket { ordinal: 3, ..first };
        let result = |ticket, id, app| Event::RecentPlayers {
            ticket,
            result: Ok(vec![model::RecentPlayer {
                steam_id: id, app_id: Some(app), ..Default::default()
            }]),
        };
        snapshot.apply(&Event::RecentPlayersStarted { ticket: first });
        snapshot.apply(&result(first, 8, 42));

        let seat = LobbySeat::default();
        let old_proof = proof(&seat);
        let old_scope = Scope::from_state(&snapshot, 8).unwrap();
        let (_old_review, old_offer) = ActorReview::new(old_scope, old_proof);
        let lane = InviteLane::default();
        let (request, mut old) = LobbyInviteRequest::new(
            &lane, old_scope, Phase::Confirm(old_offer), || {},
        ).unwrap();
        let old_work = request.claim().unwrap();
        snapshot.apply(&Event::RecentPlayersStarted { ticket: overtaken });
        snapshot.apply(&Event::RecentPlayersStarted { ticket: latest });
        snapshot.apply(&Event::RecentPlayers {
            ticket: overtaken, result: Err("fixture superseded".into()),
        });
        assert!(matches!(&snapshot.recent_players, Some(Ok(rows)) if rows.len() == 1 && rows[0].steam_id == 8));
        snapshot.apply(&result(latest, 9, 43));
        assert!(matches!(&snapshot.recent_players, Some(Ok(rows)) if rows.len() == 1 && rows[0].steam_id == 9 && rows[0].app_id == Some(43)));
        assert!(old.poll_current(&snapshot).is_none());
        assert!(!old.is_finished(), "a list refresh does not change the current invite game or friend");

        snapshot.playing = Some(43);
        snapshot.playing_revision += 1;
        snapshot.stop_review_binding = Some((StopReviewTicket {
            app_id: 43, worker_nonce: 13, ..ticket()
        }, snapshot.playing_revision));
        let next_scope = Scope::from_state(&snapshot, 8).unwrap();
        // A typed local refusal can arrive after the game changes, without a
        // lobby send. It belongs to neither the new game nor the list refresh.
        old_work.finish(LobbyInviteResult::Finished(LobbyInviteStatus::Denied));
        assert!(old.poll_current(&snapshot).is_none());
        assert!(old.is_finished());
        snapshot.apply(&result(overtaken, 8, 42));
        assert!(matches!(&snapshot.recent_players, Some(Ok(rows)) if rows.len() == 1 && rows[0].steam_id == 9));

        let next_context = LobbyContext { app: 43, ..context() };
        assert!(seat.begin(next_context).unwrap().confirm(55));
        let next_proof = seat.witness(next_context, 55).unwrap();
        let (_next_review, offer) = ActorReview::new(next_scope, next_proof);
        assert_eq!((offer.recipient(), offer.app_id(), offer.lobby_id()), (8, 43, 55));
        let (request, mut current) = LobbyInviteRequest::new(
            &lane, next_scope, Phase::Confirm(offer), || {},
        ).unwrap();
        assert!(current.poll_current(&snapshot).is_none());
        assert!(!current.is_finished());
        // Simulate only an explicit failure result, not an actual send.
        request.claim().unwrap().finish(LobbyInviteResult::Finished(LobbyInviteStatus::Expired));
        assert!(matches!(
            current.poll_current(&snapshot),
            Some(LobbyInviteResult::Finished(LobbyInviteStatus::Expired))
        ));
        assert!(current.poll_current(&snapshot).is_none());
        assert!(old.poll_current(&snapshot).is_none());
    }
}
