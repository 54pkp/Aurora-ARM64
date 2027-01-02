// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SteamInRust contributors
// Adapted from SteamInRust apps/desktop/src/builtin/friends_voice.rs,
// revision 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8 (MIT).
// The integrated voice crate carries the complete MIT notice (J0).

//! Native, scrollable friend voice controls, also shared by group voice.
//! No request, device enumeration, or microphone authorization on page entry.
use super::{BigPicture, Frame, Id, Rect, Ui, pos2, vec2, steam_views_scale};
use crate::bigpicture::steam_ui::primitives::{sp_row_action, sp_row_toggle, sp_dropdown_overlay_owned, SpDropdownOutcome};
use model::voice::VoiceGateLevel;
use crate::bigpicture::steam_skin::SpPalette;
use crate::bigpicture::focus::{Focus, Place};
use crate::bigpicture::{Page, steam_ui::VoiceRoute};
use crate::bigpicture::paint;
use i18n::t;
use model::{Relationship, SteamId};
use super::group_voice::RoomMembership;
use model::voice::{AudioDevice, Call, CallEnd, CallPhase, CallTarget, VoiceCallScope, VoiceInviteTicket, VoiceOp,
    VoicePersistField, VoiceRoomTicket, VoiceSessionScope, VoiceSettingsChange, VoiceSettingsOutcome, VoiceSettingsTicket};
use client::{Command, State};
use client::voice::{LeaveReceipt, LeaveStatus, RoomJoinReceipt, RoomJoinStatus};
use ui::widgets as w;
use std::sync::atomic::{AtomicU64, Ordering};

mod duplex;

static NEXT_SETTINGS_REQUEST: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum View {
    Friend(Option<SteamId>),
    Group(u64),
}

impl View {
    fn from_voice_page(page: Page, owner: VoiceSessionScope) -> Option<Self> {
        match page {
            Page::Voice(scope, VoiceRoute::Friends(peer)) if scope == owner => Some(Self::Friend(peer)),
            Page::Voice(scope, VoiceRoute::Group(group)) if scope == owner => Some(Self::Group(group)),
            _ => None,
        }
    }

    fn includes(self, target: CallTarget) -> bool {
        match (self, target) {
            (Self::Friend(None), CallTarget::Friend(_)) => true,
            (Self::Friend(Some(id)), CallTarget::Friend(peer)) => id == peer,
            (Self::Group(id), CallTarget::Room { group, .. }) => id == group,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Confirm {
    Start(CallTarget),
    JoinRoom(VoiceRoomTicket),
    Accept(VoiceInviteTicket),
    Microphone(VoiceCallScope, u64),
}

impl Confirm {
    fn target(self) -> CallTarget {
        match self {
            Self::Start(target) => target,
            Self::JoinRoom(ticket) => ticket.target(),
            Self::Accept(ticket) => CallTarget::Friend(ticket.peer),
            Self::Microphone(scope, _) => scope.target,
        }
    }
}

#[derive(Clone)]
struct Pending {
    view: View,
    session: VoiceSessionScope,
    action: Confirm,
    visit: u64,
    armed_frame: u64,
    seen_frame: u64,
    origin: Id,
    room_members: Option<RoomMembership>,
    microphone_fault_at_open: bool,
    direct_input_at_open: Option<DirectInputReview>,
}

impl Pending {
    fn valid(&self, view: View, session: Option<VoiceSessionScope>, visit: u64, frame: u64) -> bool {
        self.view == view && Some(self.session) == session && self.visit == visit
            && view.includes(self.action.target())
            && (frame == self.seen_frame || frame == self.seen_frame.saturating_add(1))
    }

    fn microphone_current(&self, state: &State) -> bool {
        let Confirm::Microphone(call, _) = self.action else { return true };
        state.voice.call.as_ref().is_some_and(|c| microphone_fault(c) == self.microphone_fault_at_open)
            && (!matches!(call.target, CallTarget::Friend(_)) || self.direct_input_at_open.as_ref()
                .is_some_and(|review| review.current(state)))
    }

    fn members_current(&self, state: &State) -> bool {
        match self.action {
            Confirm::JoinRoom(ticket) => self.room_members.as_ref().is_some_and(|roster| roster.current(state, ticket)),
            _ => true,
        }
    }

    fn accept(&self, frame: u64) -> Option<Intent> {
        if frame <= self.armed_frame || frame != self.seen_frame { return None; }
        Some(match self.action {
            Confirm::JoinRoom(ticket) => Intent::JoinReviewed(ticket, self.room_members.clone()?),
            action => Intent::Confirmed(action),
        })
    }
}

enum Intent {
    Confirmed(Confirm),
    JoinReviewed(VoiceRoomTicket, RoomMembership),
    Decline(VoiceInviteTicket),
    Scoped(VoiceCallScope, VoiceOp),
    Settings(SettingsPress),
    Device { input: bool, selected: Option<String>, inventory: u64, call: Option<VoiceCallScope> },
    Devices,
}

fn authenticated_scope(state: &State) -> Option<VoiceSessionScope> {
    state.voice_session_scope.filter(|scope|
        state.steam_id != 0 && scope.account == state.steam_id && scope.epoch != 0)
}

fn session_scope(state: &State) -> Option<VoiceSessionScope> {
    authenticated_scope(state).filter(|_| state.online())
}

// The actor publishes raw State and Scope separately. Neither half of a
// retirement is a confirmed empty call slot.
fn call_slot_empty(state: &State) -> bool {
    state.voice.call.is_none() && state.voice_call_scope.is_none()
}

fn call_scope(state: &State) -> Option<VoiceCallScope> {
    let call = state.voice.call.as_ref()?;
    let session = session_scope(state)?;
    state.voice_call_scope.filter(|scope|
        scope.session == session && scope.target == call.target && scope.generation != 0)
}

fn call_in_view(state: &State, view: View) -> Option<(&Call, VoiceCallScope)> {
    let scope = call_scope(state).filter(|scope| view.includes(scope.target))?;
    Some((state.voice.call.as_ref()?, scope))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EndNotice { Finished, Declined, NoAnswer, Failed }

fn room_left_locally() -> &'static str {
    match i18n::language() {
        i18n::Lang::English => "Left voice chat on this device. Server status not verified here.",
        i18n::Lang::French => "Chat vocal quitté sur cet appareil. État du serveur non vérifié ici.",
        i18n::Lang::Spanish => "Saliste del chat de voz en este dispositivo. Aquí no se verifica el estado del servidor.",
        i18n::Lang::Russian => "Вы вышли из голосового чата на этом устройстве. Состояние сервера здесь не проверяется.",
        i18n::Lang::SimplifiedChinese => "已在此设备退出语音聊天，远端状态未核实。",
    }
}

impl EndNotice {
    fn read(state: &State) -> Option<Self> {
        Some(match state.voice_ended.as_ref()? {
            CallEnd::Finished => Self::Finished,
            CallEnd::Declined => Self::Declined,
            CallEnd::NoAnswer => Self::NoAnswer,
            CallEnd::Failed(_) => Self::Failed,
        })
    }

    // Finished is also emitted before the Leave RPC settles. Only the
    // private receipt for this call distinguishes a local departure; neither
    // that receipt nor an empty local call slot is server acknowledgement.
    fn label_after_leave(self, call: Option<VoiceCallScope>,
        status_for: impl FnOnce(VoiceCallScope) -> Option<LeaveStatus>) -> &'static str {
        if let Some(scope) = call {
            match status_for(scope) {
                Some(LeaveStatus::ProcessedLocally) => return room_left_locally(),
                Some(LeaveStatus::Queued | LeaveStatus::Processing | LeaveStatus::Unconfirmed) if self == Self::Finished =>
                    return t!("Not confirmed"),
                _ => {}
            }
        }
        self.label()
    }

    fn label(self) -> &'static str {
        match self {
            Self::Finished => t!("Voice chat ended"),
            Self::Declined => t!("Voice call declined"),
            Self::NoAnswer => t!("No answer"),
            Self::Failed => t!("Voice chat failed. Try again."),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FeedbackPlace {
    view: View,
    session: VoiceSessionScope,
    visit: u64,
    frame: u64,
}

impl FeedbackPlace {
    fn same_visit(self, old: Self) -> bool {
        self.view == old.view && self.session == old.session && self.visit == old.visit
    }

    fn follows(self, old: Self) -> bool {
        self.same_visit(old) && (self.frame == old.frame || old.frame.checked_add(1) == Some(self.frame))
    }
}

#[derive(Clone, Copy)]
struct RoomJoinRejection {
    place: FeedbackPlace,
    ticket: VoiceRoomTicket,
    review_changed: bool,
}

impl RoomJoinRejection {
    // A queue refusal is evidence only for the exact submitted lease.
    // An expired local review may explain why a fresh selection is needed
    // in the original visit, but is not a result for any replacement row.
    fn visible(self, place: FeedbackPlace, state: &State, pending: bool,
        live_room: impl FnOnce(VoiceRoomTicket) -> bool) -> Option<super::group_voice::JoinNotice> {
        use super::group_voice::JoinNotice;
        if !(if self.review_changed { place.same_visit(self.place) } else { place.follows(self.place) })
            || !self.ticket.identifies(place.session) || !place.view.includes(self.ticket.target())
            || session_scope(state) != Some(place.session)
            || !call_slot_empty(state) || pending {
            return None;
        }
        if self.review_changed {
            Some(JoinNotice::RoomChanged)
        } else if live_room(self.ticket) {
            Some(JoinNotice::Rejected)
        } else {
            (place.frame == self.place.frame).then_some(JoinNotice::RoomChanged)
        }
    }
}

// The legacy Ended/Rejected fields have no target or sequence. Present them
// only with a contiguous, same-view observation of the exact call (for an
// end) or the existing legacy friend-request diagnostic. A room admission
// or leave does not gain a matched reply from an unscoped problem.
#[derive(Clone, Copy)]
struct VoiceFeedback {
    place: FeedbackPlace,
    target: CallTarget,
    call: Option<VoiceCallScope>,
    before_end: Option<EndNotice>,
    before_problem: Option<Id>,
    requested: bool,
    reported: bool,
}

impl VoiceFeedback {
    fn new(place: FeedbackPlace, target: CallTarget, call: Option<VoiceCallScope>,
        state: &State, requested: bool) -> Self {
        Self {
            place, target, call, before_end: EndNotice::read(state),
            before_problem: voice_problem_stamp(state), requested, reported: false,
        }
    }

    fn observe(place: FeedbackPlace, previous: Option<Self>, state: &State)
        -> (Option<Self>, Option<EndNotice>, bool) {
        if session_scope(state) != Some(place.session) { return (None, None, false); }
        let previous = previous.filter(|p| place.follows(p.place));
        let end = EndNotice::read(state);
        let problem = voice_problem_stamp(state);
        if let Some(scope) = call_scope(state) {
            if !place.view.includes(scope.target) { return (None, None, false); }
            let mut next = previous.filter(|prior| prior.call == Some(scope))
                .unwrap_or_else(|| Self::new(place, scope.target, Some(scope), state, false));
            next.place = place;
            next.before_end = end;
            next.before_problem = next.before_problem.filter(|prior| Some(*prior) == problem);
            // An unrelated live call, or merely seeing activity, never arms a rejection.
            let rejected = !matches!(next.target, CallTarget::Room { .. })
                && next.requested && problem.is_some() && next.before_problem.is_none();
            return (Some(next), None, rejected);
        }
        let Some(mut next) = previous else { return (None, None, false); };
        let raw = state.voice.call.as_ref().map(|call| call.target);
        if raw.is_some_and(|target| target != next.target) { return (None, None, false); }
        next.place = place;
        if let Some(scope) = state.voice_call_scope {
            // A newer scope can precede the new raw State. It retires the
            // old presentation, not evidence that the old request settled.
            if scope.session != place.session || scope.target != next.target
                || next.call.is_some_and(|old| old != scope) {
                return (None, None, false);
            }
            return (Some(next), None, false);
        }
        next.before_end = next.before_end.filter(|prior| Some(*prior) == end);
        next.before_problem = next.before_problem.filter(|prior| Some(*prior) == problem);
        let room = matches!(next.target, CallTarget::Room { .. });
        // For a room, only an observed exact call disappearing may present an
        // end. A generic actor problem or Ended without that witness is not a
        // result for the local room ticket or a requested Leave.
        let ended = end.filter(|_| next.before_end.is_none() && (!room || next.call.is_some()));
        let rejected = !room && next.requested && problem.is_some() && next.before_problem.is_none();
        let visible = ended.is_some() || rejected;
        if !visible && (next.reported || next.call.is_some() && raw.is_none()) {
            return (None, None, false);
        }
        next.reported |= visible;
        (Some(next), ended, rejected)
    }
}

// The actor publishes State and Scope separately. A local command dispatch is
// neither admission nor a connection, and a render pass cannot mint another
// command while those events travel. This latch deliberately survives changing
// friend/room screens; it is owned by the authenticated session, not a row.
const REQUEST_UNCONFIRMED_SECONDS: f64 = 25.0;

fn voice_problem_stamp(state: &State) -> Option<Id> {
    // Never echo the free-form backend error; an in-memory stamp only lets us
    // distinguish a new error from the one already present at dispatch.
    state.voice_problem.as_ref().map(|reason| Id::new(reason))
}

#[derive(Clone, PartialEq)]
struct AdmissionAwait {
    action: Confirm,
    place: Option<FeedbackPlace>,
    room_members: Option<RoomMembership>,
    room_receipt: Option<RoomJoinReceipt>,
    since: f64,
    before_end: Option<EndNotice>,
    before_problem: Option<Id>,
}

impl AdmissionAwait {
    fn target(&self) -> CallTarget {
        self.action.target()
    }

    fn target_current(&self, state: &State, live_room: impl Fn(VoiceRoomTicket) -> bool) -> bool {
        if self.place.is_none_or(|place| session_scope(state) != Some(place.session))
            || !target_allowed(state, self.target()) {
            return false;
        }
        match self.action {
            Confirm::Start(CallTarget::Friend(_)) => true,
            Confirm::Accept(ticket) => current_invite(state, ticket),
            Confirm::JoinRoom(ticket) => live_room(ticket)
                && self.room_members.as_ref().is_some_and(|roster| roster.current(state, ticket)),
            _ => false,
        }
    }

    fn room_status(&self) -> Option<RoomJoinStatus> {
        let Confirm::JoinRoom(ticket) = self.action else { return None };
        self.room_receipt.as_ref()?.status_for(ticket)
    }

    fn label(&self, now: f64) -> &'static str {
        if matches!(self.room_status(), Some(RoomJoinStatus::Unconfirmed(_))) {
            t!("Not confirmed")
        } else {
            request_label(now, self.since)
        }
    }

    fn owns_room_focus(status: Option<RoomJoinStatus>, call: VoiceCallScope) -> bool {
        matches!(status, Some(RoomJoinStatus::Preparing(owner) | RoomJoinStatus::Submitted(owner)
            | RoomJoinStatus::Rejected(Some(owner))) if owner == call)
    }

    fn needs_room_wake(status: Option<RoomJoinStatus>) -> bool {
        // The sender may finish after reconciliation but before painting. Even after the
        // timeout text appeared, a definitive result needs a fresh reconciliation frame.
        status.is_some() && !matches!(status, Some(RoomJoinStatus::Unconfirmed(_)))
    }

    fn owns_failure(status: Option<RoomJoinStatus>, call: VoiceCallScope) -> bool {
        Self::owns_room_focus(status, call) || matches!(status,
            Some(RoomJoinStatus::Unconfirmed(owner) | RoomJoinStatus::Retired(owner)) if owner == call)
    }

    fn poll_room(&self) -> bool { Self::needs_room_wake(self.room_status()) }

    fn terminal(&self, state: &State, status: Option<RoomJoinStatus>, left_locally: impl FnOnce(VoiceCallScope) -> bool) -> bool {
        if let Some(status) = status {
            // A private sender can settle before the intermediate Connecting frame ever paints.
            // A registry lease, a generic error or a matching room name is not this attempt.
            return match status {
                RoomJoinStatus::Admitted(_) | RoomJoinStatus::Rejected(_) | RoomJoinStatus::Retired(_) => true,
                RoomJoinStatus::Queued => false,
                RoomJoinStatus::Preparing(old) | RoomJoinStatus::Submitted(old) | RoomJoinStatus::Unconfirmed(old) =>
                    call_scope(state).is_some_and(|new| new.session == old.session && new.generation > old.generation)
                    || call_slot_empty(state) && left_locally(old),
            };
        }
        // A live scope is authoritative for legacy untracked submissions.
        // A raw State-before-Scope publication is not admission or rejection.
        if call_scope(state).is_some() { return true; }
        if !call_slot_empty(state) { return false; }
        // Without a private result the compatibility path has no matched failure.
        if matches!(self.action, Confirm::JoinRoom(_)) { return false; }
        let end = EndNotice::read(state);
        let problem = voice_problem_stamp(state);
        (end.is_some() && end != self.before_end)
            || (problem.is_some() && problem != self.before_problem)
            // With no raw call, an actor snapshot that retired the exact
            // invitation cannot authorize another answer to that ticket.
            || matches!(self.action, Confirm::Accept(ticket) if !current_invite(state, ticket))
    }
}

// PTT mode and key have different actor fields but share one physical
// microphone permission. A queued edit must not be combined with another
// edit (or new grant) based on the old mode/key/capture snapshot.
#[derive(Clone, Copy, PartialEq)]
struct PttAwait {
    ticket: VoiceSettingsTicket,
    since: f64,
}

impl PttAwait {
    fn current(self, state: &State) -> bool {
        session_scope(state) == Some(self.ticket.session)
            && match self.ticket.call {
                None => state.voice.call.is_none() && state.voice_call_scope.is_none(),
                Some(call) => state.voice.call.as_ref().is_some_and(|raw| raw.target == call.target)
                    && state.voice_call_scope.is_none_or(|scope| scope == call)
                    && state.voice_ended.is_none(),
            }
    }

    fn settled(self, state: &State) -> bool {
        let readback = &state.voice_settings.readback;
        if readback.session != Some(self.ticket.session) { return false; }
        readback.receipt.as_ref().is_some_and(|receipt| {
            let ticket = receipt.ticket;
            ticket.session == self.ticket.session && ticket.call == self.ticket.call
                && ((ticket == self.ticket
                    && matches!(&receipt.change, VoiceSettingsChange::PushToTalk(_) | VoiceSettingsChange::PushToTalkKey(_)))
                    // The actor's per-session SettingsEdits.seen increases
                    // before handling a request. A newer matching-scope
                    // receipt also fences the older request: it may have
                    // applied or been rejected, but cannot apply later.
                    // Do not report success from this superseding receipt.
                    || ticket.request > self.ticket.request)
        })
    }
}

type SharedLeaveAttempt = (VoiceCallScope, Option<LeaveReceipt>, f64);

fn shared_leave_attempt_id() -> Id { Id::new("bp-voice-shared-leave-attempt") }

#[derive(Clone, Copy, PartialEq)]
struct DeafAwait {
    scope: VoiceCallScope,
    desired: bool,
    since: f64,
}

impl DeafAwait {
    fn settled(self, current: Option<VoiceCallScope>, actual: Option<bool>, empty: bool) -> bool {
        empty || current.is_some_and(|call| call != self.scope || actual == Some(self.desired))
    }
}

#[derive(Clone, Default, PartialEq)]
struct VoiceRequests {
    session: Option<VoiceSessionScope>,
    admission: Option<AdmissionAwait>,
    refused_room: Option<AdmissionAwait>,
    refused_friend: Option<AdmissionAwait>,
    leaving: Option<(VoiceCallScope, f64)>,
    leave_receipt: Option<LeaveReceipt>,
    leave_rejected: Option<VoiceCallScope>,
    declining: Vec<(VoiceInviteTicket, f64)>,
    ptt: Option<PttAwait>,
    deaf: Option<DeafAwait>,
    deaf_not_queued: Option<VoiceCallScope>,
}

impl VoiceRequests {
    // Read the current private attempt once, not two independently changing snapshots.
    fn reconcile_admission(&mut self, state: &State, read: impl FnOnce(&AdmissionAwait) -> Option<RoomJoinStatus>) {
        let Some(a) = self.admission.as_mut() else { return };
        let status = read(a);
        if a.terminal(state, status, |old| self.leave_receipt.as_ref().and_then(|r| r.status_for(old))
            == Some(LeaveStatus::ProcessedLocally)) {
            let settled = self.admission.take();
            self.refused_friend = settled.as_ref().filter(|a| a.place.is_some()
                && matches!(a.action, Confirm::Start(CallTarget::Friend(_)) | Confirm::Accept(_))
                && call_slot_empty(state)
                && voice_problem_stamp(state).is_some_and(|problem| Some(problem) != a.before_problem))
                .cloned();
            self.refused_room = settled.filter(|a|
                a.place.is_some() && matches!(status, Some(RoomJoinStatus::Rejected(_))));
        } else {
            if state.voice_ended.is_none() { a.before_end = None; }
            if state.voice_problem.is_none() { a.before_problem = None; }
        }
    }

    fn reconcile(&mut self, state: &State) -> bool {
        let previous = self.clone();
        let session = authenticated_scope(state);
        if self.session != session {
            *self = Self { session, ..Default::default() };
        } else if session_scope(state).is_some() {
            self.reconcile_admission(state, AdmissionAwait::room_status);
            let current = call_scope(state);
            if self.deaf.is_some_and(|pending| pending.settled(
                current, state.voice.call.as_ref().map(|call| call.deaf), call_slot_empty(state)))
            {
                self.deaf = None;
            }
            // Keep the private local Leave evidence across the two retirement publications.
            // It carries no dispatch authority and no newer call may inherit it.
            if current.is_some_and(|call| self.leave_receipt.as_ref().is_some_and(|r| r.status_for(call).is_none())) {
                self.leave_receipt = None;
            }
            let retired = |scope| call_slot_empty(state) || current.is_some_and(|now| now != scope);
            if self.deaf_not_queued.is_some_and(retired) { self.deaf_not_queued = None; }
            if self.leave_rejected.is_some_and(retired) { self.leave_rejected = None; }
            if let Some((scope, _)) = self.leaving {
                if retired(scope) {
                    self.leaving = None;
                } else if current == Some(scope)
                    && let Some(status) = self.leave_receipt.as_ref().and_then(|r| r.status_for(scope))
                {
                    self.observe_leave(scope, status);
                }
            }
            self.declining.retain(|(ticket, _)| current_invite(state, *ticket));
            if self.ptt.is_some_and(|pending| !pending.current(state) || pending.settled(state)) {
                self.ptt = None;
            }
        } else {
            // Losing transport with the same authenticated owner/epoch is
            // not admission or leave acknowledgement. Keep those latches,
            // but the old PTT setting/grant is not retained while offline.
            self.ptt = None;
        }
        *self != previous
    }

    fn reconcile_presentation(&mut self, state: &State, live_room: impl Fn(VoiceRoomTicket) -> bool) {
        self.reconcile(state);
        if self.refused_room.as_ref().is_some_and(|a|
            call_scope(state).is_some_and(|current| a.room_status() != Some(RoomJoinStatus::Rejected(Some(current))))) {
            self.refused_room = None;
        } else if let Some(a) = self.refused_room.as_mut() && !a.target_current(state, &live_room) {
            // Retire the named presentation but keep enough provenance to avoid repeating
            // this exact room's failure as an anonymous group-wide retry recommendation.
            a.place = None;
        }
        if let Some(admission) = self.admission.as_mut()
            && !admission.target_current(state, live_room)
        {
            // This is local retirement, not an actor result. Keep the global
            // single-flight latch but never reattach the old named waiting row.
            admission.place = None;
        }
    }

    fn submit_leave(&mut self, scope: VoiceCallScope, now: f64, receipt: Option<LeaveReceipt>) {
        self.leaving = receipt.as_ref().map(|_| (scope, now));
        self.leave_rejected = receipt.is_none().then_some(scope);
        self.leave_receipt = receipt;
    }

    fn sync_shared_leave(&mut self, state: &State, shared: Option<SharedLeaveAttempt>) -> (bool, bool) {
        let Some((scope, receipt, since)) = shared else { return (false, false); };
        if self.session != Some(scope.session) {
            return (false, true);
        }
        let current = call_scope(state);
        if current.is_some_and(|now| now != scope) {
            return (false, true);
        }
        if call_slot_empty(state) {
            if self.leave_receipt.is_none()
                && receipt.as_ref().and_then(|r| r.status_for(scope)).is_some()
            {
                self.leave_receipt = receipt;
            }
            return (false, true);
        }
        let same_call = current == Some(scope)
            || state.voice_call_scope == Some(scope)
            || state.voice.call.as_ref().is_some_and(|raw| raw.target == scope.target);
        if !same_call {
            return (false, true);
        }
        let adopt = match self.leaving {
            None => true,
            Some((old, old_since)) => old == scope && since > old_since,
        };
        if adopt {
            let rejected = receipt.is_none();
            self.submit_leave(scope, since, receipt);
            return (true, rejected);
        }
        (false, false)
    }

    fn leave_status_label_for(status: Option<LeaveStatus>, now: f64, since: f64) -> &'static str {
        match status {
            Some(LeaveStatus::ProcessedLocally) =>
                t!("Leave request processed locally. Remote departure not confirmed."),
            Some(LeaveStatus::Unconfirmed) => t!("Not confirmed"),
            _ => request_label(now, since),
        }
    }

    fn call_leaving(&self, scope: VoiceCallScope) -> bool {
        self.leaving.is_some_and(|(leaving, _)| leaving == scope)
    }

    fn leave_status_label(&self, scope: VoiceCallScope, now: f64, since: f64) -> &'static str {
        Self::leave_status_label_for(
            self.leave_receipt.as_ref().and_then(|r| r.status_for(scope)),
            now,
            since,
        )
    }

    fn observe_leave(&mut self, scope: VoiceCallScope, status: LeaveStatus) {
        // The receipt came from this attempt's private channel. A local
        // completion or interrupted processing cannot authorize another
        // Leave, redial, or microphone grant. Await normal State + Scope.
        if status == LeaveStatus::Rejected && self.leaving.is_some_and(|(call, _)| call == scope) {
            self.leaving = None;
            self.leave_receipt = None;
            self.leave_rejected = Some(scope);
        }
    }

    fn deaf_pending(&self, scope: VoiceCallScope) -> Option<DeafAwait> {
        self.deaf.filter(|pending| pending.scope == scope)
    }

    fn ordinary_ready(&self) -> bool {
        self.admission.is_none() && self.leaving.is_none()
    }

    fn ptt_ready(&self) -> bool {
        self.ordinary_ready() && self.ptt.is_none()
    }

    fn device_ready(&self, input: bool) -> bool {
        self.ordinary_ready() && (!input || self.ptt.is_none())
    }

    // The wire is globally single-flight, but a different page, visit or
    // replacement lease cannot claim the original request's presentation.
    fn visible_admission(&self, place: FeedbackPlace, state: &State,
        live_room: impl Fn(VoiceRoomTicket) -> bool) -> Option<AdmissionAwait> {
        let admission = self.admission.as_ref()?;
        (self.session == Some(place.session)
            && admission.place.is_some_and(|origin| place.same_visit(origin))
            && place.view.includes(admission.target())
            && admission.target_current(state, live_room)).then(|| admission.clone())
    }

    fn refusal_for(&self, place: FeedbackPlace, state: &State, ticket: VoiceRoomTicket,
        live_room: impl Fn(VoiceRoomTicket) -> bool) -> Option<&AdmissionAwait> {
        self.refused_room.as_ref().filter(|a| self.admission.is_none()
            && self.session == Some(place.session) && a.action == Confirm::JoinRoom(ticket)
            && a.place.is_some_and(|origin| place.same_visit(origin)) && place.view.includes(ticket.target())
            && a.target_current(state, live_room))
    }

    // A legacy failure can hold its original navigation anchor during the
    // receipt fence; it cannot authorize a retry or identify a different row.
    fn friend_refusal_for(&self, place: FeedbackPlace, state: &State, action: Confirm)
        -> Option<&AdmissionAwait> {
        self.refused_friend.as_ref().filter(|a| self.admission.is_none()
            && self.session == Some(place.session) && a.action == action
            && a.place.is_some_and(|origin| place.same_visit(origin))
            && place.view.includes(a.target()) && a.target_current(state, |_| false))
    }

    fn declining(&self, ticket: VoiceInviteTicket) -> Option<f64> {
        self.declining.iter().find(|(old, _)| *old == ticket).map(|(_, since)| *since)
    }

    fn allows_confirm(&self, action: Confirm) -> bool {
        self.ordinary_ready() && match action {
            Confirm::Accept(ticket) => self.declining(ticket).is_none(),
            Confirm::Microphone(..) => self.ptt.is_none(),
            _ => true,
        }
    }

    fn allows_intent(&self, intent: &Intent) -> bool {
        match intent {
            Intent::Confirmed(action) => self.allows_confirm(*action),
            Intent::JoinReviewed(ticket, _) => self.allows_confirm(Confirm::JoinRoom(*ticket)),
            Intent::Decline(ticket) => self.declining(*ticket).is_none()
                && !self.admission.as_ref().is_some_and(|a| a.action == Confirm::Accept(*ticket)),
            Intent::Scoped(_, VoiceOp::Leave) => self.leaving.is_none(),
            Intent::Scoped(scope, VoiceOp::SetDeaf(_)) =>
                self.ordinary_ready() && self.deaf_pending(*scope).is_none(),
            // Revocation must remain available even as a leave is settling.
            Intent::Scoped(_, VoiceOp::SetMuted(true)) => true,
            Intent::Settings(press) if matches!(&press.edit,
                SettingsEdit::PushToTalk { .. } | SettingsEdit::PushToTalkKey { .. }) => self.ptt_ready(),
            Intent::Device { input, .. } => self.device_ready(*input),
            _ => self.ordinary_ready(),
        }
    }

    fn note_admission(&mut self, action: Confirm, place: Option<FeedbackPlace>, state: &State, now: f64) {
        if matches!(action, Confirm::Start(_) | Confirm::JoinRoom(_) | Confirm::Accept(_)) {
            self.leave_receipt = None;
            self.refused_room = None;
            self.refused_friend = None;
            self.admission = Some(AdmissionAwait {
                action, place, room_receipt: None, since: now, before_end: EndNotice::read(state),
                before_problem: voice_problem_stamp(state),
                room_members: match action {
                    Confirm::JoinRoom(ticket) => RoomMembership::read(state, ticket),
                    _ => None,
                },
            });
        }
    }

    fn note_deaf_delivery(&mut self, scope: VoiceCallScope, desired: bool, since: f64, queued: bool) {
        if queued {
            self.deaf = Some(DeafAwait { scope, desired, since });
            self.deaf_not_queued = None;
        } else {
            // Definite non-delivery is not a backend readback; keep the real sound state.
            self.deaf_not_queued = Some(scope);
        }
    }

    fn note_other(&mut self, command: &Command, place: Option<FeedbackPlace>, state: &State, now: f64) {
        match command {
            Command::VoiceSessionScoped(_, VoiceOp::CallFriend(peer)) =>
                self.note_admission(Confirm::Start(CallTarget::Friend(*peer)), place, state, now),
            Command::VoiceSessionScoped(_, VoiceOp::Accept(ticket)) =>
                self.note_admission(Confirm::Accept(*ticket), place, state, now),
            Command::VoiceSessionScoped(_, VoiceOp::Decline(ticket)) => {
                if self.declining(*ticket).is_none() { self.declining.push((*ticket, now)); }
            }
            Command::VoiceScoped(scope, VoiceOp::Leave) => {
                self.leave_rejected = None;
                self.leave_receipt = None;
                self.leaving = Some((*scope, now));
            }
            Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings { ticket,
                change: VoiceSettingsChange::PushToTalk(_) | VoiceSettingsChange::PushToTalkKey(_), .. }) =>
                self.ptt = Some(PttAwait { ticket: *ticket, since: now }),
            _ => {}
        }
    }
}

fn request_label(now: f64, since: f64) -> &'static str {
    if now.is_finite() && since.is_finite() && now >= since
        && now - since < REQUEST_UNCONFIRMED_SECONDS {
        t!("Waiting for confirmation")
    } else {
        // Time alone is not a rejection or a safe authorization to redial.
        t!("Not confirmed")
    }
}

fn friend_presence(state: &State, peer: SteamId) -> Option<&'static str> {
    // Persona Busy is a presence status, not proof a call was refused or
    // that the peer is on another call. Preserve explicit admission controls.
    match state.personas.get(&peer).map(|p| p.state) {
        Some(model::PersonaState::Busy) => Some(t!("Busy")),
        Some(model::PersonaState::Offline) => Some(t!("Offline")),
        _ => None,
    }
}

fn is_friend(state: &State, id: SteamId) -> bool {
    id != 0 && id != state.steam_id && state.friends.get(&id) == Some(&Relationship::Friend)
}

fn current_invite(state: &State, ticket: VoiceInviteTicket) -> bool {
    session_scope(state).is_some_and(|scope| ticket.identifies(scope))
        && is_friend(state, ticket.peer) && state.voice.incoming_tickets.contains(&ticket)
}

fn can_start(state: &State, target: CallTarget) -> bool {
    call_slot_empty(state) && target_allowed(state, target)
        && !matches!(target, CallTarget::Friend(id) if state.voice.incoming.contains(&id)
            || state.voice.incoming_tickets.iter().any(|ticket| ticket.peer == id))
}

fn target_allowed(state: &State, target: CallTarget) -> bool {
    match target {
        CallTarget::Friend(id) => is_friend(state, id),
        CallTarget::Room { group, room } => super::group_voice::has_unique_room(state, group, room),
    }
}

// The client admission lease can retire before a separately delivered State
// snapshot. Keep ordinary call UI and its input witness tied to both.
fn current_call_room_ticket(state: &State, client: &client::Client) -> Option<VoiceRoomTicket> {
    let scope = call_scope(state)?;
    let CallTarget::Room { group, room } = scope.target else { return None; };
    client.voice_room_ticket(scope.session, group, room)
        .filter(|ticket| current_room_ticket(state, client, *ticket))
}

fn call_target_live(state: &State, scope: VoiceCallScope, ticket: Option<VoiceRoomTicket>) -> bool {
    call_scope(state) == Some(scope) && target_allowed(state, scope.target)
        && match scope.target {
            CallTarget::Friend(_) => true,
            CallTarget::Room { .. } => ticket.is_some_and(|ticket|
                ticket.identifies(scope.session) && ticket.target() == scope.target),
        }
}

fn call_settings_live(state: &State, view: View, ticket: Option<VoiceRoomTicket>) -> bool {
    call_settings_in_view(state, view) && call_scope(state)
        .is_none_or(|scope| call_target_live(state, scope, ticket))
}

// A new lease for the same room/call is not the lease on which the control
// was painted. Safety-only operations deliberately remain available.
fn intent_room_lease_current(state: &State, intent: &Intent,
    painted: Option<VoiceRoomTicket>, current: Option<VoiceRoomTicket>) -> bool {
    let Some(scope) = call_scope(state) else { return true; };
    if !matches!(scope.target, CallTarget::Room { .. }) { return true; }
    match intent {
        Intent::Scoped(_, VoiceOp::Leave | VoiceOp::SetMuted(true)) => true,
        Intent::Confirmed(Confirm::Microphone(..)) | Intent::Scoped(..)
        | Intent::Settings(_) | Intent::Device { .. } | Intent::Devices =>
            painted == current && call_target_live(state, scope, current),
        _ => true, // Join/Accept retain their own exact receipt and review gates.
    }
}

fn fresh_snapshot(expected: VoiceSessionScope, live: Option<VoiceSessionScope>,
    expected_call: VoiceCallScope, current_call: Option<VoiceCallScope>) -> bool {
    Some(expected) == live && expected_call.session == expected && Some(expected_call) == current_call
}

fn may_grant(expected: VoiceSessionScope, live: Option<VoiceSessionScope>,
    selected: VoiceCallScope, current: Option<VoiceCallScope>, phase: CallPhase, muted: bool) -> bool {
    fresh_snapshot(expected, live, selected, current) && phase == CallPhase::InCall && muted
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MicrophoneReadiness {
    UnsupportedKey,
    WaitingForCapture,
    Ready(u64),
}

impl MicrophoneReadiness {
    fn revision(self) -> Option<u64> {
        match self {
            Self::Ready(revision) => Some(revision),
            _ => None,
        }
    }

    fn notice(self) -> Option<&'static str> {
        match self {
            Self::UnsupportedKey => Some(t!("Choose a supported push-to-talk key before unmuting")),
            Self::WaitingForCapture => Some(match i18n::language() {
                i18n::Lang::English => "Microphone not ready yet",
                i18n::Lang::French => "Micro pas encore prêt",
                i18n::Lang::Spanish => "Micrófono aún no listo",
                i18n::Lang::Russian => "Микрофон ещё не готов",
                i18n::Lang::SimplifiedChinese => "麦克风尚未就绪",
            }),
            Self::Ready(_) => None,
        }
    }
}

pub(super) fn call_device_change_pending(state: &State, scope: VoiceCallScope, input: bool) -> bool {
    let readback = &state.voice_settings.readback;
    readback.session == Some(scope.session)
        && readback.device(input).pending.as_ref().is_some_and(|(ticket, _)| {
            ticket.session == scope.session && ticket.call == Some(scope)
        })
}

// A device list does not open a stream. Conversely, once this direct call
// has an inventory, a saved explicit ID absent (or ambiguous) in that
// direction cannot identify the old route. A system-default preference is
// not a device ID: accepted graph proof remains authoritative there.
fn direct_preference_present(state: &State, call: VoiceCallScope, input: bool) -> bool {
    if !matches!(call.target, CallTarget::Friend(_)) { return true; }
    let settings = &state.voice_settings;
    let Some(selected) = (if input { &settings.input } else { &settings.output }).as_deref()
        else { return true; };
    match (&state.voice_devices, settings.readback.inventory_revision) {
        (None, None) => true, // never require enumeration merely to read independent graph proof
        (Some((inputs, outputs)), Some(_)) => !selected.is_empty()
            && (if input { inputs } else { outputs }).iter()
                .filter(|d| d.id == selected).take(2).count() == 1,
        _ => false, // invalidated/incomplete snapshot cannot revive a retired explicit choice
    }
}

#[derive(Clone)]
struct DirectInputReview {
    selected: Option<String>,
    inventory: Option<u64>,
    default_inputs: Option<Vec<String>>,
}

impl DirectInputReview {
    // Devices and Settings are separate actor events. A System default review
    // has no explicit ID: bind it to input identities, never labels or output order.
    fn default_inputs(state: &State) -> Option<Vec<&str>> {
        if state.voice_settings.input.is_some() { return None; }
        let (inputs, _) = state.voice_devices.as_ref()?;
        let mut ids: Vec<_> = inputs.iter().map(|device| device.id.as_str()).collect();
        ids.sort_unstable();
        Some(ids)
    }

    fn capture(state: &State) -> Self {
        Self { selected: state.voice_settings.input.clone(), inventory: state.voice_settings.readback.inventory_revision,
            default_inputs: Self::default_inputs(state).map(|ids| ids.into_iter().map(str::to_owned).collect()) }
    }

    fn current(&self, state: &State) -> bool {
        self.selected == state.voice_settings.input && self.inventory == state.voice_settings.readback.inventory_revision
            && match (&self.default_inputs, Self::default_inputs(state)) {
                (None, None) => true,
                (Some(old), Some(now)) => old.iter().map(String::as_str).eq(now),
                _ => false,
            }
    }
}

fn microphone_readiness(state: &State, selected: VoiceCallScope) -> Option<MicrophoneReadiness> {
    let call = state.voice.call.as_ref()?;
    if !may_grant(selected.session, session_scope(state), selected, call_scope(state), call.phase, call.muted)
        || !target_allowed(state, selected.target) {
        return None;
    }
    let settings = &state.voice_settings;
    if !client::voice::ptt_config_valid(settings) {
        return Some(MicrophoneReadiness::UnsupportedKey);
    }
    // An accepted input change revokes capture before the actor publishes its
    // pending Settings snapshot. The independent mute/capture update can lag.
    // Do not let that older capture revision arm the review during the switch.
    if call_device_change_pending(state, selected, true) || !direct_preference_present(state, selected, true) {
        return Some(MicrophoneReadiness::WaitingForCapture);
    }
    // State/Scope may arrive before the independent Settings event. This is
    // the actor's revision, not evidence of a device opening or failing.
    Some(match settings.readback.capture {
        Some((scope, revision)) if scope == selected && settings.readback.session == Some(selected.session) =>
            MicrophoneReadiness::Ready(revision),
        _ => MicrophoneReadiness::WaitingForCapture,
    })
}

// The production actor publishes these independent directional failures for
// both friend calls and group rooms. A group route is not a mic permission.
fn microphone_fault(call: &Call) -> bool {
    call.mic_problem.is_some()
}

fn microphone_permission_current(state: &State, scope: VoiceCallScope) -> bool {
    call_scope(state) == Some(scope) && target_allowed(state, scope.target)
        && state.voice.call.as_ref().is_some_and(|call|
            call.phase == CallPhase::InCall && !call.muted && !microphone_fault(call))
        && state.voice_settings.readback.session == Some(scope.session)
        && !call_device_change_pending(state, scope, true)
        // Zero is a valid initial capture revision; this is permission, not
        // a verified live microphone stream.
        && state.voice_settings.readback.capture.is_some_and(|(owner, _)| owner == scope)
}

fn microphone_row_id(scope: VoiceCallScope, revision: Option<u64>) -> Id {
    // A just-enabled row cannot borrow the old row's input witness.
    voice_id((scope, "mic", revision))
}

type MicrophoneFocus = (FeedbackPlace, VoiceCallScope, Option<VoiceRoomTicket>, Id);

fn microphone_focus_key(ctx: &egui::Context) -> Id {
    voice_id(("microphone-focus", ctx.viewport_id()))
}

// Resolve only the displaced navigation anchor on the exact current call and
// visit. The revision-specific operation id still requires a new input witness.
fn microphone_focus_destination(state: &State, place: FeedbackPlace, scope: VoiceCallScope,
    room: Option<VoiceRoomTicket>, focused: Id, previous: Option<MicrophoneFocus>,
    retired: Option<&Pending>) -> Option<Id> {
    if !place.view.includes(scope.target) || scope.session != place.session
        || !call_target_live(state, scope, room) { return None; }
    let displaced_review = retired.is_some_and(|p| p.valid(place.view, Some(place.session), place.visit, place.frame)
        && matches!(p.action, Confirm::Microphone(old, _) if old == scope)
        && (focused == confirmation_id(p.action, "confirm-cancel")
            || focused == confirmation_id(p.action, "confirm-apply")));
    let displaced_row = previous.is_some_and(|(origin, call, lease, row)|
        place.follows(origin) && call == scope && lease == room && focused == row);
    if !displaced_review && !displaced_row { return None; }
    let destination = microphone_readiness(state, scope)
        .map_or_else(|| leave_row_id(scope, place.visit), |readiness| microphone_row_id(scope, readiness.revision()));
    (destination != focused).then_some(destination)
}

// Invoked only for one activated row. Re-read the authoritative owner, call,
// friend/channel membership and participant rather than trusting old row text.
fn current_room_ticket(state: &State, client: &client::Client, ticket: VoiceRoomTicket) -> bool {
    session_scope(state) == Some(ticket.session)
        && target_allowed(state, ticket.target())
        && client.voice_room_ticket(ticket.session, ticket.group, ticket.room) == Some(ticket)
}

// The revision the actor expects is part of the observed intent, not
// authority that can be refreshed when an old pointer contact is released.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SettingsBaseline {
    session: VoiceSessionScope,
    call: Option<VoiceCallScope>,
    revision: u64,
}

impl SettingsBaseline {
    fn observed(state: &State) -> Option<Self> {
        let session = session_scope(state)?;
        let call = call_scope(state);
        let readback = &state.voice_settings.readback;
        if readback.session != Some(session) || (!call_slot_empty(state) && call.is_none()) {
            return None;
        }
        Some(Self { session, call, revision: readback.revision })
    }

    fn press(self, edit: SettingsEdit) -> SettingsPress {
        SettingsPress { baseline: self, edit, member_route: None }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GainTarget {
    Input,
    Output,
    Member(SteamId, u64),
}

impl GainTarget {
    fn original(self, state: &State) -> f32 {
        match self {
            Self::Input => state.voice_settings.input_volume,
            Self::Output => state.voice_settings.output_volume,
            Self::Member(who, _) => state.voice_settings.volume_of(who),
        }
    }

    fn change(self, gain: f32) -> VoiceSettingsChange {
        match self {
            Self::Input => VoiceSettingsChange::InputGain(gain),
            Self::Output => VoiceSettingsChange::OutputGain(gain),
            Self::Member(who, stream_revision) => VoiceSettingsChange::PersonGain { who, stream_revision, gain },
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
enum SettingsEdit {
    // Bits preserve exact readback, even if painted values round to the same percentage.
    Gain { target: GainTarget, original: u32, desired: Option<u32> },
    NoiseGate { original: VoiceGateLevel, desired: VoiceGateLevel, capture: Option<u64> },
    AutoGain { original: bool, capture: Option<u64> },
    Duplex { echo: bool, original: bool, scope: model::voice::VoiceDuplexScope },
    PushToTalk { original: bool, key: String, desired: bool },
    PushToTalkKey { original: String, ptt: bool, desired: String },
    PersonMute { who: SteamId, stream_revision: u64, original: bool, desired: bool },
}

impl SettingsEdit {
    fn gain(target: GainTarget, original: f32, desired: Option<f32>) -> Self {
        Self::Gain { target, original: original.to_bits(), desired: desired.map(f32::to_bits) }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct SettingsPress {
    baseline: SettingsBaseline,
    edit: SettingsEdit,
    // The graph-confirmed output route may change without a settings
    // revision. Bind a member operation to the route actually painted.
    member_route: Option<String>,
}

impl SettingsPress {
    fn with_member_route(mut self, route: Option<&str>) -> Self {
        self.member_route = route.map(str::to_owned);
        self
    }

    fn member_route_current(&self, state: &State) -> bool {
        let (who, revision) = match &self.edit {
            SettingsEdit::Gain { target: GainTarget::Member(who, revision), .. } => (*who, *revision),
            SettingsEdit::PersonMute { who, stream_revision, .. } => (*who, *stream_revision),
            _ => return true,
        };
        self.baseline.call.is_some_and(|scope|
            member_edit_route(state, scope, who, revision).is_ok_and(|route|
                self.member_route.as_deref() == Some(route)))
    }

    fn is_member_edit(&self) -> bool {
        matches!(&self.edit,
            SettingsEdit::Gain { target: GainTarget::Member(..), .. } |
            SettingsEdit::PersonMute { .. })
    }

    fn finish_rail(mut self, gain: f32) -> Option<Self> {
        let SettingsEdit::Gain { desired, .. } = &mut self.edit else { return None; };
        if desired.is_some() { return None; }
        *desired = Some(gain.to_bits());
        Some(self)
    }

    fn change(self, state: &State) -> Option<VoiceSettingsChange> {
        let old = &state.voice_settings;
        match self.edit {
            SettingsEdit::Gain { target, original, desired: Some(desired) }
                if target.original(state).to_bits() == original
                    && f32::from_bits(desired) != sane_volume(f32::from_bits(original)) =>
                Some(target.change(f32::from_bits(desired))),
            SettingsEdit::NoiseGate { original, desired, capture }
                if old.noise_gate == original && processing_capture(state) == Some(capture) =>
                Some(VoiceSettingsChange::NoiseGate { level: desired, capture }),
            SettingsEdit::AutoGain { original, capture }
                if old.auto_gain_control == original && processing_capture(state) == Some(capture) =>
                Some(VoiceSettingsChange::AutoGain { enabled: !original, capture }),
            SettingsEdit::Duplex { echo, original, scope } =>
                duplex::change(state, echo, original, scope),
            SettingsEdit::PushToTalk { original, key, desired }
                if old.push_to_talk == original && old.push_to_talk_key == key =>
                Some(VoiceSettingsChange::PushToTalk(desired)),
            SettingsEdit::PushToTalkKey { original, ptt, desired }
                if old.push_to_talk_key == original && old.push_to_talk == ptt =>
                Some(VoiceSettingsChange::PushToTalkKey(desired)),
            SettingsEdit::PersonMute { who, stream_revision, original, desired }
                if old.muted_for_me(who) == original =>
                Some(VoiceSettingsChange::PersonMute { who, stream_revision, muted: desired }),
            _ => None,
        }
    }
}

fn settings_request(state: &State, original: SettingsBaseline, change: VoiceSettingsChange) -> Option<Command> {
    if SettingsBaseline::observed(state) != Some(original) || !settings_allowed(state, &change) {
        return None;
    }
    let request = NEXT_SETTINGS_REQUEST.fetch_update(Ordering::AcqRel, Ordering::Acquire, |id|
        id.checked_add(1)).ok()? + 1;
    Some(Command::VoiceSessionScoped(original.session, VoiceOp::ChangeSettings {
        ticket: VoiceSettingsTicket {
            session: original.session, call: original.call, revision: original.revision, request,
        },
        change,
    }))
}

fn reviewed_room_join(state: &State, session: VoiceSessionScope, ticket: VoiceRoomTicket,
    reviewed: &RoomMembership, live_roster: impl FnOnce(VoiceRoomTicket) -> bool) -> Option<Command>
{
    (ticket.identifies(session) && can_start(state, ticket.target())
        && live_roster(ticket) && reviewed.current(state, ticket))
        .then_some(Command::VoiceRoomJoinScoped(ticket))
}

fn route(state: &State, expected: VoiceSessionScope, intent: Intent,
    live_room: impl Fn(VoiceRoomTicket) -> bool) -> Option<Command> {
    let session = session_scope(state)?;
    if session != expected { return None; }
    let out = match intent {
        Intent::Device { input, selected, inventory, call } => {
            if state.voice_settings.readback.inventory_revision != Some(inventory)
                || call_scope(state) != call {
                return None;
            }
            // The endpoint picker keeps its own visit, scope and inventory fence.
            let change = if input { VoiceSettingsChange::Input(selected) }
                else { VoiceSettingsChange::Output(selected) };
            return settings_request(state, SettingsBaseline::observed(state)?, change);
        }
        Intent::Confirmed(Confirm::Start(CallTarget::Friend(id)))
            if can_start(state, CallTarget::Friend(id)) =>
            Command::VoiceSessionScoped(session, VoiceOp::CallFriend(id)),
        Intent::JoinReviewed(ticket, reviewed) =>
            reviewed_room_join(state, session, ticket, &reviewed, live_room)?,
        Intent::Confirmed(Confirm::Accept(ticket)) if call_slot_empty(state)
            && current_invite(state, ticket) =>
            Command::VoiceSessionScoped(session, VoiceOp::Accept(ticket)),
        Intent::Decline(ticket) if current_invite(state, ticket) =>
            Command::VoiceSessionScoped(session, VoiceOp::Decline(ticket)),
        Intent::Confirmed(Confirm::Microphone(scope, capture_revision)) => {
            if microphone_readiness(state, scope) != Some(MicrophoneReadiness::Ready(capture_revision)) {
                return None;
            }
            // Only the ticket observed before showing the confirmation may grant.
            Command::VoiceScoped(scope, VoiceOp::GrantMicrophone { capture_revision })
        }
        Intent::Scoped(scope, op) => {
            if !fresh_snapshot(expected, Some(session), scope, call_scope(state)) { return None; }
            let call = state.voice.call.as_ref()?;
            let valid = match &op {
                VoiceOp::Leave | VoiceOp::SetMuted(true) => true,
                VoiceOp::SetDeaf(desired) => *desired != call.deaf
                    && call.phase == CallPhase::InCall && target_allowed(state, scope.target),
                _ => false,
            };
            if !valid { return None; }
            Command::VoiceScoped(scope, op)
        }
        Intent::Settings(press) => {
            if !press.member_route_current(state) { return None; }
            return settings_request(state, press.baseline, press.change(state)?);
        }
        Intent::Devices => Command::VoiceSessionScoped(session, VoiceOp::ListDevices),
        _ => return None,
    };
    Some(out)
}

fn call_settings_in_view(state: &State, view: View) -> bool {
    // Even nominally global preferences carry the active call on the actor
    // ticket, and e.g. an input change revokes that call's capture permission.
    call_slot_empty(state) || call_scope(state).is_some_and(|scope|
        view.includes(scope.target) && target_allowed(state, scope.target))
}

fn route_visible(state: &State, view: View, expected: VoiceSessionScope, intent: Intent,
    live_room: impl Fn(VoiceRoomTicket) -> bool) -> Option<Command> {
    let belongs = match &intent {
        Intent::Confirmed(action) => view.includes(action.target()),
        Intent::JoinReviewed(ticket, _) => view.includes(ticket.target()),
        Intent::Decline(ticket) => view.includes(CallTarget::Friend(ticket.peer)),
        Intent::Scoped(scope, _) => view.includes(scope.target),
        Intent::Settings(_) | Intent::Device { .. } | Intent::Devices => call_settings_in_view(state, view),
    };
    if !belongs { return None; }
    route(state, expected, intent, live_room)
}

// None = no usable setting owner. Some(None) = a preference for a later call.
fn processing_capture(state: &State) -> Option<Option<u64>> {
    let base = SettingsBaseline::observed(state)?;
    let rb = &state.voice_settings.readback;
    if rb.processing_pending.is_some() { return None; }
    processing_owner(state, base)
}

// Same capture identity for the live action and for a passive pending readout.
// Having an owner is not permission to dispatch while processing is pending.
fn processing_owner(state: &State, base: SettingsBaseline) -> Option<Option<u64>> {
    let rb = &state.voice_settings.readback;
    match base.call {
        None => Some(None),
        Some(call) if state.voice.call.as_ref()?.phase == CallPhase::InCall &&
            !call_device_change_pending(state, call, true) =>
            rb.capture.filter(|(owner, _)| *owner == call).map(|(_, revision)| Some(revision)),
        _ => None,
    }
}

fn settings_allowed(state: &State, change: &VoiceSettingsChange) -> bool {
    use VoiceSettingsChange::*;
    let Some(session) = session_scope(state) else { return false; };
    let old = &state.voice_settings;
    let call = state.voice.call.as_ref();
    if old.readback.session != Some(session) || (!call_slot_empty(state) && call_scope(state).is_none()) {
        return false;
    }
    let member = |id: SteamId, revision: u64| call_scope(state).is_some_and(|scope|
        member_edit_route(state, scope, id, revision).is_ok());
    let gain_valid = |gain: f32| gain.is_finite() && (0.0..=4.0).contains(&gain);
    match change {
        Input(selected) | Output(selected) => {
            let input = matches!(change, Input(_));
            // Selecting the saved preference is an explicit reopen, not a
            // no-op. Never target a stale inventory or queue two same-direction opens.
            old.readback.inventory_revision.is_some()
                && old.readback.device(input).pending.as_ref().is_none_or(|(ticket, _)|
                    ticket.session != session || ticket.call != call_scope(state))
                && call.is_none_or(|c| c.phase == CallPhase::InCall)
                && state.voice_devices.as_ref().is_some_and(|(ins, outs)| {
                    let list = if input { ins } else { outs };
                    selected.as_ref().map_or_else(|| !list.is_empty(), |id|
                        list.iter().filter(|device| &device.id == id).count() == 1)
                })
        }
        NoiseGate { level, capture } => *level != old.noise_gate && processing_capture(state) == Some(*capture),
        AutoGain { enabled, capture } => *enabled != old.auto_gain_control && processing_capture(state) == Some(*capture),
        NoiseSuppression { enabled, scope } => duplex::change_allowed(state, false, *enabled, *scope),
        EchoCancellation { enabled, scope } => duplex::change_allowed(state, true, *enabled, *scope),
        InputGain(gain) => gain_valid(*gain) && old.input_volume != *gain,
        OutputGain(gain) => gain_valid(*gain) && old.output_volume != *gain,
        PushToTalk(on) => *on != old.push_to_talk && client::voice::ptt_edit_valid(old, change),
        PushToTalkKey(key) => *key != old.push_to_talk_key && client::voice::ptt_edit_valid(old, change),
        PersonGain { who, stream_revision, gain } =>
            member(*who, *stream_revision) && gain_valid(*gain) && old.volume_of(*who) != *gain,
        PersonMute { who, stream_revision, muted } =>
            member(*who, *stream_revision) && old.muted_for_me(*who) != *muted,
    }
}

fn voice_id(key: impl std::hash::Hash + std::fmt::Debug) -> Id { Id::unique(("bp-voice", key)) }

fn next_root_ptt_key(current: &str) -> Option<&'static str> {
    let mut first = None;
    let mut after_current = false;
    for key in client::voice::ptt::root_keys().filter(|key| client::voice::native_ptt_key_assignable(key)) {
        first.get_or_insert(key);
        if after_current {
            return Some(key);
        }
        after_current = key == current;
    }
    first.filter(|key| *key != current)
}

// Focus can navigate to off-screen rows. Its activation is only a
// candidate: a voice action also needs a witness from the painted viewport.
#[derive(Clone, Copy, PartialEq, Eq)]
struct VoiceSurface {
    view: View,
    visit: u64,
    session: Option<VoiceSessionScope>,
    call: Option<VoiceCallScope>,
    // Scope may remain unchanged through a media loss/recovery. The presented
    // phase and authoritative inverse-action value are also part of the input
    // witness, not just the call generation.
    call_presentation: Option<(CallPhase, bool)>,
    room_lease: Option<VoiceRoomTicket>,
    review: Option<(Confirm, u64)>,
}

#[derive(Clone, Copy, PartialEq)]
struct VoicePaint {
    rect: Rect,
    clip: Rect,
    review: Option<Rect>,
}

impl VoicePaint {
    fn fully_visible(self) -> bool {
        let covered = |rect: Rect| rect.is_finite() && rect.is_positive() && self.clip.contains_rect(rect);
        self.clip.is_finite() && self.clip.is_positive() && covered(self.rect)
            && self.review.is_none_or(covered)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ContactId {
    Mouse,
    Touch(egui::TouchDeviceId, egui::TouchId),
}

#[derive(Clone, Copy)]
struct Contact {
    row: Id,
    id: ContactId,
    origin: egui::Pos2,
}

// egui also synthesizes mouse events for touch. Use one stream, so a
// different finger or the synthesized release cannot complete a transaction.
fn voice_contact(events: &[egui::Event], row: Id, rect: Rect, mut down: Option<Contact>,
    horizontal_drag: bool) -> (Option<Contact>, Option<egui::Pos2>) {
    use egui::{Event, PointerButton, TouchPhase};
    let touch = down.is_some_and(|c| matches!(c.id, ContactId::Touch(..)))
        || events.iter().any(|event| matches!(event, Event::Touch { .. }));
    let inside = |c: Contact, id, pos: egui::Pos2| c.row == row && c.id == id && rect.contains(pos)
        && if horizontal_drag { (c.origin.y - pos.y).abs() <= 12.0 }
           else { c.origin.distance(pos) <= 12.0 };
    let mut released = None;
    for event in events {
        let (id, phase, pos) = match *event {
            Event::Touch { device_id, id, phase, pos, .. } =>
                (ContactId::Touch(device_id, id), phase, pos),
            Event::PointerButton { button: PointerButton::Primary, pressed, pos, .. } if !touch =>
                (ContactId::Mouse, if pressed { TouchPhase::Start } else { TouchPhase::End }, pos),
            Event::PointerMoved(pos) if !touch && down.is_some() =>
                (ContactId::Mouse, TouchPhase::Move, pos),
            Event::PointerGone if !touch && down.is_some() => return (None, None),
            Event::WindowFocused(false) => return (None, None),
            _ => continue,
        };
        match phase {
            TouchPhase::Start if down.is_none() && released.is_none() && rect.contains(pos) =>
                down = Some(Contact { row, id, origin: pos }),
            TouchPhase::Move if down.is_some_and(|c| inside(c, id, pos)) => {}
            TouchPhase::End if down.is_some_and(|c| inside(c, id, pos)) => {
                down = None;
                released = Some(pos);
            }
            _ => return (None, None),
        }
    }
    (down, released)
}

#[derive(Clone)]
struct VoicePaintRow {
    paint: VoicePaint,
    settings: Option<SettingsPress>,
}

#[derive(Clone)]
struct VoiceHold {
    contact: Contact,
    settings: Option<SettingsPress>,
    stale: bool,
}

#[derive(Clone)]
struct VoicePaintFrame {
    surface: VoiceSurface,
    frame: u64,
    rows: std::collections::HashMap<Id, VoicePaintRow>,
    contact: Option<VoiceHold>,
    member_roster: Vec<(SteamId, u64)>,
}

#[derive(Default)]
struct VoiceWitness {
    ready: bool,
    held: bool,
    released: bool,
    release_pos: Option<egui::Pos2>,
    released_settings: Option<SettingsPress>,
}

impl VoiceWitness {
    fn accepts(&self, pointer: bool, touch_scroll: bool) -> bool {
        self.ready && if pointer { self.released } else { !touch_scroll }
    }
}

struct VoiceGate {
    old: Option<VoicePaintFrame>,
    next: VoicePaintFrame,
    first_pass: bool,
    moving: bool,
    spent: bool,
    member_roster_changed: bool,
}

impl VoiceGate {
    fn new(old: Option<VoicePaintFrame>, surface: VoiceSurface, frame: u64,
        first_pass: bool, moving: bool) -> Self {
        let old = old.filter(|p| p.surface == surface
            && (p.frame == frame || p.frame.checked_add(1) == Some(frame)));
        Self {
            old, next: VoicePaintFrame { surface, frame, rows: Default::default(), contact: None,
                member_roster: Vec::new() },
            first_pass, moving, spent: false, member_roster_changed: false,
        }
    }

    fn with_member_roster(mut self, roster: Vec<(SteamId, u64)>) -> Self {
        self.member_roster_changed = self.old.as_ref().is_some_and(|old| old.member_roster != roster);
        self.next.member_roster = roster;
        self
    }

    #[cfg(test)]
    fn observe(&mut self, row: Id, paint: VoicePaint, events: &[egui::Event],
        horizontal_drag: bool) -> VoiceWitness {
        self.observe_operation(row, paint, events, horizontal_drag, None)
    }

    fn observe_operation(&mut self, row: Id, paint: VoicePaint, events: &[egui::Event],
        horizontal_drag: bool, settings: Option<&SettingsPress>) -> VoiceWitness {
        if self.moving || !paint.fully_visible() {
            return VoiceWitness::default();
        }
        self.next.rows.insert(row, VoicePaintRow { paint, settings: settings.cloned() });
        // A disappearing or reordered member can make host focus fall back to
        // another previously painted control at the same position. Retire
        // all member operation witnesses on that exact roster transition,
        // independently of unchanged row geometry. Never retire safety actions.
        if self.member_roster_changed && settings.is_some_and(SettingsPress::is_member_edit) {
            return VoiceWitness::default();
        }
        let Some(old) = self.old.as_ref() else { return VoiceWitness::default(); };
        let Some(painted) = old.rows.get(&row).filter(|prior| prior.paint == paint) else {
            return VoiceWitness::default();
        };
        let hold = old.contact.as_ref().filter(|hold| hold.contact.row == row);
        let stable = painted.settings.as_ref() == settings;
        // Keep the first rendered authority with the physical contact. Once
        // stale, even a value that flips back cannot revive the same press.
        let original = hold.map_or(painted.settings.as_ref(), |hold| hold.settings.as_ref());
        let stale = !stable || hold.is_some_and(|hold| hold.stale) || original != settings;
        if !self.first_pass || old.frame == self.next.frame {
            // A later egui layout pass may invalidate, but cannot reconsume input.
            if old.frame == self.next.frame && let Some(hold) = hold {
                self.next.contact = Some(VoiceHold { stale, ..hold.clone() });
            }
            return VoiceWitness::default();
        }
        let (contact, released) = voice_contact(events, row, paint.rect,
            hold.map(|hold| hold.contact), horizontal_drag);
        if let Some(contact) = contact {
            self.next.contact = Some(VoiceHold { contact, settings: original.cloned(), stale });
        }
        let release_pos = released.filter(|_| !stale);
        VoiceWitness {
            ready: stable, held: !stale && contact.is_some(), released: release_pos.is_some(),
            release_pos, released_settings: release_pos.and(original).cloned(),
        }
    }

    fn permit(&mut self, witness: &VoiceWitness, pointer: bool, touch_scroll: bool) -> bool {
        let permit = !self.spent && witness.accepts(pointer, touch_scroll);
        self.spent |= permit;
        permit
    }
}

enum VoiceActivation {
    Plain,
    Settings(SettingsPress),
}

impl VoiceActivation {
    fn settings(self) -> Option<SettingsPress> {
        match self { Self::Settings(press) => Some(press), Self::Plain => None }
    }
}

fn action_hit_rect(rect: Rect) -> Rect {
    Rect::from_center_size(rect.center(),
        vec2(rect.width().max(paint::MIN_HIT_TARGET_PX), rect.height().max(paint::MIN_HIT_TARGET_PX)))
}

type VoiceGalley = std::sync::Arc<egui::Galley>;

fn voice_wrapped_text(ui: &Ui, text: &str, font: egui::FontId, width: f32, rows: usize) -> VoiceGalley {
    let mut job = egui::text::LayoutJob::simple(text.to_owned(), font, egui::Color32::PLACEHOLDER, width.max(1.0));
    job.wrap.break_anywhere = true;
    job.wrap.max_rows = rows;
    job.wrap.overflow_character = Some('…');
    ui.painter().layout_job(job)
}

// Reserve both explicit controls and the full consent disclosure before
// measuring the identity heading. Pathological long names may wrap/elide,
// but cannot push confirmation permanently outside the view or be scrolled
// away independently of the text the user is confirming.
fn voice_review_galleys(ui: &Ui, width: f32, view_height: f32, s: f32,
    title: &str, description: &str) -> (VoiceGalley, VoiceGalley) {
    let description = voice_wrapped_text(ui, description, w::font_medium(17.0 * s), width, usize::MAX);
    let buttons = 2.0 * (56.0 * s).max(paint::MIN_HIT_TARGET_PX) + 5.0 * s;
    let title_budget = view_height - description.size().y - buttons - 44.0 * s;
    let mut rows = 8;
    let measure = |rows| voice_wrapped_text(ui, title, w::font_bold(24.0 * s), width, rows);
    let mut title = measure(rows);
    while rows > 1 && title.size().y > title_budget {
        rows -= 1;
        title = measure(rows);
    }
    (title, description)
}

// The channel is measured before its optional group context. On a short
// aperture the secondary line can elide or yield, never the channel,
// full consent disclosure, or either minimum-size decision.
fn voice_review_group_line(ui: &Ui, width: f32, height: f32, s: f32,
    title: &VoiceGalley, disclosure: &VoiceGalley, group: Option<&str>) -> Option<VoiceGalley> {
    let group = voice_wrapped_text(ui, group?, w::font_medium(17.0 * s), width, 1);
    let controls = 2.0 * (56.0 * s).max(paint::MIN_HIT_TARGET_PX) + 5.0 * s;
    (title.size().y + group.size().y + disclosure.size().y + controls + 47.0 * s <= height)
        .then_some(group)
}

// Keep the full disclosure and both controls at minimum hit height. Only
// compact an otherwise physically unreachable review, never omit the
// disclaimer or allow a clipped confirmation. The ordinary scale remains
// unchanged whenever its measured content fits.
fn voice_review_fit_scale(ui: &Ui, width: f32, height: f32, scale: f32,
    title: &str, description: &str) -> f32 {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return scale;
    }
    let mut fitted = scale;
    let floor = scale.min(0.75);
    loop {
        let (heading, disclosure) = voice_review_galleys(ui, width, height, fitted, title, description);
        let buttons = 2.0 * (56.0 * fitted).max(paint::MIN_HIT_TARGET_PX) + 5.0 * fitted;
        if heading.size().y + disclosure.size().y + buttons + 44.0 * fitted <= height
            || fitted <= floor {
            return fitted;
        }
        fitted = (fitted * 0.9).max(floor);
    }
}

// Room review fits the channel and full disclosure before considering
// optional group context. Height alone is not proof that a candidate fits:
// a font with wider glyphs can make the row-limited heading elide first.
struct RoomReviewLayout {
    scale: f32,
    text_step: f32,
    title: VoiceGalley,
    disclosure: VoiceGalley,
    group: Option<VoiceGalley>,
}

fn room_review_required_height(scale: f32, text_step: f32, title: f32, disclosure: f32) -> f32 {
    let button = (56.0 * scale).max(paint::MIN_HIT_TARGET_PX);
    title + disclosure + 2.0 * (text_step * scale) + 2.0 * button + 5.0 * scale
}

impl RoomReviewLayout {
    fn new(ui: &Ui, width: f32, height: f32, scale: f32,
        channel: &str, description: &str, group: Option<&str>) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let floor = scale.min(0.75);
        // A point of slack covers independent galley and row-position
        // rounding at fractional UI scales.
        let budget = (height - 1.0).max(0.0);
        // Bare/recreated contexts may not have the theme's named faces yet.
        // Measure and paint with an installed face, rather than sizing one
        // synthetic missing-glyph box per character in an unregistered family.
        let (heading_family, body_family) = ui.painter().fonts_mut(|fonts| {
            let families = &fonts.definitions().families;
            let resolve = |family| {
                if families.get(&family).is_some_and(|faces| !faces.is_empty()) {
                    family
                } else {
                    egui::FontFamily::Proportional
                }
            };
            (resolve(w::font_bold(1.0).family), resolve(w::font_medium(1.0).family))
        });
        // Epaint rounds its wrap width and row positions independently.
        let wrap_width = (width - 1.0).max(1.0);
        let mut s = scale;
        loop {
            let title = voice_wrapped_text(ui, channel,
                egui::FontId::new(24.0 * s, heading_family.clone()), wrap_width, usize::MAX);
            let body_font = egui::FontId::new(17.0 * s, body_family.clone());
            let disclosure = voice_wrapped_text(ui, description, body_font.clone(), wrap_width, usize::MAX);
            let fits = |step| {
                !title.elided && !disclosure.elided
                    && title.size().x <= width && disclosure.size().x <= width
                    && room_review_required_height(s, step, title.size().y, disclosure.size().y) <= budget
            };
            // Reduce spacing before font size, without ever trading away the
            // channel, disclosure, or the two minimum-size action targets.
            if let Some(text_step) = [22.0, 12.0, 9.0].into_iter().find(|&step| fits(step)) {
                let group = group.map(|label| voice_wrapped_text(ui, label, body_font, wrap_width, 1))
                    .filter(|g| g.size().x <= width && room_review_required_height(
                        s, text_step, title.size().y, disclosure.size().y) + g.size().y + 3.0 * s <= budget);
                return Self { scale: s, text_step, title, disclosure, group };
            }
            if s <= floor {
                // Extremely small clips keep the full scrollable review. The
                // existing paint witness still rejects Apply unless the whole
                // review and its action are both visible.
                return Self { scale: s, text_step: 9.0, title, disclosure, group: None };
            }
            s = (s * 0.9).max(floor);
        }
    }
}

// Measure the invitation as one block. An oversized identity may elide,
// but should not consume the space needed for either decision. Use the
// full aperture so scrolling does not change the hit geometry.
fn voice_invite_heading(ui: &Ui, width: f32, view_height: f32, scale: f32,
    name: &str, answer: &str, decline: &str) -> (VoiceGalley, f32) {
    voice_pair_heading(ui, width, view_height, scale, name, (answer, None), decline, |s| 39.0 * s)
}

// A friend's changing display name is informational. Reserve the *measured*
// actions and intervening readouts before spending lines on the name. Keep
// the requested scale whenever both actions and a line of identity fit.
fn voice_pair_heading(ui: &Ui, width: f32, view_height: f32, scale: f32,
    name: &str, first: (&str, Option<&str>), second: &str, between: impl Fn(f32) -> f32)
    -> (VoiceGalley, f32) {
    let floor = scale.min(0.75);
    let mut s = scale;
    loop {
        let controls = VoiceCardLayout::new(ui, width, view_height, s, first.0, None, first.1).height
            + VoiceCardLayout::new(ui, width, view_height, s, second, None, None).height;
        let reserved = controls + (22.0 + 10.0) * s + between(s);
        let measure = |rows| voice_wrapped_text(ui, name, w::font_bold(24.0 * s), width, rows);
        let mut rows = 8;
        let mut heading = measure(rows);
        while rows > 1 && heading.size().y + reserved > view_height {
            rows -= 1;
            heading = measure(rows);
        }
        if heading.size().y + reserved <= view_height || s <= floor {
            return (heading, s);
        }
        s = (s * 0.9).max(floor);
    }
}

struct VoiceCardLayout {
    title: VoiceGalley,
    detail: Option<VoiceGalley>,
    value: Option<VoiceGalley>,
    title_pos: egui::Vec2,
    detail_pos: egui::Vec2,
    value_pos: egui::Vec2,
    height: f32,
    value_inline: bool,
}

impl VoiceCardLayout {
    fn new(ui: &Ui, width: f32, view_height: f32, s: f32, title: &str,
        detail: Option<&str>, value: Option<&str>) -> Self {
        let inset = (14.0 * s).min(width * 0.25);
        let wide = (width - 2.0 * inset).max(1.0);
        let gap = 4.0 * s;
        let pad_y = 8.0 * s;
        let value = value.filter(|text| !text.is_empty());
        let label = |text, w, n| voice_wrapped_text(ui, text, w::font_medium(14.0 * s), w, n);
        // Put the command beside the identity only when both get usable
        // columns and the full command fits. On a narrow/high-scale surface
        // the complete command gets its own wrap width instead.
        let candidate = value.filter(|_| wide >= 308.0 * s)
            .map(|text| label(text, wide * 0.42, 2))
            .filter(|g| !g.elided);
        let value_inline = candidate.is_some();
        let value = candidate.or_else(|| value.map(|text| label(text, wide, 3)));
        let title_w = if value_inline {
            wide - value.as_ref().map_or(0.0, |g| g.size().x) - 12.0 * s
        } else {
            wide
        };
        let detail = detail.filter(|text| !text.is_empty()).map(|text| label(text, title_w, 3));
        let detail_h = detail.as_ref().map_or(0.0, |g| gap + g.size().y);
        let value_h = value.as_ref().map_or(0.0, |g| g.size().y);
        let height_for = |title_h: f32| {
            let left_h = title_h + detail_h;
            if value_inline { left_h.max(value_h) }
            else { left_h + if value.is_some() { gap + value_h } else { 0.0 } }
        };
        let mut max_title_rows = 8;
        let measure_title = |n| voice_wrapped_text(ui, title, w::font_medium(16.0 * s), title_w, n);
        let mut title = measure_title(max_title_rows);
        // Bound pathological names and reduce further only when the card
        // would be impossible to fully reveal. Consent draws its own title.
        if view_height.is_finite() && view_height > 0.0 {
            while max_title_rows > 1 && height_for(title.size().y) + 2.0 * pad_y > view_height {
                max_title_rows -= 1;
                title = measure_title(max_title_rows);
            }
        }
        let left_h = title.size().y + detail_h;
        let content_h = height_for(title.size().y);
        let standard_h = if detail.is_some() { 74.0 } else { 56.0 };
        let height = (standard_h * s).max(content_h + 2.0 * pad_y).max(paint::MIN_HIT_TARGET_PX);
        let start = (height - content_h) * 0.5;
        let title_pos = vec2(inset, start);
        let detail_pos = title_pos + vec2(0.0, title.size().y + gap);
        let value_pos = if value_inline {
            vec2(width - inset - value.as_ref().map_or(0.0, |g| g.size().x), (height - value_h) * 0.5)
        } else {
            title_pos + vec2(0.0, left_h + gap)
        };
        Self { title, detail, value, title_pos, detail_pos, value_pos, height, value_inline }
    }

    fn paint(&self, ui: &Ui, rect: Rect, clip: Rect, enabled: bool, focused: bool, danger: bool) {
        let p = ui.painter_at(rect.intersect(clip));
        if !enabled { p.rect_filled(rect, 0.0, SpPalette::GREYNEUTRAL_5); }
        let emphasis = if !enabled { SpPalette::GREYNEUTRAL_10 }
            else if focused { SpPalette::HIGH_EMPHASIS }
            else if danger { SpPalette::DESTRUCTIVE_RED }
            else { SpPalette::FIELD_LABEL };
        let secondary = if focused { SpPalette::HIGH_EMPHASIS.gamma_multiply(0.85) }
            else if enabled { SpPalette::GREYNEUTRAL_11 }
            else { SpPalette::GREYNEUTRAL_10 };
        p.galley(rect.min + self.title_pos, self.title.clone(), emphasis);
        if let Some(detail) = self.detail.as_ref() {
            p.galley(rect.min + self.detail_pos, detail.clone(), secondary);
        }
        if let Some(value) = self.value.as_ref() {
            let color = if self.value_inline { secondary } else { emphasis };
            p.galley(rect.min + self.value_pos, value.clone(), color);
        }
    }
}

// Reflow may push a controller-selected card below the current aperture
// without a direction edge. Only reveal a moved, formerly visible witness;
// a user scroll, new visit, or pointer focus must not re-anchor it.
fn voice_card_reveal(prior: Option<VoicePaint>, paint: VoicePaint, follow: bool) -> bool {
    follow && !paint.fully_visible()
        && paint.rect.height() <= paint.clip.height() && paint.rect.width() <= paint.clip.width()
        && prior.is_some_and(|old| old.fully_visible() && old != paint)
}

// The member identity must remain part of the actually visible control, not
// only a separate upstream heading that can scroll away. Keep hit regions
// disjoint at high scale and only enable a practically reachable rail.
struct MemberGainLayout {
    name: VoiceGalley,
    name_rect: Rect,
    controls: Rect,
    minus: Rect,
    plus: Rect,
    rail: Rect,
    track: Rect,
    compact_value: Option<Rect>,
    usable: bool,
}

impl MemberGainLayout {
    fn new(ui: &Ui, min: egui::Pos2, width: f32, view_height: f32, s: f32, name: &str) -> Self {
        let inset = (14.0 * s).min(width * 0.25);
        let h = (52.0 * s).max(paint::MIN_HIT_TARGET_PX);
        let edge = (58.0 * s).min(width * 0.18).max(paint::MIN_HIT_TARGET_PX);
        let gap = 8.0 * s;
        let usable = width >= paint::MIN_HIT_TARGET_PX;
        let rail_usable = width >= 2.0 * edge + 2.0 * gap + paint::MIN_HIT_TARGET_PX + 20.0 * s;
        let stacked = width < 2.0 * paint::MIN_HIT_TARGET_PX + gap;
        let value_h = 26.0 * s;
        let control_h = if rail_usable { h } else {
            value_h + if stacked { 2.0 * h + gap } else { h }
        };
        let measure = |rows| voice_wrapped_text(ui, name, w::font_medium(16.0 * s),
            (width - 2.0 * inset).max(1.0), rows);
        let mut rows = 8;
        let mut name = measure(rows);
        while rows > 1 && name.size().y + 12.0 * s + control_h > view_height {
            rows -= 1;
            name = measure(rows);
        }
        let name_rect = Rect::from_min_size(min, vec2(width, name.size().y + 12.0 * s));
        let controls = Rect::from_min_size(pos2(min.x, name_rect.bottom()), vec2(width, control_h));
        let (minus, plus, rail, compact_value) = if rail_usable {
            let minus = Rect::from_min_max(controls.min, pos2(controls.left() + edge, controls.bottom()));
            let plus = Rect::from_min_max(pos2(controls.right() - edge, controls.top()), controls.max);
            let rail = Rect::from_min_max(pos2(minus.right() + gap, controls.top()),
                pos2(plus.left() - gap, controls.bottom()));
            (minus, plus, rail, None)
        } else {
            // At a narrow aperture a truthful percentage and full-size step
            // buttons survive even when a drag rail would overlap them.
            let value = Rect::from_min_size(controls.min, vec2(width, value_h));
            let top = value.bottom();
            let (minus, plus) = if stacked {
                (Rect::from_min_size(pos2(min.x, top), vec2(width, h)),
                 Rect::from_min_size(pos2(min.x, top + h + gap), vec2(width, h)))
            } else {
                let w = (width - gap) * 0.5;
                (Rect::from_min_size(pos2(min.x, top), vec2(w, h)),
                 Rect::from_min_size(pos2(min.x + w + gap, top), vec2(w, h)))
            };
            (minus, plus, Rect::NOTHING, Some(value))
        };
        let track = if rail_usable { rail.shrink2(vec2(10.0 * s, 0.0)) } else { Rect::NOTHING };
        Self { name, name_rect, controls, minus, plus, rail, track, compact_value, usable }
    }
}

// Register only the existing logical focus while an exact operation is inert.
// The disabled child cannot consume pointer input, and this branch never
// records a VoiceGate paint/contact witness that could authorize a later retry.
fn keep_voice_readout_focus(focus: &mut Focus, ui: &mut Ui, id: Id, rect: Rect, clip: Rect) -> bool {
    if focus.current != Some(id) || !ui.is_enabled() || !ui.is_visible() {
        return false;
    }
    let mut readout = ui.new_child(egui::UiBuilder::new().id_salt(("voice-readout", id)).max_rect(rect));
    readout.disable();
    readout.set_clip_rect(clip.intersect(ui.clip_rect()));
    focus.item(&readout, id, rect, clip, Place::Page).focused
}

fn leave_row_id(scope: VoiceCallScope, visit: u64) -> Id {
    voice_id((scope, visit, "leave"))
}

fn room_row_id(session: Option<VoiceSessionScope>, group: u64, room: u64, ticket: Option<VoiceRoomTicket>) -> Id {
    voice_id((session, group, room, ticket, "room"))
}

fn friend_start_row_id(session: Option<VoiceSessionScope>, peer: SteamId) -> Id {
    voice_id((session, peer, "call"))
}

#[derive(Clone, Copy)]
enum VoiceFocusOwner {
    Invitation(VoiceInviteTicket),
    Call(VoiceCallScope, Option<VoiceRoomTicket>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum VoiceFocusStep { Live, Split, Returned(Id) }

// A visible exact row may hand off navigation, not permission. The actor
// withdraws an invite by removing its ticket and retires a call in separate
// publications. The shared focus fallback cannot identify either handoff.
#[derive(Clone, Copy)]
struct VoiceFocusReturn {
    place: FeedbackPlace,
    origin: Id,
    owner: VoiceFocusOwner,
    step: VoiceFocusStep,
}

impl VoiceFocusReturn {
    fn new(place: FeedbackPlace, origin: Id, owner: VoiceFocusOwner) -> Self {
        Self { place, origin, owner, step: VoiceFocusStep::Live }
    }

    fn take(ctx: &egui::Context) -> Option<Self> {
        ctx.data_mut(|d| {
            let key = voice_id("voice-focus-return");
            let prior = d.get_temp::<Self>(key);
            d.remove::<Self>(key);
            prior
        })
    }

    fn remember(self, ctx: &egui::Context) {
        ctx.data_mut(|d| d.insert_temp(voice_id("voice-focus-return"), self));
    }

    fn observe(self, place: FeedbackPlace, state: &State, focus: Option<Id>, idle: bool,
        live_room: impl FnOnce(VoiceRoomTicket) -> bool) -> Option<Self> {
        if !place.follows(self.place) || session_scope(state) != Some(place.session) {
            return None;
        }
        let replay = matches!(self.step, VoiceFocusStep::Returned(_));
        if (replay && place.frame != self.place.frame) || (!replay && (!idle || focus != Some(self.origin))) {
            return None;
        }
        let (target, row) = match self.owner {
            VoiceFocusOwner::Invitation(ticket) => {
                if !ticket.identifies(place.session) || current_invite(state, ticket) {
                    return None;
                }
                (CallTarget::Friend(ticket.peer), friend_start_row_id(Some(place.session), ticket.peer))
            }
            VoiceFocusOwner::Call(scope, room) => {
                if scope.session != place.session || scope.generation == 0 || !place.view.includes(scope.target)
                    || call_scope(state) == Some(scope)
                    || state.voice_call_scope.is_some_and(|current| current != scope)
                    || state.voice.call.as_ref().is_some_and(|raw| raw.target != scope.target)
                {
                    return None;
                }
                let row = match (scope.target, room) {
                    (CallTarget::Friend(peer), None) => friend_start_row_id(Some(place.session), peer),
                    (CallTarget::Room { group, room }, Some(ticket))
                        if ticket.identifies(place.session) && ticket.target() == scope.target
                            && target_allowed(state, scope.target) && live_room(ticket) =>
                        room_row_id(Some(place.session), group, room, Some(ticket)),
                    _ => return None,
                };
                if !call_slot_empty(state) {
                    // Hold the old ID as a passive anchor through one real
                    // split publication frame, including repeated egui passes.
                    return (!replay && (self.step == VoiceFocusStep::Live || place.frame == self.place.frame))
                        .then_some(Self { place, step: VoiceFocusStep::Split, ..self });
                }
                (scope.target, row)
            }
        };
        (place.view.includes(target) && can_start(state, target))
            .then_some(Self { place, step: VoiceFocusStep::Returned(row), ..self })
    }
}

fn keep_voice_return(bp: &mut BigPicture, ui: &Ui, row: Id, handoff: Option<VoiceFocusReturn>) -> bool {
    let Some(handoff) = handoff.filter(|focus| focus.step == VoiceFocusStep::Returned(row)) else {
        return false;
    };
    // A repeated pass keeps the row inert, but never takes focus back from
    // newer navigation. The initial pass still owns the exact retired ID.
    if bp.focus.current == Some(handoff.origin) { restore_dismissed_origin(bp, row); }
    handoff.remember(ui.ctx());
    ui.ctx().request_repaint();
    true
}

type RoomLeaveBookmark = (RoomLeaveFocus, LeaveReceipt);

// Presentation only. The request latch still owns dispatch and receipt
// handling. This holds the same private delivery, never a generic end.
#[derive(Clone, Copy)]
struct RoomLeaveFocus {
    place: FeedbackPlace,
    call: VoiceCallScope,
    ticket: VoiceRoomTicket,
    step: RoomLeaveStep,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RoomLeaveStep { Wait, EmptyFence, Return }

impl RoomLeaveFocus {
    fn observe(self, place: FeedbackPlace, state: &State, ticket: Option<VoiceRoomTicket>,
        status: LeaveStatus, focus: Option<Id>) -> Option<RoomLeaveStep> {
        let origin = leave_row_id(self.call, place.visit);
        let destination = room_row_id(Some(place.session), self.ticket.group, self.ticket.room, ticket);
        let same_frame = place.frame == self.place.frame;
        if !place.follows(self.place) || session_scope(state) != Some(place.session)
            || self.call.session != place.session || place.view != View::Group(self.ticket.group)
            || !self.ticket.identifies(place.session) || self.ticket.target() != self.call.target
            || ticket != Some(self.ticket)
            || !target_allowed(state, self.ticket.target())
            || focus != Some(if self.step == RoomLeaveStep::Return { destination } else { origin })
            || self.step == RoomLeaveStep::Return && !same_frame
            || state.voice_call_scope.is_some_and(|now| now != self.call)
            || state.voice.call.as_ref().is_some_and(|raw| raw.target != self.call.target)
        {
            return None;
        }
        match (status, call_slot_empty(state)) {
            (LeaveStatus::ProcessedLocally, true) => Some(RoomLeaveStep::Return),
            // State and Scope publication can get to the UI before the private
            // delivery is marked. Carry only across that fenced real frame.
            (LeaveStatus::Queued | LeaveStatus::Processing, true)
                if self.step == RoomLeaveStep::Wait || self.step == RoomLeaveStep::EmptyFence && same_frame
                => Some(RoomLeaveStep::EmptyFence),
            (LeaveStatus::Queued | LeaveStatus::Processing | LeaveStatus::ProcessedLocally, false)
                if self.step == RoomLeaveStep::Wait => Some(RoomLeaveStep::Wait),
            _ => None,
        }
    }
}

#[derive(Clone, Copy)]
enum VoiceReaderControl { Leave, Revoke, AllowMicrophone, MicrophonePending, Playback }

// Keep navigation tied to the same typed action while a changed friend
// disclosure retires the old confirmation press, even at identical bounds.
fn voice_action_witness(id: Id, title: &str, value: Option<&str>, review_title: Option<&str>) -> Id {
    let witness = id.with((title, value));
    match review_title {
        Some(name) => witness.with(name),
        None => witness,
    }
}

struct Panel {
    reader_offer: Option<(Id, VoiceCallScope, VoiceReaderControl)>,
    left: f32,
    width: f32,
    y: f32,
    scale: f32,
    input_blocked: bool,
    clip: Rect,
    gate: VoiceGate,
    touch_scroll: bool,
    scroll_key: String,
    member_manual_scroll: bool,
    member_scroll_in_flight: bool,
    group_member_focus: Option<GroupMemberFocus>,
}

impl Panel {
    fn new(bp: &mut BigPicture, ui: &Ui, f: &Frame, top: f32, controls: &Controls) -> Self {
        let scale = steam_views_scale(bp, ui, f);
        let pad = f.pad.min(f.view.width() * 0.08);
        let key = voice_id("visible-actions");
        let scroll_key = format!("{}/page", bp.page_state_key());
        let in_scroll = bp.scroll.get(&scroll_key).is_some_and(|sc| sc.pos != sc.target);
        let (wheel, touch_scroll) = ui.input(|i| (
            i.smooth_scroll_delta != egui::Vec2::ZERO
                || i.raw.events.iter().any(|e| matches!(e, egui::Event::MouseWheel { delta, .. }
                    if *delta != egui::Vec2::ZERO)),
            i.raw.events.iter().any(|e| matches!(e, egui::Event::Touch {
                phase: egui::TouchPhase::Move | egui::TouchPhase::Cancel, .. })),
        ));
        let room_lease = controls.room_lease;
        let member_roster = call_in_view(&f.app.state, controls.view)
            .filter(|(_, scope)| call_target_live(&f.app.state, *scope, room_lease))
            .map_or_else(Vec::new, |(call, _)| call.people.iter()
                .map(|person| (person.steam_id, person.stream_revision)).collect());
        let gate = VoiceGate::new(ui.ctx().data(|d| d.get_temp(key)), VoiceSurface {
            view: controls.view, visit: controls.visit, session: controls.session,
            call: call_scope(&f.app.state),
            call_presentation: call_scope(&f.app.state).and_then(|_| f.app.state.voice.call.as_ref())
                .map(|call| (call.phase, call.deaf)),
            room_lease,
            review: controls.pending.as_ref().map(|p| (p.action, p.armed_frame)),
        }, controls.frame, ui.ctx().current_pass_index() == 0,
            !controls.enabled || !ui.is_visible() || wheel || in_scroll || f.stick_scroll != 0.0
                || bp.focus.moved || bp.focus.last_dir.is_some()).with_member_roster(member_roster);
        Self {
            reader_offer: None,
            left: f.view.left() + pad, width: (f.view.width() - 2.0 * pad).max(1.0),
            y: top + 12.0 * scale, scale, input_blocked: controls.block_panel,
            clip: f.view.intersect(ui.clip_rect()), gate, touch_scroll, scroll_key,
            member_manual_scroll: wheel || touch_scroll || f.stick_scroll != 0.0,
            member_scroll_in_flight: in_scroll,
            group_member_focus: None,
        }
    }

    fn witness(&mut self, ui: &Ui, row: Id, bounds: VoicePaint, horizontal_drag: bool,
        settings: Option<&SettingsPress>) -> VoiceWitness {
        let witness = ui.input(|i| self.gate.observe_operation(row, bounds, &i.raw.events, horizontal_drag, settings));
        if self.gate.first_pass && !self.gate.moving && bounds.fully_visible() && !witness.ready {
            ui.ctx().request_repaint();
        }
        witness
    }

    fn guard_hit(&mut self, bp: &mut BigPicture, ui: &Ui, row: Id, bounds: VoicePaint,
        hit: crate::bigpicture::focus::Hit, settings: Option<&SettingsPress>) -> Option<VoiceActivation> {
        let witness = self.witness(ui, row, bounds, false, settings);
        if !hit.activated { return None; }
        let pointer = hit.response.as_ref().is_some_and(|r| r.clicked());
        if self.gate.permit(&witness, pointer, self.touch_scroll) {
            return match settings {
                Some(_) if pointer => witness.released_settings.map(VoiceActivation::Settings),
                Some(settings) => Some(VoiceActivation::Settings(settings.clone())),
                None => Some(VoiceActivation::Plain),
            };
        }
        if hit.focused && self.gate.first_pass && !bounds.fully_visible() {
            // Ordinary focus following reveals the row. A review row needs
            // the disclosure and action together, not just its button.
            if let Some(review) = bounds.review.filter(|_| bounds.clip.is_positive()
                && bp.focus.last_dir.is_none()) {
                let joined = bounds.rect.union(review);
                let sc = bp.scroll.entry(self.scroll_key.clone()).or_default();
                let first = joined.top() - bounds.clip.top() + sc.pos;
                sc.reveal(first, first + joined.height(), bounds.clip.height(), 12.0 * self.scale);
                bp.focus.moved = false;
            } else {
                bp.focus.moved = true;
            }
            ui.ctx().request_repaint();
        }
        None
    }

    fn action(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, rect: Rect, title: &str,
        detail: Option<&str>, value: Option<&str>, danger: bool, review: Option<Rect>,
        settings: Option<&SettingsPress>, review_title: Option<&str>) -> Option<VoiceActivation> {
        let bounds = VoicePaint { rect: action_hit_rect(rect), clip: self.clip, review };
        let hit = sp_row_action(ui, &mut bp.focus, id, rect, self.clip, title, detail, value, danger, self.scale);
        let witness_id = if settings.is_some() { id } else { voice_action_witness(id, title, value, review_title) };
        self.guard_hit(bp, ui, witness_id, bounds, hit, settings)
    }

    fn store_paint(&mut self, ui: &Ui) {
        let rows = std::mem::take(&mut self.gate.next.rows);
        let next = VoicePaintFrame { rows, ..self.gate.next.clone() };
        ui.ctx().data_mut(|d| {
            d.insert_temp(voice_id("visible-actions"), next);
            let key = voice_id("group-member-focus");
            if let Some(bookmark) = self.group_member_focus {
                d.insert_temp(key, bookmark);
            } else {
                d.remove::<GroupMemberFocus>(key);
            }
        });
    }

    fn text(&mut self, ui: &Ui, label: &str, heading: bool) {
        let size = if heading { 24.0 } else { 17.0 };
        paint::line(ui.painter(), pos2(self.left, self.y + 7.0 * self.scale),
            egui::Align2::LEFT_TOP, label,
            if heading { w::font_bold(size * self.scale) } else { w::font_medium(size * self.scale) },
            if heading { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_11 }, self.width);
        self.y += (size + 22.0) * self.scale;
    }

    fn stage_text(&mut self, ui: &Ui, label: &str, heading: bool) {
        let size = if heading { 24.0 } else { 17.0 };
        let color = if heading { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_11 };
        let font = if heading { w::font_bold(size * self.scale) } else { w::font_medium(size * self.scale) };
        let galley = voice_wrapped_text(ui, label, font, self.width, 8);
        self.stage_galley(ui, galley, color);
    }

    fn stage_galley(&mut self, ui: &Ui, galley: VoiceGalley, color: egui::Color32) {
        let y = self.y + 7.0 * self.scale;
        self.y += galley.size().y + 22.0 * self.scale;
        ui.painter().with_clip_rect(self.clip).galley(pos2(self.left, y), galley, color);
    }

    fn card(&mut self, bp: &mut BigPicture, ui: &mut Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, danger: bool, enabled: bool) -> bool {
        self.card_with_readout_focus(bp, ui, id, title, detail, value, danger, enabled, false)
    }

    fn card_with_readout_focus(&mut self, bp: &mut BigPicture, ui: &mut Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, danger: bool, enabled: bool,
        retain_current: bool) -> bool {
        self.card_with_voice_reader(bp, ui, id, title, detail, value, danger, enabled, retain_current, None)
    }

    fn card_with_voice_reader(&mut self, bp: &mut BigPicture, ui: &mut Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, danger: bool, enabled: bool,
        retain_current: bool, reader: Option<(VoiceCallScope, VoiceReaderControl)>) -> bool {
        let text = VoiceCardLayout::new(ui, self.width, self.clip.height(), self.scale, title, detail, value);
        let rect = Rect::from_min_size(pos2(self.left, self.y), vec2(self.width, text.height));
        self.y += text.height + 5.0 * self.scale;
        let fits = rect.width() >= paint::MIN_HIT_TARGET_PX;
        if !enabled || !ui.is_enabled() || self.input_blocked || !fits {
            // Readable passive rows never create the activation witness below.
            // The reader rejects disabled or clipped registrations.
            let read_passive = retain_current && fits && !self.input_blocked && ui.is_enabled()
                && ui.is_visible() && bp.focus.current == Some(id)
                && (matches!(reader, Some((scope, VoiceReaderControl::Leave))
                        if matches!(scope.target, CallTarget::Room { .. }))
                    || matches!(reader, Some((_, VoiceReaderControl::MicrophonePending | VoiceReaderControl::Playback))));
            let focused = if read_passive {
                bp.focus.take_press();
                bp.focus.item(ui, id, action_hit_rect(rect), self.clip, Place::Page).focused
            } else {
                retain_current && fits
                    && keep_voice_readout_focus(&mut bp.focus, ui, id, action_hit_rect(rect), self.clip)
            };
            text.paint(ui, rect, self.clip, false, focused, danger);
            if read_passive && focused && let Some((scope, control)) = reader {
                self.reader_offer = Some((id, scope, control));
            }
            return false;
        }

        // The shared Steam primitive owns registration, focus highlight and
        // input. Only its old fixed single-line text slots are replaced.
        let hit = sp_row_action(ui, &mut bp.focus, id, rect, self.clip, "", None, None, danger, self.scale);
        text.paint(ui, rect, self.clip, true, hit.focused, danger);
        let bounds = VoicePaint { rect: action_hit_rect(rect), clip: self.clip, review: None };
        if hit.focused && ui.is_visible() && bounds.fully_visible()
            && let Some((scope, control)) = reader {
            self.reader_offer = Some((id, scope, control));
        }
        let witness_id = id.with((title, value));
        let prior = self.gate.old.as_ref().and_then(|frame| frame.rows.get(&witness_id))
            .map(|row| row.paint);
        let follow = hit.focused && !bp.focus.by_pointer && !self.touch_scroll
            && self.gate.first_pass && !self.gate.moving;
        if voice_card_reveal(prior, bounds, follow) {
            let sc = bp.scroll.entry(self.scroll_key.clone()).or_default();
            let start = bounds.rect.top() - bounds.clip.top() + sc.pos;
            sc.reveal(start, start + bounds.rect.height(), bounds.clip.height(), 12.0 * self.scale);
            ui.ctx().request_repaint();
        }
        self.guard_hit(bp, ui, witness_id, bounds, hit, None).is_some()
    }

    fn review_content(&mut self, ui: &Ui, title: &str, description: &str, group: Option<&str>) -> Rect {
        let (title, description) = voice_review_galleys(ui, self.width, self.clip.height(),
            self.scale, title, description);
        let group = voice_review_group_line(ui, self.width, self.clip.height(), self.scale,
            &title, &description, group);
        self.paint_review_content(ui, title, description, group, 22.0)
    }

    fn paint_review_content(&mut self, ui: &Ui, title: VoiceGalley, description: VoiceGalley,
        group: Option<VoiceGalley>, text_step: f32) -> Rect {
        let painter = ui.painter().with_clip_rect(self.clip);
        let title_pos = pos2(self.left, self.y + 7.0 * self.scale);
        let mut review = Rect::from_min_size(title_pos, title.size());
        self.y += title.size().y + text_step * self.scale;
        painter.galley(title_pos, title, SpPalette::HIGH_EMPHASIS);
        if let Some(group) = group {
            let group_pos = review.left_bottom() + vec2(0.0, 3.0 * self.scale);
            review = review.union(Rect::from_min_size(group_pos, group.size()));
            self.y += group.size().y + 3.0 * self.scale;
            painter.galley(group_pos, group, SpPalette::GREYNEUTRAL_11);
        }
        let desc_pos = pos2(self.left, self.y + 7.0 * self.scale);
        let desc_bounds = Rect::from_min_size(desc_pos, description.size());
        self.y += desc_bounds.height() + text_step * self.scale;
        painter.galley(desc_pos, description, SpPalette::GREYNEUTRAL_11);
        review.union(desc_bounds)
    }

    fn track_group_member(&mut self, bp: &mut BigPicture, ui: &Ui, control: Id,
        required: Rect, member: Option<(VoiceCallScope, u64, SteamId)>) {
        let Some((scope, visit, who)) = member else { return };
        let frame = self.gate.next.frame;
        if bp.focus.current != Some(control) || bp.focus.by_pointer
            || self.input_blocked || !ui.is_enabled() || !ui.is_visible() { return; }
        let key = voice_id("group-member-focus");
        let prior = ui.ctx().data(|d| d.get_temp::<GroupMemberFocus>(key))
            .filter(|p| p.current(scope, visit, frame) && p.control == control);
        let bookmark = GroupMemberFocus { scope, visit, frame, who, control,
            origin: group_member_origin(scope, visit, who), required, clip: self.clip };
        self.group_member_focus = Some(bookmark);
        if self.gate.first_pass && !self.member_manual_scroll
            && (!self.member_scroll_in_flight || bp.focus.moved)
            && super::group_voice::member_reveal(prior.map(|p| (p.required, p.clip)),
                required, self.clip, bp.focus.moved) {
            let sc = bp.scroll.entry(self.scroll_key.clone()).or_default();
            let start = required.top() - self.clip.top() + sc.pos;
            sc.reveal(start, start + required.height(), self.clip.height(), 12.0 * self.scale);
            // The host's button-only reveal must not overwrite the composite.
            bp.focus.moved = false;
            ui.ctx().request_repaint();
        }
    }

    /// Pointer uses the actual full rail; controller gets independent focusable
    /// decrement/increment targets. Paint/drag previews don't commit an edit.
    fn gain_slider(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, name: &str, original: f32,
        enabled: bool, baseline: Option<SettingsBaseline>, target: GainTarget,
        member_route: Option<&str>, member: Option<(VoiceCallScope, u64, SteamId)>) -> Option<SettingsPress> {
        let value = sane_volume(original);
        let s = self.scale;
        let layout = MemberGainLayout::new(ui, pos2(self.left, self.y), self.width, self.clip.height(), s, name);
        let r = layout.name_rect.union(layout.controls);
        self.y = r.bottom() + 5.0 * s;
        let MemberGainLayout { name, name_rect, minus, plus, rail, track, compact_value, usable, .. } = layout;
        let review = Some(name_rect.union(compact_value.unwrap_or(name_rect)));
        let visible = self.clip.intersect(rail);
        let navigable = usable && ui.is_enabled() && !self.input_blocked && baseline.is_some();
        let enabled = enabled && navigable;
        let press = |desired| baseline.map(|base| base.press(SettingsEdit::gain(target, original, desired))
            .with_member_route(member_route));
        let rail_press = press(None);
        let response = (enabled && visible.is_positive() && track.width() > 1.0)
            .then(|| ui.interact(visible, id.with("track"), egui::Sense::click_and_drag()));
        let proof = if response.is_some() {
            self.witness(ui, id.with("track"),
                VoicePaint { rect: rail, clip: self.clip, review }, true, rail_press.as_ref())
        } else {
            VoiceWitness::default()
        };
        let gain_at = |p: egui::Pos2| {
            (((p.x - track.left()) / track.width()).clamp(0.0, 1.0) * 400.0).round() / 100.0
        };
        let candidate = response.as_ref().and_then(|hit| hit.interact_pointer_pos())
            .filter(|p| visible.contains(*p)).map(gain_at);
        let p = ui.painter_at(r.intersect(self.clip));
        p.rect_filled(r, 0.0, SpPalette::GREYNEUTRAL_5);
        p.galley(pos2(name_rect.left() + (14.0 * s).min(self.width * 0.25),
            name_rect.top() + 6.0 * s), name, SpPalette::GREYNEUTRAL_11);
        if usable && track.width() > 1.0 {
            let y = rail.center().y + 6.0 * s;
            let shown = response.as_ref().filter(|hit| proof.held && hit.dragged())
                .and(candidate).unwrap_or(value);
            let x = egui::lerp(track.left()..=track.right(), shown / 4.0);
            p.line_segment([pos2(track.left(), y), pos2(track.right(), y)], egui::Stroke::new(4.0 * s, SpPalette::GREYNEUTRAL_10));
            p.line_segment([pos2(track.left(), y), pos2(x, y)], egui::Stroke::new(4.0 * s,
                if enabled { SpPalette::BLUE_8 } else { SpPalette::GREYNEUTRAL_11 }));
            p.circle_filled(pos2(x, y), 5.0 * s,
                if enabled { SpPalette::HIGH_EMPHASIS } else { SpPalette::GREYNEUTRAL_10 });
            paint::line(&p, pos2(rail.left(), rail.top() + 6.0 * s), egui::Align2::LEFT_TOP,
                &format!("{:.0}%", shown * 100.0), w::font_medium(14.0 * s),
                SpPalette::HIGH_EMPHASIS, rail.width());
        }
        if let Some(rect) = compact_value {
            paint::line(&p, rect.center(), egui::Align2::CENTER_CENTER, &format!("{:.0}%", value * 100.0),
                w::font_medium(14.0 * s), SpPalette::HIGH_EMPHASIS, rect.width());
        }
        if !usable { return None; }
        if !enabled {
            // Keep the same-member navigation identity during a transient
            // unavailable stream, but never create an operation witness.
            for (key, rect, label) in [(id.with("down"), minus, "−"), (id.with("up"), plus, "+")] {
                if navigable {
                    let _ = bp.focus.item(ui, key, rect, self.clip, Place::Page);
                    self.track_group_member(bp, ui, key, rect.union(review.unwrap_or(rect)), member);
                }
                paint::line(&p, rect.center(), egui::Align2::CENTER_CENTER, label,
                    w::font_medium(16.0 * s), SpPalette::GREYNEUTRAL_10, rect.width());
            }
            return None;
        }
        let down = self.action(bp, ui, id.with("down"), minus, "−", None, None, false, review,
            press(Some(step_volume(value, -1.0))).as_ref(), None);
        let up = self.action(bp, ui, id.with("up"), plus, "+", None, None, false, review,
            press(Some(step_volume(value, 1.0))).as_ref(), None);
        for (key, rect) in [(id.with("down"), minus), (id.with("up"), plus)] {
            self.track_group_member(bp, ui, key, rect.union(review.unwrap_or(rect)), member);
        }
        if let Some(activated) = down.or(up) {
            return activated.settings();
        }
        if response.as_ref().is_some_and(|r| r.clicked() || r.drag_stopped())
            && self.gate.permit(&proof, true, self.touch_scroll) {
            let gain = gain_at(proof.release_pos.filter(|p| visible.contains(*p))?);
            if gain != value {
                return proof.released_settings?.finish_rail(gain);
            }
        }
        None
    }

    fn member_settings_card(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, name: &str,
        action: &str, value: Option<&str>, enabled: bool, press: Option<SettingsPress>,
        member: Option<(VoiceCallScope, u64, SteamId)>) -> Option<SettingsPress> {
        let text = VoiceCardLayout::new(ui, self.width, self.clip.height(), self.scale, name, Some(action), value);
        let rect = Rect::from_min_size(pos2(self.left, self.y), vec2(self.width, text.height));
        self.y += text.height + 5.0 * self.scale;
        let navigable = ui.is_enabled() && !self.input_blocked && press.is_some()
            && rect.width() >= paint::MIN_HIT_TARGET_PX;
        if !enabled || !navigable {
            if navigable {
                let _ = bp.focus.item(ui, id, rect, self.clip, Place::Page);
                self.track_group_member(bp, ui, id, rect, member);
            }
            text.paint(ui, rect, self.clip, false, false, false);
            return None;
        }
        let hit = sp_row_action(ui, &mut bp.focus, id, rect, self.clip, "", None, None, false, self.scale);
        text.paint(ui, rect, self.clip, true, hit.focused, false);
        self.track_group_member(bp, ui, id, action_hit_rect(rect), member);
        self.guard_hit(bp, ui, id, VoicePaint { rect: action_hit_rect(rect), clip: self.clip, review: None },
            hit, press.as_ref()).and_then(VoiceActivation::settings)
    }

    fn row(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, danger: bool, enabled: bool) -> bool {
        self.row_requiring(bp, ui, id, title, detail, value, danger, enabled, None, None)
    }

    fn row_requiring(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, danger: bool, enabled: bool, review: Option<Rect>,
        review_title: Option<&str>) -> bool {
        self.row_action(bp, ui, id, title, detail, value, danger, enabled, review, None, review_title).is_some()
    }

    fn settings_row(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, enabled: bool, press: Option<SettingsPress>) -> Option<SettingsPress> {
        self.row_action(bp, ui, id, title, detail, value, false, enabled && press.is_some(), None,
            press.as_ref(), None).and_then(VoiceActivation::settings)
    }

    fn ptt_settings_row(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, enabled: bool, awaiting: bool,
        press: Option<SettingsPress>) -> Option<SettingsPress> {
        if awaiting && enabled && ui.is_enabled() && !self.input_blocked && press.is_some() {
            // Keep the original navigation row while the explicitly labeled
            // readback is waiting, or the PAD key is now selected. No operation witness or dispatch,
            // so neither repeat A nor a surviving contact can submit it.
            let height = ((if detail.is_some() { 74.0 } else { 56.0 }) * self.scale)
                .max(paint::MIN_HIT_TARGET_PX);
            let rect = Rect::from_min_size(pos2(self.left, self.y), vec2(self.width, height));
            self.y += height + 5.0 * self.scale;
            let _ = sp_row_action(ui, &mut bp.focus, id, rect, self.clip, title,
                detail, value, false, self.scale);
            None
        } else {
            self.settings_row(bp, ui, id, title, detail, value, enabled && !awaiting, press)
        }
    }

    fn row_action(&mut self, bp: &mut BigPicture, ui: &Ui, id: Id, title: &str,
        detail: Option<&str>, value: Option<&str>, danger: bool, enabled: bool, review: Option<Rect>,
        settings: Option<&SettingsPress>, review_title: Option<&str>) -> Option<VoiceActivation> {
        let height = ((if detail.is_some() { 74.0 } else { 56.0 }) * self.scale)
            .max(paint::MIN_HIT_TARGET_PX);
        let rect = Rect::from_min_size(pos2(self.left, self.y), vec2(self.width, height));
        self.y += height + 5.0 * self.scale;
        if enabled && ui.is_enabled() && !self.input_blocked {
            self.action(bp, ui, id, rect, title, detail, value, danger, review, settings, review_title)
        } else {
            ui.painter().rect_filled(rect, 0.0, SpPalette::GREYNEUTRAL_5);
            paint::line(ui.painter(), rect.left_center() + vec2(14.0 * self.scale, 0.0),
                egui::Align2::LEFT_CENTER, title, w::font_medium(16.0 * self.scale),
                SpPalette::GREYNEUTRAL_10, (rect.width() * 0.54).max(1.0));
            if let Some(value) = value {
                paint::line(ui.painter(), rect.right_center() - vec2(14.0 * self.scale, 0.0),
                    egui::Align2::RIGHT_CENTER, value, w::font_medium(14.0 * self.scale),
                    SpPalette::GREYNEUTRAL_10, (rect.width() * 0.40).max(1.0));
            }
            None
        }
    }
}

fn room_voice_names(state: &State, group: u64, room: u64) -> (String, Option<String>) {
    let channel = super::group_voice::current_room(state, group, room)
        .map(super::group_voice::room_display_name)
        .unwrap_or_else(|| t!("Voice channel").to_string());
    (channel, super::group_voice::current_group_display_name(state, group))
}

fn voice_friend_name(state: &State, id: SteamId, nickname_parens: bool) -> Option<String> {
    is_friend(state, id).then(||
        crate::bigpicture::steam_skin_views::friend_display_name(&state.persona(id), true, nickname_parens))
}

fn target_name(state: &State, target: CallTarget, nickname_parens: bool) -> String {
    match target {
        CallTarget::Friend(id) => voice_friend_name(state, id, nickname_parens)
            .unwrap_or_else(|| t!("Voice chat").to_owned()),
        CallTarget::Room { group, room } => {
            let (name, group_name) = room_voice_names(state, group, room);
            match group_name {
                Some(group_name) => format!("{group_name} · {name}"),
                None => name,
            }
        }
    }
}

// A foreign live call is not a foreign command target. Give this page a
// route back to the exact current owner, even if its roster row was removed.
// No Join/Accept/Leave or microphone operation is attached to this link.
fn other_call_route(state: &State, view: View, expected: VoiceCallScope) -> Option<VoiceRoute> {
    if call_scope(state) != Some(expected) || view.includes(expected.target) { return None; }
    let route = match expected.target {
        CallTarget::Friend(id) => VoiceRoute::Friends(Some(id)),
        CallTarget::Room { group, .. } => VoiceRoute::Group(group),
    };
    crate::bigpicture::steam_ui::voice_route_available(state, route).then_some(route)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct SameGroupRoomReturn {
    current: VoiceCallScope,
    other: VoiceRoomTicket,
    visit: u64,
}

impl SameGroupRoomReturn {
    fn observe(state: &State, place: FeedbackPlace, other: VoiceRoomTicket) -> Option<Self> {
        let (call, current) = call_in_view(state, place.view)?;
        let CallTarget::Room { group, room } = current.target else { return None; };
        // A currently scoped room remains a safety target across a media
        // reconnect. It does not make the other room's lease an admission.
        (room != 0 && group == other.group && room != other.room
            && other.identifies(place.session) && current.session == place.session
            && target_allowed(state, other.target())
            && matches!(call.phase, CallPhase::InCall | CallPhase::Reconnecting))
            .then_some(Self { current, other, visit: place.visit })
    }

    fn row(self) -> Id {
        // The B lease and A call generation are both part of this navigation
        // control's identity. Never inherit an old A edge or touch release.
        voice_id((self.current, self.other, self.visit, "same-group-current-call"))
    }

    fn leave_row(self) -> Id { leave_row_id(self.current, self.visit) }

    fn destination(self, state: &State, place: FeedbackPlace,
        live_room: impl FnOnce(VoiceRoomTicket) -> bool) -> Option<Id> {
        (Self::observe(state, place, self.other) == Some(self) && live_room(self.other))
            .then(|| self.leave_row())
    }
}

fn focus_existing_leave(focus: &mut Focus, destination: Id) -> bool {
    if !focus.exists(destination) { return false; }
    // Even a touch that coincides with A is only a navigation gesture.
    // The ordinary host reveal follows this moved item without dispatch.
    let _ = focus.take_press();
    focus.redirect_direction(destination);
    true
}

// Only these exact tickets may paint a caller or enter the visual arming
// history. The compatibility peer list is not a session receipt: the client
// can retain it even after discarding a foreign ticket from the same event.
fn incoming_friend_rows(state: &State, view: View)
    -> (Vec<VoiceInviteTicket>, std::collections::HashSet<SteamId>, bool)
{
    let mut peers = std::collections::HashSet::new();
    let tickets = state.voice.incoming_tickets.iter().copied().filter(|ticket|
        view.includes(CallTarget::Friend(ticket.peer)) && current_invite(state, *ticket)
            && peers.insert(ticket.peer)).collect();
    let mut awaiting_ticket = false;
    if session_scope(state).is_some() {
        for &peer in &state.voice.incoming {
            if view.includes(CallTarget::Friend(peer)) && is_friend(state, peer) && peers.insert(peer) {
                awaiting_ticket = true;
            }
        }
    }
    (tickets, peers, awaiting_ticket)
}

type InvitePresentation = (View, u64, u64, Vec<VoiceInviteTicket>, Vec<VoiceInviteTicket>);

fn invite_armed_tickets(view: View, visit: u64, frame: u64,
    live: &[VoiceInviteTicket], previous: Option<&InvitePresentation>) -> Vec<VoiceInviteTicket> {
    let prior = previous.filter(|(v, old_visit, _, _, _)| *v == view && *old_visit == visit);
    live.iter().copied().filter(|ticket| prior.is_some_and(|(_, _, old_frame, shown, armed)| {
        if *old_frame == frame { armed.contains(ticket) }
        else { old_frame.saturating_add(1) == frame && shown.contains(ticket) }
    })).collect()
}

fn confirmation_id(action: Confirm, label: &'static str) -> Id {
    voice_id((action, label))
}

fn confirm_allowed(state: &State, action: Confirm, live_room: impl Fn(VoiceRoomTicket) -> bool) -> bool {
    match action {
        Confirm::Start(target @ CallTarget::Friend(_)) => can_start(state, target),
        Confirm::Start(CallTarget::Room { .. }) => false,
        Confirm::JoinRoom(ticket) => can_start(state, ticket.target()) && live_room(ticket),
        Confirm::Accept(ticket) => call_slot_empty(state) && current_invite(state, ticket),
        Confirm::Microphone(scope, revision) =>
            microphone_readiness(state, scope) == Some(MicrophoneReadiness::Ready(revision)),
    }
}

/// A local picker is bound to one visit, direction, call, and inventory
/// presentation. An old focus/pointer edge cannot apply a new list entry.
#[derive(Clone, Copy)]
struct DevicePicker {
    view: View,
    visit: u64,
    session: VoiceSessionScope,
    call: Option<VoiceCallScope>,
    input: bool,
    inventory: u64,
    origin: Id,
    gate: Option<(SettingsBaseline, VoiceGateLevel, Option<u64>)>,
    opened: u64,
    armed: u64,
    seen: u64,
    page: Option<usize>,
}

impl DevicePicker {
    fn same_visit(self, view: View, session: Option<VoiceSessionScope>, visit: u64, frame: u64) -> bool {
        self.view == view && Some(self.session) == session && self.visit == visit
            && (frame == self.seen || frame == self.seen.saturating_add(1))
    }

    fn current(self, state: &State) -> bool {
        if let Some((base, original, capture)) = self.gate {
            return SettingsBaseline::observed(state) == Some(base) && state.voice_settings.noise_gate == original
                && processing_capture(state) == Some(capture) && call_settings_in_view(state, self.view);
        }
        session_scope(state) == Some(self.session)
            && state.voice_settings.readback.session == Some(self.session)
            && state.voice_settings.readback.inventory_revision == Some(self.inventory)
            && state.voice_devices.as_ref().is_some_and(|(inputs, outputs)| {
                !(if self.input { inputs } else { outputs }).is_empty()
            })
            && call_scope(state) == self.call
            && (self.call.is_some() || call_slot_empty(state))
            && state.voice.call.as_ref().is_none_or(|call| call.phase == CallPhase::InCall)
    }

    // Losing the inventory, route or phase cancels the old device choice,
    // but the same direction row may still exist as a disabled readout.
    // This deliberately proves navigation only, never a settings ticket.
    fn endpoint_return_current(self, state: &State) -> bool {
        self.gate.is_none() && session_scope(state) == Some(self.session)
            && call_scope(state) == self.call && call_settings_in_view(state, self.view)
            && (self.call.is_some() || call_slot_empty(state))
            && self.origin == device_row_id(self.session, endpoint_scope(state, self.view), self.visit, self.input)
    }

    fn can_apply(self, frame: u64, state: &State) -> bool {
        frame > self.armed && frame == self.seen && self.current(state)
    }

    fn id(self, key: impl std::hash::Hash + std::fmt::Debug) -> Id {
        voice_id(("device-choice", self.session, self.view, self.visit, self.call, self.input,
            self.inventory, self.opened, self.page, key))
    }
}

fn return_to_row(bp: &mut BigPicture, origin: Id) {
    bp.preferred = Some(origin);
    bp.focus.current = bp.preferred;
}

fn restore_dismissed_origin(bp: &mut BigPicture, origin: Id) {
    bp.preferred = Some(origin);
    // The host scrolls a moved page target into view, even if the origin
    // had been far below the short confirmation view that just closed.
    bp.focus.redirect_direction(origin);
}

/// Physical Back runs before the panel reads the latest actor snapshot. Its
/// old opener is only a provisional bookmark until that exact operation is
/// confirmed still current in the receiving paint.
#[derive(Clone)]
enum DismissedReview {
    Confirmation(Pending),
    Picker(DevicePicker),
}

impl DismissedReview {
    fn origin(&self) -> Id {
        match self { Self::Confirmation(p) => p.origin, Self::Picker(p) => p.origin }
    }

    // B runs before body registration; even a valid origin may be absent in
    // the fenced dismissal frame. Allow exactly one fresh receiving paint.
    fn dismissed_at(self, frame: u64) -> Self {
        match self {
            Self::Confirmation(mut p) => { p.seen_frame = frame; Self::Confirmation(p) }
            Self::Picker(mut p) => { p.seen = frame; Self::Picker(p) }
        }
    }

    fn retained(dismissed: u64, frame: u64) -> bool {
        frame == dismissed || frame == dismissed.saturating_add(1)
    }

    // Physical Back removes the pending review before the receiving frame
    // sees the actor's withdrawal. Keep its exact opener as a navigation
    // witness only; the normal VoiceFocusReturn gate decides whether a real
    // friend row can adopt it. A different invitation, call, login, visit or
    // deliberate selection must never be the recipient of a retired edge.
    fn withdrawn_friend(&self, view: View, session: Option<VoiceSessionScope>, visit: u64,
        frame: u64, state: &State, focused: Option<Id>) -> Option<VoiceFocusReturn> {
        let Self::Confirmation(p) = self else { return None };
        let Confirm::Accept(ticket) = p.action else { return None };
        if focused != Some(p.origin) || !p.valid(view, session, visit, frame)
            || !ticket.identifies(p.session) || !can_start(state, CallTarget::Friend(ticket.peer)) {
            return None;
        }
        Some(VoiceFocusReturn::new(FeedbackPlace { view, session: p.session, visit, frame },
            p.origin, VoiceFocusOwner::Invitation(ticket)))
    }

    fn current(&self, view: View, session: Option<VoiceSessionScope>, visit: u64, frame: u64,
        state: &State, requests: &VoiceRequests, live_room: impl Fn(VoiceRoomTicket) -> bool) -> bool {
        match self {
            // This bookmark restores navigation, never consent. A roster-only
            // change may return to the same live room; a replaced lease may not.
            Self::Confirmation(p) => p.valid(view, session, visit, frame)
                && p.microphone_current(state) && requests.allows_confirm(p.action) && confirm_allowed(state, p.action, live_room),
            Self::Picker(p) => p.same_visit(view, session, visit, frame)
                && if p.gate.is_none() { p.endpoint_return_current(state) }
                    else { requests.device_ready(p.input) && call_settings_in_view(state, view) && p.current(state) },
        }
    }
}

fn clear_old_origin(bp: &mut BigPicture, origin: Id) {
    if bp.preferred == Some(origin) { bp.preferred = None; }
    if bp.focus.current == Some(origin) { bp.focus.current = None; }
}

// Both dismiss routes keep their original same-frame fences. Do not restore
// focus to a prior visit, but do quarantine its pointer/pad input on retirement.
fn panel_input_fence(ctx: &egui::Context, frame: u64, old_picker: bool,
    retired_picker: bool, retired_confirmation: bool) -> bool {
    let picker_fence = voice_id("device-picker-dismissed");
    let confirmation_fence = voice_id("confirmation-dismissed");
    ctx.data_mut(|d| {
        if retired_picker { d.insert_temp(picker_fence, frame); }
        if retired_confirmation { d.insert_temp(confirmation_fence, frame); }
        old_picker || d.get_temp::<u64>(picker_fence) == Some(frame)
            || d.get_temp::<u64>(confirmation_fence) == Some(frame)
    })
}

// A local voice review is not a global launcher drawer. Cut the current
// press immediately both when its surface takes input and when it returns it.
// This is only an input fence; it never changes consent or starts a call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PttReviewOwner(View, VoiceSessionScope, u64);

/// The ROOT keyboard/mouse and launcher-pad adapters share this read-only
/// gate. A retired review cannot block a different voice navigation visit.
#[cfg(any(test, target_os = "linux"))]
pub(in crate::bigpicture) fn voice_review_blocks_ptt(ctx: &egui::Context, page: Page, visit: u64) -> bool {
    let Page::Voice(session, _) = &page else { return false; };
    let session = *session;
    let Some(view) = View::from_voice_page(page, session) else { return false; };
    ctx.data(|d| d.get_temp::<PttReviewOwner>(voice_id("ptt-review-owner")) ==
        Some(PttReviewOwner(view, session, visit)))
}

fn update_ptt_review(ctx: &egui::Context, next: Option<PttReviewOwner>) -> bool {
    let key = voice_id("ptt-review-owner");
    ctx.data_mut(|d| {
        if d.get_temp::<PttReviewOwner>(key) == next { return false; }
        if let Some(owner) = next { d.insert_temp(key, owner); }
        else { d.remove::<PttReviewOwner>(key); }
        true
    })
}

// One UI visit and one authenticated session. No consent survives page
// departure, disabled content, loss of window focus or a new call generation.
struct Controls {
    view: View,
    session: Option<VoiceSessionScope>,
    room_lease: Option<VoiceRoomTicket>,
    frame: u64,
    visit: u64,
    key: Id,
    pending: Option<Pending>,
    device_picker: Option<DevicePicker>,
    requests: VoiceRequests,
    ptt_transition: bool,
    block_panel: bool,
    intent: Option<Intent>,
    enabled: bool,
}

fn friend_setup_pending(phase: CallPhase) -> bool {
    matches!(phase, CallPhase::Connecting | CallPhase::Ringing)
}

// B may cancel only the exact focused, fully visible Cancel of a direct
// call being established. It is never a shortcut to answer, grant capture,
// end an established call, or cancel another visit.
#[derive(Clone, Copy)]
struct FriendBackCancel {
    scope: VoiceCallScope,
    view: View,
    visit: u64,
    paint: VoicePaint,
}

fn painted_friend_cancel(painted: &VoicePaintFrame, view: View, owner: VoiceSessionScope,
    visit: u64, frame: u64, focus: Option<Id>) -> Option<FriendBackCancel> {
    let surface = painted.surface;
    let scope = surface.call?;
    let (phase, _) = surface.call_presentation?;
    if surface.view != view || surface.visit != visit || surface.session != Some(owner)
        || scope.session != owner || !matches!(scope.target, CallTarget::Friend(_))
        || !view.includes(scope.target) || surface.review.is_some() || !friend_setup_pending(phase)
        || painted.frame.checked_add(1) != Some(frame) {
        return None;
    }
    let row = leave_row_id(scope, visit);
    if focus != Some(row) { return None; }
    let paint = painted.rows.get(&row.with((t!("Cancel"), None::<&str>)))?.paint;
    paint.fully_visible().then_some(FriendBackCancel { scope, view, visit, paint })
}

impl FriendBackCancel {
    fn intent(self, state: &State, view: View, visit: u64, paint: Option<VoicePaint>) -> Option<Intent> {
        let (call, scope) = call_in_view(state, view)?;
        (view == self.view && visit == self.visit && scope == self.scope
            && friend_setup_pending(call.phase) && paint == Some(self.paint))
            .then_some(Intent::Scoped(scope, VoiceOp::Leave))
    }
}

/// Same one-shot cancellation used by touch and the host's physical B route.
/// Focus is restored only to the currently armed visit's origin.
pub(crate) fn cancel_pending(bp: &mut BigPicture, ctx: &egui::Context,
    owner: VoiceSessionScope, visit: u64) -> bool {
    if bp.page_focus_epoch != visit { return false; }
    let Some(view) = View::from_voice_page(bp.page(), owner) else { return false; };
    let key = voice_id("confirmation");
    let frame = ctx.cumulative_frame_nr();
    let picker = ctx.data_mut(|d| {
        let key = voice_id("device-picker");
        let p = d.get_temp::<DevicePicker>(key)?;
        if !p.same_visit(view, Some(owner), visit, frame) { return None; }
        d.remove::<DevicePicker>(key);
        d.insert_temp(voice_id("device-picker-dismissed"), frame);
        d.insert_temp(voice_id("dismissed-review-origin"), (frame, DismissedReview::Picker(p).dismissed_at(frame)));
        Some(p)
    });
    if let Some(picker) = picker {
        return_to_row(bp, picker.origin);
        ctx.request_repaint();
        return true;
    }
    let pending = ctx.data_mut(|d| {
        let p = d.get_temp::<Pending>(key)?;
        if !p.valid(view, Some(owner), visit, frame) { return None; }
        d.remove::<Pending>(key);
        d.insert_temp(voice_id("confirmation-dismissed"), frame);
        let origin = p.origin;
        d.insert_temp(voice_id("dismissed-review-origin"), (frame, DismissedReview::Confirmation(p).dismissed_at(frame)));
        Some(origin)
    });
    if let Some(origin) = pending {
        return_to_row(bp, origin);
        ctx.request_repaint();
        return true;
    }
    if matches!(view, View::Friend(_)) {
        let focus = (!bp.focus.by_pointer).then_some(bp.focus.current).flatten();
        let armed = ctx.data_mut(|d| {
            let key = voice_id("friend-back-cancel");
            // A repeated physical edge in the same frame cannot create a
            // second request; the next paint consumes at most this ticket.
            if d.get_temp::<(u64, FriendBackCancel)>(key).is_some_and(|(at, _)| at == frame) {
                return true;
            }
            let Some(paint) = d.get_temp::<VoicePaintFrame>(voice_id("visible-actions")) else { return false };
            let Some(cancel) = painted_friend_cancel(&paint, view, owner, visit, frame, focus)
                else { return false };
            d.insert_temp(key, (frame, cancel));
            true
        });
        if armed { ctx.request_repaint(); }
        return armed;
    }
    let View::Group(group) = view else { return false };
    let key = voice_id("group-member-focus");
    let origin = ctx.data_mut(|d| {
        let bookmark = d.get_temp::<GroupMemberFocus>(key)?;
        let origin = bookmark.back(group, owner, visit, frame, bp.focus.current)?;
        d.remove::<GroupMemberFocus>(key);
        d.insert_temp(voice_id("group-member-back"), (frame, bookmark));
        Some(origin)
    });
    let Some(origin) = origin else { return false };
    restore_dismissed_origin(bp, origin);
    ctx.request_repaint();
    true
}

impl Controls {
    fn new(bp: &mut BigPicture, ui: &Ui, f: &Frame, view: View) -> Self {
        let frame = ui.ctx().cumulative_frame_nr();
        let visit = bp.page_focus_epoch;
        let key = voice_id("confirmation");
        let enabled = ui.is_enabled() && ui.input(|input| input.raw.focused) && !f.app.demo;
        let session = enabled.then(|| session_scope(&f.app.state)).flatten();
        // Reconcile against the authoritative session even when this panel
        // is covered or disabled. Losing focus is not a command receipt.
        let request_key = voice_id("wire-requests");
        let transition_key = voice_id("wire-request-transition");
        let mut requests = ui.ctx().data(|d| d.get_temp::<VoiceRequests>(request_key)).unwrap_or_default();
        let mut previous = requests.clone();
        let live_room = |ticket| current_room_ticket(&f.app.state, &f.app.client, ticket);
        requests.reconcile_presentation(&f.app.state, live_room);
        let shared_leave = ui.ctx().data(|d| d.get_temp::<SharedLeaveAttempt>(shared_leave_attempt_id()));
        let (adopted_leave, clear_shared_leave) = requests.sync_shared_leave(&f.app.state, shared_leave);
        if adopted_leave {
            requests.reconcile_presentation(&f.app.state, live_room);
        }
        if clear_shared_leave {
            ui.ctx().data_mut(|d| d.remove::<SharedLeaveAttempt>(shared_leave_attempt_id()));
        }
        let ptt_changed = previous.ptt != requests.ptt;
        previous.ptt = requests.ptt;
        // An output-only receipt must not fence Leave, Revoke, or other edits.
        // The sound row itself has no press witness while waiting.
        previous.deaf = requests.deaf;
        let transitioned = previous != requests;
        let ptt_key = voice_id("ptt-request-transition");
        ui.ctx().data_mut(|d| {
            if transitioned { d.insert_temp(transition_key, frame); }
            if ptt_changed { d.insert_temp(ptt_key, frame); }
            d.insert_temp(request_key, requests.clone());
        });
        let request_transition = ui.ctx().data(|d| d.get_temp::<u64>(transition_key)) == Some(frame);
        // Receipt repaint keeps the inert PTT row registered until a fresh
        // real frame. No new grant or edit can consume its old physical edge.
        let ptt_transition = ui.ctx().data(|d| d.get_temp::<u64>(ptt_key)) == Some(frame);
        let dismissed_review = ui.ctx().data_mut(|d| {
            let key = voice_id("dismissed-review-origin");
            let witness = d.get_temp::<(u64, DismissedReview)>(key);
            if witness.as_ref().is_some_and(|(old, _)| !DismissedReview::retained(*old, frame)) {
                d.remove::<(u64, DismissedReview)>(key);
                None
            } else { witness }
        }).and_then(|(at, review)| {
            if review.current(view, session, visit, frame, &f.app.state, &requests,
                |ticket| current_room_ticket(&f.app.state, &f.app.client, ticket)) {
                Some((at, review))
            } else {
                // Once stale, it cannot reclaim focus even if an old label or
                // selection happens to reappear before the next paint.
                if let Some(handoff) = review.withdrawn_friend(view, session, visit, frame,
                    &f.app.state, bp.focus.current) {
                    handoff.remember(ui.ctx());
                } else {
                    clear_old_origin(bp, review.origin());
                }
                ui.ctx().data_mut(|d| d.remove::<(u64, DismissedReview)>(voice_id("dismissed-review-origin")));
                None
            }
        });
        let room_lease = current_call_room_ticket(&f.app.state, &f.app.client);
        let lease_changed = ui.ctx().data(|d| d.get_temp::<VoicePaintFrame>(voice_id("visible-actions")))
            .is_some_and(|paint| paint.surface.view == view && paint.surface.visit == visit
                && paint.surface.call == call_scope(&f.app.state)
                && paint.surface.room_lease != room_lease);
        let previous = ui.ctx().data(|d| d.get_temp::<Pending>(key));
        let reviewed_room = |ticket| confirmed_room_roster(&f.app.state, &f.app.client, ticket).is_some();
        let mut pending = previous.as_ref().filter(|p| p.valid(view, session, visit, frame)
            && requests.allows_confirm(p.action) && confirm_allowed(&f.app.state, p.action, reviewed_room)
            && (!matches!(p.action, Confirm::Microphone(scope, _) if !call_target_live(&f.app.state, scope, room_lease))
                && !matches!(p.action, Confirm::Microphone(scope, _) if lease_changed && matches!(scope.target, CallTarget::Room { .. })))
            && p.microphone_current(&f.app.state) && p.members_current(&f.app.state)).cloned();
        if pending.is_none() && let Some(p) = previous.as_ref()
            && p.valid(view, session, visit, frame) && let Confirm::JoinRoom(ticket) = p.action
            && (!reviewed_room(ticket) || !p.members_current(&f.app.state))
        {
            let place = FeedbackPlace { view, session: p.session, visit, frame };
            ui.ctx().data_mut(|d| {
                d.insert_temp(voice_id("room-join-rejected"), RoomJoinRejection { place, ticket, review_changed: true });
                if requests.allows_confirm(p.action) && confirm_allowed(&f.app.state, p.action, live_room) {
                    // The old consent died but the exact row still exists.
                    // Defer navigation across the same fence as physical B.
                    d.insert_temp(voice_id("dismissed-review-origin"),
                        (frame, DismissedReview::Confirmation(p.clone()).dismissed_at(frame)));
                }
            });
            ui.ctx().request_repaint();
        }
        if pending.is_none() && let Some(p) = previous.as_ref()
            && p.valid(view, session, visit, frame) && let Confirm::Accept(ticket) = p.action
            && !current_invite(&f.app.state, ticket)
            && let Some(origin) = bp.focus.current.filter(|id|
                *id == confirmation_id(p.action, "confirm-cancel") || *id == confirmation_id(p.action, "confirm-apply"))
        {
            VoiceFocusReturn::new(FeedbackPlace { view, session: p.session, visit, frame }, origin,
                VoiceFocusOwner::Invitation(ticket)).remember(ui.ctx());
        }
        if let Some(p) = pending.as_mut() { p.seen_frame = frame; }
        let (old_picker, dismissed) = ui.ctx().data(|d| (
            d.get_temp::<DevicePicker>(voice_id("device-picker")),
            d.get_temp::<u64>(voice_id("device-picker-dismissed")) == Some(frame),
        ));
        let from_this_visit = old_picker.filter(|p| p.same_visit(view, session, visit, frame));
        let mut device_picker = from_this_visit.filter(|p| pending.is_none() && requests.device_ready(p.input)
            && !lease_changed && call_settings_live(&f.app.state, view, room_lease) && p.current(&f.app.state));
        if let Some(p) = device_picker.as_mut() { p.seen = frame; }
        if let Some(p) = from_this_visit.filter(|_| device_picker.is_none()) {
            if pending.is_none() && !lease_changed
                && call_scope(&f.app.state).is_none_or(|scope| !matches!(scope.target, CallTarget::Room { .. })
                    || call_target_live(&f.app.state, scope, room_lease))
                && p.endpoint_return_current(&f.app.state) {
                // Keep the exact direction as a navigation bookmark even
                // when a hotplug/reconnect made the old inventory unusable.
                ui.ctx().data_mut(|d| d.insert_temp(voice_id("dismissed-review-origin"),
                    (frame, DismissedReview::Picker(p).dismissed_at(frame))));
                return_to_row(bp, p.origin);
                ui.ctx().request_repaint();
            } else if p.gate.is_some() && !lease_changed && p.current(&f.app.state)
                && call_settings_live(&f.app.state, view, room_lease) {
                return_to_row(bp, p.origin);
            } else {
                clear_old_origin(bp, p.origin);
            }
        }
        // Keep the old picker fence even across account, call or page visits.
        // Any expired/replaced review may leave a same-frame input edge,
        // including for the independent group management entry. The fence
        // survives an egui repeat pass after Controls::finish removes it.
        let retired_confirmation = pending.is_none() && previous.is_some();
        let returned_microphone = if pending.is_none() && old_picker.is_none() && !lease_changed
            && ui.is_visible() && !bp.focus.by_pointer && bp.focus.last_dir.is_none()
            && let (Some(session), Some((_, scope)), Some(focused)) =
                (session, call_in_view(&f.app.state, view), bp.focus.current)
            && !requests.call_leaving(scope)
        {
            let place = FeedbackPlace { view, session, visit, frame };
            let focus_key = microphone_focus_key(ui.ctx());
            let bookmark = ui.ctx().data(|d| d.get_temp::<MicrophoneFocus>(focus_key));
            if let Some(destination) = microphone_focus_destination(
                &f.app.state, place, scope, room_lease, focused, bookmark, previous.as_ref())
            {
                bp.focus.take_press();
                restore_dismissed_origin(bp, destination);
                ui.ctx().request_repaint();
                true
            } else { false }
        } else { false };
        let block_panel = panel_input_fence(ui.ctx(), frame, old_picker.is_some(),
            old_picker.is_some() && device_picker.is_none(), retired_confirmation || returned_microphone)
            || dismissed || request_transition;
        if let Some((at, review)) = dismissed_review {
            if at == frame {
                // The host may reconcile away this provisional focus because
                // its real rows are not registered through the dismissal fence.
                ui.ctx().request_repaint();
            } else if !block_panel && pending.is_none() && device_picker.is_none() {
                restore_dismissed_origin(bp, review.origin());
            }
        }
        Self { view, session, room_lease, frame, visit, key, pending, device_picker, requests, ptt_transition,
            block_panel, intent: None, enabled }
    }

    fn activate(&mut self, bp: &mut BigPicture, state: &State, origin: Id, action: Confirm) {
        let Some(session) = self.session else { return };
        if self.pending.is_some() || self.device_picker.is_some() || self.block_panel || self.intent.is_some()
            || !self.view.includes(action.target()) || !self.requests.allows_confirm(action) { return; }
        let room_members = if let Confirm::JoinRoom(ticket) = action {
            let Some(roster) = RoomMembership::read(state, ticket) else { return; };
            Some(roster)
        } else { None };
        self.pending = Some(Pending { view: self.view, session, action,
            visit: self.visit, armed_frame: self.frame, seen_frame: self.frame, origin, room_members,
            // Re-enumeration may change even the system default without
            // changing the capture revision. Never move the old consent.
            direct_input_at_open: matches!(action, Confirm::Microphone(scope, _) if matches!(scope.target, CallTarget::Friend(_)))
                .then(|| DirectInputReview::capture(state)),
            microphone_fault_at_open: matches!(action, Confirm::Microphone(..))
                && state.voice.call.as_ref().is_some_and(microphone_fault) });
        bp.preferred = Some(confirmation_id(action, "confirm-cancel"));
        bp.focus.current = bp.preferred;
    }

    fn choose(&mut self, intent: Intent) {
        if self.session.is_some() && self.pending.is_none() && self.device_picker.is_none()
            && !self.block_panel && self.intent.is_none() && self.requests.allows_intent(&intent) {
            self.intent = Some(intent);
        }
    }

    fn open_gate(&mut self, ui: &Ui, origin: Id, base: SettingsBaseline, original: VoiceGateLevel, capture: Option<u64>) {
        if self.session != Some(base.session) || self.pending.is_some() || self.intent.is_some()
            || self.device_picker.is_some() || self.block_panel || !self.requests.device_ready(true) { return; }
        self.device_picker = Some(DevicePicker { view: self.view, visit: self.visit, session: base.session,
            call: base.call, input: true, inventory: 0, origin, gate: Some((base, original, capture)),
            opened: self.frame, armed: self.frame, seen: self.frame, page: None });
        self.block_panel = true;
        ui.ctx().request_repaint();
    }

    fn open_devices(&mut self, ui: &Ui, state: &State, input: bool, origin: Id) {
        let (Some(session), Some(inventory)) = (self.session, state.voice_settings.readback.inventory_revision)
            else { return };
        if self.pending.is_some() || self.intent.is_some() || self.device_picker.is_some() || self.block_panel
            || !self.requests.device_ready(input) { return; }
        let picker = DevicePicker { view: self.view, visit: self.visit, session,
            call: call_scope(state), input, inventory, origin, gate: None, opened: self.frame, armed: self.frame,
            seen: self.frame, page: None };
        if !picker.current(state) { return; }
        self.device_picker = Some(picker);
        self.block_panel = true;
        ui.ctx().request_repaint();
    }

    fn confirmation(&mut self, panel: &mut Panel, bp: &mut BigPicture, ui: &Ui, f: &Frame) {
        let Some(p) = self.pending.as_ref() else { return };
        let nickname_parens = f.app.prefs.friends_nickname_parens;
        let ((title, group), description) = match p.action {
            Confirm::Start(target) => ((target_name(&f.app.state, target, nickname_parens), None),
                t!("Start voice in listening mode? Your microphone stays off.")),
            Confirm::JoinRoom(ticket) => (room_voice_names(&f.app.state, ticket.group, ticket.room),
                t!("Start voice in listening mode? Your microphone stays off.")),
            Confirm::Accept(ticket) => ((target_name(&f.app.state, CallTarget::Friend(ticket.peer), nickname_parens), None),
                t!("Answer in listening mode? Your microphone stays off.")),
            Confirm::Microphone(..) => ((t!("Microphone permission").to_owned(), None),
                t!("Allow others in this call to hear your microphone?")),
        };
        let normal_scale = panel.scale;
        let (left, width) = (panel.left, panel.width);
        let review = if matches!(p.action, Confirm::JoinRoom(_)) {
            // Measure the visible width and a stable full scroll aperture,
            // reserving the panel's own top inset. Do not refit as it scrolls.
            panel.left = left.max(panel.clip.left());
            panel.width = ((left + width).min(panel.clip.right()) - panel.left).max(1.0);
            let layout = RoomReviewLayout::new(ui, panel.width, panel.clip.height() - 12.0 * normal_scale,
                normal_scale, &title, description, group.as_deref());
            panel.scale = layout.scale;
            panel.paint_review_content(ui, layout.title, layout.disclosure, layout.group, layout.text_step)
        } else {
            panel.scale = voice_review_fit_scale(ui, panel.width, panel.clip.height(), normal_scale, &title, description);
            panel.review_content(ui, &title, description, group.as_deref())
        };
        let cancel = panel.row(bp, ui, confirmation_id(p.action, "confirm-cancel"), t!("Cancel"), None, None, false, true);
        let label = match p.action {
            Confirm::Start(_) | Confirm::JoinRoom(_) => t!("Confirm and start listening"),
            Confirm::Accept(_) => t!("Confirm and answer"),
            Confirm::Microphone(..) => t!("Allow microphone for this call"),
        };
        if cancel {
            cancel_pending(bp, ui.ctx(), p.session, p.visit);
            self.pending = None;
        } else if panel.row_requiring(bp, ui, confirmation_id(p.action, "confirm-apply"), label,
            None, None, false, p.microphone_current(&f.app.state), Some(review),
            matches!(p.action, Confirm::Start(CallTarget::Friend(_)) | Confirm::Accept(_)).then_some(title.as_str()))
            && let Some(intent) = p.accept(self.frame) {
            let origin = p.origin;
            self.pending = None;
            self.intent = Some(intent);
            bp.preferred = Some(origin);
            bp.focus.current = bp.preferred;
        }
        panel.scale = normal_scale;
        panel.left = left;
        panel.width = width;
    }

    fn feedback_place(&self) -> Option<FeedbackPlace> {
        Some(FeedbackPlace { view: self.view, session: self.session?, visit: self.visit, frame: self.frame })
    }

    fn finish(self, panel: &mut Panel, ui: &Ui, f: &mut Frame) {
        panel.store_paint(ui);
        // No automatic action from rendering, returning focus, or settings readback.
        let live_session = self.session.filter(|session| {
            self.enabled && session_scope(&f.app.state) == Some(*session)
        });
        let painted_room = panel.gate.next.surface.room_lease;
        let current_room = current_call_room_ticket(&f.app.state, &f.app.client);
        let pending = self.pending.as_ref().filter(|p| p.valid(self.view, live_session, self.visit, self.frame)
            && p.microphone_current(&f.app.state)
            && (!matches!(p.action, Confirm::Microphone(scope, _) if !call_target_live(&f.app.state, scope, current_room))
                && !matches!(p.action, Confirm::Microphone(scope, _) if matches!(scope.target, CallTarget::Room { .. }) && painted_room != current_room)));
        let picker = self.device_picker.filter(|p| {
            pending.is_none() && self.intent.is_none()
                && p.same_visit(self.view, live_session, self.visit, self.frame)
                && painted_room == current_room && call_settings_live(&f.app.state, self.view, current_room)
                && p.current(&f.app.state)
        });
        ui.ctx().data_mut(|d| {
            match pending {
                Some(p) => { d.insert_temp(self.key, p.clone()); }
                None => { d.remove::<Pending>(self.key); }
            }
            let key = voice_id("device-picker");
            match picker {
                Some(p) => { d.insert_temp(key, p); }
                None => { d.remove::<DevicePicker>(key); }
            }
        });
        let review = pending.map(|p| PttReviewOwner(p.view, p.session, p.visit))
            .or_else(|| picker.map(|p| PttReviewOwner(p.view, p.session, p.visit)));
        if update_ptt_review(ui.ctx(), review) {
            crate::bigpicture::input::revoke_voice_input(ui.ctx());
        }
        let place = self.feedback_place();
        if let (true, Some(session), Some(intent)) = (self.enabled, self.session, self.intent) {
            let dispatch_key = voice_id("last-dispatched-frame");
            let dispatched = ui.ctx().data(|d| d.get_temp::<u64>(dispatch_key));
            // Re-read the shared latch at the actual dispatch boundary.
            // An earlier rendered panel cannot overwrite another same-session
            // admission that was submitted before this panel finished.
            let request_key = voice_id("wire-requests");
            let mut requests = ui.ctx().data(|d| d.get_temp::<VoiceRequests>(request_key)).unwrap_or_default();
            let live_room = |ticket| current_room_ticket(&f.app.state, &f.app.client, ticket);
            requests.reconcile_presentation(&f.app.state, live_room);
            let shared_leave = ui.ctx().data(|d| d.get_temp::<SharedLeaveAttempt>(shared_leave_attempt_id()));
            let (adopted_leave, clear_shared_leave) = requests.sync_shared_leave(&f.app.state, shared_leave);
            if adopted_leave {
                requests.reconcile_presentation(&f.app.state, live_room);
            }
            if clear_shared_leave {
                ui.ctx().data_mut(|d| d.remove::<SharedLeaveAttempt>(shared_leave_attempt_id()));
            }
            if dispatched != Some(self.frame) && requests.allows_intent(&intent)
                && intent_room_lease_current(&f.app.state, &intent, painted_room,
                    current_call_room_ticket(&f.app.state, &f.app.client))
                && (!matches!(&intent, Intent::Settings(press) if press.is_member_edit())
                    || member_intent_roster_current(&f.app.state, &intent,
                    painted_room.and_then(|ticket|
                        confirmed_room_roster(&f.app.state, &f.app.client, ticket).map(|(room, _)| room)))) {
                // The registry can have a newer occupant set without issuing
                // a new admission lease. Recheck at the final UI boundary;
                // the State-to-State review alone cannot see that update.
                let reviewed_room = |ticket| confirmed_room_roster(&f.app.state, &f.app.client, ticket).is_some();
                let room_intent = match &intent {
                    Intent::JoinReviewed(ticket, roster) =>
                        Some((*ticket, !reviewed_room(*ticket) || !roster.current(&f.app.state, *ticket))),
                    _ => None,
                };
                let admission = match &intent {
                    Intent::Confirmed(Confirm::Start(target)) => Some(*target),
                    Intent::JoinReviewed(ticket, _) => Some(ticket.target()),
                    Intent::Confirmed(Confirm::Accept(ticket)) => Some(CallTarget::Friend(ticket.peer)),
                    _ => None,
                };
                let feedback = voice_id("room-join-rejected");
                if let Some(cmd) = route_visible(&f.app.state, self.view, session, intent, reviewed_room) {
                    let requested = place.and_then(|place| {
                        let (target, call) = match &cmd {
                            Command::VoiceScoped(scope, VoiceOp::Leave) => (scope.target, Some(*scope)),
                            _ => (admission?, None),
                        };
                        place.view.includes(target).then(||
                            VoiceFeedback::new(place, target, call, &f.app.state, call.is_none()))
                    });
                    ui.ctx().data_mut(|d| d.insert_temp(dispatch_key, self.frame));
                    // Stop any old held PTT at the actual authorized dispatch,
                    // without waiting for an asynchronous readback. The native
                    // root adapter still quarantines an old physical down.
                    let revoke_ptt = match &cmd {
                        Command::VoiceScoped(_, VoiceOp::Leave | VoiceOp::SetMuted(_) | VoiceOp::GrantMicrophone { .. })
                        | Command::VoiceSessionScoped(_, VoiceOp::CallFriend(_) | VoiceOp::Accept(_))
                        | Command::VoiceRoomJoinScoped(_) => true,
                        Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings { change:
                            VoiceSettingsChange::PushToTalk(_) | VoiceSettingsChange::PushToTalkKey(_)
                            | VoiceSettingsChange::Input(_), .. }) => true,
                        _ => false,
                    };
                    if revoke_ptt { crate::bigpicture::input::revoke_voice_input(ui.ctx()); }
                    match cmd {
                        Command::VoiceScoped(scope, VoiceOp::Leave) => {
                            let receipt = f.app.client.try_leave_voice_call(scope);
                            let room_focus = place.zip(receipt.as_ref()).and_then(|(place, receipt)| {
                                let CallTarget::Room { group, room } = scope.target else { return None };
                                let ticket = f.app.client.voice_room_ticket(scope.session, group, room)
                                    .filter(|ticket| current_room_ticket(&f.app.state, &f.app.client, *ticket))?;
                                Some((RoomLeaveFocus { place, call: scope, ticket, step: RoomLeaveStep::Wait }, receipt.clone()))
                            });
                            let shared = (scope, receipt.clone(), f.now);
                            requests.submit_leave(scope, f.now, receipt);
                            ui.ctx().data_mut(|d| {
                                let key = voice_id("room-leave-focus");
                                if let Some(focus) = room_focus { d.insert_temp(key, focus); }
                                else { d.remove::<RoomLeaveBookmark>(key); }
                                d.insert_temp(shared_leave_attempt_id(), shared);
                                d.insert_temp(request_key, requests);
                                if let Some(requested) = requested {
                                    d.insert_temp(voice_id("call-feedback"), requested);
                                }
                            });
                        }
                        Command::VoiceRoomJoinScoped(ticket) => {
                            // The final Client queue check compares the very
                            // same ticket; no fallback to bare JoinRoom.
                            let receipt = f.app.client.try_join_voice_room_tracked(ticket);
                            let queued = receipt.is_some();
                            requests.refused_room = None;
                            if let Some(receipt) = receipt {
                                requests.note_admission(Confirm::JoinRoom(ticket), place, &f.app.state, f.now);
                                if let Some(a) = requests.admission.as_mut() { a.room_receipt = Some(receipt); }
                            }
                            ui.ctx().data_mut(|d| {
                                d.insert_temp(request_key, requests);
                                if queued {
                                    d.remove::<RoomJoinRejection>(feedback);
                                    if let Some(requested) = requested {
                                        d.insert_temp(voice_id("call-feedback"), requested);
                                    }
                                } else if let Some(place) = place {
                                    d.insert_temp(feedback, RoomJoinRejection { place, ticket, review_changed: false });
                                }
                            });
                        }
                        Command::VoiceScoped(scope, VoiceOp::SetDeaf(desired)) => {
                            let queued = f.app.client.try_set_voice_deaf(scope, desired);
                            requests.note_deaf_delivery(scope, desired, f.now, queued);
                            ui.ctx().data_mut(|d| d.insert_temp(request_key, requests));
                        }
                        other => {
                            if let Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings { ticket, change }) = &other {
                                ui.ctx().data_mut(|d| d.insert_temp(voice_id("settings-request"),
                                    (self.view, self.visit, *ticket)));
                                duplex::note_request(ui.ctx(), self.view, self.visit, *ticket, change, f.now);
                            }
                            requests.note_other(&other, place, &f.app.state, f.now);
                            f.app.client.send(other);
                            ui.ctx().data_mut(|d| d.insert_temp(request_key, requests));
                            if let Some(requested) = requested {
                                ui.ctx().data_mut(|d| d.insert_temp(voice_id("call-feedback"), requested));
                            }
                        }
                    }
                    ui.ctx().request_repaint();
                } else if let (Some((ticket, review_changed)), Some(place)) = (room_intent, place) {
                    ui.ctx().data_mut(|d| d.insert_temp(feedback, RoomJoinRejection { place, ticket, review_changed }));
                    ui.ctx().request_repaint();
                }
            }
        }
    }
}

pub(super) fn call_phase_label(phase: CallPhase) -> &'static str {
    match phase {
        CallPhase::Connecting => t!("Connecting…"),
        CallPhase::Ringing => t!("Ringing…"),
        CallPhase::InCall => t!("In voice chat"),
        CallPhase::Reconnecting => t!("Reconnecting audio…"),
    }
}

fn scoped_phase_label(state: &State, scope: VoiceCallScope, phase: CallPhase) -> &'static str {
    if call_scope(state) != Some(scope) || (phase == CallPhase::InCall
        && (state.voice_settings.readback.session != Some(scope.session) || !target_allowed(state, scope.target))) {
        t!("Not confirmed")
    } else { call_phase_label(phase) }
}

// These two scoped safety actions remain available during connection loss,
// roster removal, and while the ordinary group management editor is expanded.
// They are still subject to the same full-visibility and UI input gates.
fn render_call_safety(bp: &mut BigPicture, ui: &mut Ui, state: &State, now: f64,
    panel: &mut Panel, controls: &mut Controls, call: &Call, scope: VoiceCallScope,
    nickname_parens: bool) {
    let call_leaving = controls.requests.call_leaving(scope);
    let live_target = call_target_live(state, scope, panel.gate.next.surface.room_lease);
    let name = if matches!(scope.target, CallTarget::Room { .. }) && !live_target {
        t!("Voice chat").to_owned()
    } else { target_name(state, call.target, nickname_parens) };
    let current = !call_leaving && call.phase == CallPhase::InCall && live_target;
    let mic_problem = current && !call_device_change_pending(state, scope, true)
        && call.mic_problem.is_some();
    let output_problem = current && call_playback_readout(state, scope) == Some(CallPlaybackReadout::Unavailable);
    let leaving = controls.requests.leaving.filter(|(call, _)| *call == scope);
    let rejected = controls.requests.leave_rejected == Some(scope);
    let leave_label = leaving.map(|(_, since)| controls.requests.leave_status_label(scope, now, since));
    // A late InCall snapshot can still carry this same generation before
    // the private Leave settles. Keep its identity, not a live claim.
    let phase = if call_leaving {
        leave_label.unwrap_or_else(|| t!("Not confirmed"))
    } else if call.phase == CallPhase::InCall && !live_target {
        t!("Not confirmed")
    } else {
        scoped_phase_label(state, scope, call.phase)
    };
    let normal_scale = panel.scale;
    let cancel_setup = matches!(scope.target, CallTarget::Friend(_)) && friend_setup_pending(call.phase);
    let leave = if cancel_setup { t!("Cancel") } else { t!("Leave voice chat") };
    let revoke = t!("Mute and revoke microphone permission");
    if matches!(scope.target, CallTarget::Friend(_)) {
        let labels = [Some(phase), mic_problem.then(|| t!("Microphone unavailable")),
            output_problem.then(|| t!("Speakers unavailable"))];
        let status_lines = usize::from(rejected)
            + usize::from(leave_label == Some(t!("Not confirmed")));
        // Do not use panel.y here. Scrolling would otherwise continuously
        // resize the cards under a physical contact. Fit the whole safety
        // group to a stationary aperture, keeping all actual diagnostics.
        let (heading, s) = voice_pair_heading(ui, panel.width, panel.clip.height(), normal_scale,
            &name, (leave, leave_label), revoke, |s| {
                labels.iter().flatten().map(|text|
                    voice_wrapped_text(ui, text, w::font_medium(17.0 * s), panel.width, 8).size().y + 22.0 * s
                ).sum::<f32>() + status_lines as f32 * 39.0 * s
            });
        panel.scale = s;
        panel.stage_galley(ui, heading, SpPalette::HIGH_EMPHASIS);
    } else {
        panel.stage_text(ui, &name, true);
    }
    panel.stage_text(ui, phase, false);
    if mic_problem { panel.stage_text(ui, t!("Microphone unavailable"), false); }
    if output_problem { panel.stage_text(ui, t!("Speakers unavailable"), false); }
    // An ordinary group form no longer hides these rows. The actual launcher
    // keyboard, however, still owns both controller and pointer while visible.
    let keyboard = egui::LayerId::new(egui::Order::Foreground, Id::unique("bp-osk-overlay"));
    let keyboard_open = ui.ctx().memory(|memory| memory.areas().is_visible(&keyboard));
    let enabled = controls.session == Some(scope.session) && controls.pending.is_none()
        && controls.intent.is_none() && !keyboard_open && !ui.ctx().will_discard();
    let leave_id = leave_row_id(scope, controls.visit);
    // A receipt transition still fences every activation for the current
    // frame. Keep the current Leave position through waiting and that fence;
    // another visit or call generation cannot adopt it.
    let retain_current = enabled && controls.device_picker.is_none()
        && (leaving.is_some() || rejected || controls.block_panel);
    if panel.card_with_voice_reader(bp, ui, leave_id, leave, None, leave_label,
        true, enabled && leaving.is_none(), retain_current, Some((scope, VoiceReaderControl::Leave))) {
        controls.choose(Intent::Scoped(scope, VoiceOp::Leave));
    }
    if cancel_setup {
        let requested = ui.ctx().data_mut(|d| {
            let key = voice_id("friend-back-cancel");
            let requested = d.get_temp::<(u64, FriendBackCancel)>(key);
            d.remove::<(u64, FriendBackCancel)>(key);
            requested.filter(|(at, _)| *at == controls.frame).map(|(_, cancel)| cancel)
        });
        if let Some(cancel) = requested.filter(|_| enabled && leaving.is_none()
            && panel.gate.first_pass && !panel.touch_scroll && !bp.focus.by_pointer
            && bp.focus.current == Some(leave_id)) {
            let painted = panel.gate.next.rows.get(&leave_id.with((leave, leave_label))).map(|row| row.paint);
            if let Some(intent) = cancel.intent(state, controls.view, controls.visit, painted) {
                controls.choose(intent);
            }
        }
    }
    if rejected {
        panel.text(ui, t!("Voice request rejected. Check the current session and retry."), false);
    }
    if let Some(label) = leave_label {
        if !call_leaving { panel.text(ui, label, false); }
        if label == t!("Not confirmed") {
            panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        }
        // A dropped command has no global event to wake this window. Keep
        // checking its private result while the command is still queued.
        if label != t!("Not confirmed") || controls.requests.leave_receipt.as_ref()
            .is_some_and(|r| matches!(r.status_for(scope),
                Some(LeaveStatus::Queued | LeaveStatus::Processing | LeaveStatus::Rejected)))
        {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
    }
    // A visible explicit revoke dispatches immediately, even with a muted/error readback.
    if panel.card_with_voice_reader(bp, ui, voice_id((scope, "revoke")),
        revoke, None, None, true, enabled, false, Some((scope, VoiceReaderControl::Revoke))) {
        controls.choose(Intent::Scoped(scope, VoiceOp::SetMuted(true)));
    }
    panel.scale = normal_scale;
    if !current && !call_leaving {
        // Like QAM, show both friend and room's explicit local safety bits;
        // an absent route does not prove unmuted, audible or speaking.
        if call.muted { panel.stage_text(ui, t!("Muted"), false); }
        if call.deaf { panel.stage_text(ui, t!("Sound off"), false); }
    }
}

// State and Settings are separate actor events. A member activity sample
// must not turn into an audible/capture indication while that direction's
// exact call proof is missing, cleared or belongs to the previous room.
// Graph proof comes from the actor, never from opening or selecting a picker
// row. A known inventory contradiction retires an explicit direct endpoint;
// the system default is not itself an endpoint ID.
pub(super) fn activity_route_current(state: &State, scope: VoiceCallScope, input: bool) -> bool {
    let settings = &state.voice_settings;
    let readback = &settings.readback;
    if call_scope(state) != Some(scope) || readback.session != Some(scope.session)
        || state.voice.call.as_ref().is_none_or(|call| call.phase != CallPhase::InCall
            || if input { call.muted || microphone_fault(call) } else { call.speaker_problem.is_some() })
    {
        return false;
    }
    let device = readback.device(input);
    // The actor may retain the old route for rollback. A current in-flight
    // switch, even System default -> System default, is not proof that
    // this direction is active on the newly opened route.
    if call_device_change_pending(state, scope, input) || !direct_preference_present(state, scope, input) {
        return false;
    }
    let selected = if input { &settings.input } else { &settings.output };
    device.verified_route.as_ref().is_some_and(|(owner, id)| {
        *owner == scope && !id.is_empty()
            && selected.as_deref().is_none_or(|id_selected| id_selected == id.as_str())
            && (!input || readback.capture.is_some_and(|(call, revision)|
                call == scope && revision != 0))
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CallPlaybackReadout {
    Off, ZeroGain, Unavailable, Pending, Unverified, Ready,
}

impl CallPlaybackReadout {
    pub(super) fn label(self) -> String {
        match self {
            Self::Off => t!("Sound off").into(),
            Self::ZeroGain => format!("{}: 0%", t!("Voice volume")),
            Self::Unavailable => t!("Speakers unavailable").into(),
            Self::Pending => format!("{}: {}", t!("Speakers or headphones"), t!("Pending")),
            Self::Unverified => format!("{}: {}", t!("Speakers or headphones"), t!("Not confirmed")),
            Self::Ready => format!("{}: {}", t!("Speakers or headphones"), t!("On")),
        }
    }

    pub(super) fn compact_issue(self) -> Option<String> {
        // The group entry is a compact link, not an output settings page.
        matches!(self, Self::Off | Self::ZeroGain | Self::Unavailable).then(|| self.label())
    }
}

pub(super) fn call_playback_readout(state: &State, scope: VoiceCallScope) -> Option<CallPlaybackReadout> {
    use CallPlaybackReadout::*;
    let call = state.voice.call.as_ref()?;
    if super::super::steam_ui::voice_session(state) != Some(scope.session)
        || call_scope(state) != Some(scope) || call.phase != CallPhase::InCall
        || !target_allowed(state, scope.target) {
        return None;
    }
    Some(if call.deaf { Off }
        else if call_device_change_pending(state, scope, false) { Pending }
        else if call.speaker_problem.is_some() { Unavailable }
        // Volume/preferences can arrive independently from a retired login.
        // They cannot describe this call before the current session readback.
        else if state.voice_settings.readback.session != Some(scope.session) { Unverified }
        else if state.voice_settings.output_volume == 0.0 { ZeroGain }
        else if audible_gain(state.voice_settings.output_volume)
            && activity_route_current(state, scope, false) { Ready }
        else { Unverified })
}

// Playback status describes the current route; a failed device selection
// independently describes why the requested endpoint did not replace it.
fn output_change_failure(state: &State, scope: VoiceCallScope) -> Option<&'static str> {
    call_playback_readout(state, scope)?;
    let readback = &state.voice_settings.readback;
    if readback.session != Some(scope.session) || call_device_change_pending(state, scope, false) {
        return None;
    }
    let receipt = readback.output_device.receipt.as_ref()?;
    (receipt.ticket.session == scope.session && receipt.ticket.call == Some(scope)
        && matches!(&receipt.change, VoiceSettingsChange::Output(_))
        && receipt.outcome == VoiceSettingsOutcome::Unavailable)
        .then(|| t!("Device or stream unavailable. Kept the previous setting."))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MemberEditUnavailable {
    Stream, Playback(CallPlaybackReadout), Unverified,
}

impl MemberEditUnavailable {
    fn label(self) -> String {
        match self {
            Self::Stream => t!("Waiting for this participant’s audio stream.").into(),
            Self::Playback(playback) => playback.label(),
            Self::Unverified => t!("This voice setting is unavailable.").into(),
        }
    }
}

// A direct friend call only has the local account and that exact friend;
// lingering participants from a prior room cannot retain volume or speech here.
fn participant_belongs(scope: VoiceCallScope, steam_id: SteamId) -> bool {
    steam_id != 0 && match scope.target {
        CallTarget::Friend(peer) => steam_id == scope.session.account || steam_id == peer,
        CallTarget::Room { .. } => true,
    }
}

// Shared paint/dispatch eligibility. The actor still owns the member's exact
// stream, engine and one in-flight edit; UI can only require its current
// published output proof, never grant authority or infer it from a device list.
fn member_edit_route(state: &State, scope: VoiceCallScope, who: SteamId,
    revision: u64) -> Result<&str, MemberEditUnavailable> {
    use MemberEditUnavailable::*;
    let playback = call_playback_readout(state, scope).ok_or(Unverified)?;
    if !participant_belongs(scope, who) || who == scope.session.account || revision == 0 {
        return Err(Stream);
    }
    let call = state.voice.call.as_ref().ok_or(Unverified)?;
    let mut people = call.people.iter().filter(|p| p.steam_id == who);
    if !people.next().is_some_and(|p| p.stream_revision == revision) || people.next().is_some() {
        return Err(Stream);
    }
    if playback != CallPlaybackReadout::Ready {
        return Err(Playback(playback));
    }
    // Ready already proves same-call graph readback, no pending output
    // edit, positive master gain, and no speaker fault or deafen.
    state.voice_settings.readback.output_device.verified_route.as_ref()
        .filter(|(owner, id)| *owner == scope && !id.is_empty())
        .map(|(_, id)| id.as_str()).ok_or(Unverified)
}

// A room's call/stream and the independently confirmed roster must agree.
// A stale member may survive in raw call.people while a new room's output
// route is already verified; that route cannot confer a personal edit.
fn member_on_confirmed_roster(scope: VoiceCallScope, who: SteamId,
    room: Option<&model::ChatRoomChannel>) -> bool {
    match scope.target {
        CallTarget::Room { room: expected, .. } => {
            let account = model::account_id(who);
            account != 0 && room.is_some_and(|room|
                room.id == expected && room.voice_allowed && room.members_in_voice.contains(&account))
        }
        CallTarget::Friend(_) => true,
    }
}

fn member_edit_route_for_room<'a>(state: &'a State, scope: VoiceCallScope, who: SteamId,
    revision: u64, room: Option<&model::ChatRoomChannel>) -> Result<&'a str, MemberEditUnavailable> {
    if !member_on_confirmed_roster(scope, who, room) {
        return Err(MemberEditUnavailable::Unverified);
    }
    member_edit_route(state, scope, who, revision)
}

// The caller supplies only a current actor-corroborated room receipt.
// Re-check an old gain/mute gesture here as well as when it was painted.
fn member_intent_roster_current(state: &State, intent: &Intent,
    room: Option<&model::ChatRoomChannel>) -> bool {
    let Intent::Settings(press) = intent else { return true; };
    let (who, revision) = match &press.edit {
        SettingsEdit::Gain { target: GainTarget::Member(who, revision), .. } => (*who, *revision),
        SettingsEdit::PersonMute { who, stream_revision, .. } => (*who, *stream_revision),
        _ => return true,
    };
    press.baseline.call.is_some_and(|scope|
        member_edit_route_for_room(state, scope, who, revision, room).is_ok_and(|route|
            press.member_route.as_deref() == Some(route)))
}

fn audible_gain(gain: f32) -> bool { gain.is_finite() && gain > 0.0 }

fn voice_reader_label(state: &State, view: View, expected: VoiceCallScope,
    control: VoiceReaderControl) -> Option<String> {
    let (call, scope) = call_in_view(state, view)?;
    if scope != expected || crate::bigpicture::steam_ui::voice_session(state) != Some(scope.session) {
        return None;
    }
    let current_media = call.phase == CallPhase::InCall && target_allowed(state, scope.target);
    // Only fixed command/state labels, never a room, friend, device, raw
    // provider error, volume preference draft or other private content.
    let action = match control {
        VoiceReaderControl::Leave if matches!(scope.target, CallTarget::Friend(_))
            && friend_setup_pending(call.phase) => t!("Cancel"),
        VoiceReaderControl::Leave => t!("Leave voice chat"),
        VoiceReaderControl::Revoke => t!("Mute and revoke microphone permission"),
        VoiceReaderControl::AllowMicrophone if current_media
            && microphone_readiness(state, scope).and_then(MicrophoneReadiness::revision).is_some() =>
            t!("Allow microphone"),
        VoiceReaderControl::MicrophonePending if current_media && call_device_change_pending(state, scope, true) =>
            t!("Microphone"),
        VoiceReaderControl::Playback if current_media =>
            if call.deaf { t!("Turn sound back on") } else { t!("Deafen") },
        _ => return None,
    };
    let mut result = format!("{action}. {}.", scoped_phase_label(state, scope, call.phase));
    if current_media {
        if call.muted {
            result.push(' ');
            result.push_str(t!("Microphone off"));
            result.push('.');
        }
        if call_device_change_pending(state, scope, true) {
            result.push_str(&format!(" {}: {}.", t!("Microphone"), t!("Pending")));
        } else if microphone_fault(call) {
            result.push(' ');
            result.push_str(t!("Microphone unavailable"));
            result.push('.');
        } else if !call.muted && microphone_permission_current(state, scope) {
            result.push(' ');
            result.push_str(t!("Microphone allowed for this call"));
            result.push('.');
        } else if !call.muted {
            result.push_str(&format!(" {}: {}.", t!("Microphone"), t!("Not confirmed")));
        }
        if let Some(output) = call_playback_readout(state, scope) {
            result.push(' ');
            result.push_str(&output.label());
            result.push('.');
        }
        if matches!(control, VoiceReaderControl::Playback)
            && let Some(notice) = output_change_failure(state, scope)
        {
            result.push(' ');
            result.push_str(notice); // The localized sentence includes punctuation.
        }
    }
    Some(result)
}

// A retired room has only safety controls and its generic phase; a stale
// route must not reappear via the accessibility reader.
fn voice_reader_label_live(state: &State, view: View, scope: VoiceCallScope,
    control: VoiceReaderControl, room: Option<VoiceRoomTicket>) -> Option<String> {
    if matches!(scope.target, CallTarget::Room { .. }) && !call_target_live(state, scope, room) {
        let (call, current) = call_in_view(state, view)?;
        if current != scope || crate::bigpicture::steam_ui::voice_session(state) != Some(scope.session) { return None; }
        let action = match control {
            VoiceReaderControl::Leave => t!("Leave voice chat"),
            VoiceReaderControl::Revoke => t!("Mute and revoke microphone permission"),
            _ => return None,
        };
        let phase = if call.phase == CallPhase::InCall { t!("Not confirmed") } else { call_phase_label(call.phase) };
        return Some(format!("{action}. {phase}."));
    }
    voice_reader_label(state, view, scope, control)
}

// One unambiguous local participant and an actor-verified capture route. A VU
// sample, an open room or a recovered output is not microphone permission.
pub(super) fn self_speaking(state: &State, scope: VoiceCallScope, call: &Call) -> bool {
    let mut me = call.people.iter().filter(|p| p.steam_id == scope.session.account);
    let Some(local) = me.next() else { return false };
    call.phase == CallPhase::InCall && call_scope(state) == Some(scope) && !call.muted
        && local.talking && me.next().is_none() && speaking_input(state, scope, call, local)
}

fn ptt_speech_current(state: &State, scope: VoiceCallScope, person: &model::voice::Participant,
    held: impl FnOnce(&str, client::voice::ptt::PadCall, u64) -> bool) -> bool
{
    use client::voice::ptt::{PadCall, PadTarget};
    let settings = &state.voice_settings;
    if !settings.push_to_talk {
        // Settings may arrive before the corresponding new activity sample.
        return person.local_ptt_activity.is_none();
    }
    let Some(activity) = person.local_ptt_activity else { return false };
    if activity.call != scope || activity.key != settings.push_to_talk_key.as_str()
        || settings.readback.capture != Some((scope, activity.capture_revision))
        || !client::voice::ptt_config_valid(settings)
    {
        return false;
    }
    let target = match scope.target {
        CallTarget::Friend(friend) => PadTarget::Friend(friend),
        CallTarget::Room { group, room } => PadTarget::Room { group, room },
    };
    held(activity.key, PadCall { owner: scope.session.account, epoch: scope.session.epoch,
        generation: scope.generation, target }, activity.key_epoch)
}

fn speaking_input(state: &State, scope: VoiceCallScope, call: &Call, person: &model::voice::Participant) -> bool {
    // Friendship/room withdrawal can arrive before the voice State update.
    // A retained participant sample and capture route do not outlive that grant.
    microphone_permission_current(state, scope)
        && call.mic_problem.is_none() && audible_gain(state.voice_settings.input_volume)
        && activity_route_current(state, scope, true)
        && ptt_speech_current(state, scope, person, client::voice::ptt::activity_is_current)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ParticipantActivity { InCall, Muted, NoMic, Talking, Unverified, Reconnecting }

fn participant_activity(state: &State, scope: VoiceCallScope, call: &Call,
    person: &model::voice::Participant) -> ParticipantActivity {
    use ParticipantActivity::*;
    if call_scope(state) != Some(scope) || !participant_belongs(scope, person.steam_id) {
        return Unverified;
    }
    if call.phase == CallPhase::InCall && state.voice_settings.readback.session != Some(scope.session) {
        return Unverified;
    }
    if call.phase != CallPhase::InCall {
        return if call.phase == CallPhase::Reconnecting { Reconnecting } else { Unverified };
    }
    let own = person.steam_id == state.steam_id;
    // Listening and emitting audio are independent. Remote playback mute
    // is a local preference; it never becomes the remote microphone state.
    if if own { call.muted } else { person.muted } { Muted }
    else if (own && microphone_fault(call)) || (!own && person.no_mic) { NoMic }
    else if person.talking
        && if own { speaking_input(state, scope, call, person) }
        else { person.stream_revision != 0 && !call.deaf && call.speaker_problem.is_none()
            && !state.voice_settings.muted_for_me(person.steam_id)
            && audible_gain(state.voice_settings.output_volume)
            && audible_gain(state.voice_settings.volume_of(person.steam_id))
            && activity_route_current(state, scope, false) } { Talking }
    else { InCall }
}

pub(super) fn participant_label(state: &State, scope: VoiceCallScope, call: &Call,
    person: &model::voice::Participant) -> &'static str {
    match participant_activity(state, scope, call, person) {
        ParticipantActivity::InCall => t!("In voice chat"),
        ParticipantActivity::Muted => t!("Muted"),
        ParticipantActivity::NoMic => t!("Microphone unavailable"),
        ParticipantActivity::Talking => t!("Talking"),
        ParticipantActivity::Unverified => t!("Not confirmed"),
        ParticipantActivity::Reconnecting => call_phase_label(CallPhase::Reconnecting),
    }
}

// QAM and the full group page must use the same single-line room identity,
// physical route receipts and speaking predicate. No second voice session.
pub(in crate::bigpicture) fn qam_party_name(state: &State, group: u64, room: u64) -> Option<String> {
    let channel = super::group_voice::current_room(state, group, room)?;
    let name = super::group_voice::room_display_name(channel);
    Some(match super::group_voice::current_group_display_name(state, group) {
        Some(group) => format!("{group} · {name}"),
        None => name,
    })
}

pub(in crate::bigpicture) fn qam_party_media(state: &State, scope: VoiceCallScope)
    -> Option<(String, Option<String>, Option<&'static str>)>
{
    // The playback portion is shared by direct calls and parties. Only a
    // party projects the separate participant/speaking readout.
    let output = call_playback_readout(state, scope)?.label();
    let output_notice = output_change_failure(state, scope);
    let call = state.voice.call.as_ref()?;
    if !matches!(scope.target, CallTarget::Room { .. }) || !call.people.iter().any(|p| p.talking) {
        return Some((output, None, output_notice));
    }
    let mut unique = std::collections::HashSet::new();
    let mut ambiguous = std::collections::HashSet::new();
    for p in &call.people {
        if !unique.insert(p.steam_id) { ambiguous.insert(p.steam_id); }
    }
    let observed_room = match scope.target {
        CallTarget::Room { group, room } => super::group_voice::current_room(state, group, room),
        CallTarget::Friend(_) => None,
    };
    let mut speakers = call.people.iter().filter(|p| p.talking && p.steam_id != 0
        && !ambiguous.contains(&p.steam_id)
        && room_participant_current(scope, p, observed_room)
        && participant_activity(state, scope, call, p) == ParticipantActivity::Talking);
    let speaking = speakers.next().map(|first| {
        let name = if first.steam_id == state.steam_id { t!("You").to_owned() }
            else { super::group_voice::voice_identity(&state.persona(first.steam_id).display_name()) };
        let extra = speakers.count();
        let mut label = t!("Talking").to_owned();
        if !name.is_empty() { label.push_str(": "); label.push_str(&name); }
        if extra > 0 { label.push_str(&format!(" (+{extra})")); }
        label
    });
    Some((output, speaking, output_notice))
}

pub(super) fn participant_sound_status(state: &State, call: &Call,
    person: &model::voice::Participant) -> Option<&'static str> {
    let sound_off = if person.steam_id == state.steam_id { call.deaf } else { person.deaf };
    (call.phase == CallPhase::InCall && sound_off).then(|| t!("Sound off"))
}

// The group roster and the call's media participants arrive separately.
fn room_participant_current(scope: VoiceCallScope, person: &model::voice::Participant,
    room: Option<&model::ChatRoomChannel>) -> bool
{
    if let CallTarget::Room { room: expected, .. } = scope.target
        && person.steam_id != scope.session.account
    {
        let account = model::account_id(person.steam_id);
        return account != 0 && room.is_some_and(|room| room.id == expected
            && room.members_in_voice.contains(&account));
    }
    true
}

// The group roster and the call's media participants arrive separately.
// Keep navigation identity but withhold activity from a removed or not-yet
// corroborated remote member; a verified local capture and direct-call
// participants don't depend on the group's membership publication.
pub(super) fn visible_participant_status(state: &State, scope: VoiceCallScope, call: &Call,
    person: &model::voice::Participant, room: Option<&model::ChatRoomChannel>)
    -> (&'static str, Option<&'static str>)
{
    if call.phase != CallPhase::InCall {
        return (call_phase_label(call.phase), None);
    }
    if !room_participant_current(scope, person, room) {
        return (t!("Not confirmed"), None);
    }
    (participant_label(state, scope, call, person), participant_sound_status(state, call, person))
}

fn member_receipt_matches(change: &VoiceSettingsChange, who: SteamId, revision: u64) -> bool {
    revision != 0 && match change {
        VoiceSettingsChange::PersonGain { who: member, stream_revision, .. }
        | VoiceSettingsChange::PersonMute { who: member, stream_revision, .. } =>
            *member == who && *stream_revision == revision,
        _ => false,
    }
}

fn settings_outcome_label(outcome: &VoiceSettingsOutcome) -> Option<&'static str> {
    match outcome {
        VoiceSettingsOutcome::Unavailable => Some(t!("Device or stream unavailable. Kept the previous setting.")),
        VoiceSettingsOutcome::Stale => Some(t!("Voice settings changed. Review and try again.")),
        VoiceSettingsOutcome::Invalid => Some(t!("This voice setting is unavailable.")),
        VoiceSettingsOutcome::Preference => Some(t!("Selected for the next voice connection.")),
        VoiceSettingsOutcome::SelectedForCapture => None,
        VoiceSettingsOutcome::Applied => None,
    }
}

fn member_controls_id(scope: VoiceCallScope, visit: u64, who: SteamId) -> Id {
    // Navigation identity is the actual member within the current call visit.
    // Stream incarnation remains part of SettingsPress and the precise roster
    // witness, so reacquiring a stream does not acquire a stale edit.
    voice_id((scope, visit, who, "member-controls"))
}


#[derive(Clone, Copy)]
struct GroupMemberFocus {
    scope: VoiceCallScope,
    visit: u64,
    frame: u64,
    who: SteamId,
    control: Id,
    origin: Id,
    required: Rect,
    clip: Rect,
}

impl GroupMemberFocus {
    fn current(self, scope: VoiceCallScope, visit: u64, frame: u64) -> bool {
        self.scope == scope && self.visit == visit
            && (self.frame == frame || self.frame.checked_add(1) == Some(frame))
    }

    fn back(self, group: u64, owner: VoiceSessionScope, visit: u64, frame: u64,
        focused: Option<Id>) -> Option<Id> {
        (self.current(self.scope, visit, frame)
            && self.scope.session == owner
            && matches!(self.scope.target, CallTarget::Room { group: g, .. } if g == group)
            && self.control != self.origin
            && focused == Some(self.control)).then_some(self.origin)
    }

    // Only the retired focus of this exact live call/visit may return.
    // A duplicate member is as ambiguous as a removed member. Do not let
    // the old controller edge fall onto a surviving neighbour.
    fn retired_destination(self, state: &State, scope: VoiceCallScope, visit: u64,
        frame: u64, focused: Option<Id>) -> Option<Id> {
        if !self.current(scope, visit, frame) || call_scope(state) != Some(scope)
            || !matches!(scope.target, CallTarget::Room { .. })
            || !matches!(focused, Some(id) if id == self.control || id == self.origin)
        { return None; }
        let call = state.voice.call.as_ref()?;
        let present = target_allowed(state, scope.target)
            && super::group_voice::ordered_party_people(&call.people, state.steam_id)
                .iter().any(|person| person.steam_id == self.who);
        (!present).then(|| leave_row_id(scope, visit))
    }
}

fn group_member_origin(scope: VoiceCallScope, visit: u64, who: SteamId) -> Id {
    member_controls_id(scope, visit, who).with("readout")
}

fn render_microphone_details(bp: &mut BigPicture, ui: &mut Ui, state: &State, panel: &mut Panel,
    controls: &mut Controls, call: &Call, scope: VoiceCallScope, enabled: bool) {
    let switching = call_device_change_pending(state, scope, true);
    if let Some(readiness) = microphone_readiness(state, scope) {
        let revision = readiness.revision();
        let mic_id = microphone_row_id(scope, revision);
        let fault = (!switching && microphone_fault(call)).then(|| t!("Microphone unavailable"));
        let value = if switching { Some(t!("Pending")) } else { revision.map(|_| t!("Allow microphone")) };
        let reader = if switching { VoiceReaderControl::MicrophonePending } else { VoiceReaderControl::AllowMicrophone };
        if panel.card_with_voice_reader(bp, ui, mic_id, t!("Microphone off"), fault, value, false,
            enabled && controls.requests.ptt_ready() && !controls.ptt_transition && revision.is_some(),
            controls.session == Some(scope.session) && controls.device_picker.is_none(), Some((scope, reader)))
            && let Some(revision) = revision
        {
            controls.activate(bp, state, mic_id, Confirm::Microphone(scope, revision));
        }
        if bp.focus.current == Some(mic_id) && ui.is_visible() && let Some(place) = controls.feedback_place() {
            let key = microphone_focus_key(ui.ctx());
            ui.ctx().data_mut(|d| d.insert_temp(key, (place, scope, controls.room_lease, mic_id)));
        }
        if !switching && let Some(notice) = readiness.notice() {
            panel.text(ui, notice, false);
        }
    } else if switching {
        panel.text(ui, t!("Pending"), false);
    } else if call.muted {
        panel.text(ui, t!("Microphone off"), false);
    } else if microphone_fault(call) {
        // State, provider faults and Settings can reach the page in
        // different passes. Never present an old grant as current.
        panel.text(ui, t!("Microphone unavailable"), false);
    } else if microphone_permission_current(state, scope) {
        // A grant is not an open microphone (e.g. PTT released). Keep the
        // permission wording but distinguish missing current physical route.
        panel.text(ui, t!("Microphone allowed for this call"), false);
        if !activity_route_current(state, scope, true) {
            panel.text(ui, t!("Selected, not yet verified"), false);
        }
    } else {
        // Do not claim the previous room's permission (revoke remains above).
        panel.text(ui, t!("Selected, not yet verified"), false);
    }
}

fn render_call_details(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, panel: &mut Panel,
    controls: &mut Controls, call: &Call, scope: VoiceCallScope) {
    let state = &f.app.state;
    // A queued Leave is not a connected or muted readback. The exact
    // remaining safety rows are above; stale positive media must not reappear.
    if controls.requests.call_leaving(scope) { return; }
    // Keep the scoped leave/revoke above, but do not present old participant
    // activity or allow ordinary controls after the roster authority is lost.
    if !call_target_live(state, scope, panel.gate.next.surface.room_lease) {
        panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        return;
    }
    let live = call.phase == CallPhase::InCall;
    let enabled = controls.session == Some(scope.session) && controls.pending.is_none()
        && controls.intent.is_none() && controls.requests.ordinary_ready();
    if live {
        render_microphone_details(bp, ui, state, panel, controls, call, scope, enabled);
    }
    if let Some(pending) = controls.requests.ptt {
        panel.text(ui, request_label(f.now, pending.since), false);
    }
    if live {
        let output = call_playback_readout(state, scope).map(CallPlaybackReadout::label);
        let action = if call.deaf { t!("Turn sound back on") } else { t!("Deafen") };
        // Measured card, not a fixed-width side label. A long translation
        // gets a separate row and the next participant/volume hit starts
        // after the entire sound card, even at a narrow 1.5x aperture.
        let pending = controls.requests.deaf_pending(scope).map(|request| request_label(f.now, request.since));
        if pending.is_some_and(|label| label != t!("Not confirmed")) {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
        if panel.card_with_voice_reader(bp, ui, voice_id((scope, "deaf")), action, pending, output.as_deref(),
            false, enabled && pending.is_none(), enabled && pending.is_some(),
            Some((scope, VoiceReaderControl::Playback))) {
            controls.choose(Intent::Scoped(scope, VoiceOp::SetDeaf(!call.deaf)));
        }
        if controls.requests.deaf_not_queued == Some(scope) {
            panel.stage_text(ui, t!("Request not queued"), false);
        }
        if let Some(notice) = output_change_failure(state, scope) {
            // No focus item or hitbox; the existing sound card stays in place.
            panel.stage_text(ui, notice, false);
        }
    }
    if !matches!(call.phase, CallPhase::InCall | CallPhase::Reconnecting) { return; }
    if (live || matches!(scope.target, CallTarget::Room { .. }))
        && state.voice_settings.readback.session != Some(scope.session) {
        // A lagging old Settings snapshot must not accompany a new call's
        // participant records with a current activity or a member operation.
        panel.stage_text(ui, t!("Voice session is not ready. Please reconnect."), false);
        return;
    }
    panel.text(ui, t!("People in voice chat"), true);
    let request = ui.ctx().data(|d| d.get_temp::<(View, u64, VoiceSettingsTicket)>(voice_id("settings-request")));
    let member_receipt = request.filter(|(view, visit, ticket)|
        *view == controls.view && *visit == controls.visit
            && ticket.session == scope.session && ticket.call == Some(scope))
        .and_then(|(_, _, ticket)| state.voice_settings.readback.receipt.as_ref()
            .filter(|receipt| receipt.ticket == ticket));
    let is_group = matches!(controls.view, View::Group(_));
    let room = panel.gate.next.surface.room_lease
        .and_then(|ticket| confirmed_room_roster(state, &f.app.client, ticket))
        .map(|(room, _)| room);
    // Use the same stable member order as QAM. Per-member actions below are
    // still keyed by the exact call/visit and stream witness, not by this order.
    let participants: Vec<_> = if is_group {
        super::group_voice::ordered_party_people(&call.people, state.steam_id)
    } else {
        // Direct calls retain their existing order and duplicate guard.
        let mut seen = std::collections::HashSet::new();
        let mut ambiguous = std::collections::HashSet::new();
        for person in &call.people {
            if !seen.insert(person.steam_id) { ambiguous.insert(person.steam_id); }
        }
        call.people.iter().filter(|p| participant_belongs(scope, p.steam_id) && !ambiguous.contains(&p.steam_id)).collect()
    };
    let mut labels: Vec<_> = participants.iter().map(|person| {
        let id = person.steam_id;
        let name = if id == state.steam_id { t!("You").to_string() } else { state.persona(id).display_name() };
        let label = if is_group { super::group_voice::voice_identity(&name) } else { name };
        (id, label)
    }).collect();
    if is_group {
        super::group_voice::member_labels(&mut labels);
    }
    let baseline = SettingsBaseline::observed(state);
    // When a selected row disappears, never leave the same A edge on a
    // neighbor's writable operation. A surviving summary is navigation only.
    let back = is_group.then(|| ui.ctx().data_mut(|d| {
        let key = voice_id("group-member-back");
        let (at, bookmark) = d.get_temp::<(u64, GroupMemberFocus)>(key)?;
        d.remove::<(u64, GroupMemberFocus)>(key);
        (at == controls.frame && bookmark.current(scope, controls.visit, controls.frame)
            && bp.focus.current == Some(bookmark.origin)).then_some(bookmark)
    })).flatten();
    // The host begins focus after the B callback and resets moved. Reapply
    // after the current roster verifies the same member, not the old index.
    if let Some(back) = back
        && baseline.is_some() && controls.enabled && !panel.input_blocked
        && labels.iter().any(|(id, _)| *id == back.who)
    {
        restore_dismissed_origin(bp, back.origin);
    }
    for (person, (id, name)) in participants.into_iter().zip(labels) {
        let own = id == state.steam_id;
        let (status, sound) = visible_participant_status(state, scope, call, person, room);
        let member = (is_group && !own).then_some((scope, controls.visit, id));
        let key = member_controls_id(scope, controls.visit, id);
        let summary = member.map_or_else(|| voice_id((scope, id, "participant-readout")),
            |(scope, visit, who)| group_member_origin(scope, visit, who));
        let summary_top = panel.y;
        let opened = panel.card(bp, ui, summary, &name, Some(status), sound, false,
            member.is_some() && baseline.is_some() && controls.enabled && !panel.input_blocked);
        // Summary focus needs the same retirement bookmark as a member
        // operation, but ordinary Back from a summary still leaves the page.
        if member.is_some() && baseline.is_some() && controls.enabled && !panel.input_blocked
            && bp.focus.current == Some(summary) && !bp.focus.by_pointer && ui.is_visible()
        {
            panel.group_member_focus = Some(GroupMemberFocus { scope, visit: controls.visit,
                frame: controls.frame, who: id, control: summary, origin: summary,
                required: Rect::from_min_max(pos2(panel.left, summary_top),
                    pos2(panel.left + panel.width, panel.y)), clip: panel.clip });
        }
        if own { continue; }
        let stream_revision = person.stream_revision;
        // The roster is still the current call during reconnect. Keep its
        // known preferences and passive focus identity, not a writable stream.
        if baseline.is_none() {
            panel.text(ui, t!("This voice setting is unavailable."), false);
            continue;
        }
        let roster_current = member_on_confirmed_roster(scope, id, room);
        let availability = member_edit_route_for_room(state, scope, id, stream_revision, room);
        let member_route = availability.as_ref().ok().copied();
        let ready = live && enabled && member_route.is_some();
        if opened {
            bp.focus.redirect_direction(key.with("volume").with("down"));
        }
        let target = GainTarget::Member(id, stream_revision);
        if let Some(press) = panel.gain_slider(bp, ui, key.with("volume"), &name, target.original(state),
            ready, baseline, target, member_route, member) {
            controls.choose(Intent::Settings(press));
        }
        if live && roster_current && state.voice_settings.readback.member_gain_not_saved(scope, id, stream_revision) {
            panel.stage_text(ui, t!("Applied this session; not saved."), false);
        }
        let muted = state.voice_settings.muted_for_me(id);
        let press = baseline.map(|baseline| baseline.press(SettingsEdit::PersonMute {
            who: id, stream_revision, original: muted, desired: !muted,
        }).with_member_route(member_route));
        if let Some(press) = panel.member_settings_card(bp, ui, key.with("mute"), &name,
            if muted { t!("Unmute for me") } else { t!("Mute for me") },
            muted.then(|| t!("Muted")), ready, press, member) {
            controls.choose(Intent::Settings(press));
        }
        if let Err(reason) = availability {
            panel.stage_text(ui, &reason.label(), false);
        }
        if live && roster_current && let Some(receipt) = member_receipt
            && member_receipt_matches(&receipt.change, id, stream_revision)
            && let Some(label) = settings_outcome_label(&receipt.outcome) {
            panel.stage_text(ui, label, false);
        }
    }
}

fn sane_volume(value: f32) -> f32 { if value.is_finite() { value.clamp(0.0, 4.0) } else { 1.0 } }
fn step_volume(value: f32, direction: f32) -> f32 {
    (sane_volume(value) + direction * 0.1).clamp(0.0, 4.0)
}

// System default and the real, deduplicated current provider list only.
// A disconnected selection remains readable but is never a writable option.
fn devices(entries: &[AudioDevice]) -> Vec<(Option<String>, String)> {
    device_options(entries, t!("System default"), t!("Audio device"), t!("Current selection unavailable"))
}

fn device_options(entries: &[AudioDevice], default: &str, unnamed: &str, unavailable: &str)
    -> Vec<(Option<String>, String)>
{
    use std::collections::{HashMap, HashSet};

    let mut out = vec![(None, default.to_owned())];
    let mut counts = HashMap::new();
    for entry in entries { *counts.entry(&entry.id).or_insert(0usize) += 1; }
    // Keep the existing ambiguity rule, not first-row wins. Normalize the
    // visible name before grouping: blank/whitespace-only names share the
    // localized fallback, including a real device with that literal name.
    let normalize = |name: &str| name.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut unique: Vec<_> = entries.iter().filter(|entry| !entry.id.is_empty()
        && counts.get(&entry.id) == Some(&1))
        .map(|entry| {
            let name = normalize(&entry.name);
            let label = if name.is_empty() { normalize(unnamed) } else { name };
            (entry, label)
        }).collect();
    // IDs determine stable order among identical display names only. They
    // are never used in display text, and provider ordering is irrelevant.
    unique.sort_by(|(a, a_label), (b, b_label)| (a_label, &a.id).cmp(&(b_label, &b.id)));

    // Reserve all real, normalized names before assigning any ordinal.
    // A second "Mic" must not take the literal third device "Mic (1)".
    // Also reserve the real default and unavailable readback sentinels.
    let reserved: HashSet<&str> = unique.iter().map(|(_, label)| label.as_str()).collect();
    let mut used = HashSet::from([normalize(default), normalize(unavailable)]);
    let mut start = 0;
    while start < unique.len() {
        let label = &unique[start].1;
        let end = start + unique[start..].iter().take_while(|(_, name)| name == label).count();
        let mut ordinal = 1usize;
        for (entry, name) in &unique[start..end] {
            let display = if end - start == 1 && used.insert(name.clone()) {
                name.clone()
            } else {
                loop {
                    let candidate = format!("{name} ({ordinal})");
                    ordinal += 1;
                    if !reserved.contains(candidate.as_str()) && used.insert(candidate.clone()) {
                        break candidate;
                    }
                }
            };
            out.push((Some(entry.id.clone()), display));
        }
        start = end;
    }
    out
}

fn device_label<'a>(options: &'a [(Option<String>, String)], selected: &Option<String>) -> &'a str {
    options.iter().find(|(id, _)| id == selected).map_or(t!("Current selection unavailable"), |(_, name)| name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DeviceRouteStatus<'a> {
    Pending(&'a str),
    SelectedUnverified,
    Confirmed(&'a str),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DeviceRouteFeedback<'a> {
    status: DeviceRouteStatus<'a>,
    selection: &'a str,
    selection_available: bool,
    problem: bool,
    receipt: Option<VoiceSettingsOutcome>,
}

// This is a pure view of provider readback. A saved preference (even Applied
// or Preference) is never an open stream; only the provider's current scoped
// route may confirm it. Keep the independent fault and selection visible.
fn device_route_feedback<'a>(state: &State, session: VoiceSessionScope, input: bool,
    options: &'a [(Option<String>, String)]) -> DeviceRouteFeedback<'a> {
    let settings = &state.voice_settings;
    let readback = settings.readback.device(input);
    let call = call_scope(state).filter(|scope| scope.session == session && scope.generation != 0);
    let current_call = state.voice.call.as_ref().filter(|_| call.is_some());
    let scoped = session_scope(state) == Some(session)
        && settings.readback.session == Some(session)
        && (call_slot_empty(state) || call.is_some());
    let ticket_current = |ticket: VoiceSettingsTicket| scoped
        && ticket.session == session && ticket.call == call;
    let selected = if input { &settings.input } else { &settings.output };
    let selection = if scoped { device_label(options, selected) } else { t!("Not confirmed") };
    let selection_available = scoped && settings.readback.inventory_revision.is_some()
        && options.iter().any(|(id, _)| id.is_some())
        && options.iter().any(|(id, _)| id == selected);
    let problem = current_call.is_some_and(|c|
        if input { c.mic_problem.is_some() } else { c.speaker_problem.is_some() });
    let pending = readback.pending.as_ref().filter(|(ticket, _)| ticket_current(*ticket));
    let verified_name = readback.verified_route.as_ref()
        .filter(|(scope, id)| scoped && Some(*scope) == call && !id.is_empty()
            && selection_available && !problem
            && current_call.is_some_and(|c| c.phase == CallPhase::InCall
                && (!input || (!c.muted && settings.readback.capture.is_some_and(|(s, revision)|
                    s == *scope && revision != 0))))
            && selected.as_ref().is_none_or(|selected| selected == id))
        .and_then(|(_, id)| options.iter().find_map(|(key, label)|
            (key.as_deref() == Some(id.as_str())).then_some(label.as_str())));
    let status = if let Some((_, target)) = pending {
        DeviceRouteStatus::Pending(device_label(options, target))
    } else if let Some(name) = verified_name {
        DeviceRouteStatus::Confirmed(name)
    } else {
        DeviceRouteStatus::SelectedUnverified
    };
    let receipt = pending.is_none().then(|| readback.receipt.as_ref()
        .filter(|r| ticket_current(r.ticket)
            && matches!((&r.change, input),
                (VoiceSettingsChange::Input(_), true) | (VoiceSettingsChange::Output(_), false)))
        .map(|r| r.outcome)).flatten();
    DeviceRouteFeedback { status, selection, selection_available, problem, receipt }
}

// Persistence feedback is independent of a verified live route, the
// pending device request and the current settings-operation receipt.
fn persistence_label(state: &State, session: VoiceSessionScope, field: VoicePersistField) -> Option<&'static str> {
    let rb = &state.voice_settings.readback;
    if session_scope(state) != Some(session) || rb.session != Some(session)
        || (!call_slot_empty(state) && call_scope(state).is_none())
        || !rb.persistence.failed(session, rb.revision, field) { return None; }
    // Selection of a microphone does not certify an open capture stream.
    Some(match field {
        VoicePersistField::Input | VoicePersistField::Output => t!("Selected for this session; not saved."),
        VoicePersistField::InputGain | VoicePersistField::OutputGain => t!("Applied this session; not saved."),
    })
}

fn endpoint_scope(state: &State, view: View) -> Option<VoiceCallScope> {
    call_in_view(state, view).map(|(_, scope)| scope)
        .filter(|scope| target_allowed(state, scope.target))
}

#[cfg(test)]
fn direct_endpoint_scope(state: &State, view: View) -> Option<VoiceCallScope> {
    endpoint_scope(state, view).filter(|scope| matches!(scope.target, CallTarget::Friend(_)))
}

fn device_row_id(session: VoiceSessionScope, live: Option<VoiceCallScope>, visit: u64, input: bool) -> Id {
    if let Some(scope) = live {
        voice_id((scope, visit, "call-device", input))
    } else {
        voice_id((session, visit, "idle-device", input))
    }
}

fn direct_device_retry(feedback: &DeviceRouteFeedback<'_>, choices: bool) -> bool {
    choices && !matches!(feedback.status, DeviceRouteStatus::Pending(_))
        && (feedback.problem || feedback.receipt == Some(VoiceSettingsOutcome::Unavailable))
}

fn device_row(bp: &mut BigPicture, ui: &mut Ui, panel: &mut Panel, controls: &mut Controls,
    state: &State, input: bool, list: &[AudioDevice], enabled: bool) {
    let Some(session) = controls.session else { return };
    let options = devices(list);
    let feedback = device_route_feedback(state, session, input, &options);
    let title = if input { t!("Microphone") } else { t!("Speakers or headphones") };
    let detail = match feedback.status {
        DeviceRouteStatus::Pending(target) => format!("{}: {target}", t!("Pending")),
        DeviceRouteStatus::Confirmed(name) => format!("{}: {name}", t!("Confirmed device")),
        DeviceRouteStatus::SelectedUnverified => t!("Selected, not yet verified").to_owned(),
    };
    let live = endpoint_scope(state, controls.view);
    let origin = device_row_id(session, live, controls.visit, input);
    let row_enabled = enabled && !matches!(feedback.status, DeviceRouteStatus::Pending(_))
        && !list.is_empty();
    // Retry opens the existing scoped selector. Even reselecting the same
    // preference is a new explicit operation, not a replay of the old request.
    let detail = if live.is_some() && direct_device_retry(&feedback, row_enabled) {
        format!("{}: {detail}", t!("Try again"))
    } else { detail };
    // Keep only the current selector's focus through a loss/pending pass;
    // its disabled paint never provides an activation witness.
    if panel.card_with_readout_focus(bp, ui, origin, title, Some(&detail), Some(feedback.selection),
        false, row_enabled, true) {
        controls.open_devices(ui, state, input, origin);
    }
    if feedback.problem {
        panel.text(ui, if input { t!("Microphone unavailable") } else { t!("Speakers unavailable") }, false);
    }
    if !feedback.selection_available && feedback.selection != t!("Current selection unavailable") {
        panel.text(ui, t!("Current selection unavailable"), false);
    }
    let label = match feedback.receipt {
        Some(VoiceSettingsOutcome::Unavailable) => Some(t!("Device or stream unavailable. Kept the previous setting.")),
        Some(VoiceSettingsOutcome::Stale) => Some(t!("Voice settings changed. Review and try again.")),
        Some(VoiceSettingsOutcome::Invalid) => Some(t!("This voice setting is unavailable.")),
        // A Preference receipt remains a selection, not a promise about the
        // next call. A later exact stream proof supersedes that old wording.
        Some(VoiceSettingsOutcome::Preference | VoiceSettingsOutcome::Applied | VoiceSettingsOutcome::SelectedForCapture) | None => None,
    };
    if let Some(label) = label { panel.text(ui, label, false); }
    let field = if input { VoicePersistField::Input } else { VoicePersistField::Output };
    if let Some(label) = persistence_label(state, session, field) {
        panel.stage_text(ui, label, false);
    }
}

fn device_option(panel: &mut Panel, bp: &mut BigPicture, ui: &Ui, rect: Rect, clip: Rect, id: Id,
    text: &str, selected: bool, scale: f32) -> bool {
    let hit = bp.focus.item(ui, id, rect, clip, Place::Page);
    let p = ui.painter_at(rect.intersect(clip));
    let color = if hit.focused {
        bp.focus.hide_ring();
        p.rect_filled(rect, 0.0, SpPalette::FOCUS_BG);
        egui::Color32::from_rgb(14, 20, 27)
    } else {
        p.rect_filled(rect, 0.0, SpPalette::GREYNEUTRAL_5);
        SpPalette::GREYNEUTRAL_11
    };
    let pad = (14.0 * scale).min(rect.width() * 0.18);
    let font = w::font_medium(16.0 * scale);
    let text_width = (rect.width() - (if selected { 3.5 } else { 2.0 }) * pad).max(1.0);
    let line_height = p.layout_no_wrap("Mg".into(), font.clone(), color).size().y.max(1.0);
    let rows = ((rect.height() - 4.0) / line_height).floor().clamp(1.0, 3.0) as usize;
    let galley = voice_wrapped_text(ui, text, font.clone(), text_width, rows);
    p.galley(pos2(rect.left() + pad, rect.center().y - galley.size().y * 0.5), galley, color);
    if selected {
        paint::line(&p, rect.right_center() - vec2(pad, 0.0), egui::Align2::RIGHT_CENTER,
            "✓", font, color, pad.max(1.0));
    }
    panel.guard_hit(bp, ui, id.with((text, selected)), VoicePaint { rect, clip, review: None }, hit, None).is_some()
}

#[derive(Clone, Copy, Debug)]
struct DevicePickerLayout {
    step: f32,
    gap: f32,
    width: f32,
    per_page: usize,
    compact_nav: bool,
}

impl DevicePickerLayout {
    fn new(clip: Rect, scale: f32, count: usize) -> Option<Self> {
        let min = paint::MIN_HIT_TARGET_PX;
        if !clip.is_finite() || !scale.is_finite() || scale <= 0.0
            || clip.width() < min || clip.height() < 2.0 * min || count == 0 {
            return None;
        }
        // Interior pages need a previous target, an endpoint, a next target
        // and Cancel, not just a single endpoint. Only combine the navigation
        // row when the full vertical shape cannot fit at minimum hit size.
        let vertical_min = count.min(3) + 1;
        let width = (420.0 * scale).min(clip.width() * 0.94).max(min);
        let compact_nav = count > 1 && clip.height() < min * vertical_min as f32;
        if compact_nav && width < 2.0 * min { return None; }
        let required = if compact_nav { 3 } else { vertical_min };
        if clip.height() < min * required as f32 { return None; }
        // Keep a pixel of centering slack whenever possible. Strict
        // fully-visible witnesses must not lose edge rows to float rounding.
        let budget = (clip.height() - 1.0).max(min * required as f32);
        let gap = (2.0 * scale).min((budget - min * required as f32).max(0.0));
        let step = (48.0 * scale).max(min).min((budget - gap) / required as f32);
        let rows = (((budget - gap) / step).floor() as usize).max(required);
        let reserve = if compact_nav { 2 } else { 3 };
        let per_page = if count + 1 <= rows {
            count.min(8)
        } else {
            rows.saturating_sub(reserve).clamp(1, 8)
        };
        Some(Self { step, gap, width, per_page, compact_nav })
    }

    fn height(self, items: usize, previous: bool, next: bool) -> f32 {
        let nav = if self.compact_nav { (previous || next) as usize }
            else { previous as usize + next as usize };
        self.step * (items + nav + 1) as f32 + self.gap
    }
}

fn draw_device_picker(bp: &mut BigPicture, ui: &Ui, frame: &Frame, controls: &mut Controls, panel: &mut Panel) {
    let scale = panel.scale;
    let Some(mut picker) = controls.device_picker else { return };
    let state = &frame.app.state;
    let current_room = current_call_room_ticket(state, &frame.app.client);
    if panel.gate.next.surface.room_lease != current_room
        || !call_settings_live(state, controls.view, current_room) { return; }
    if let Some((base, original, capture)) = picker.gate {
        if !picker.can_apply(controls.frame, state) { return; }
        let levels = [VoiceGateLevel::Off, VoiceGateLevel::Low, VoiceGateLevel::Medium, VoiceGateLevel::High];
        let labels = levels.map(gate_label);
        let selected = levels.iter().position(|level| *level == original).unwrap_or(0);
        let outcome = sp_dropdown_overlay_owned(ui, &mut bp.focus, frame.view.intersect(ui.clip_rect()),
            processing_label(false), &labels, selected, scale, picker.id("gate-popup"), picker.origin, false);
        if matches!(outcome, SpDropdownOutcome::Open) { return; }
        controls.device_picker = None;
        ui.ctx().data_mut(|d| d.insert_temp(voice_id("device-picker-dismissed"), controls.frame));
        if let SpDropdownOutcome::Selected(index) = outcome
            && let Some(&desired) = levels.get(index).filter(|&&v| v != original) {
            controls.intent = Some(Intent::Settings(base.press(SettingsEdit::NoiseGate { original, desired, capture })));
        }
        return_to_row(bp, picker.origin);
        ui.ctx().request_repaint();
        return;
    }
    let Some((inputs, outputs)) = state.voice_devices.as_ref() else { return };
    let options = devices(if picker.input { inputs } else { outputs });
    let current = if picker.input { &state.voice_settings.input } else { &state.voice_settings.output };
    let clip = frame.view.intersect(ui.clip_rect());
    if !clip.is_positive() { return; }
    let Some(layout) = DevicePickerLayout::new(clip, scale, options.len()) else {
        // An impossibly short aperture must not trap the user or admit a
        // clipped endpoint. Return to the real selector; it can be reopened
        // after geometry changes. The existing physical Back still works.
        controls.device_picker = None;
        ui.ctx().data_mut(|d| {
            d.insert_temp(voice_id("device-picker-dismissed"), controls.frame);
            d.insert_temp(voice_id("dismissed-review-origin"),
                (controls.frame, DismissedReview::Picker(picker).dismissed_at(controls.frame)));
        });
        return_to_row(bp, picker.origin);
        ui.ctx().request_repaint();
        return;
    };
    let DevicePickerLayout { step, gap, width, per_page, compact_nav } = layout;
    let pages = options.len().div_ceil(per_page);
    let current_index = options.iter().position(|(id, _)| id == current).unwrap_or(0);
    let first = picker.page.is_none();
    let focused_index = bp.focus.current.and_then(|focus| options.iter().position(|(id, _)|
        picker.id(("endpoint", id)) == focus));
    let page = focused_index.map(|index| index / per_page)
        .or(picker.page).unwrap_or(current_index / per_page).min(pages - 1);
    let changed_page = picker.page.is_some_and(|old| old != page);
    if changed_page { picker.armed = controls.frame; }
    picker.page = Some(page);
    let items = &options[page * per_page..((page + 1) * per_page).min(options.len())];
    let height = layout.height(items.len(), page > 0, page + 1 < pages);
    let rect = Rect::from_center_size(clip.center(), vec2(width, height));
    ui.painter_at(clip).rect_filled(clip, 0.0, egui::Color32::from_black_alpha(190));
    let mut top = rect.top();
    let mut next_rect = || {
        let row = Rect::from_min_size(pos2(rect.left(), top), vec2(width, step));
        top += step;
        row
    };
    if first || changed_page {
        let index = focused_index.unwrap_or(current_index).saturating_sub(page * per_page).min(items.len() - 1);
        return_to_row(bp, picker.id(("endpoint", &items[index].0)));
    }
    let mut selected = None;
    let mut move_page = None;
    let accept = picker.can_apply(controls.frame, state);
    if compact_nav && (page > 0 || page + 1 < pages) {
        let row = next_rect();
        let split = row.center().x;
        let previous = Rect::from_min_max(row.min, pos2(split, row.bottom()));
        let next = Rect::from_min_max(pos2(split, row.top()), row.max);
        if page > 0 && device_option(panel, bp, ui, previous, clip, picker.id("previous"), t!("Previous"), false, scale) {
            move_page = Some(page - 1);
        }
        if page + 1 < pages && device_option(panel, bp, ui, next, clip, picker.id("next"), t!("Next"), false, scale) {
            move_page = Some(page + 1);
        }
    } else if page > 0 && device_option(panel, bp, ui, next_rect(), clip, picker.id("previous"), t!("Previous"), false, scale) {
        move_page = Some(page - 1);
    }
    for (id, name) in items {
        if device_option(panel, bp, ui, next_rect(), clip, picker.id(("endpoint", id)), name, id == current, scale)
            && selected.is_none() {
            selected = Some(id.clone());
        }
    }
    if !compact_nav && page + 1 < pages && device_option(panel, bp, ui, next_rect(), clip, picker.id("next"), t!("Next"), false, scale) {
        move_page = Some(page + 1);
    }
    let cancel = device_option(panel, bp, ui, next_rect().translate(vec2(0.0, gap)), clip,
        picker.id("cancel"), t!("Cancel"), false, scale);
    if accept && cancel {
        controls.device_picker = None;
        ui.ctx().data_mut(|d| {
            d.insert_temp(voice_id("device-picker-dismissed"), controls.frame);
            d.insert_temp(voice_id("dismissed-review-origin"),
                (controls.frame, DismissedReview::Picker(picker).dismissed_at(controls.frame)));
        });
        return_to_row(bp, picker.origin);
        ui.ctx().request_repaint();
    } else if let Some(next) = move_page.filter(|_| accept) {
        picker.page = Some(next);
        picker.armed = controls.frame;
        controls.device_picker = Some(picker);
        return_to_row(bp, picker.id(("endpoint", &options[next * per_page].0)));
        ui.ctx().request_repaint();
    } else if let Some(selected) = selected.filter(|_| accept) {
        controls.device_picker = None;
        controls.intent = Some(Intent::Device { input: picker.input, selected,
            inventory: picker.inventory, call: picker.call });
        // Restore only the real, same-direction opener on the receiving
        // paint. Pending or a failed receipt never replays the choice.
        ui.ctx().data_mut(|d| d.insert_temp(voice_id("dismissed-review-origin"),
            (controls.frame, DismissedReview::Picker(picker).dismissed_at(controls.frame))));
        return_to_row(bp, picker.origin);
    } else {
        controls.device_picker = Some(picker);
    }
}

fn gate_label(level: VoiceGateLevel) -> &'static str {
    match (i18n::language(), level) {
        (_, VoiceGateLevel::Off) => t!("Off"),
        (i18n::Lang::SimplifiedChinese, VoiceGateLevel::Low) => "低",
        (i18n::Lang::SimplifiedChinese, VoiceGateLevel::Medium) => "中",
        (i18n::Lang::SimplifiedChinese, VoiceGateLevel::High) => "高",
        (_, VoiceGateLevel::Low) => t!("Low"), (_, VoiceGateLevel::Medium) => t!("Medium"),
        (_, VoiceGateLevel::High) => t!("High"),
    }
}

fn processing_label(agc: bool) -> &'static str {
    match (i18n::language(), agc) {
        (i18n::Lang::SimplifiedChinese, false) => "语音传输门限",
        (i18n::Lang::SimplifiedChinese, true) => "自动增益控制",
        (i18n::Lang::French, false) => "Seuil de transmission vocale",
        (i18n::Lang::French, true) => "Contrôle automatique du gain",
        (i18n::Lang::Spanish, false) => "Umbral de transmisión de voz",
        (i18n::Lang::Spanish, true) => "Control automático de ganancia",
        (i18n::Lang::Russian, false) => "Порог передачи голоса",
        (i18n::Lang::Russian, true) => "Автоматическая регулировка усиления",
        (_, false) => "Voice transmission threshold", (_, true) => "Automatic gain control",
    }
}

fn auto_gain_row_id(surface: VoiceSurface, owner: Option<(Option<VoiceCallScope>, Option<u64>)>) -> Id {
    voice_id((surface.view, surface.visit, surface.session, surface.room_lease, "auto-gain", owner))
}

fn processing_rows(bp: &mut BigPicture, ui: &mut Ui, panel: &mut Panel, controls: &mut Controls,
    state: &State, base: Option<SettingsBaseline>, enabled: bool) {
    let s = &state.voice_settings;
    let capture = processing_capture(state);
    let ready = enabled && capture.is_some() && !controls.ptt_transition && controls.requests.device_ready(true);
    // Account settings are the displayed selection, not a microphone or a live
    // DSP claim. A waiting worker never previews the requested value.
    let gate = voice_id((controls.session, "noise-gate", base.map(|b| (b.call, b.revision)), capture, s.noise_gate));
    if panel.row(bp, ui, gate, processing_label(false), None, Some(&format!("{}  ▾", gate_label(s.noise_gate))),
        false, ready) && let (Some(base), Some(capture)) = (base, capture) {
        controls.open_gate(ui, gate, base, s.noise_gate, capture);
    }
    let owner = base.and_then(|base| processing_owner(state, base).map(|revision| (base.call, revision)));
    let id = auto_gain_row_id(panel.gate.next.surface, owner);
    let keep_pending = enabled && !controls.ptt_transition && controls.requests.device_ready(true)
        && !controls.block_panel && !panel.input_blocked && ui.is_enabled() && ui.is_visible()
        && matches!(owner, Some((Some(_), Some(_))))
        && base.zip(s.readback.processing_pending).is_some_and(|(base, ticket)|
            ticket.session == base.session && ticket.call == base.call
                && ticket.revision <= base.revision);
    let rect = Rect::from_min_size(pos2(panel.left, panel.y), vec2(panel.width, (56.0 * panel.scale).max(paint::MIN_HIT_TARGET_PX)));
    panel.y += rect.height() + 5.0 * panel.scale;
    let usable = ready && !controls.block_panel && !panel.input_blocked && ui.is_enabled();
    if usable {
        let hit = sp_row_toggle(ui, &mut bp.focus, id, rect, panel.clip, processing_label(true), None,
            s.auto_gain_control, panel.scale);
        let press = base.zip(capture).map(|(b, capture)| b.press(SettingsEdit::AutoGain { original: s.auto_gain_control, capture }));
        if let Some(press) = panel.guard_hit(bp, ui, id, VoicePaint { rect: action_hit_rect(rect),
            clip: panel.clip, review: None }, hit, press.as_ref()).and_then(VoiceActivation::settings) {
            controls.choose(Intent::Settings(press));
        }
    } else {
        // Like the other voice readouts, keep only the existing logical focus,
        // using a disabled UI and never recording a VoiceGate action witness.
        let retain = keep_pending && bp.focus.current == Some(id)
            && rect.width() >= paint::MIN_HIT_TARGET_PX
            && rect.intersect(panel.clip).intersect(ui.clip_rect()).is_positive();
        let mut disabled = ui.new_child(egui::UiBuilder::new().id_salt(("voice-readout", id)).max_rect(rect));
        disabled.disable();
        let mut inert = Focus::default();
        let focus = if retain { &mut bp.focus } else { &mut inert };
        let _ = sp_row_toggle(&disabled, focus, id, rect, panel.clip, processing_label(true), None,
            s.auto_gain_control, panel.scale);
    }
    if s.readback.processing_pending.is_some() { panel.text(ui, t!("Pending"), false); }
    else if let Some((call, rev, gate, agc)) = s.readback.processing_applied
        && Some(call) == call_scope(state) && s.readback.capture == Some((call, rev))
        && (gate, agc) == (s.noise_gate, s.auto_gain_control) {
        panel.text(ui, match i18n::language() {
            i18n::Lang::SimplifiedChinese => "本次通话已采用这些设置。麦克风权限未改变。",
            i18n::Lang::French => "Réglages appliqués à cet appel. Autorisation du micro inchangée.",
            i18n::Lang::Spanish => "Ajustes aplicados a esta llamada. El permiso del micrófono no ha cambiado.",
            i18n::Lang::Russian => "Настройки применены к этому звонку. Разрешение микрофона не изменилось.",
            i18n::Lang::English => "Configured for this call. Microphone permission is unchanged.",
        }, false);
    }
    else if !ready && !controls.block_panel { panel.text(ui, t!("This voice setting is unavailable."), false); }
}

fn retired_local_mic_row(previous: Option<[Id; 3]>, current: [(Id, bool); 3], focus: Option<Id>) -> bool {
    focus.is_some_and(|id| previous.is_some_and(|rows| rows.contains(&id))
        && !current.into_iter().any(|(row, enabled)| row == id && enabled))
}

// Scope is checked before either sample. The snapshot used to paint the rows
// must not borrow a level or a start affordance from a retiring worker.
#[derive(Clone, Copy)]
struct LocalMicFrame {
    running: bool,
    level: Option<u8>,
    may_start: bool,
}

fn local_mic_frame(status: Option<client::voice::local_monitor::Readback>) -> LocalMicFrame {
    use client::voice::local_monitor::Phase;
    let running = status.is_some_and(|r| !r.released && matches!(r.phase, Phase::Starting | Phase::Running));
    LocalMicFrame {
        running,
        level: status.filter(|r| !r.released && r.phase == Phase::Running).and_then(|r| r.level),
        // This is only a presentation gate. can_start/start must still
        // verify the live scope, gesture and process-wide release fence.
        may_start: !running && status.is_none_or(|r| r.released),
    }
}

fn local_mic_next_repaint(
    painted: Option<client::voice::local_monitor::Readback>,
    latest: Option<client::voice::local_monitor::Readback>,
) -> Option<std::time::Duration> {
    use std::time::Duration;
    if painted != latest {
        Some(Duration::ZERO)
    } else if latest.is_some_and(|r| !r.released) {
        Some(Duration::from_millis(40))
    } else {
        None
    }
}

fn local_mic_test_rows(bp: &mut BigPicture, ui: &mut Ui, f: &Frame,
    panel: &mut Panel, controls: &Controls, enabled: bool) {
    use client::voice::local_monitor as local;
    let top = panel.y;
    panel.stage_text(ui, t!("Microphone test"), true);
    panel.stage_text(ui, t!("Local only, up to 12 seconds. Nothing is sent or recorded."), false);
    let visible = controls.enabled && enabled && !controls.block_panel && controls.pending.is_none()
        && controls.device_picker.is_none() && controls.intent.is_none() && ui.is_visible()
        && ui.is_enabled();
    let scope = visible.then(|| bp.local_mic_test_scope(&*f.app, ui.ctx())).flatten();
    if scope.is_none() { local::revoke_all(); }
    let status = scope.as_ref().and_then(local::readback);
    let LocalMicFrame { running, level, may_start } = local_mic_frame(status);
    // Actual sample measurement only; no fake zero while starting/unavailable.
    let level_label = level.map_or_else(|| t!("Unknown").to_string(), |n| format!("{n}%"));
    panel.stage_text(ui, &format!("{}: {}", t!("Microphone level"), level_label), false);
    let rail = Rect::from_min_size(pos2(panel.left, panel.y), vec2(panel.width, 10.0 * panel.scale));
    let painter = ui.painter().with_clip_rect(panel.clip);
    painter.rect_filled(rail, 0.0, SpPalette::GREYNEUTRAL_5);
    if let Some(level) = level.filter(|v| *v > 0) {
        let filled = Rect::from_min_size(rail.min, vec2(rail.width() * f32::from(level) / 100.0, rail.height()));
        painter.rect_filled(filled, 0.0, SpPalette::BLUE_8);
    }
    panel.y += rail.height() + 12.0 * panel.scale;
    if let Some(status) = status {
        panel.stage_text(ui, match status.phase {
            local::Phase::Starting => t!("Opening local microphone test…"),
            local::Phase::Running => if status.monitoring { t!("Local playback is on") } else { t!("Testing microphone") },
            local::Phase::Stopped => t!("Microphone test stopped"),
            local::Phase::Unavailable => t!("Microphone test unavailable"),
        }, false);
    }
    let settings = &f.app.state.voice_settings;
    let row = |kind| voice_id(("local-mic-test", controls.session, controls.visit,
        settings.readback.inventory_revision, &settings.input, &settings.output,
        scope.as_ref().map(local::Scope::presentation_revision), kind));
    // Ordinary guarded rows consume the actual touch/gamepad action and
    // require a same-visible-row witness, never an inherited focus/release.
    let start_level = may_start && scope.as_ref().is_some_and(|s| local::can_start(s, false));
    let start_monitor = may_start && scope.as_ref().is_some_and(|s| local::can_start(s, true));
    if visible && !ui.ctx().will_discard() {
        let rows = [(row("start"), start_level), (row("monitor"), start_monitor), (row("stop"), running)];
        let key = voice_id("local-mic-test-presented-rows");
        let previous = ui.ctx().data_mut(|data| {
            let old = data.get_temp::<[Id; 3]>(key);
            data.insert_temp(key, rows.map(|(id, _)| id));
            old
        });
        if retired_local_mic_row(previous, rows, bp.focus.current) {
            // A held press on a retired monitor row must not restart a test
            // or retarget an active call's microphone. Return to a safe
            // already-rendered settings row, navigation only.
            bp.focus.take_press();
            if let Some(id) = controls.session.map(|session| voice_id((session, "devices")))
                .filter(|id| bp.focus.exists(*id))
            {
                restore_dismissed_origin(bp, id);
            }
        }
    }
    let start = panel.row(bp, ui, row("start"), t!("Start microphone test"), None, None, false, start_level);
    let monitor = panel.row(bp, ui, row("monitor"), t!("Start test with quiet local playback"),
        Some(t!("Use headphones to avoid feedback.")), None, false, start_monitor && !start);
    let stop = panel.row(bp, ui, row("stop"), t!("Stop microphone test"), None, None, false, running);
    if let Some(scope) = scope.as_ref() {
        if stop {
            local::stop(scope);
            return_to_row(bp, row("start"));
            ui.ctx().request_repaint();
        } else if (start || monitor) && local::start(scope, controls.frame, monitor) {
            return_to_row(bp, row("stop"));
            ui.ctx().request_repaint();
        }
    }
    if !local::supported() {
        panel.stage_text(ui, t!("Microphone test unavailable"), false);
    } else if scope.is_none() && !running {
        let state = &f.app.state;
        if let Some(source) = super::super::steam_ui::voice_projection(state).label() {
            // Only the current, public call/incoming phase; no old device or
            // playback identity and no previous local test's level.
            panel.stage_text(ui, &format!("{}: {source}", t!("Voice chat")), false);
        } else if state.voice.call.is_some() || state.voice_call_scope.is_some()
            || !state.voice.incoming.is_empty() || !state.voice.incoming_tickets.is_empty()
        {
            panel.stage_text(ui, t!("Pending"), false);
        } else {
            panel.stage_text(ui, t!("Select a listed microphone while voice chat is idle."), false);
        }
    } else if !running && status.is_some_and(|s| !s.released) {
        panel.stage_text(ui, t!("Pending"), false);
    } else if !running && !start_level {
        panel.stage_text(ui, t!("Microphone test unavailable"), false);
    } else if !running && scope.as_ref().is_some_and(|s| !s.has_output()) {
        panel.stage_text(ui, t!("Select a listed output device for local playback."), false);
    }
    // Renew access only when this section really occupies visible geometry.
    let section = Rect::from_min_max(pos2(panel.left, top), pos2(panel.left + panel.width, panel.y));
    if let Some(scope) = scope.as_ref().filter(|_| section.intersect(panel.clip).is_positive()) {
        // A terminal/retiring frame may observe release but never renews
        // a lease. The worker does not wake egui when it finishes.
        let latest = if running { local::observe(scope) } else { local::readback(scope) };
        if let Some(delay) = local_mic_next_repaint(status, latest) {
            ui.ctx().request_repaint_after(delay);
        }
    } else {
        local::revoke_all();
    }
}

#[test]
fn local_mic_release_edge_repaints_once() {
    use client::voice::local_monitor::{Phase, Readback};
    use std::time::Duration;
    let live = Readback { phase: Phase::Running, level: Some(72), monitoring: true, released: false };
    let retiring = Readback { phase: Phase::Stopped, level: None, monitoring: false, released: false };
    let done = Readback { released: true, ..retiring };
    let poll = Some(Duration::from_millis(40));
    let immediate = Some(Duration::ZERO);

    assert_eq!(local_mic_frame(Some(live)).level, Some(72));
    assert!(!local_mic_frame(Some(live)).may_start);
    assert_eq!(local_mic_next_repaint(Some(live), Some(live)), poll);
    assert_eq!(local_mic_next_repaint(Some(live), Some(Readback { level: Some(0), ..live })), immediate);
    assert_eq!(local_mic_next_repaint(Some(retiring), Some(retiring)), poll);
    assert!(!local_mic_frame(Some(retiring)).may_start);

    // Covers explicit stop/expiry inside this paint and hot-unplug. The
    // following unchanged frame has neither a stale meter nor a timer.
    for last in [done, Readback { phase: Phase::Unavailable, ..done }] {
        assert_eq!(local_mic_next_repaint(Some(live), Some(last)), immediate);
        assert_eq!(local_mic_next_repaint(Some(retiring), Some(last)), immediate);
        let painted = local_mic_frame(Some(last));
        assert!(!painted.running && painted.level.is_none() && painted.may_start);
        assert_eq!(local_mic_next_repaint(Some(last), Some(last)), None);
    }
    // Scope loss (room/session/device): never reuse the previous level.
    assert_eq!(local_mic_next_repaint(Some(live), None), immediate);
    assert_eq!(local_mic_next_repaint(Some(retiring), None), immediate);
    assert!(local_mic_frame(None).level.is_none() && !local_mic_frame(None).running);
    assert_eq!(local_mic_next_repaint(None, None), None);
}

#[test]
fn w52_m24e_retired_local_mic_row_never_transfers_held_focus_after_rejoin() {
    let old = [Id::new(("synthetic-mic-start", 1)), Id::new(("synthetic-mic-monitor", 1)),
        Id::new(("synthetic-mic-stop", 1))];
    let new = [Id::new(("synthetic-mic-start", 2)), Id::new(("synthetic-mic-monitor", 2)),
        Id::new(("synthetic-mic-stop", 2))];
    let in_call = [(new[0], false), (new[1], false), (new[2], false)];
    let idle = [(new[0], true), (new[1], true), (new[2], false)];
    assert!(retired_local_mic_row(Some(old), in_call, Some(old[2])));
    assert!(retired_local_mic_row(Some(old), idle, Some(old[1])));
    assert!(!retired_local_mic_row(Some(new), idle, Some(new[0])));
    assert!(retired_local_mic_row(Some(new), idle, Some(new[2])));
    assert!(!retired_local_mic_row(Some(old), idle, Some(Id::new("current-call-safety"))));
}

fn settings(bp: &mut BigPicture, ui: &mut Ui, f: &Frame, panel: &mut Panel, controls: &mut Controls) {
    let Some(session) = controls.session else { return };
    let state = &f.app.state;
    let in_view = call_settings_live(state, controls.view, panel.gate.next.surface.room_lease);
    let enabled = controls.pending.is_none() && controls.intent.is_none()
        && controls.requests.ordinary_ready() && in_view;
    let s = &state.voice_settings;
    let scope_ready = s.readback.session == Some(session);
    let baseline = SettingsBaseline::observed(state);
    panel.text(ui, t!("Voice settings"), true);
    if !in_view {
        // Switching to a foreign voice view retires any prior local monitor.
        client::voice::local_monitor::revoke_all();
        // Do not paint the previous/foreign channel's scoped device receipts,
        // microphone grants or participant settings on this pane.
        panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        return;
    }
    let observed = ui.ctx().data(|d| d.get_temp::<(View, u64, VoiceSettingsTicket)>(voice_id("settings-request")));
    if let Some((_, _, ticket)) = observed.filter(|(view, visit, ticket)|
        scope_ready && *view == controls.view && *visit == controls.visit && ticket.session == session && ticket.call == call_scope(state))
        && let Some(receipt) = s.readback.receipt.as_ref().filter(|r| r.ticket == ticket
            && !matches!(&r.change, VoiceSettingsChange::Input(_) | VoiceSettingsChange::Output(_)
                | VoiceSettingsChange::PersonGain { .. } | VoiceSettingsChange::PersonMute { .. }))
        && let Some(label) = if duplex::is_change(&receipt.change) {
            duplex::outcome_label(&receipt.outcome)
        } else { settings_outcome_label(&receipt.outcome) }
    {
        panel.stage_text(ui, label, false);
    }
    if panel.row(bp, ui, voice_id((session, "devices")), t!("Look for devices again"), None, None, false, enabled) {
        controls.choose(Intent::Devices);
    }
    if let Some((inputs, outputs)) = state.voice_devices.as_ref()
        && s.readback.inventory_revision.is_some() {
        let live = state.voice.call.as_ref().is_none_or(|call| call.phase == CallPhase::InCall);
        if inputs.is_empty() { panel.text(ui, t!("No microphone devices found"), false); }
        if outputs.is_empty() { panel.text(ui, t!("No output devices found"), false); }
        let input_enabled = enabled && live && scope_ready && controls.requests.device_ready(true)
            && !controls.ptt_transition;
        device_row(bp, ui, panel, controls, state, true, inputs, input_enabled);
        if call_in_view(state, controls.view).is_some_and(|(_, scope)| microphone_permission_current(state, scope)) {
            panel.text(ui, t!("Changing microphones revokes microphone permission for this call."), false);
        }
        let output_enabled = enabled && live && scope_ready && controls.requests.device_ready(false);
        device_row(bp, ui, panel, controls, state, false, outputs, output_enabled);
    } else {
        panel.text(ui, t!("Device list unavailable. Select refresh to retry."), false);
        // Keep the same disabled selectors and explain their unverified
        // preferences/route failures even during an inventory refresh.
        device_row(bp, ui, panel, controls, state, true, &[], false);
        device_row(bp, ui, panel, controls, state, false, &[], false);
    }
    if !scope_ready {
        // Preserve M24H's fail-closed local monitor retirement even though
        // the previous account's local test section is no longer painted.
        client::voice::local_monitor::revoke_all();
        let old = ui.ctx().data_mut(|d| {
            let key=voice_id("local-mic-test-presented-rows");
            let rows=d.get_temp::<[Id; 3]>(key);
            d.remove::<[Id; 3]>(key);
            rows
        });
        if old.is_some_and(|rows| bp.focus.current.is_some_and(|focus| rows.contains(&focus))) {
            bp.focus.take_press();
            let refresh=voice_id((session, "devices"));
            if bp.focus.exists(refresh) { restore_dismissed_origin(bp,refresh); }
        }
        // Keep the current selector origins visible for navigation, but
        // don't show an old account's volume, PTT, DSP or local test values.
        panel.stage_text(ui, t!("Voice session is not ready. Please reconnect."), false);
        return;
    }
    local_mic_test_rows(bp, ui, f, panel, controls, enabled && scope_ready);
    for (key, label, target) in [
        ("input-vol", t!("Microphone volume"), GainTarget::Input),
        ("output-vol", t!("Voice volume"), GainTarget::Output),
    ] {
        let original = target.original(state);
        let volume = sane_volume(original);
        let shown = format!("{:.0}%", volume * 100.0);
        for (direction, step) in [(t!("Lower volume"), -1.0), (t!("Raise volume"), 1.0)] {
            let press = baseline.map(|base| base.press(SettingsEdit::gain(target, original,
                Some(step_volume(volume, step)))));
            if let Some(press) = panel.settings_row(bp, ui, voice_id((session, key, step > 0.0)),
                label, Some(direction), Some(&shown),
                enabled && scope_ready && if step > 0.0 { volume < 4.0 } else { volume > 0.0 }, press) {
                controls.choose(Intent::Settings(press));
            }
        }
        let field = match target {
            GainTarget::Input => VoicePersistField::InputGain,
            GainTarget::Output => VoicePersistField::OutputGain,
            _ => unreachable!("ordinary settings gain row"),
        };
        if let Some(label) = persistence_label(state, session, field) {
            panel.stage_text(ui, label, false);
        }
    }
    processing_rows(bp, ui, panel, controls, state, baseline, enabled && scope_ready);
    duplex::rows(bp, ui, panel, controls, state, baseline, enabled && scope_ready, f.now);
    let key_ok = client::voice::native_ptt_key_assignable(&s.push_to_talk_key);
    let ptt_enabled = enabled && scope_ready;
    let ptt_awaiting = controls.requests.ptt.is_some() || controls.ptt_transition;
    if in_view && let Some(pending) = controls.requests.ptt {
        let label = request_label(f.now, pending.since);
        panel.text(ui, label, false);
        if label == t!("Not confirmed") {
            panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
    }
    let ptt_press = baseline.map(|base| base.press(SettingsEdit::PushToTalk {
        original: s.push_to_talk, key: s.push_to_talk_key.clone(), desired: !s.push_to_talk,
    }));
    if let Some(press) = panel.ptt_settings_row(bp, ui, voice_id((session, "ptt")), t!("Push to talk"), None,
        Some(if s.push_to_talk { t!("On") } else { t!("Off") }),
        ptt_enabled && (s.push_to_talk || key_ok), ptt_awaiting, ptt_press) {
        controls.choose(Intent::Settings(press));
    }
    let key_press = |desired: &str| baseline.map(|base| base.press(SettingsEdit::PushToTalkKey {
        original: s.push_to_talk_key.clone(), ptt: s.push_to_talk, desired: desired.to_owned(),
    }));
    // Bounded choices only; no device enumeration, global monitor or side
    // effect on entry. Changing the preference is not microphone consent.
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    for &key in client::voice::ptt::PAD_KEYS {
        let selected = s.push_to_talk_key == key;
        if let Some(press) = panel.ptt_settings_row(bp, ui, voice_id((session,"pad-ptt",key)),
            t!("Push-to-talk key"), Some(key), selected.then_some(t!("Selected")),
            ptt_enabled, ptt_awaiting || selected, key_press(key)) {
            controls.choose(Intent::Settings(press));
        }
    }
    let next = next_root_ptt_key(&s.push_to_talk_key);
    // Keep a recognizable legacy value visible next to its reason; never echo
    // opaque contents of an unknown stored key.
    let selected = if client::voice::ptt::known(&s.push_to_talk_key) {
        s.push_to_talk_key.as_str()
    } else {
        t!("Unavailable")
    };
    if let Some(press) = panel.ptt_settings_row(bp, ui, voice_id((session, "ptt-key")),
        t!("Push-to-talk key"), Some(t!("Select next key")), Some(selected), ptt_enabled,
        ptt_awaiting, next.and_then(key_press)) {
        controls.choose(Intent::Settings(press));
    }
    if !key_ok {
        panel.text(ui, t!("Choose a supported push-to-talk key before unmuting"), false);
    } else if s.push_to_talk {
        panel.text(ui, t!("Hold the chosen key to talk after allowing the microphone."), false);
    }
}

pub(super) fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, friend: Option<SteamId>) -> f32 {
    show_voice(bp, ui, f, top, View::Friend(friend))
}

fn keep_admission_origin(bp: &mut BigPicture, controls: &Controls, row: Id,
    admission: Option<&AdmissionAwait>) -> bool {
    let Some(place) = controls.feedback_place() else { return false; };
    let Some(origin) = admission.and_then(|a| a.place).filter(|origin| place.same_visit(*origin))
        else { return false; };
    // The submitting review may have consumed the previous frame's focus.
    // Only the first receiving frame can transfer it, without a click/press.
    if origin.frame.checked_add(1) == Some(place.frame)
        && !bp.focus.by_pointer && !bp.focus.moved && bp.focus.last_dir.is_none()
    {
        restore_dismissed_origin(bp, row);
    }
    true
}

fn room_member_caption(members: Option<usize>) -> Option<String> {
    members.map(|members| t!("{n} people in voice", n = members).to_string())
}

fn confirmed_room_roster<'a>(state: &'a State, client: &client::Client, ticket: VoiceRoomTicket)
    -> Option<(&'a model::ChatRoomChannel, usize)>
{
    if !session_scope(state).is_some_and(|scope| ticket.identifies(scope)) { return None; }
    let observed = super::group_voice::current_room(state, ticket.group, ticket.room)?;
    Some((observed, client.voice_room_member_count(ticket, observed)?))
}

fn current_room_member_caption(state: &State, client: &client::Client, ticket: Option<VoiceRoomTicket>) -> Option<String> {
    room_member_caption(ticket.and_then(|ticket| confirmed_room_roster(state, client, ticket).map(|(_, count)| count)))
}

pub(super) fn show_voice(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, view: View) -> f32 {
    let mut controls = Controls::new(bp, ui, f, view);
    let mut panel = Panel::new(bp, ui, f, top, &controls);
    let prior_focus = VoiceFocusReturn::take(ui.ctx());
    let state = &f.app.state;
    // The reviewed channel is this transient room page's heading. A second
    // generic heading would spend vertical room reserved for its decisions.
    if !controls.pending.as_ref().is_some_and(|p| matches!(p.action, Confirm::JoinRoom(_))) {
        panel.text(ui, match view { View::Friend(_) => t!("Voice chat"), View::Group(_) => t!("Voice channels") }, true);
    }
    if session_scope(state).is_none() || f.app.demo {
        client::voice::local_monitor::revoke_all();
        if !f.app.demo {
            match state.link {
                client::Link::Reconnecting { .. } => { panel.text(ui, t!("Reconnecting…"), false); }
                client::Link::Offline => { panel.text(ui, t!("Offline"), false); }
                client::Link::Online => {}
            }
        }
        panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        controls.finish(&mut panel, ui, f);
        return (panel.y - top).max(f.view.height());
    }
    // Never echo backend free-form errors; they may contain private details.
    let feedback = voice_id("room-join-rejected");
    let room_feedback = ui.ctx().data(|d| d.get_temp::<RoomJoinRejection>(feedback));
    let local_notice = controls.feedback_place().and_then(|place|
        room_feedback.and_then(|rejection| rejection.visible(place, state,
                controls.pending.is_some() || controls.requests.admission.is_some(),
                |ticket| current_room_ticket(state, &f.app.client, ticket))));
    let queue_rejected = room_feedback.filter(|_| matches!(local_notice, Some(super::group_voice::JoinNotice::Rejected)))
        .map(|r| r.ticket);
    if local_notice.is_none() {
        ui.ctx().data_mut(|d| d.remove::<RoomJoinRejection>(feedback));
    } else {
        if let Some(notice @ super::group_voice::JoinNotice::RoomChanged) = local_notice {
            panel.text(ui, notice.label(), false);
        }
        if room_feedback.is_some_and(|feedback| !feedback.review_changed) {
            ui.ctx().request_repaint(); // a transient queue event, not the local reselect prompt
        }
    }
    let call_feedback = voice_id("call-feedback");
    let prior = ui.ctx().data(|d| d.get_temp::<VoiceFeedback>(call_feedback));
    let (next, ended, rejected) = controls.feedback_place().map_or((None, None, false),
        |place| VoiceFeedback::observe(place, prior, state));
    ui.ctx().data_mut(|d| match next {
        Some(next) => { d.insert_temp(call_feedback, next); }
        None => { d.remove::<VoiceFeedback>(call_feedback); }
    });
    if rejected {
        panel.text(ui, t!("Voice request rejected. Check the current session and retry."), false);
    }
    if let Some(ended) = ended {
        let call = prior.and_then(|p| p.call);
        let leave = |scope| controls.requests.leave_receipt.as_ref()?.status_for(scope);
        let room_reporting = call.is_some_and(|scope|
            [controls.requests.admission.as_ref(), controls.requests.refused_room.as_ref()].into_iter().flatten()
                .any(|a| AdmissionAwait::owns_failure(a.room_status(), scope)));
        // Do not promote a private denial (or opaque RPC loss) into a generic "try again"
        // for every room. The original row or the unknown-status readout below owns it.
        if ended != EndNotice::Failed || !room_reporting || call.and_then(leave) == Some(LeaveStatus::ProcessedLocally) {
            panel.text(ui, ended.label_after_leave(call, leave), false);
        }
    }
    let visible_admission = controls.feedback_place().and_then(|place| controls.requests.visible_admission(
        place, state, |ticket| current_room_ticket(state, &f.app.client, ticket)));
    if let Some(admission) = visible_admission.as_ref() {
        panel.stage_text(ui, &target_name(state, admission.target(), f.app.prefs.friends_nickname_parens), true);
        let label = admission.label(f.now);
        panel.text(ui, label, false);
        if label == t!("Not confirmed") {
            panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        }
        if label != t!("Not confirmed") || admission.poll_room() {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
    } else if let Some(admission) = controls.requests.admission.as_ref() {
        // An unresolved session-wide command can block this pane even when
        // its old room lease/visit is gone. Explain the block without
        // attributing its target or result to the newly visible room.
        let label = admission.label(f.now);
        panel.text(ui, label, false);
        if label == t!("Not confirmed") {
            panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
        }
        if label != t!("Not confirmed") || admission.poll_room() {
            ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
        }
    }
    if controls.pending.is_some() {
        client::voice::local_monitor::revoke_all();
        controls.confirmation(&mut panel, bp, ui, f);
        controls.finish(&mut panel, ui, f);
        return (panel.y - top).max(f.view.height());
    }

    let focus_place = controls.feedback_place().filter(|_| controls.device_picker.is_none()
        && ui.is_visible() && panel.width >= paint::MIN_HIT_TARGET_PX);
    let idle_focus = !panel.gate.moving && !panel.touch_scroll && !bp.focus.by_pointer
        && ui.input(|i| !i.pointer.any_down() && !i.pointer.any_pressed() && !i.pointer.any_released());
    let return_focus = prior_focus.and_then(|prior| {
        if let VoiceFocusOwner::Call(scope, Some(_)) = prior.owner
            && ui.ctx().data(|d| d.get_temp::<RoomLeaveBookmark>(voice_id("room-leave-focus")))
                .is_some_and(|(local, _)| local.call == scope)
        {
            // Local group Leave owns its private receipt/focus path.
            return None;
        }
        prior.observe(focus_place?, state, bp.focus.current, idle_focus,
            |ticket| current_room_ticket(state, &f.app.client, ticket))
    });
    if let Some((call, scope)) = call_in_view(state, view) {
        // Resolve a missing member before registering the destination card.
        // Returning to the current call is navigation only: neither its
        // Leave action nor any adjacent control inherits an old A/release.
        if matches!(view, View::Group(_)) && controls.enabled && !controls.block_panel
            && controls.device_picker.is_none() && ui.is_visible() && !bp.focus.by_pointer
        {
            let prior = ui.ctx().data(|d| {
                d.get_temp::<(u64, GroupMemberFocus)>(voice_id("group-member-back"))
                    .filter(|(at, _)| *at == controls.frame).map(|(_, bookmark)| bookmark)
                    .or_else(|| d.get_temp::<GroupMemberFocus>(voice_id("group-member-focus")))
            });
            if let Some(destination) = prior.and_then(|prior| prior.retired_destination(
                state, scope, controls.visit, controls.frame, bp.focus.current))
            {
                bp.focus.take_press();
                restore_dismissed_origin(bp, destination);
                panel.gate.moving = true;
                ui.ctx().request_repaint();
            }
        }
        render_call_safety(bp, ui, state, f.now, &mut panel, &mut controls, call, scope,
            f.app.prefs.friends_nickname_parens);
        let origin = leave_row_id(scope, controls.visit);
        if bp.focus.current == Some(origin) && let Some(place) = focus_place {
            let ticket = match scope.target {
                CallTarget::Friend(_) => None,
                CallTarget::Room { group, room } => f.app.client.voice_room_ticket(scope.session, group, room)
                    .filter(|ticket| current_room_ticket(state, &f.app.client, *ticket)),
            };
            VoiceFocusReturn::new(place, origin, VoiceFocusOwner::Call(scope, ticket)).remember(ui.ctx());
        }
    } else if let Some(scope) = call_scope(state) {
        panel.text(ui, t!("Already in another voice chat"), false);
        if let Some(route) = other_call_route(state, view, scope) {
            let current_route = match view {
                View::Friend(peer) => VoiceRoute::Friends(peer),
                View::Group(group) => VoiceRoute::Group(group),
            };
            // screens.rs already paints the companion route when a separate
            // incoming request coexists. Do not duplicate that exact link.
            let companion = crate::bigpicture::steam_ui::voice_companion_route(state, current_route);
            let keyboard = egui::LayerId::new(egui::Order::Foreground, Id::unique("bp-osk-overlay"));
            let keyboard_open = ui.ctx().memory(|memory| memory.areas().is_visible(&keyboard));
            let enabled = controls.session == Some(scope.session) && controls.intent.is_none()
                && controls.device_picker.is_none() && !controls.block_panel
                && !keyboard_open && !ui.ctx().will_discard();
            let target = if matches!(scope.target, CallTarget::Room { .. })
                && !call_target_live(state, scope, panel.gate.next.surface.room_lease) {
                t!("Voice chat").to_owned()
            } else { target_name(state, scope.target, f.app.prefs.friends_nickname_parens) };
            if companion.is_none_or(|(other, _)| other != route)
                && panel.card(bp, ui, voice_id((scope, "return-current-call")),
                    t!("Voice call in progress"), Some(&target),
                    Some(t!("Open")), false, enabled)
                && bp.page_focus_epoch == controls.visit
                && View::from_voice_page(bp.page(), scope.session) == Some(view)
                && other_call_route(&f.app.state, view, scope) == Some(route)
                && bp.open_voice(&f.app.state, route, f.now, false)
            {
                client::voice::local_monitor::revoke_all();
                // Finish only the old paint; the new visit must get its own
                // fresh input witness before any existing safety action.
                controls.finish(&mut panel, ui, f);
                return (panel.y - top + 24.0 * panel.scale).max(f.view.height());
            }
        }
    } else if let Some(focus) = return_focus.filter(|focus| focus.step == VoiceFocusStep::Split) {
        // Neither half makes a row actionable. Preserve only the old focus,
        // not a name, mute status, Leave action, or permission from that call.
        panel.card_with_readout_focus(bp, ui, focus.origin, t!("Voice chat"), None,
            ended.is_none().then(|| t!("Waiting for confirmation")), false, false, true);
        focus.remember(ui.ctx());
        ui.ctx().request_repaint();
    } else if !call_slot_empty(state) && ended.is_none() {
        // A raw snapshot can survive scope retirement until the next actor
        // event. Never show its old label, members, or buttons.
        panel.text(ui, t!("Voice session is not ready. Please reconnect."), false);
    }

    if let View::Group(group) = view {
        let (next, expanded) = super::chat_invites::group_management(bp, ui, f,
            super::chat_invites::GroupManagePlace::Voice(group), panel.left, panel.y, panel.width, panel.scale,
            controls.enabled && controls.intent.is_none() && !controls.block_panel && ui.is_enabled());
        panel.y=next;
        if expanded {
            client::voice::local_monitor::revoke_all();
            // Stay exclusive for admission, microphone grants and edits.
            // The separately scoped safety actions above never grant access.
            ui.ctx().data_mut(|d| d.remove::<RoomLeaveBookmark>(voice_id("room-leave-focus")));
            let _ = VoiceFocusReturn::take(ui.ctx());
            controls.finish(&mut panel, ui, f);
            return (panel.y-top+24.0*panel.scale).max(f.view.height());
        }
    }
    let state = &f.app.state;
    if let Some((call, scope)) = call_in_view(state, view) {
        render_call_details(bp, ui, f, &mut panel, &mut controls, call, scope);
    }
    match view {
        View::Friend(friend) => {
            let (live, incoming, awaiting_ticket) = incoming_friend_rows(state, view);
            if awaiting_ticket {
                // No caller name/action for a split or stale compatibility
                // snapshot. The same peer still cannot receive a redial.
                panel.text(ui, t!("Waiting for confirmation"), false);
            }
            let presentation = voice_id("incoming-ticket-presentation");
            let previous = ui.ctx().data(|d| d.get_temp::<InvitePresentation>(presentation));
            // Newly presented rows must not eat a click/click-equivalent from
            // the removed instance in the same frame. A repeated egui pass
            // also cannot arm a new row sooner than the next real frame.
            let armed_tickets = invite_armed_tickets(view, controls.visit, controls.frame, &live, previous.as_ref());
            for ticket in live.iter().copied() {
                let Some(name) = voice_friend_name(state, ticket.peer, f.app.prefs.friends_nickname_parens)
                    else { continue };
                let armed = armed_tickets.contains(&ticket);
                let answer = t!("Answer");
                let decline = t!("Decline");
                let scale = panel.scale;
                let (heading, invite_scale) = voice_invite_heading(ui, panel.width,
                    panel.clip.height(), scale, &name, answer, decline);
                panel.scale = invite_scale;
                panel.stage_galley(ui, heading, SpPalette::HIGH_EMPHASIS);
                let decline_since = controls.requests.declining(ticket);
                let answering = visible_admission.as_ref().filter(|a| a.action == Confirm::Accept(ticket));
                if let Some(since) = decline_since {
                    let label = request_label(f.now, since);
                    panel.text(ui, label, false);
                    if label != t!("Not confirmed") {
                        ui.ctx().request_repaint_after(std::time::Duration::from_secs(1));
                    }
                } else if let Some(admission) = answering {
                    panel.text(ui, request_label(f.now, admission.since), false);
                } else {
                    panel.text(ui, t!("Calling you…"), false);
                }
                let answer_id = voice_id((ticket, "accept"));
                let keep_waiting_focus = controls.session == Some(ticket.session)
                    && controls.pending.is_none() && controls.device_picker.is_none();
                // A real in-flight decision may keep the already focused
                // row, but the readout registers no activation witness.
                let refused = controls.feedback_place().filter(|_| controls.block_panel).and_then(|place|
                    controls.requests.friend_refusal_for(place, state, Confirm::Accept(ticket)));
                let waiting = keep_waiting_focus && keep_admission_origin(bp, &controls, answer_id, answering.or(refused));
                if panel.card_with_readout_focus(bp, ui, answer_id, answer, None, None, false,
                    armed && call_slot_empty(state) && controls.requests.allows_confirm(Confirm::Accept(ticket)),
                    waiting) {
                    controls.activate(bp, state, answer_id, Confirm::Accept(ticket));
                }
                let decline_id = voice_id((ticket, "decline"));
                if panel.card_with_readout_focus(bp, ui, decline_id, decline,
                    None, None, true, armed && controls.requests.allows_intent(&Intent::Decline(ticket)),
                    keep_waiting_focus && decline_since.is_some()) {
                    controls.choose(Intent::Decline(ticket));
                }
                if let Some(place) = focus_place
                    && let Some(origin) = bp.focus.current.filter(|id| *id == answer_id || *id == decline_id)
                {
                    VoiceFocusReturn::new(place, origin, VoiceFocusOwner::Invitation(ticket)).remember(ui.ctx());
                }
                panel.scale = scale;
            }
            if previous.as_ref().is_none_or(|(v, visit, frame, tickets, armed)|
                *v != view || *visit != controls.visit || *frame != controls.frame || *tickets != live
                    || *armed != armed_tickets) {
                let needs_next_frame = live != armed_tickets;
                ui.ctx().data_mut(|d| d.insert_temp(presentation, (view, controls.visit, controls.frame, live, armed_tickets)));
                if needs_next_frame { ui.ctx().request_repaint(); }
            }
            if call_slot_empty(state) {
                let mut friends: Vec<_> = state.friends.keys().copied().filter(|id| is_friend(state, *id)
                    && friend.is_none_or(|chosen| chosen == *id) && !incoming.contains(id)).collect();
                friends.sort_unstable();
                if friends.is_empty() && incoming.is_empty() { panel.text(ui, t!("No friends available for voice"), false); }
                for id in friends {
                    let Some(name) = voice_friend_name(state, id, f.app.prefs.friends_nickname_parens)
                        else { continue };
                    let key = friend_start_row_id(controls.session, id);
                    let request = visible_admission.as_ref().filter(|a| a.action == Confirm::Start(CallTarget::Friend(id)));
                    let action = request.map_or(t!("Start a voice call"), |a| request_label(f.now, a.since));
                    let returning = keep_voice_return(bp, ui, key, return_focus);
                    let refused = controls.feedback_place().filter(|_| controls.block_panel).and_then(|place|
                        controls.requests.friend_refusal_for(place, state, Confirm::Start(CallTarget::Friend(id))));
                    let waiting = !returning && keep_admission_origin(bp, &controls, key, request.or(refused));
                    if panel.card_with_readout_focus(bp, ui, key, &name, friend_presence(state, id),
                        Some(action), false, !returning && controls.requests.ordinary_ready(), returning || waiting) {
                        controls.activate(bp, state, key, Confirm::Start(CallTarget::Friend(id)));
                    }
                }
            }
        }
        View::Group(group) => {
            let rooms = super::group_voice::rooms(state, group);
            let focus_key = voice_id("room-leave-focus");
            let previous = ui.ctx().data(|d| d.get_temp::<RoomLeaveBookmark>(focus_key));
            let mut next = None;
            if rooms.is_empty() { panel.text(ui, t!("No voice channels available"), false); }
            for room in rooms {
                let ticket = controls.session.and_then(|session|
                    f.app.client.voice_room_ticket(session, group, room.id))
                    .filter(|ticket| current_room_ticket(state, &f.app.client, *ticket));
                let key = room_row_id(controls.session, group, room.id, ticket);
                // Even a current unique lease is not a current occupancy
                // receipt while actor and State rosters are between frames.
                let members = current_room_member_caption(state, &f.app.client, ticket);
                let target = CallTarget::Room { group, room: room.id };
                let ready = call_slot_empty(state) && ticket.is_some() && controls.requests.ordinary_ready();
                let handoff = previous.as_ref().and_then(|(focus, receipt)| {
                    if focus.ticket.target() != target || panel.width < paint::MIN_HIT_TARGET_PX {
                        return None;
                    }
                    let place = controls.feedback_place()?;
                    let step = focus.observe(place, state, ticket, receipt.status_for(focus.call)?, bp.focus.current)?;
                    if step == RoomLeaveStep::Return && !ready
                        || step == RoomLeaveStep::EmptyFence && !controls.block_panel { return None; }
                    next = Some((RoomLeaveFocus { place, step, ..*focus }, receipt.clone()));
                    Some((*focus, step))
                });
                let request = visible_admission.as_ref()
                    .filter(|a| ticket.is_some_and(|t| a.action == Confirm::JoinRoom(t)));
                let action = request.map_or_else(|| if ticket.is_some() && members.is_none() {
                    t!("Waiting for confirmation")
                } else { t!("Join voice") }, |a| a.label(f.now));
                let refused = ticket.and_then(|ticket| controls.requests.refusal_for(controls.feedback_place()?,
                    state, ticket, |origin| current_room_ticket(state, &f.app.client, origin)));
                let refused_here = call_slot_empty(state) && ticket.is_some() && (queue_rejected == ticket || refused.is_some());
                if let Some(active) = call_scope(state).filter(|call| call.target == target) {
                    if let Some(origin) = request.or(refused).filter(|a| AdmissionAwait::owns_room_focus(a.room_status(), active)) {
                        // Connecting can paint before the final service reply. Keep only the exact
                        // original row's navigation anchor, never an actionable second Join.
                        let held = keep_admission_origin(bp, &controls, key, Some(origin));
                        panel.card_with_readout_focus(bp, ui, key, &room.name, members.as_deref(),
                            Some(t!("Pending")), false, false, held);
                    }
                    continue;
                }
                match handoff {
                    Some((focus, step @ (RoomLeaveStep::Wait | RoomLeaveStep::EmptyFence))) => {
                        // State and Scope can retire one at a time. Keep only
                        // a passive navigation anchor for the old Leave row.
                        panel.card_with_readout_focus(bp, ui, leave_row_id(focus.call, controls.visit),
                            &room.name, members.as_deref(), Some(t!("Pending")), false, false, true);
                        if step == RoomLeaveStep::EmptyFence { ui.ctx().request_repaint(); }
                    }
                    Some((focus, RoomLeaveStep::Return)) => {
                        if focus.step != RoomLeaveStep::Return { restore_dismissed_origin(bp, key); }
                        // All passes of this transfer frame are navigation
                        // only. The returning Join must earn a fresh witness.
                        panel.card_with_readout_focus(bp, ui, key, &room.name, members.as_deref(),
                            Some(action), false, false, true);
                        ui.ctx().request_repaint();
                    }
                    None => {
                        let returning = keep_voice_return(bp, ui, key, return_focus);
                        let waiting = !returning && keep_admission_origin(bp, &controls, key, request.or(
                            refused.filter(|_| !ready || controls.block_panel)));
                        if panel.card_with_readout_focus(bp, ui, key, &room.name, members.as_deref(),
                            Some(action), false, ready && members.is_some() && !returning, returning || waiting)
                            && let Some(ticket) = ticket
                            && confirmed_room_roster(state, &f.app.client, ticket).is_some() {
                            controls.activate(bp, state, key, Confirm::JoinRoom(ticket));
                        }
                        // Keep B visibly unjoinable and give it an independent
                        // link to the actual A Leave row, not a switch action.
                        if let Some(place) = controls.feedback_place()
                            && let Some(occupied) = ticket.and_then(|ticket|
                                SameGroupRoomReturn::observe(state, place, ticket))
                        {
                            panel.stage_text(ui, t!("Already in another voice chat"), false);
                            let keyboard = egui::LayerId::new(egui::Order::Foreground,
                                Id::unique("bp-osk-overlay"));
                            let keyboard_open = ui.ctx().memory(|memory| memory.areas().is_visible(&keyboard));
                            let enabled = controls.intent.is_none() && controls.device_picker.is_none()
                                && !controls.block_panel && !keyboard_open && !ui.ctx().will_discard();
                            if bp.focus.exists(occupied.leave_row())
                                && panel.card(bp, ui, occupied.row(), t!("Voice call in progress"),
                                    Some(&target_name(state, occupied.current.target, f.app.prefs.friends_nickname_parens)), Some(t!("Open")), false, enabled)
                                && bp.page_focus_epoch == place.visit
                                && View::from_voice_page(bp.page(), place.session) == Some(place.view)
                                && let Some(destination) = occupied.destination(&f.app.state, place,
                                    |ticket| current_room_ticket(&f.app.state, &f.app.client, ticket))
                                && focus_existing_leave(&mut bp.focus, destination)
                            {
                                ui.ctx().request_repaint();
                            }
                        }
                    }
                }
                if refused_here {
                    panel.text(ui, super::group_voice::JoinNotice::Rejected.label(), false);
                }
                if ticket.is_none() {
                    panel.stage_text(ui, t!("Voice session is not ready. Please reconnect."), false);
                }
            }
            if previous.is_some() {
                ui.ctx().data_mut(|d| {
                    if let Some(focus) = next { d.insert_temp(focus_key, focus); }
                    else { d.remove::<RoomLeaveBookmark>(focus_key); }
                });
            }
        }
    }
    if call_in_view(&f.app.state, view).is_some_and(|(_, scope)| controls.requests.call_leaving(scope)) {
        // Endpoint/duplex readbacks can lag the raw state independently.
        client::voice::local_monitor::revoke_all();
    } else {
        settings(bp, ui, f, &mut panel, &mut controls);
        draw_device_picker(bp, ui, f, &mut controls, &mut panel);
    }
    if controls.pending.is_some() || controls.device_picker.is_some() || controls.intent.is_some() {
        // This same-pass edit/review/cover retires the old test before dispatch.
        client::voice::local_monitor::revoke_all();
    }
    // A review, picker, group editor or navigation never reuses an
    // underlying status. The root retained pass also checks final owner,
    // visibility, the explicit reader preference, and cover revocation.
    if controls.enabled && !controls.block_panel && controls.pending.is_none()
        && controls.device_picker.is_none() && controls.intent.is_none()
        && bp.page_focus_epoch == controls.visit
        && let Some((id, scope, control)) = panel.reader_offer
        && View::from_voice_page(bp.page(), scope.session) == Some(view)
        && bp.focus.reader_visible_focus(ui.ctx()) == Some(id)
    {
        let label = if controls.requests.call_leaving(scope) {
            controls.requests.leaving.filter(|(call, _)| *call == scope).and_then(|(_, since)| {
                let action = match control {
                    VoiceReaderControl::Leave => if matches!(scope.target, CallTarget::Friend(_))
                        && f.app.state.voice.call.as_ref().is_some_and(|c| friend_setup_pending(c.phase)) {
                        t!("Cancel")
                    } else { t!("Leave voice chat") },
                    VoiceReaderControl::Revoke => t!("Mute and revoke microphone permission"),
                    _ => return None,
                };
                Some(format!("{action}. {}.", controls.requests.leave_status_label(scope, f.now, since)))
            })
        } else {
            voice_reader_label_live(&f.app.state, view, scope, control,
                current_call_room_ticket(&f.app.state, &f.app.client))
        };
        if let Some(mut label) = label {
            if matches!(control, VoiceReaderControl::Playback)
                && let Some(request) = controls.requests.deaf_pending(scope)
            {
                label.push_str(&format!(" {}.", request_label(f.now, request.since)));
            } else if matches!(control, VoiceReaderControl::Playback) && controls.requests.deaf_not_queued == Some(scope) {
                label.push(' ');
                label.push_str(t!("Request not queued"));
            }
            crate::bigpicture::focus::offer_reader_label(ui.ctx(), id, true, &label);
        }
    }
    controls.finish(&mut panel, ui, f);
    (panel.y - top + 24.0 * panel.scale).max(f.view.height())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_textures::FrameTextures;

    #[test]
    fn w53_m43d_deaf_request_blocks_new_pad_and_touch_until_same_call_readback() {
        use egui::TouchPhase::{End, Start};

        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, call, view) = w52_member_direction_fixture(target);
            let mut requests = VoiceRequests::default();
            requests.reconcile(&state);
            let surface = VoiceSurface {
                view, visit: 1, session: Some(session), call: Some(call),
                call_presentation: Some((CallPhase::InCall, false)), ..w26_surface()
            };
            let paint = w26_paint();
            let row = voice_id((call, "deaf"));
            let route_press = |requests: &VoiceRequests, state: &State, desired| {
                let intent = Intent::Scoped(call, VoiceOp::SetDeaf(desired));
                requests.allows_intent(&intent).then(|| route_visible(state, view, session, intent, |_| false)).flatten()
            };

            let mut paint_first = VoiceGate::new(None, surface, 1, true, false);
            paint_first.observe(row, paint, &[], false);
            let mut pad = VoiceGate::new(Some(paint_first.next), surface, 2, true, false);
            let pad_press = pad.observe(row, paint, &[], false);
            assert!(pad.permit(&pad_press, false, false));
            let cmd = route_press(&requests, &state, true).unwrap();
            assert!(matches!(&cmd, Command::VoiceScoped(scope, VoiceOp::SetDeaf(true)) if *scope == call));
            let (closed_tx, closed_rx) = tokio::sync::mpsc::unbounded_channel();
            drop(closed_rx);
            let closed = client::Client::from_sender(closed_tx);
            // Independent A and touch activations on the closed channel neither latch nor fabricate output.
            for by_touch in [false, true] {
                if by_touch {
                    let mut down = VoiceGate::new(Some(pad.next.clone()), surface, 3, true, false);
                    assert!(down.observe(row, paint, &[w26_touch(4, Start, paint.rect.center())], false).held);
                    let mut up = VoiceGate::new(Some(down.next), surface, 4, true, false);
                    let touch = up.observe(row, paint, &[w26_touch(4, End, paint.rect.center())], false);
                    assert!(up.permit(&touch, true, false));
                }
                let Some(Command::VoiceScoped(sent, VoiceOp::SetDeaf(bit))) = route_press(&requests, &state, true) else { panic!("current sound row"); };
                requests.note_deaf_delivery(sent, bit, 2.0, closed.try_set_voice_deaf(sent, bit));
                assert!(requests.deaf_pending(call).is_none());
                assert_eq!(requests.deaf_not_queued, Some(call));
                assert!(!state.voice.call.as_ref().unwrap().deaf);
            }
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let online = client::Client::from_sender(tx);
            requests.note_deaf_delivery(call, true, 2.0, online.try_set_voice_deaf(call, true));
            assert!(matches!(rx.try_recv(), Ok(Command::VoiceScoped(sent, VoiceOp::SetDeaf(true))) if sent == call));
            assert!(rx.try_recv().is_err());
            assert_eq!(requests.deaf_not_queued, None);

            // Exercise the final request gate even if a fresh physical
            // press already won the ordinary painted-row gate.
            let mut down = VoiceGate::new(Some(pad.next), surface, 3, true, false);
            assert!(down.observe(row, paint, &[w26_touch(4, Start, paint.rect.center())], false).held);
            let mut up = VoiceGate::new(Some(down.next), surface, 4, true, false);
            let touch = up.observe(row, paint, &[w26_touch(4, End, paint.rect.center())], false);
            assert!(up.permit(&touch, true, false));
            assert!(route_press(&requests, &state, true).is_none());
            assert!(requests.allows_intent(&Intent::Scoped(call, VoiceOp::Leave)));
            assert!(requests.allows_intent(&Intent::Scoped(call, VoiceOp::SetMuted(true))));
            assert!(requests.ordinary_ready());
            assert_eq!(request_label(50.0, requests.deaf_pending(call).unwrap().since), t!("Not confirmed"));
            assert!(!requests.reconcile(&state));
            assert!(route_press(&requests, &state, true).is_none());

            // A raw output bit during split publication is not a receipt.
            state.voice_call_scope = None;
            state.voice.call.as_mut().unwrap().deaf = true;
            requests.reconcile(&state);
            assert!(requests.deaf_pending(call).is_some());
            state.voice_call_scope = Some(call);
            assert!(requests.reconcile(&state));
            assert!(requests.deaf_pending(call).is_none());
            assert!(matches!(route_press(&requests, &state, false),
                Some(Command::VoiceScoped(scope, VoiceOp::SetDeaf(false))) if scope == call));
            let inverse = route_press(&requests, &state, false).unwrap();
            let Command::VoiceScoped(sent, VoiceOp::SetDeaf(bit)) = inverse else { unreachable!() };
            requests.note_deaf_delivery(sent, bit, 51.0, online.try_set_voice_deaf(sent, bit));
            let next = VoiceCallScope { generation: call.generation + 1, ..call };
            state.voice_call_scope = Some(next);
            requests.reconcile(&state);
            assert!(requests.deaf_pending(call).is_none() && requests.deaf_pending(next).is_none());
            assert!(route_press(&requests, &state, false).is_none());
        }
    }

    #[test]
    fn w53_m43d_voice_friend_disclosure_distinguishes_alias_without_rebinding_ticket() {
        use egui::TouchPhase::{End, Start};

        let (mut state, session, _) = w17_state(CallTarget::Friend(9));
        state.voice.call = None;
        state.voice_call_scope = None;
        for (id, name) in [(9, "Alpha"), (10, "Beta"), (11, "Private")] {
            if id != 11 { state.friends.insert(id, Relationship::Friend); }
            state.personas.insert(id, model::Persona {
                steam_id: id, name: name.into(), nickname: Some("Alias".into()), ..Default::default()
            });
        }
        let a = VoiceInviteTicket { session, peer: 9, voice_chat: 40, generation: 2 };
        let b = VoiceInviteTicket { peer: 10, voice_chat: 41, ..a };
        state.voice.incoming = vec![a.peer, b.peer];
        state.voice.incoming_tickets = vec![a, b];
        let view = View::Friend(None);
        let action = Confirm::Accept(a);
        let id = confirmation_id(action, "confirm-apply");
        let original = voice_friend_name(&state, a.peer, true).unwrap();
        assert_eq!(target_name(&state, CallTarget::Friend(a.peer), true), "Alpha (Alias)");
        assert_eq!(target_name(&state, CallTarget::Friend(b.peer), true), "Beta (Alias)");
        assert_eq!(voice_friend_name(&state, a.peer, false).as_deref(), Some("Alias"));
        assert_eq!(voice_friend_name(&state, b.peer, false).as_deref(), Some("Alias"));
        assert!(voice_friend_name(&state, 11, true).is_none());
        assert_eq!(target_name(&state, CallTarget::Friend(11), true), t!("Voice chat"));
        assert_ne!(id, confirmation_id(Confirm::Accept(b), "confirm-apply"));

        let paint = w26_paint();
        let old_row = voice_action_witness(id, "Confirm and answer", None, Some(&original));
        let surface = VoiceSurface {
            view, session: Some(session), call: None, call_presentation: None,
            review: Some((action, 1)), ..w26_surface()
        };
        let mut first = VoiceGate::new(None, surface, 1, true, false);
        first.observe(old_row, paint, &[], false);
        let mut held = VoiceGate::new(Some(first.next), surface, 2, true, false);
        let center = paint.rect.center();
        assert!(held.observe(old_row, paint, &[w26_touch(1, Start, center)], false).held);

        state.personas.get_mut(&a.peer).unwrap().name = "Gamma".into();
        let renamed = target_name(&state, CallTarget::Friend(a.peer), true);
        assert_eq!(renamed, "Gamma (Alias)");
        let row = voice_action_witness(id, "Confirm and answer", None, Some(&renamed));
        let mut refresh = VoiceGate::new(Some(held.next), surface, 3, true, false);
        let release = refresh.observe(row, paint, &[w26_touch(1, End, center)], false);
        assert!(!release.accepts(false, false) && !release.accepts(true, false));
        let returned = VoiceSurface { visit: surface.visit + 1, ..surface };
        let mut reentry = VoiceGate::new(Some(refresh.next), returned, 4, true, false);
        assert!(!reentry.observe(row, paint, &[], false).accepts(false, false));
        let mut fresh = VoiceGate::new(Some(reentry.next), returned, 5, true, false);
        let press = fresh.observe(row, paint, &[], false);
        assert!(fresh.permit(&press, false, false));
        assert!(matches!(route_visible(&state, view, session, Intent::Confirmed(action), |_| false),
            Some(Command::VoiceSessionScoped(_, VoiceOp::Accept(ticket))) if ticket == a));
        state.friends.remove(&a.peer);
        assert!(route_visible(&state, view, session, Intent::Confirmed(action), |_| false).is_none());
        assert!(voice_friend_name(&state, a.peer, true).is_none());
        assert!(current_invite(&state, b));
    }

    #[test]
    fn m26u_ptt_review_blocks_only_current_route_session_and_visit() {
        let ctx = egui::Context::default();
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let friend = Page::Voice(session, VoiceRoute::Friends(Some(9)));
        let room = Page::Voice(session, VoiceRoute::Group(22));
        let other_session = Page::Voice(VoiceSessionScope { epoch: 9, ..session },
            VoiceRoute::Friends(Some(9)));
        assert!(!voice_review_blocks_ptt(&ctx, friend.clone(), 2));
        assert!(update_ptt_review(&ctx, Some(PttReviewOwner(View::Friend(Some(9)), session, 2))));
        assert!(voice_review_blocks_ptt(&ctx, friend.clone(), 2));
        assert!(!voice_review_blocks_ptt(&ctx, friend.clone(), 3));
        assert!(!voice_review_blocks_ptt(&ctx, room.clone(), 2));
        assert!(!voice_review_blocks_ptt(&ctx, other_session, 2));
        assert!(!voice_review_blocks_ptt(&ctx, Page::Tab(crate::bigpicture::Tab::Home), 2));
        assert!(update_ptt_review(&ctx, Some(PttReviewOwner(View::Group(22), session, 3))));
        assert!(!voice_review_blocks_ptt(&ctx, friend, 2));
        assert!(voice_review_blocks_ptt(&ctx, room.clone(), 3));
        assert!(update_ptt_review(&ctx, None));
        assert!(!voice_review_blocks_ptt(&ctx, room, 3));
    }

    #[test]
    fn m26o_ptt_review_edges_belong_to_the_same_voice_visit_not_paint_passes() {
        let ctx = egui::Context::default();
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let friend = PttReviewOwner(View::Friend(Some(9)), session, 2);
        let group = PttReviewOwner(View::Group(22), session, 3);
        assert!(!update_ptt_review(&ctx, None));
        assert!(update_ptt_review(&ctx, Some(friend)));
        assert!(!update_ptt_review(&ctx, Some(friend))); // repeat layout
        assert!(update_ptt_review(&ctx, Some(group)));
        assert!(update_ptt_review(&ctx, None)); // return cannot replay the hold
        assert!(!update_ptt_review(&ctx, None));
    }

    #[test]
    fn m25f_old_ptt_lamp_cannot_cross_release_repress_or_setting_change() {
        use model::voice::VoicePttActivity;
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope, _) = w40_mic_state(target);
            state.voice_settings.readback.capture = Some((scope, 8));
            let proof = VoicePttActivity { call: scope, capture_revision: 8, key: "V", key_epoch: 3 };
            let mut local = model::voice::Participant {
                steam_id: session.account, talking: true, local_ptt_activity: Some(proof),
                ..Default::default()
            };
            let live = |s: &State, person: &model::voice::Participant, current| {
                ptt_speech_current(s, scope, person, |key, call, epoch|
                    key == "V" && call.owner == session.account && call.epoch == session.epoch
                        && call.generation == scope.generation && current == Some(epoch))
            };
            assert!(live(&state, &local, Some(3)));
            assert!(!live(&state, &local, None), "release or focus retirement");
            assert!(!live(&state, &local, Some(5)), "new physical press cannot relight old speech");
            local.local_ptt_activity = Some(VoicePttActivity { key_epoch: 5, ..proof });
            assert!(live(&state, &local, Some(5)));
            state.voice_settings.readback.capture = Some((scope, 9));
            assert!(!live(&state, &local, Some(5)), "old capture revision");
            state.voice_settings.readback.capture = Some((scope, 8));
            state.voice_settings.push_to_talk_key = "Mouse4".into();
            assert!(!live(&state, &local, Some(5)), "rebind");
            state.voice_settings.push_to_talk = false;
            assert!(!live(&state, &local, Some(5)), "old PTT sample is not open mic");
            local.local_ptt_activity = None;
            assert!(live(&state, &local, None), "new open-mic sample needs no PTT edge");
            state.voice_settings.push_to_talk = true;
            state.voice_settings.push_to_talk_key = "V".into();
            assert!(!live(&state, &local, Some(5)), "missing actor evidence");
            let next = VoiceCallScope { generation: scope.generation + 1, ..scope };
            local.local_ptt_activity = Some(VoicePttActivity { call: next, ..proof });
            assert!(!live(&state, &local, Some(3)), "another call's evidence is rejected");
        }
    }

    #[test]
    fn m25f_local_activity_retires_when_voice_target_withdraws_before_state() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope, _) = w40_mic_state(target);
            // Open-mic fixture isolates the target withdrawal from PTT input.
            state.voice_settings.push_to_talk = false;
            state.voice_settings.readback.capture = Some((scope, 8));
            state.voice_settings.readback.input_device.verified_route = Some((scope, "a".into()));
            state.voice_settings.readback.output_device.verified_route = Some((scope, "a".into()));
            let call = state.voice.call.as_mut().unwrap();
            call.muted = false;
            call.people.push(model::voice::Participant {
                steam_id: session.account, talking: true, ..Default::default()
            });
            let speaking = |s: &State| {
                let call = s.voice.call.as_ref().unwrap();
                (self_speaking(s, scope, call), participant_activity(s, scope, call, &call.people[0]))
            };
            assert!(speaking(&state).0);
            assert!(speaking(&state).1 == ParticipantActivity::Talking);

            match target {
                CallTarget::Friend(peer) => { state.friends.remove(&peer); }
                CallTarget::Room { group, .. } => { state.chat_groups.remove(&group); }
            }
            assert!(activity_route_current(&state, scope, true), "old media route still present");
            assert!(!microphone_permission_current(&state, scope));
            assert!(!speaking(&state).0);
            assert!(speaking(&state).1 == ParticipantActivity::InCall);
            assert!(state.voice.call.as_ref().unwrap().people[0].talking,
                "fixture retains the stale actor sample; rendering alone rejects it");
        }
    }

    #[test]
    fn m28o_group_lease_loss_replacement_and_friend_safety_dispatch() {
        let (mut state, session, scope, view) = w40_mic_state(w36_room());
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        let CallTarget::Room { group, room } = scope.target else { unreachable!() };
        let ticket = VoiceRoomTicket { session, group, room, lease: 1 };
        let newer = VoiceRoomTicket { lease: 2, ..ticket };
        let foreign = VoiceRoomTicket { room: room + 1, ..ticket };
        state.voice_settings.readback.capture = Some((scope, 7));
        state.voice_settings.readback.output_device.verified_route = Some((scope, "a".into()));
        let ordinary = Intent::Scoped(scope, VoiceOp::SetDeaf(true));
        let microphone = Intent::Confirmed(Confirm::Microphone(scope, 7));
        // Independently retired admission while the raw roster, phase,
        // capture revision, and physical route remain the old values.
        assert!(call_target_live(&state, scope, Some(ticket)));
        assert!(call_settings_live(&state, view, Some(ticket)));
        assert!(intent_room_lease_current(&state, &ordinary, Some(ticket), Some(ticket)));
        assert!(intent_room_lease_current(&state, &microphone, Some(ticket), Some(ticket)));
        for current in [None, Some(newer), Some(foreign)] {
            assert!(!intent_room_lease_current(&state, &ordinary, Some(ticket), current));
            assert!(!intent_room_lease_current(&state, &microphone, Some(ticket), current));
            assert!(!intent_room_lease_current(&state, &Intent::Devices, Some(ticket), current));
            for op in [VoiceOp::Leave, VoiceOp::SetMuted(true)] {
                let safety = Intent::Scoped(scope, op);
                assert!(intent_room_lease_current(&state, &safety, Some(ticket), current));
                assert!(route_visible(&state, view, session, safety, |_| false).is_some());
            }
        }
        assert!(!call_target_live(&state, scope, None));
        assert!(!call_settings_live(&state, view, None));
        assert!(voice_reader_label_live(&state, view, scope, VoiceReaderControl::Playback, None).is_none());
        let safety = voice_reader_label_live(&state, view, scope, VoiceReaderControl::Leave, None).unwrap();
        assert!(safety.contains(t!("Not confirmed")) && !safety.contains(t!("Speakers or headphones")));
        assert!(voice_reader_label_live(&state, view, scope, VoiceReaderControl::Playback, Some(newer)).is_some());
        assert!(intent_room_lease_current(&state, &ordinary, Some(newer), Some(newer)));
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert!(route_visible(&state, view, session, Intent::Scoped(scope, VoiceOp::SetDeaf(true)), |_| false).is_none());
        let next = VoiceCallScope { generation: scope.generation + 1, ..scope };
        state.voice_call_scope = Some(next);
        state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
        assert!(!call_target_live(&state, scope, Some(newer)));
        assert!(route_visible(&state, view, session, Intent::Scoped(scope, VoiceOp::Leave), |_| false).is_none());
        // Friend popup never needs a room ticket.
        let (friend, _, friend_scope, friend_view) = w40_mic_state(CallTarget::Friend(9));
        assert!(call_target_live(&friend, friend_scope, None));
        assert!(call_settings_live(&friend, friend_view, None));
    }

    #[test]
    fn m28o_same_room_new_lease_cannot_adopt_old_touch_or_controller_at_scale() {
        use egui::TouchPhase::{End, Start};
        let (_, session, scope, view) = w40_mic_state(w36_room());
        let CallTarget::Room { group, room } = scope.target else { unreachable!() };
        let ticket = VoiceRoomTicket { session, group, room, lease: 1 };
        let surface = VoiceSurface { view, session: Some(session), call: Some(scope),
            room_lease: Some(ticket), ..w26_surface() };
        let retired = VoiceSurface { room_lease: None, ..surface };
        let restored = VoiceSurface { room_lease: Some(VoiceRoomTicket { lease: 2, ..ticket }), ..surface };
        let row = voice_id((scope, "deaf"));
        for scale in [1.0, 1.42, 1.5] {
            let paint = VoicePaint { rect: Rect::from_min_size(pos2(20.0, 20.0), vec2(200.0 * scale, 60.0 * scale)),
                clip: Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 200.0)), review: None };
            let center = paint.rect.center();
            let mut initial = VoiceGate::new(None, surface, 1, true, false);
            initial.observe(row, paint, &[], false);
            let mut hold = VoiceGate::new(Some(initial.next), surface, 2, true, false);
            assert!(hold.observe(row, paint, &[w26_touch(1, Start, center)], false).held);
            let mut loss = VoiceGate::new(Some(hold.next), retired, 3, true, false);
            assert!(!loss.observe(row, paint, &[], false).accepts(false, false));
            let mut recover = VoiceGate::new(Some(loss.next), restored, 4, true, false);
            let stale = recover.observe(row, paint, &[w26_touch(1, End, center)], false);
            assert!(!stale.accepts(true, false) && !stale.accepts(false, false));
            let mut fresh = VoiceGate::new(Some(recover.next), restored, 5, true, false);
            assert!(fresh.observe(row, paint, &[w26_touch(2, Start, center)], false).held);
            let mut release = VoiceGate::new(Some(fresh.next), restored, 6, true, false);
            let witness = release.observe(row, paint, &[w26_touch(2, End, center)], false);
            assert!(release.permit(&witness, true, false));
            assert!(!release.permit(&witness, true, false));
        }
    }

    #[test]
    fn w52_direct_endpoint_fault_retry_and_reentry_never_reuse_grant_or_focus() {
        use CallPlaybackReadout::*;
        let (mut state, session, scope, view) = w40_mic_state(CallTarget::Friend(9));
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.voice_settings.output = None;
        state.voice_settings.output_volume = 1.0;
        state.voice_settings.readback.capture = Some((scope, 7));
        state.voice_settings.readback.output_device.verified_route = Some((scope, "out".into()));
        state.voice.call.as_mut().unwrap().muted = false;
        assert!(microphone_permission_current(&state, scope));
        assert_eq!(call_playback_readout(&state, scope), Some(Ready));

        state.voice.call.as_mut().unwrap().mic_problem = Some("fixture fault".into());
        assert!(!microphone_permission_current(&state, scope));
        assert_eq!(call_playback_readout(&state, scope), Some(Ready));
        assert!(!voice_reader_label(&state, view, scope, VoiceReaderControl::Leave)
            .unwrap().contains("fixture fault"));
        state.voice.call.as_mut().unwrap().muted = true;
        state.voice_settings.readback.capture = Some((scope, 8));
        assert!(route_visible(&state, view, session, Intent::Confirmed(Confirm::Microphone(scope, 7)), |_| false).is_none());
        assert_eq!(microphone_readiness(&state, scope), Some(MicrophoneReadiness::Ready(8)));
        assert!(state.voice.call.as_ref().unwrap().muted);
        assert!(route_visible(&state, view, session, Intent::Scoped(scope, VoiceOp::Leave), |_| false).is_some());

        state.voice.call.as_mut().unwrap().speaker_problem = Some("fixture loss".into());
        state.voice_settings.readback.output_device.verified_route = None;
        let endpoints = [(None, "Default".into()), (Some("out".into()), "Fixture".into())];
        let feedback = device_route_feedback(&state, session, false, &endpoints);
        assert_eq!(call_playback_readout(&state, scope), Some(Unavailable));
        assert!(direct_device_retry(&feedback, true));
        assert!(!direct_device_retry(&feedback, false));
        let ticket = VoiceSettingsTicket { session, call: Some(scope), revision: 3, request: 4 };
        state.voice_settings.readback.output_device.pending = Some((ticket, None));
        let feedback = device_route_feedback(&state, session, false, &endpoints);
        assert_eq!(call_playback_readout(&state, scope), Some(Pending));
        assert!(!direct_device_retry(&feedback, true));
        state.voice_settings.readback.output_device.pending = None;
        state.voice.call.as_mut().unwrap().speaker_problem = None;
        assert_eq!(call_playback_readout(&state, scope), Some(Unverified));
        state.voice_settings.readback.output_device.verified_route = Some((scope, "out".into()));
        assert_eq!(call_playback_readout(&state, scope), Some(Ready));
        assert!(state.voice.call.as_ref().unwrap().muted);

        let row = device_row_id(session, direct_endpoint_scope(&state, view), 1, false);
        assert_ne!(row, device_row_id(session, Some(scope), 2, false));
        let next = VoiceCallScope { generation: scope.generation + 1, ..scope };
        state.voice_call_scope = Some(next);
        assert_eq!(direct_endpoint_scope(&state, view), Some(next));
        assert_ne!(row, device_row_id(session, Some(next), 1, false));
        assert_ne!(row, device_row_id(session, Some(scope), 1, true));
        assert_eq!(call_playback_readout(&state, next), Some(Unverified));
        assert!(route_visible(&state, view, session, Intent::Scoped(scope, VoiceOp::Leave), |_| false).is_none());
    }

    #[test]
    fn w52_voice_friend_readout_exact_private_free_call_and_playback() {
        use CallPlaybackReadout::*;
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope, view) = w40_mic_state(target);
            state.phase = client::state::Phase::LoggedIn;
            state.account = "fixture-account".into();
            state.voice_settings.readback.output_device.verified_route = Some((scope, "private-endpoint".into()));
            state.voice_settings.output = None;
            state.voice_settings.output_volume = 1.0;
            assert_eq!(call_playback_readout(&state, scope), Some(Ready));
            let label = |s: &State| voice_reader_label(s, view, scope, VoiceReaderControl::Playback);
            let spoken = label(&state).unwrap();
            assert!(spoken.contains(t!("In voice chat")));
            assert!(spoken.contains(t!("Microphone off")));
            assert!(spoken.contains(t!("Speakers or headphones")));
            assert!(!spoken.contains("private-endpoint") && !spoken.contains("fixture-account"));
            assert!(spoken.len() <= 512 && !spoken.chars().any(char::is_control));

            state.voice_settings.output_volume = 0.0;
            assert_eq!(call_playback_readout(&state, scope), Some(ZeroGain));
            assert!(label(&state).unwrap().contains("0%"));
            state.voice.call.as_mut().unwrap().deaf = true;
            let sound_off = label(&state).unwrap();
            assert!(sound_off.contains(t!("Sound off")) && sound_off.contains(t!("Turn sound back on")));
            state.voice.call.as_mut().unwrap().deaf = false;
            state.voice_settings.output_volume = 1.0;
            let ticket = VoiceSettingsTicket { session, call: Some(scope), revision: 5, request: 2 };
            state.voice_settings.readback.output_device.pending = Some((ticket, None));
            assert_eq!(call_playback_readout(&state, scope), Some(Pending));
            state.voice_settings.readback.output_device.pending = None;
            state.voice.call.as_mut().unwrap().speaker_problem = Some("private provider error".into());
            assert_eq!(call_playback_readout(&state, scope), Some(Unavailable));
            assert!(!label(&state).unwrap().contains("private provider error"));
            state.voice.call.as_mut().unwrap().speaker_problem = None;
            state.voice_settings.readback.output_device.verified_route =
                Some((VoiceCallScope { generation: scope.generation - 1, ..scope }, "old".into()));
            assert_eq!(call_playback_readout(&state, scope), Some(Unverified));

            let other = match view { View::Group(_) => View::Group(23), _ => View::Friend(Some(10)) };
            assert!(voice_reader_label(&state, other, scope, VoiceReaderControl::Leave).is_none());
            state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
            assert!(label(&state).is_none());
            let recovery = voice_reader_label(&state, view, scope, VoiceReaderControl::Leave).unwrap();
            assert!(recovery.contains(t!("Reconnecting audio…")));
            assert!(!recovery.contains(t!("Microphone off")) && !recovery.contains(t!("Speakers or headphones")));
            state.link = client::Link::Offline;
            assert!(voice_reader_label(&state, view, scope, VoiceReaderControl::Leave).is_none());
            state.link = client::Link::Online;
            state.voice_session_scope = Some(VoiceSessionScope { epoch: session.epoch + 1, ..session });
            assert!(voice_reader_label(&state, view, scope, VoiceReaderControl::Leave).is_none());
        }
    }

    #[test]
    fn w52_voice_friend_readout_zero_capture_or_reconnect_masks_old_activity() {
        let (mut state, session, scope, _) = w40_mic_state(CallTarget::Friend(9));
        state.voice_settings.push_to_talk = false;
        let mut old = model::voice::Participant {
            steam_id: session.account, talking: true, ..Default::default()
        };
        state.voice.call.as_mut().unwrap().muted = false;
        state.voice_settings.readback.capture = Some((scope, 2));
        state.voice_settings.readback.input_device.verified_route = Some((scope, "a".into()));
        state.voice_settings.input_volume = 1.0;
        let read = |s: &State, p: &model::voice::Participant|
            participant_label(s, scope, s.voice.call.as_ref().unwrap(), p);
        assert_eq!(read(&state, &old), t!("Talking"));
        state.voice_settings.input_volume = 0.0;
        assert_eq!(read(&state, &old), t!("In voice chat"));
        old.steam_id = 9;
        old.stream_revision = 4;
        old.muted = true;
        old.deaf = true;
        assert_eq!(read(&state, &old), t!("Muted"));
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert_eq!(read(&state, &old), call_phase_label(CallPhase::Reconnecting));
        assert_eq!(participant_sound_status(&state, state.voice.call.as_ref().unwrap(), &old), None);
    }


    #[test]
    fn w52_voice_persistence_status_independent_and_wrapped_before_following_controls() {
        use model::voice::VoicePersistField::*;
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        state.voice_settings.readback.persistence.stage(session, Input, 4, 1);
        state.voice_settings.readback.persistence.stage(session, OutputGain, 5, 2);
        assert!(state.voice_settings.readback.persistence.settle(session, 2, 5, false));
        let selected = persistence_label(&state, session, Input).unwrap();
        let applied = persistence_label(&state, session, OutputGain).unwrap();
        assert_eq!(selected, t!("Selected for this session; not saved."));
        assert_eq!(applied, t!("Applied this session; not saved."));
        assert!(persistence_label(&state, session, Output).is_none());
        assert!(persistence_label(&state, session, InputGain).is_none());
        let options = devices(&state.voice_devices.as_ref().unwrap().0);
        assert_eq!(device_route_feedback(&state, session, true, &options).status, DeviceRouteStatus::SelectedUnverified);
        state.voice_settings.readback.persistence.settle(session, 3, 5, true);
        assert!(persistence_label(&state, session, Input).is_none());
        assert!(persistence_label(&state, session, OutputGain).is_none());
        state.voice_settings.readback.persistence.stage(session, Input, 6, 4);
        state.voice_settings.readback.revision = 6;
        state.voice_settings.readback.persistence.settle(session, 4, 6, false);
        let next = VoiceSessionScope { account: session.account, epoch: session.epoch + 1 };
        state.voice_session_scope = Some(next);
        assert!(persistence_label(&state, next, Input).is_none());

        // Actual stage_text measures complete text and advances following
        // controls. Long localized reason does not create a focus target.
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.42, 1.5] {
                for width in [220.0, 360.0, 684.0] {
                    let surface = VoiceSurface { view: View::Friend(Some(9)), visit: 1, session: Some(session),
                        call: Some(call), call_presentation: Some((CallPhase::InCall, false)), room_lease: None, review: None };
                    let mut panel = Panel { reader_offer: None, left: 10.0, width, y: 20.0, scale,
                        input_blocked: false, clip: Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 900.0)),
                        gate: VoiceGate::new(None, surface, 1, true, false), touch_scroll: false, scroll_key: String::new(),
                        member_manual_scroll: false, member_scroll_in_flight: false, group_member_focus: None };
                    for label in [selected, applied, "Cette preference est appliquee pour cette session, mais elle reste non enregistree."] {
                        let y = panel.y;
                        let galley = voice_wrapped_text(ui, label, w::font_medium(17.0 * scale), width, 8);
                        assert!(!galley.elided && galley.size().x <= width + 1.0);
                        panel.stage_text(ui, label, false);
                        assert!(panel.y >= y + galley.size().y + 21.9 * scale);
                        assert!(panel.y > y + 7.0 * scale + galley.size().y);
                    }
                    assert!(panel.gate.next.rows.is_empty());
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_voice_friend_readout_long_status_stays_above_volume_hit_targets() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.42, 1.5] {
                for width in [180.0, 254.0, 684.0] {
                    let origin = pos2(21.0, 35.0);
                    let action = "Включить звук голосового чата";
                    let status = "Динамики или наушники: подключение не подтверждено";
                    let card = VoiceCardLayout::new(ui, width, 480.0, scale, action, None, Some(status));
                    let sound_hit = action_hit_rect(Rect::from_min_size(origin, vec2(width, card.height)));
                    let status = card.value.as_ref().unwrap();
                    assert!(sound_hit.contains_rect(Rect::from_min_size(origin + card.value_pos, status.size())));
                    if width <= 254.0 {
                        assert!(!card.value_inline);
                        assert!(card.title_pos.y + card.title.size().y < card.value_pos.y);
                    }
                    let name = "Synthetic Long Voice Room · Étage supérieur 南門 ".repeat(18);
                    let volume = MemberGainLayout::new(ui, pos2(origin.x, sound_hit.bottom() + 5.0 * scale),
                        width, 480.0, scale, &name);
                    for hit in [volume.minus, volume.plus] {
                        assert!(hit.width() >= paint::MIN_HIT_TARGET_PX && hit.height() >= paint::MIN_HIT_TARGET_PX);
                        assert!(!sound_hit.intersects(hit) && !volume.name_rect.shrink(0.1).intersects(hit));
                    }
                    assert!(!volume.minus.intersects(volume.plus));
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w50_voice_device_picker_keeps_every_endpoint_and_cancel_in_short_aperture() {
        // The previous fixed 72px rows needed 291px for an interior page
        // at 150%, even when the viewport was only 220px high.
        for scale in [1.0, 1.25, 1.42, 1.5] {
            for width in [200.0, 320.0, 684.0] {
                for height in [132.0, 149.0, 175.0, 176.0, 220.0, 291.0, 480.0] {
                    let clip = Rect::from_min_size(pos2(21.0, 38.0), vec2(width, height));
                    for count in [1usize, 2, 3, 9, 27] {
                        let layout = DevicePickerLayout::new(clip, scale, count).expect("usable aperture");
                        assert!(layout.step >= paint::MIN_HIT_TARGET_PX);
                        assert!(layout.width <= width && layout.per_page > 0);
                        if layout.compact_nav { assert!(layout.width * 0.5 >= paint::MIN_HIT_TARGET_PX); }
                        let pages = count.div_ceil(layout.per_page);
                        let mut reached = 0;
                        for page in 0..pages {
                            let items = (count - page * layout.per_page).min(layout.per_page);
                            let card_height = layout.height(items, page > 0, page + 1 < pages);
                            assert!(card_height <= height + 0.01, "{layout:?}: {count} options at {width}x{height}");
                            reached += items;
                        }
                        assert_eq!(reached, count);
                    }
                }
            }
        }
        assert!(DevicePickerLayout::new(
            Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0)), 1.5, 27).is_none());
    }

    #[test]
    fn w52_voice_long_caller_keeps_both_decisions_in_the_invite_aperture() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let name = "SyntheticLongCallerIdentity".repeat(24);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let width = 254.0;
            for (identity, height) in [(name.as_str(), 220.0), (name.as_str(), 350.0), ("Ada", 480.0)] {
                let (heading, s) = voice_invite_heading(ui, width, height, 1.5,
                    identity, "Answer", "Decline");
                let answer = VoiceCardLayout::new(ui, width, height, s, "Answer", None, None);
                let decline = VoiceCardLayout::new(ui, width, height, s, "Decline", None, None);
                assert!(answer.height >= paint::MIN_HIT_TARGET_PX && decline.height >= paint::MIN_HIT_TARGET_PX);
                assert!(!answer.title.elided && !decline.title.elided);
                assert!(heading.size().y + answer.height + decline.height + 71.0 * s <= height);
                if identity == "Ada" {
                    assert!(!heading.elided);
                    assert_eq!(s, 1.5);
                } else {
                    assert!(heading.elided);
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w50_voice_review_compacts_without_eliding_disclosure_or_shrinking_hit_targets() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let name = "SyntheticChannelLongUnbrokenTitle".repeat(30);
        let description = "Start voice in listening mode? Your microphone stays off.";
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for measured_height in [220.0, 280.0, 480.0] {
                let width = 254.0;
                let requested = 1.5;
                let fitted = voice_review_fit_scale(ui, width, measured_height, requested, &name, description);
                let (title, disclosure) = voice_review_galleys(ui, width, measured_height, fitted, &name, description);
                let button = (56.0 * fitted).max(paint::MIN_HIT_TARGET_PX);
                let total = title.size().y + disclosure.size().y + 2.0 * button + 49.0 * fitted;
                assert!(!disclosure.elided && total <= measured_height && button >= paint::MIN_HIT_TARGET_PX);
                if measured_height == 480.0 { assert_eq!(fitted, requested); }
                if measured_height == 220.0 { assert!(fitted < requested); }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_room_review_group_cannot_consume_channel_or_controls() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let channel = "Squad 08";
        let group = "SyntheticUnbrokenGroupName".repeat(40);
        let description = "Start voice in listening mode? Your microphone stays off.";
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for width in [200.0, 254.0, 480.0] {
                for height in [220.0, 360.0, 480.0] {
                    for scale in [1.0, 1.25, 1.42, 1.5] {
                        let RoomReviewLayout { scale: s, text_step, title, disclosure, group } =
                            RoomReviewLayout::new(ui, width, height, scale, channel, description, Some(&group));
                        let button = (56.0 * s).max(paint::MIN_HIT_TARGET_PX);
                        let usable = room_review_required_height(s, text_step, title.size().y, disclosure.size().y);
                        assert_eq!(title.text(), channel);
                        assert!(!title.elided && !disclosure.elided && usable <= height,
                            "room review at {width}x{height}, requested {scale}, fitted {s}, needs {usable}");
                        assert!(button >= paint::MIN_HIT_TARGET_PX);
                        if height == 480.0 { assert!(group.is_some()); }
                        if let Some(group) = group {
                            assert_eq!(group.rows.len(), 1);
                            assert!(group.elided);
                            assert!(usable + group.size().y + 3.0 * s <= height + 0.01);
                        }
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_room_review_reserves_whole_channel_and_both_actions_in_clipped_aperture() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let group = "SyntheticVeryLongGroupName".repeat(40);
        let channel = "Squad 08 – Workshop North Annex / Salle vocale 2";
        let disclosure = "Start voice in listening mode? Your microphone stays off.";
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for (width, outer_height, requested) in [(200.0, 240.0, 1.5), (236.0, 270.0, 1.42), (480.0, 420.0, 1.25)] {
                let inset = 12.0 * requested;
                let clip = Rect::from_min_size(pos2(18.0, 31.0), vec2(width, outer_height));
                let RoomReviewLayout { scale: s, text_step, title, disclosure: desc, group } =
                    RoomReviewLayout::new(ui, width, outer_height - inset, requested, channel, disclosure, Some(&group));
                assert_eq!(title.text(), channel);
                assert_eq!(desc.text(), disclosure);
                assert!(!title.elided && !desc.elided);
                let group_height = group.map_or(0.0, |line| line.size().y + 3.0 * s);
                let y = clip.top() + inset;
                let heading = Rect::from_min_size(pos2(clip.left(), y + 7.0 * s), title.size());
                let text = Rect::from_min_size(pos2(clip.left(),
                    heading.bottom() + text_step * s + group_height), desc.size());
                let button_size = vec2(width, (56.0 * s).max(paint::MIN_HIT_TARGET_PX));
                let cancel = Rect::from_min_size(
                    pos2(clip.left(), text.bottom() + (text_step - 7.0) * s), button_size);
                let apply = Rect::from_min_size(pos2(clip.left(), cancel.bottom() + 5.0 * s), button_size);
                assert!(heading.bottom() < text.top() && text.bottom() < cancel.top());
                assert!(clip.contains_rect(cancel));
                assert!(VoicePaint { rect: apply, clip, review: Some(heading.union(text)) }.fully_visible());
                assert!(cancel.height() >= paint::MIN_HIT_TARGET_PX && !cancel.intersects(apply));
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_room_review_uses_real_faces_and_keeps_full_text_at_the_floor() {
        let channel = "协作语音频道 – Workshop North / 2";
        let disclosure = "以仅接听模式加入？麦克风保持关闭。 Your microphone stays off.";
        for themed in [false, true] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            if themed { ui::install_fonts(&ctx); }
            let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
                let width = 199.25;
                let height = 235.0;
                for requested in [1.0, 1.42, 1.5] {
                    let fitted = RoomReviewLayout::new(ui, width, height, requested,
                        channel, disclosure, Some("Optional group"));
                    let expected_heading = if themed { w::font_bold(1.0).family }
                        else { egui::FontFamily::Proportional };
                    let expected_body = if themed { w::font_medium(1.0).family }
                        else { egui::FontFamily::Proportional };
                    assert_eq!(fitted.title.job.sections[0].format.font_id.family, expected_heading);
                    assert_eq!(fitted.disclosure.job.sections[0].format.font_id.family, expected_body);
                    let needed = room_review_required_height(fitted.scale, fitted.text_step,
                        fitted.title.size().y, fitted.disclosure.size().y);
                    assert!(!fitted.title.elided && !fitted.disclosure.elided
                        && fitted.title.size().x <= width && fitted.disclosure.size().x <= width
                        && needed <= height);

                    // This clip cannot contain two 44pt targets even without
                    // any text, but the scrollable content is not truncated.
                    let tiny = RoomReviewLayout::new(ui, width, 70.0, requested,
                        channel, disclosure, Some("Optional group"));
                    assert_eq!(tiny.title.text(), channel);
                    assert_eq!(tiny.disclosure.text(), disclosure);
                    assert!(!tiny.title.elided && !tiny.disclosure.elided && tiny.group.is_none());
                    assert!(room_review_required_height(tiny.scale, tiny.text_step,
                        tiny.title.size().y, tiny.disclosure.size().y) > 70.0);
                }
            });
            textures.finish(&mut out);
        }
    }

    #[test]
    fn w50_voice_restore_bookmark_survives_fenced_registration_and_reveals_real_origin() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        let origin = voice_id(("fixture", "origin"));
        let fallback = voice_id(("fixture", "fallback"));
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 240.0));
        let first = Rect::from_min_size(pos2(10.0, 10.0), vec2(100.0, 52.0));
        let later = Rect::from_min_size(pos2(10.0, 280.0), vec2(100.0, 52.0));
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.focus.begin(ui, None, false);
            bp.focus.item(ui, fallback, first, screen, Place::Page);
            return_to_row(&mut bp, origin);
            bp.focus.end(&[origin], fallback);
            assert_eq!(bp.focus.current, Some(fallback)); // origin is fenced from this paint
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
            bp.preferred = None; // same frame reset as the host
            bp.focus.begin(ui, None, false);
            restore_dismissed_origin(&mut bp, origin);
            bp.focus.item(ui, fallback, first, screen, Place::Page);
            bp.focus.item(ui, origin, later, screen, Place::Page);
            bp.focus.end(&[origin], fallback);
            assert_eq!(bp.focus.current, Some(origin));
            assert!(bp.focus.moved, "host must scroll the restored offscreen target");
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w44_voice_card_keeps_identity_member_count_and_action_in_the_measured_rect() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let name = "语音频道AlphaLongUnbrokenTitleНастольныйКанал";
        let count = "В голосовом канале 125 участников";
        let action = "Присоединиться к голосовому каналу";
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.5] {
                for width in [254.0, 684.0] {
                    let c = VoiceCardLayout::new(ui, width, 480.0, s, name, Some(count), Some(action));
                    let detail = c.detail.as_ref().expect("always shown, including a passive room");
                    let value = c.value.as_ref().expect("action label remains visible");
                    assert!(!c.title.elided && !detail.elided && !value.elided);
                    assert_eq!(c.value_inline, width > 600.0);
                    let rect = Rect::from_min_size(pos2(39.0, 21.0), vec2(width, c.height));
                    let name_rect = Rect::from_min_size(rect.min + c.title_pos, c.title.size());
                    let detail_rect = Rect::from_min_size(rect.min + c.detail_pos, detail.size());
                    let action_rect = Rect::from_min_size(rect.min + c.value_pos, value.size());
                    for field in [name_rect, detail_rect, action_rect] { assert!(rect.contains_rect(field)); }
                    assert!(name_rect.bottom() < detail_rect.top());
                    if c.value_inline {
                        assert!(name_rect.right().max(detail_rect.right()) < action_rect.left());
                    } else {
                        assert!(detail_rect.bottom() < action_rect.top());
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w48_voice_confirmation_long_identity_disclosure_and_controls_share_one_view() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let name = "SyntheticChannelLongUnbrokenTitle".repeat(30);
        let description = "Answer in listening mode? Your microphone stays off.";
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for s in [1.0, 1.5] {
                for width in [254.0, 684.0] {
                    let view_height = 480.0;
                    let (title, disclosure) = voice_review_galleys(ui, width, view_height, s, &name, description);
                    let row_h = (56.0 * s).max(paint::MIN_HIT_TARGET_PX);
                    let required = title.size().y + disclosure.size().y + 44.0 * s + 2.0 * row_h + 5.0 * s;
                    assert!(required <= view_height);
                    assert!(!disclosure.elided && title.size().x <= width && disclosure.size().x <= width);
                    let heading = Rect::from_min_size(pos2(0.0, 0.0), title.size());
                    let explanation = Rect::from_min_size(pos2(0.0, heading.bottom() + 22.0 * s), disclosure.size());
                    let apply = Rect::from_min_size(pos2(0.0, explanation.bottom() + 22.0 * s + row_h + 5.0 * s),
                        vec2(width, row_h));
                    let review = heading.union(explanation);
                    let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, view_height));
                    assert!(VoicePaint { rect: apply, clip, review: Some(review) }.fully_visible());
                    let clipped_heading = clip.with_min_y(explanation.top());
                    assert!(!VoicePaint { rect: apply, clip: clipped_heading, review: Some(review) }.fully_visible());
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w44_voice_card_reveals_only_same_witness_and_rearms_after_a_fresh_paint() {
        let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(300.0, 200.0));
        let paint = |y| VoicePaint { rect: Rect::from_min_size(pos2(15.0, y), vec2(260.0, 80.0)),
            clip, review: None };
        let prior = paint(80.0);
        let below = paint(155.0);
        let revealed = paint(100.0);
        assert!(voice_card_reveal(Some(prior), below, true));
        assert!(!voice_card_reveal(Some(prior), below, false)); // manual scroll or pointer
        assert!(!voice_card_reveal(None, below, true)); // a different visit/target
        assert!(!voice_card_reveal(Some(prior), revealed, true));

        let surface = VoiceSurface { view: View::Group(22), visit: 7, session: None, call: None,
            call_presentation: None, room_lease: None, review: None };
        let id = voice_id(("synthetic-room-ticket", 8));
        let mut first = VoiceGate::new(None, surface, 5, true, false);
        assert!(!first.observe(id, prior, &[], false).ready);
        let mut reflow = VoiceGate::new(Some(first.next.clone()), surface, 6, true, false);
        let clipped = reflow.observe(id, below, &[], false);
        assert!(!reflow.permit(&clipped, false, false));
        let mut next = VoiceGate::new(Some(reflow.next), surface, 7, true, false);
        let shown = next.observe(id, revealed, &[], false);
        assert!(!next.permit(&shown, false, false));
        let mut later = VoiceGate::new(Some(next.next.clone()), surface, 8, true, false);
        let stable = later.observe(id, revealed, &[], false);
        assert!(later.permit(&stable, false, false));

        let other = VoiceSurface { visit: 8, ..surface };
        let mut stale = VoiceGate::new(Some(next.next), other, 8, true, false);
        let witness = stale.observe(id, revealed, &[], false);
        assert!(!stale.permit(&witness, false, false));
    }

    fn scope(account: u64, epoch: u64, generation: u64) -> VoiceCallScope {
        VoiceCallScope { session: VoiceSessionScope { account, epoch }, generation, target: CallTarget::Friend(9) }
    }
    fn w36_room() -> CallTarget { CallTarget::Room { group: 22, room: 8 } }

    fn w52_current_rooms(state: &mut State) {
        state.chat_groups.insert(22, model::ChatGroup {
            id:22, rooms:vec![
                model::ChatRoomChannel { id:8, voice_allowed:true, ..Default::default() },
                model::ChatRoomChannel { id:9, voice_allowed:true, ..Default::default() },
            ], ..Default::default()
        });
    }

    fn w36_place(session: VoiceSessionScope) -> FeedbackPlace {
        FeedbackPlace { view: View::Group(22), session, visit: 11, frame: 50 }
    }

    #[test]
    fn ui_w36_voice_ended_feedback_stays_with_original_visit_and_call() {
        let (mut state, session, original) = w17_state(w36_room());
        let place = w36_place(session);
        let (seen, ended, rejected) = VoiceFeedback::observe(place, None, &state);
        assert_eq!(call_in_view(&state, place.view).unwrap().1, original);
        assert_eq!(ended, None);
        assert!(!rejected);

        // The actor can publish Ended/Scope(None) before its empty snapshot.
        state.voice_call_scope = None;
        state.voice_ended = Some(CallEnd::Failed("private fixture detail".into()));
        let next = FeedbackPlace { frame: 51, ..place };
        let (shown, end, _) = VoiceFeedback::observe(next, seen, &state);
        assert!(call_in_view(&state, place.view).is_none());
        assert_eq!(end, Some(EndNotice::Failed));
        assert_ne!(end.unwrap().label(), "private fixture detail");
        for interrupted in [
            FeedbackPlace { view: View::Group(23), ..next },
            FeedbackPlace { visit: 12, ..next },
            FeedbackPlace { frame: 52, ..next },
        ] {
            let (marker, end, rejection) = VoiceFeedback::observe(interrupted, seen, &state);
            assert!(marker.is_none() && end.is_none() && !rejection);
        }
        state.voice.call = None;
        assert_eq!(VoiceFeedback::observe(FeedbackPlace { frame: 52, ..next }, shown, &state).1,
            Some(EndNotice::Failed));
        // A new generation of the same room ignores an older receipt.
        let (rejoined, _, _) = w17_state(w36_room());
        state.voice.call = rejoined.voice.call;
        state.voice_call_scope = Some(VoiceCallScope { generation: original.generation + 1, ..original });
        assert_eq!(VoiceFeedback::observe(FeedbackPlace { frame: 52, ..next }, shown, &state).1, None);

        // Without the matching session, even the old owner/target is powerless.
        state.voice_session_scope = Some(VoiceSessionScope { epoch: session.epoch + 1, ..session });
        assert!(VoiceFeedback::observe(next, seen, &state).0.is_none());
    }

    #[test]
    fn ui_w36_voice_unscoped_rejection_needs_fresh_local_request() {
        let (mut state, session, _) = w17_state(CallTarget::Friend(9));
        state.voice.call = None;
        state.voice_call_scope = None;
        state.voice_ended = Some(CallEnd::Declined);
        state.voice_problem = Some("previous attempt".into());
        let place = FeedbackPlace { view:View::Friend(Some(9)), ..w36_place(session) };
        assert!(!VoiceFeedback::observe(place, None, &state).2);
        let attempt = Some(VoiceFeedback::new(place, CallTarget::Friend(9), None, &state, true));
        let next = FeedbackPlace { frame: 51, ..place };
        let (attempt, ended, rejected) = VoiceFeedback::observe(next, attempt, &state);
        assert_eq!(ended, None);
        assert!(!rejected);

        state.voice_ended = None;
        state.voice_problem = None;
        let next = FeedbackPlace { frame: 52, ..place };
        let (attempt, _, _) = VoiceFeedback::observe(next, attempt, &state);
        state.voice_problem = Some("new unscoped error".into());
        let next = FeedbackPlace { frame: 53, ..place };
        assert!(VoiceFeedback::observe(next, attempt, &state).2);
        assert!(!VoiceFeedback::observe(
            FeedbackPlace { view: View::Group(23), ..next }, attempt, &state).2);
        state.voice_problem = None;
        state.voice_ended = Some(CallEnd::NoAnswer);
        assert_eq!(VoiceFeedback::observe(next, attempt, &state).1, Some(EndNotice::NoAnswer));
    }

    #[test]
    fn ui_w36_voice_reconnect_kick_and_rejoin_keep_only_current_exit_and_activity() {
        let target = w36_room();
        let (mut state, session, old) = w17_state(target);
        let mut remote = model::voice::Participant { steam_id: 9, talking: true, ..Default::default() };
        state.voice_settings.readback.output_device.verified_route = Some((old, "a".into()));
        let label = |state: &State, remote: &model::voice::Participant|
            participant_label(state, old, state.voice.call.as_ref().unwrap(), remote);
        assert_eq!(label(&state, &remote), t!("In voice chat"));
        remote.stream_revision = 4;
        assert_eq!(label(&state, &remote), t!("Talking"));
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert_eq!(label(&state, &remote), call_phase_label(CallPhase::Reconnecting));

        let view = View::Group(22);
        assert!(call_in_view(&state, View::Group(23)).is_none());
        assert!(call_in_view(&state, View::Friend(None)).is_none());
        assert!(!target_allowed(&state, target), "simulate losing the group roster while the call is retiring");
        assert_eq!(call_in_view(&state, view).unwrap().1, old);
        for op in [VoiceOp::Leave, VoiceOp::SetMuted(true)] {
            assert!(matches!(route(&state, session, Intent::Scoped(old, op), |_| false),
                Some(Command::VoiceScoped(scope, _)) if scope == old));
        }
        assert!(route(&state, session, Intent::Scoped(old, VoiceOp::SetDeaf(true)), |_| false).is_none());
        state.voice_call_scope = None;
        assert!(call_in_view(&state, view).is_none());
        assert!(route(&state, session, Intent::Scoped(old, VoiceOp::Leave), |_| false).is_none());
        let next = VoiceCallScope { generation: old.generation + 1, ..old };
        state.voice_call_scope = Some(next);
        assert_eq!(call_in_view(&state, view).unwrap().1, next);
        assert!(route(&state, session, Intent::Scoped(old, VoiceOp::SetMuted(true)), |_| false).is_none());
        assert!(matches!(route(&state, session, Intent::Scoped(next, VoiceOp::Leave), |_| false),
            Some(Command::VoiceScoped(scope, VoiceOp::Leave)) if scope == next));
    }

    #[test]
    fn w46_voice_activity_requires_the_current_direction_and_room_receipt() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, old, _) = w40_mic_state(target);
            state.voice_settings.push_to_talk = false;
            let own = model::voice::Participant { steam_id: session.account, talking: true,
                ..Default::default() };
            let remote = model::voice::Participant { steam_id: 9, stream_revision: 4,
                talking: true, ..Default::default() };
            let label = |s: &State, scope, person: &model::voice::Participant|
                participant_label(s, scope, s.voice.call.as_ref().unwrap(), person);
            state.voice.call.as_mut().unwrap().muted = false;
            state.voice_settings.readback.capture = Some((old, 8));
            // A grant alone or a saved device is not physical media.
            assert_eq!(label(&state, old, &own), t!("In voice chat"));
            assert_eq!(label(&state, old, &remote), t!("In voice chat"));
            state.voice_settings.readback.input_device.verified_route = Some((old, "a".into()));
            state.voice_settings.readback.output_device.verified_route = Some((old, "a".into()));
            assert_eq!(label(&state, old, &own), t!("Talking"));
            assert_eq!(label(&state, old, &remote), t!("Talking"));

            // Independent input route close can precede State/Muted; old PCM
            // or remote playback must not claim this local mic is speaking.
            state.voice_settings.readback.input_device.verified_route = None;
            assert_eq!(label(&state, old, &own), t!("In voice chat"));
            assert_eq!(label(&state, old, &remote), t!("Talking"));
            state.voice_call_scope = Some(VoiceCallScope { generation: old.generation + 1, ..old });
            let next = state.voice_call_scope.unwrap();
            assert_eq!(label(&state, next, &own), t!("In voice chat"));
            assert_eq!(label(&state, next, &remote), t!("In voice chat"));
            state.voice_settings.readback.input_device.verified_route = Some((next, "a".into()));
            state.voice_settings.readback.output_device.verified_route = Some((next, "a".into()));
            assert_eq!(label(&state, next, &own), t!("In voice chat"), "old capture revision");
            state.voice_settings.readback.capture = Some((next, 9));
            assert_eq!(label(&state, next, &own), t!("Talking"));
            assert_eq!(label(&state, next, &remote), t!("Talking"));

            // Keep explicit local listening preference separate from remote
            // microphone status. A stale active sample cannot defeat it.
            state.voice_settings.people_muted.insert(remote.steam_id);
            assert_eq!(label(&state, next, &remote), t!("In voice chat"));
            assert_eq!(label(&state, next, &own), t!("Talking"));
            state.voice_settings.people_muted.clear();
            state.voice_settings.set_volume(remote.steam_id, 0.0);
            assert_eq!(label(&state, next, &remote), t!("In voice chat"));
            state.voice_settings.set_volume(remote.steam_id, 1.0);
            state.voice_settings.output_volume = 0.0;
            assert_eq!(label(&state, next, &remote), t!("In voice chat"));
            state.voice_settings.output_volume = 1.0;
            state.voice.call.as_mut().unwrap().deaf = true;
            assert_eq!(label(&state, next, &remote), t!("In voice chat"));
            assert_eq!(label(&state, next, &own), t!("Talking"));
            assert_eq!(participant_sound_status(&state, state.voice.call.as_ref().unwrap(), &own),
                Some(t!("Sound off")));
            state.voice.call.as_mut().unwrap().deaf = false;
            state.voice.call.as_mut().unwrap().speaker_problem = Some("fixture".into());
            assert_eq!(label(&state, next, &remote), t!("In voice chat"));
            state.voice.call.as_mut().unwrap().speaker_problem = None;
            state.voice_settings.output = Some("b".into());
            assert_eq!(label(&state, next, &remote), t!("In voice chat"));
            state.voice_settings.output = Some("a".into());
            state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
            assert_eq!(label(&state, next, &remote), call_phase_label(CallPhase::Reconnecting));
            assert_eq!(label(&state, next, &own), call_phase_label(CallPhase::Reconnecting));
            state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
            state.voice_settings.readback.session = Some(VoiceSessionScope {
                epoch: session.epoch + 1, ..session
            });
            assert_eq!(label(&state, next, &remote), t!("Not confirmed"));
            assert_eq!(label(&state, next, &own), t!("Not confirmed"));
        }
    }

    #[test]
    fn w52_voice_participant_status_columns_do_not_overlap() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for width in [254.0, 684.0] {
                    let card = VoiceCardLayout::new(ui, width, 480.0, scale,
                        "FixtureLongParticipantName_01234567890123456789",
                        Some(t!("Talking")), Some(t!("Sound off")));
                    let detail = card.detail.as_ref().unwrap();
                    let sound = card.value.as_ref().unwrap();
                    assert!(!detail.elided && !sound.elided);
                    let bounds = [
                        Rect::from_min_size(pos2(card.title_pos.x, card.title_pos.y), card.title.size()),
                        Rect::from_min_size(pos2(card.detail_pos.x, card.detail_pos.y), detail.size()),
                        Rect::from_min_size(pos2(card.value_pos.x, card.value_pos.y), sound.size()),
                    ];
                    let card_bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, card.height));
                    assert!(bounds.iter().all(|r| card_bounds.contains_rect(*r)));
                    for (i, field) in bounds.iter().enumerate() {
                        assert!(bounds[i + 1..].iter().all(|other| !field.intersects(*other)));
                    }
                }
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_group_member_scroll_high_scale_reveals_identity_and_command() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        ctx.set_pixels_per_point(1.5);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for width in [254.0, 684.0] {
                let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(width, 400.0));
                let name = "#23 · Teste Nom multilingue très long, имя участника, かな名前";
                let mute = VoiceCardLayout::new(ui, width, clip.height(), 1.5, name,
                    Some("Mute for me"), Some("Muted"));
                assert!(!mute.detail.as_ref().unwrap().elided && !mute.value.as_ref().unwrap().elided);
                let card = Rect::from_min_size(clip.min, vec2(width, mute.height));
                assert!(clip.contains_rect(card));
                mute.paint(ui, card, clip, true, true, false);
                let layout = MemberGainLayout::new(ui, pos2(0.0, -27.0), width, 400.0, 1.5, name);
                let hit = action_hit_rect(layout.plus);
                let need = hit.union(layout.name_rect);
                assert!(clip.contains_rect(hit) && !clip.contains_rect(need));
                assert!(!VoicePaint { rect: hit, clip, review: Some(layout.name_rect) }.fully_visible());
                assert!(super::super::group_voice::member_reveal(None, need, clip, true));
                assert!(!super::super::group_voice::member_reveal(None, need, clip, false));
                let old = need.translate(vec2(0.0, 35.0));
                assert!(super::super::group_voice::member_reveal(Some((old, clip)), need, clip, false));
                let mut scroll = crate::bigpicture::focus::Scroller::default();
                scroll.pos = 100.0;
                scroll.target = scroll.pos;
                let start = need.top() + scroll.pos;
                scroll.reveal(start, start + need.height(), clip.height(), 18.0);
                let shift = vec2(0.0, scroll.pos - scroll.target);
                assert!(VoicePaint { rect: hit.translate(shift), clip,
                    review: Some(layout.name_rect.translate(shift)) }.fully_visible());
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_group_member_scroll_back_keeps_exact_same_member_visit() {
        let (_, owner, scope) = w17_state(CallTarget::Room { group: 50, room: 20 });
        let who = 41;
        let origin = group_member_origin(scope, 7, who);
        let key = member_controls_id(scope, 7, who);
        let control = key.with("volume").with("up");
        let sibling = member_controls_id(scope, 7, 42).with("volume").with("up");
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0));
        let f = GroupMemberFocus { scope, visit: 7, frame: 40, who,
            control, origin, required: bounds, clip: bounds };
        assert_eq!(f.back(50, owner, 7, 41, Some(control)), Some(origin));
        assert_eq!(f.back(50, owner, 7, 41, Some(sibling)), None);
        assert_eq!(f.back(50, owner, 7, 41, Some(origin)), None);
        assert_eq!(f.back(50, owner, 8, 41, Some(control)), None);
        assert_eq!(f.back(51, owner, 7, 41, Some(control)), None);
        assert_eq!(f.back(50, owner, 7, 42, Some(control)), None);
        assert!(!f.current(VoiceCallScope { target: CallTarget::Room { group: 50, room: 22 }, ..scope }, 7, 41));
    }

    #[test]
    fn m25l_removed_group_member_returns_to_current_call_not_neighbor() {
        let (mut state, _, scope, view) = w40_mic_state(w36_room());
        assert!(matches!(view, View::Group(_)));
        let origin = group_member_origin(scope, 7, 41);
        let control = member_controls_id(scope, 7, 41).with("volume").with("up");
        let sibling = group_member_origin(scope, 7, 42);
        let bounds = Rect::from_min_size(pos2(0.0, 0.0), vec2(200.0, 100.0));
        let focus = GroupMemberFocus { scope, visit: 7, frame: 40, who: 41,
            control, origin, required: bounds, clip: bounds };
        let member = |steam_id| model::voice::Participant {steam_id, stream_revision: 5, ..Default::default()};
        state.voice.call.as_mut().unwrap().people = vec![member(41), member(42)];
        assert_eq!(focus.retired_destination(&state, scope, 7, 41, Some(control)), None);
        state.voice.call.as_mut().unwrap().people.reverse();
        assert_eq!(focus.retired_destination(&state, scope, 7, 41, Some(origin)), None);
        state.voice.call.as_mut().unwrap().people.push(member(41));
        let destination = leave_row_id(scope, 7);
        assert_eq!(focus.retired_destination(&state, scope, 7, 41, Some(control)), Some(destination));
        state.voice.call.as_mut().unwrap().people = vec![member(42)];
        for focused in [control, origin] {
            assert_eq!(focus.retired_destination(&state, scope, 7, 41, Some(focused)), Some(destination));
        }
        assert_eq!(focus.retired_destination(&state, scope, 7, 41, Some(sibling)), None);
        state.voice.call.as_mut().unwrap().people.clear();
        assert_eq!(focus.retired_destination(&state, scope, 7, 41, Some(control)), Some(destination));
        assert_eq!(focus.retired_destination(&state, scope, 8, 41, Some(control)), None);
        assert_eq!(focus.retired_destination(&state, scope, 7, 42, Some(control)), None);
        // Losing the room permission also retires the old member even if
        // the actor temporarily retains the participant snapshot.
        let saved_rooms = state.chat_groups.clone();
        state.chat_groups.clear();
        state.voice.call.as_mut().unwrap().people = vec![member(41)];
        assert_eq!(focus.retired_destination(&state, scope, 7, 41, Some(control)), Some(destination));
        state.chat_groups = saved_rooms;
        let replacement = VoiceCallScope { generation: scope.generation + 1, ..scope };
        state.voice_call_scope = Some(replacement);
        assert_eq!(focus.retired_destination(&state, replacement, 7, 41, Some(control)), None);
        assert_eq!(focus.retired_destination(&state, scope, 7, 41, Some(control)), None);
        let summary = GroupMemberFocus { control: origin, ..focus };
        let CallTarget::Room { group, .. } = scope.target else { unreachable!() };
        assert_eq!(summary.back(group, scope.session, 7, 41, Some(origin)), None);
    }

    #[test]
    fn m25l_member_return_fence_cannot_activate_destination_on_old_release() {
        use egui::TouchPhase::{Start, End};
        let (_, session, scope, view) = w40_mic_state(w36_room());
        let surface = VoiceSurface { view, visit: 7, session: Some(session), call: Some(scope), ..w26_surface() };
        let destination = leave_row_id(scope, 7);
        let old_control = member_controls_id(scope, 7, 41).with("volume").with("up");
        let paint = w26_paint();
        let mut first = VoiceGate::new(None, surface, 1, true, false);
        first.observe(destination, paint, &[], false);
        first.observe(old_control, paint, &[], false);
        let mut down = VoiceGate::new(Some(first.next), surface, 2, true, false);
        assert!(down.observe(old_control, paint, &[w26_touch(1, Start, paint.rect.center())], false).held);
        let mut returned = VoiceGate::new(Some(down.next), surface, 3, true, false);
        returned.moving = true;
        let proof = returned.observe(destination, paint, &[w26_touch(1, End, paint.rect.center())], false);
        assert!(!returned.permit(&proof, true, false));
        assert!(!returned.permit(&proof, false, false));
        let mut settled = VoiceGate::new(Some(returned.next), surface, 4, true, false);
        let proof = settled.observe(destination, paint, &[], false);
        assert!(!settled.permit(&proof, false, false));
        let mut fresh = VoiceGate::new(Some(settled.next), surface, 5, true, false);
        let proof = fresh.observe(destination, paint, &[], false);
        assert!(fresh.permit(&proof, false, false));
    }

    #[test]
    fn m25l_group_friend_transfer_and_same_room_rejoin_require_fresh_direction() {
        let (mut state, session, old, group_view) = w40_mic_state(w36_room());
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.friends.insert(9, Relationship::Friend);
        let friend_view = View::Friend(Some(9));
        state.voice_settings.readback.capture = Some((old, 5));
        state.voice_settings.readback.output_device.verified_route = Some((old, "a".into()));
        state.voice_settings.output_volume = 1.0;
        assert_eq!(microphone_readiness(&state, old), Some(MicrophoneReadiness::Ready(5)));
        assert_eq!(call_playback_readout(&state, old), Some(CallPlaybackReadout::Ready));
        assert!(route_visible(&state, friend_view, session, Intent::Confirmed(Confirm::Microphone(old, 5)), |_| false).is_none());
        assert!(route_visible(&state, group_view, session, Intent::Scoped(old, VoiceOp::Leave), |_| false).is_some());
        assert!(other_call_route(&state, friend_view, old).is_some());

        // The same room ID after rejoin is not the old permission, while a
        // listening-mode caller may still leave using the new exact scope.
        let current = VoiceCallScope { generation: old.generation + 1, ..old };
        state.voice_call_scope = Some(current);
        assert!(other_call_route(&state, friend_view, old).is_none());
        assert!(other_call_route(&state, friend_view, current).is_some());
        assert_eq!(microphone_readiness(&state, current), Some(MicrophoneReadiness::WaitingForCapture));
        assert_eq!(call_playback_readout(&state, current), Some(CallPlaybackReadout::Unverified));
        assert!(route_visible(&state, group_view, session, Intent::Scoped(old, VoiceOp::Leave), |_| false).is_none());
        assert!(route_visible(&state, group_view, session, Intent::Scoped(current, VoiceOp::Leave), |_| false).is_some());
        assert!(route_visible(&state, group_view, session, Intent::Confirmed(Confirm::Microphone(current, 5)), |_| false).is_none());

        state.voice_settings.readback.capture = Some((current, 6));
        state.voice_settings.readback.output_device.verified_route = Some((current, "a".into()));
        assert_eq!(microphone_readiness(&state, current), Some(MicrophoneReadiness::Ready(6)));
        assert_eq!(call_playback_readout(&state, current), Some(CallPlaybackReadout::Ready));
        assert!(route_visible(&state, group_view, session, Intent::Confirmed(Confirm::Microphone(current, 6)), |_| false).is_some());
        assert!(route_visible(&state, friend_view, session, Intent::Confirmed(Confirm::Microphone(current, 6)), |_| false).is_none());

        state.chat_groups.clear();
        assert!(microphone_readiness(&state, current).is_none());
        assert!(call_playback_readout(&state, current).is_none());
        assert!(route_visible(&state, group_view, session, Intent::Confirmed(Confirm::Microphone(current, 6)), |_| false).is_none());
        assert!(route_visible(&state, group_view, session, Intent::Scoped(current, VoiceOp::Leave), |_| false).is_some());
        assert!(state.voice.call.as_ref().unwrap().muted, "presentation never grants capture");
    }

    #[test]
    fn w52_voice_member_gain_identity_and_hit_geometry_at_high_scale() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let long = "FixtureLongParticipantName_01234567890123456789_abcdef";
            for scale in [1.0, 1.25, 1.42, 1.5] {
                for width in [254.0, 684.0] {
                    let layout = MemberGainLayout::new(ui, pos2(0.0, 0.0), width, 480.0, scale, long);
                    assert!(layout.usable && layout.compact_value.is_none());
                    let controls = layout.controls;
                    assert!(layout.name_rect.bottom() <= controls.top());
                    assert!(layout.name_rect.contains_rect(Rect::from_min_size(
                        pos2((14.0 * scale).min(width * 0.25), 6.0 * scale), layout.name.size())));
                    assert!(controls.contains_rect(layout.minus) && controls.contains_rect(layout.plus)
                        && controls.contains_rect(layout.rail) && layout.rail.contains_rect(layout.track));
                    assert!(layout.minus.width() >= paint::MIN_HIT_TARGET_PX
                        && layout.plus.width() >= paint::MIN_HIT_TARGET_PX);
                    assert!(!layout.minus.intersects(layout.rail) && !layout.plus.intersects(layout.rail));
                    let clipped = VoicePaint { rect: action_hit_rect(layout.minus), clip: controls,
                        review: Some(layout.name_rect) };
                    assert!(!clipped.fully_visible(), "name cannot scroll away from member activation");
                    assert!(VoicePaint { clip: layout.name_rect.union(controls), ..clipped }.fully_visible());
                    let mute = VoiceCardLayout::new(ui, width, 480.0, scale, long,
                        Some(t!("Unmute for me")), Some(t!("Muted")));
                    assert!(!mute.detail.as_ref().unwrap().elided && !mute.value.as_ref().unwrap().elided);
                    assert!(mute.height <= 480.0);
                }
                let compact = MemberGainLayout::new(ui, pos2(0.0, 0.0), 120.0, 480.0, scale, long);
                assert!(compact.usable && compact.compact_value.is_some());
                assert!(compact.minus.width() >= paint::MIN_HIT_TARGET_PX
                    && compact.plus.width() >= paint::MIN_HIT_TARGET_PX);
                let value = compact.compact_value.unwrap();
                assert!(!value.intersects(compact.minus.shrink(0.1))
                    && !value.intersects(compact.plus.shrink(0.1))
                    && !compact.minus.intersects(compact.plus));
                assert!(compact.controls.contains_rect(compact.minus) && compact.controls.contains_rect(compact.plus));
            }
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_voice_member_roster_change_fences_fallback_focus_and_old_stream() {
        use egui::TouchPhase::{End, Start};
        let (state, session, call) = w17_state(CallTarget::Friend(9));
        let baseline = SettingsBaseline::observed(&state).unwrap();
        let surface = VoiceSurface { session: Some(session), call: Some(call), ..w26_surface() };
        let row = member_controls_id(call, 7, 11).with("volume").with("up");
        assert_ne!(row, member_controls_id(call, 7, 10).with("volume").with("up"));
        assert_ne!(row, member_controls_id(call, 8, 11).with("volume").with("up"));
        let target = GainTarget::Member(11, 5);
        let press = baseline.press(SettingsEdit::gain(target, target.original(&state), Some(1.1)));
        let replacement = GainTarget::Member(11, 6);
        let new_press = baseline.press(SettingsEdit::gain(replacement, replacement.original(&state), Some(1.1)));
        let paint = w26_paint();
        let first_roster = vec![(10, 3), (11, 5)];
        let mut first = VoiceGate::new(None, surface, 1, true, false).with_member_roster(first_roster.clone());
        first.observe_operation(row, paint, &[], false, Some(&press));
        let mut fallback = VoiceGate::new(Some(first.next), surface, 2, true, false)
            .with_member_roster(vec![(11, 5)]);
        let proof = fallback.observe_operation(row, paint, &[], false, Some(&press));
        assert!(!fallback.permit(&proof, false, false), "old focused member's edge cannot fall onto unchanged neighbor");
        let mut settled = VoiceGate::new(Some(fallback.next), surface, 3, true, false)
            .with_member_roster(vec![(11, 5)]);
        let down = [w26_touch(1, Start, paint.rect.center())];
        assert!(settled.observe_operation(row, paint, &down, false, Some(&press)).held);
        let mut replaced = VoiceGate::new(Some(settled.next), surface, 4, true, false)
            .with_member_roster(vec![(11, 6)]);
        let up = [w26_touch(1, End, paint.rect.center())];
        let proof = replaced.observe_operation(row, paint, &up, false, Some(&new_press));
        assert!(!replaced.permit(&proof, true, false));
        let mut fresh = VoiceGate::new(Some(replaced.next), surface, 5, true, false)
            .with_member_roster(vec![(11, 6)]);
        let proof = fresh.observe_operation(row, paint, &[], false, Some(&new_press));
        assert!(fresh.permit(&proof, false, false), "same member retains focus, fresh operation needs current stream");
        assert!(member_receipt_matches(&replacement.change(1.1), 11, 6));
        assert!(!member_receipt_matches(&target.change(1.1), 11, 6));
        assert!(!member_receipt_matches(&replacement.change(1.1), 10, 6));
        assert!(!member_receipt_matches(&replacement.change(1.1), 11, 0));
        assert!(!member_receipt_matches(&VoiceSettingsChange::InputGain(1.1), 11, 6));
    }

    #[test]
    fn w52_voice_listening_and_microphone_readouts_are_independent() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope, _) = w40_mic_state(target);
            state.voice_settings.push_to_talk = false;
            let own = model::voice::Participant { steam_id: session.account, talking: true,
                ..Default::default() };
            let mut remote = model::voice::Participant { steam_id: 9, stream_revision: 4,
                talking: true, deaf: true, ..Default::default() };
            state.voice_settings.readback.capture = Some((scope, 8));
            state.voice_settings.readback.input_device.verified_route = Some((scope, "a".into()));
            state.voice_settings.readback.output_device.verified_route = Some((scope, "a".into()));
            state.voice.call.as_mut().unwrap().muted = false;
            let shown = |s: &State, p: &model::voice::Participant| {
                let call = s.voice.call.as_ref().unwrap();
                (participant_label(s, scope, call, p), participant_sound_status(s, call, p))
            };
            // The remote has turned off their own speakers; we can still hear them.
            assert_eq!(shown(&state, &remote), (t!("Talking"), Some(t!("Sound off"))));
            remote.muted = true;
            assert_eq!(shown(&state, &remote), (t!("Muted"), Some(t!("Sound off"))));
            remote.muted = false;
            remote.no_mic = true;
            assert_eq!(shown(&state, &remote), (t!("Microphone unavailable"), Some(t!("Sound off"))));
            remote.no_mic = false;
            state.voice.call.as_mut().unwrap().deaf = true;
            assert_eq!(shown(&state, &remote), (t!("In voice chat"), Some(t!("Sound off"))));
            assert_eq!(shown(&state, &own), (t!("Talking"), Some(t!("Sound off"))));
            state.voice.call.as_mut().unwrap().muted = true;
            assert_eq!(shown(&state, &own), (t!("Muted"), Some(t!("Sound off"))));
            state.voice.call.as_mut().unwrap().muted = false;
            state.voice_settings.readback.capture = None;
            assert_eq!(shown(&state, &own), (t!("In voice chat"), Some(t!("Sound off"))));
        }
    }

    #[test]
    fn w51_other_call_navigation_is_exact_even_after_group_or_friend_roster_retirement() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, old) = w17_state(target);
            state.phase = client::state::Phase::LoggedIn;
            state.account = "fixture".into();
            let (own, other, route) = match target {
                CallTarget::Friend(id) => (View::Friend(Some(id)), View::Group(23), VoiceRoute::Friends(Some(id))),
                CallTarget::Room { group, .. } => (View::Group(group), View::Group(23), VoiceRoute::Group(group)),
            };
            assert!(!target_allowed(&state, target), "simulate roster already removed");
            assert_eq!(other_call_route(&state, own, old), None);
            assert_eq!(other_call_route(&state, other, old), Some(route));
            // A navigation card never broadens the scoped exit or microphone route.
            assert!(route_visible(&state, other, session, Intent::Scoped(old, VoiceOp::Leave), |_| false).is_none());
            assert!(route_visible(&state, own, session, Intent::Scoped(old, VoiceOp::Leave), |_| false).is_some());
            assert!(route_visible(&state, other, session, Intent::Confirmed(Confirm::Microphone(old, 1)), |_| false).is_none());
            state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
            assert_eq!(other_call_route(&state, other, old), Some(route));
            let new = VoiceCallScope { generation: old.generation + 1, ..old };
            state.voice_call_scope = Some(new);
            assert_eq!(other_call_route(&state, other, old), None);
            assert_eq!(other_call_route(&state, other, new), Some(route));
            state.voice_call_scope = None;
            assert_eq!(other_call_route(&state, other, new), None);
            state.voice_call_scope = Some(new);
            state.link = client::Link::Offline;
            assert_eq!(other_call_route(&state, other, new), None);
        }
    }

    #[test]
    fn w51_room_review_has_actual_group_context_without_selecting_by_name() {
        let (mut state, _, _) = w17_state(w36_room());
        for (group, name) in [(22, "Group A"), (23, "Group B")] {
            state.chat_groups.insert(group, model::ChatGroup {
                id: group, name: name.into(),
                rooms: vec![model::ChatRoomChannel { id: 8, name: "Same name".into(),
                    voice_allowed: true, ..Default::default() }], ..Default::default()
            });
        }
        assert_eq!(target_name(&state, CallTarget::Room { group: 22, room: 8 }, false), "Group A · Same name");
        assert_eq!(target_name(&state, CallTarget::Room { group: 23, room: 8 }, false), "Group B · Same name");
        assert_eq!(room_voice_names(&state, 22, 8), ("Same name".to_owned(), Some("Group A".to_owned())));
        assert_eq!(room_voice_names(&state, 23, 8), ("Same name".to_owned(), Some("Group B".to_owned())));
        let room = state.chat_groups.get_mut(&23).unwrap().rooms.first_mut().unwrap();
        room.name = "  ".into();
        assert_eq!(target_name(&state, CallTarget::Room { group: 23, room: 8 }, false),
            format!("Group B · {}", t!("Voice channel")));
        state.chat_groups.remove(&23);
        assert_eq!(target_name(&state, CallTarget::Room { group: 23, room: 8 }, false), t!("Voice channel"));
    }

    #[test]
    fn w51_room_refresh_and_same_name_never_rebind_old_join_contact_or_pad_edge() {
        use egui::TouchPhase::{Start, End};
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let old = VoiceRoomTicket { session, group: 22, room: 8, lease: 4 };
        let different = VoiceRoomTicket { room: 9, ..old };
        let refreshed = VoiceRoomTicket { lease: 5, ..old };
        let view = View::Group(22);
        let surface = VoiceSurface { view, session: Some(session), call: None, call_presentation: None, ..w26_surface() };
        let row = |ticket: VoiceRoomTicket| room_row_id(Some(session), ticket.group, ticket.room, Some(ticket))
            .with(("Same name", Some(t!("Join voice"))));
        let paint = w26_paint();
        let center = paint.rect.center();
        let mut initial = VoiceGate::new(None, surface, 1, true, false);
        initial.observe(row(old), paint, &[], false);
        let mut held = VoiceGate::new(Some(initial.next), surface, 2, true, false);
        assert!(held.observe(row(old), paint, &[w26_touch(1, Start, center)], false).held);
        for next in [different, refreshed] {
            let mut replaced = VoiceGate::new(Some(held.next.clone()), surface, 3, true, false);
            let stale = replaced.observe(row(next), paint, &[w26_touch(1, End, center)], false);
            assert!(!stale.accepts(true, false) && !stale.accepts(false, false));
            // A new visit/real physical contact must establish its own witness.
            let mut fresh = VoiceGate::new(Some(replaced.next), surface, 4, true, false);
            assert!(fresh.observe(row(next), paint, &[w26_touch(2, Start, center)], false).held);
            let mut up = VoiceGate::new(Some(fresh.next), surface, 5, true, false);
            let proof = up.observe(row(next), paint, &[w26_touch(2, End, center)], false);
            assert!(up.permit(&proof, true, false));
        }
        // Same lease reordered to a different rectangle still cannot inherit
        // a touch on its previous position.
        let mut moved = VoiceGate::new(Some(held.next), surface, 3, true, false);
        let shifted = VoicePaint { rect: paint.rect.translate(vec2(0.0, 20.0)), ..paint };
        let proof = moved.observe(row(old), shifted, &[w26_touch(1, End, center)], false);
        assert!(!proof.accepts(true, false) && !proof.accepts(false, false));
    }

    #[test]
    fn ui_w36_voice_same_room_rejoin_requires_new_pad_or_same_touch_exit() {
        use egui::TouchPhase::{End, Start};
        let (state, session, old) = w17_state(w36_room());
        let current = VoiceCallScope { generation: old.generation + 1, ..old };
        let view = View::Group(22);
        let old_surface = VoiceSurface { view, visit: 11, session: Some(session), call: Some(old),
            call_presentation: Some((CallPhase::InCall, false)), room_lease: None, review: None };
        let new_surface = VoiceSurface { call: Some(current), ..old_surface };
        let paint = w26_paint();
        let old_row = voice_id((old, "leave")).with((t!("Leave voice chat"), None::<&str>));
        let row = voice_id((current, "leave")).with((t!("Leave voice chat"), None::<&str>));
        let center = paint.rect.center();
        let mut painted = VoiceGate::new(None, old_surface, 10, true, false);
        painted.observe(old_row, paint, &[], false);
        let mut down = VoiceGate::new(Some(painted.next), old_surface, 11, true, false);
        assert!(down.observe(old_row, paint, &[w26_touch(1, Start, center)], false).held);
        let mut replaced = VoiceGate::new(Some(down.next), new_surface, 12, true, false);
        let stale = replaced.observe(row, paint, &[w26_touch(1, End, center)], false);
        assert!(!stale.accepts(true, false) && !stale.accepts(false, false));
        let mut fresh = VoiceGate::new(Some(replaced.next), new_surface, 13, true, false);
        let witness = fresh.observe(row, paint, &[w26_touch(2, Start, center)], false);
        assert!(witness.held);
        let mut released = VoiceGate::new(Some(fresh.next), new_surface, 14, true, false);
        let witness = released.observe(row, paint, &[w26_touch(2, End, center)], false);
        assert!(released.permit(&witness, true, false));
        assert!(!released.permit(&witness, true, false));
        let mut pad = VoiceGate::new(Some(released.next), new_surface, 15, true, false);
        let witness = pad.observe(row, paint, &[], false);
        assert!(pad.permit(&witness, false, false));
        // Witnesses alone never authorize a command against an old live state.
        assert!(route(&state, session, Intent::Scoped(current, VoiceOp::Leave), |_| false).is_none());
    }

    fn w26_surface() -> VoiceSurface {
        let c = scope(7, 1, 1);
        VoiceSurface { view: View::Friend(Some(9)), visit: 5, session: Some(c.session),
            call: Some(c), call_presentation: Some((CallPhase::InCall, false)), room_lease: None, review: None }
    }

    fn w26_paint() -> VoicePaint {
        VoicePaint { rect: Rect::from_min_max(pos2(20.0, 20.0), pos2(220.0, 80.0)),
            clip: Rect::from_min_max(pos2(0.0, 0.0), pos2(240.0, 160.0)), review: None }
    }

    fn w26_touch(id: u64, phase: egui::TouchPhase, pos: egui::Pos2) -> egui::Event {
        egui::Event::Touch { device_id: egui::TouchDeviceId(1), id: egui::TouchId(id),
            phase, pos, force: None }
    }

    #[test]
    fn w26_voice_hidden_focus_only_reveals_and_new_settled_press_can_act() {
        let full = w26_paint();
        let row = voice_id("leave-fixture");
        let mut first = VoiceGate::new(None, w26_surface(), 10, true, false);
        for rect in [full.rect.translate(vec2(0.0, 170.0)), full.rect.translate(vec2(0.0, 100.0))] {
            assert!(!first.observe(row, VoicePaint { rect, ..full }, &[], false).accepts(false, false));
            assert!(!first.next.rows.contains_key(&row));
        }
        let mut reveal = VoiceGate::new(Some(first.next), w26_surface(), 11, true, false);
        assert!(!reveal.observe(row, full, &[], false).accepts(false, false));
        let mut settled = VoiceGate::new(Some(reveal.next), w26_surface(), 12, true, false);
        let explicit = settled.observe(row, full, &[], false);
        assert!(settled.permit(&explicit, false, false));
        let same_frame = settled.observe(row, full, &[], false);
        assert!(!settled.permit(&same_frame, false, false));
    }

    #[test]
    fn w26_voice_manual_scroll_layout_motion_and_repeated_pass_are_not_activation() {
        let paint = w26_paint();
        let row = voice_id("ptt-fixture");
        let mut f = VoiceGate::new(None, w26_surface(), 4, true, false);
        f.observe(row, paint, &[], false);
        for (frame, first_pass, moving, panel) in [
            (5, true, true, paint),
            (5, false, false, paint),
            (4, true, false, paint),
            (6, true, false, paint),
            (5, true, false, VoicePaint { rect: paint.rect.translate(vec2(0.0, 1.0)), ..paint }),
        ] {
            let mut gate = VoiceGate::new(Some(f.next.clone()), w26_surface(), frame, first_pass, moving);
            assert!(!gate.observe(row, panel, &[], false).accepts(false, false));
        }
        let mut gate = VoiceGate::new(Some(f.next), w26_surface(), 5, true, false);
        assert!(!gate.observe(row, paint, &[], false).accepts(false, true));
    }

    #[test]
    fn w26_voice_replacement_never_inherits_pad_or_touch_permission() {
        use egui::TouchPhase::{End, Start};
        let paint = w26_paint();
        let row = voice_id("mute-fixture");
        let original = w26_surface();
        let mut first = VoiceGate::new(None, original, 7, true, false);
        first.observe(row, paint, &[], false);
        let mut held = VoiceGate::new(Some(first.next), original, 8, true, false);
        assert!(held.observe(row, paint, &[w26_touch(1, Start, paint.rect.center())], false).held);
        let release = [w26_touch(1, End, paint.rect.center())];
        for surface in [
            VoiceSurface { view: View::Friend(Some(15)), ..original },
            VoiceSurface { visit: 6, ..original },
            VoiceSurface { session: Some(scope(7, 2, 1).session), ..original },
            VoiceSurface { call: Some(scope(7, 1, 2)), ..original },
            VoiceSurface { review: Some((Confirm::Microphone(scope(7, 1, 1), 1), 9)), ..original },
        ] {
            let mut new = VoiceGate::new(Some(held.next.clone()), surface, 9, true, false);
            let proof = new.observe(row, paint, &release, false);
            assert!(!proof.accepts(false, false) && !proof.accepts(true, false));
        }
        let mut fresh = VoiceGate::new(Some(held.next), original, 9, true, false);
        assert!(fresh.observe(row, paint, &release, false).accepts(true, false));
    }

    #[test]
    fn w48_same_call_phase_or_deaf_flip_retires_old_activation() {
        use egui::TouchPhase::{End, Start};
        let paint = w26_paint();
        let row = voice_id("w48-deaf");
        let original = w26_surface();
        let mut before = VoiceGate::new(None, original, 10, true, false);
        before.observe(row, paint, &[], false);
        let mut down = VoiceGate::new(Some(before.next), original, 11, true, false);
        assert!(down.observe(row, paint, &[w26_touch(1, Start, paint.rect.center())], false).held);
        let release = [w26_touch(1, End, paint.rect.center())];
        for changed in [
            VoiceSurface { call_presentation: Some((CallPhase::Reconnecting, false)), ..original },
            VoiceSurface { call_presentation: Some((CallPhase::InCall, true)), ..original },
        ] {
            let mut after = VoiceGate::new(Some(down.next.clone()), changed, 12, true, false);
            let witness = after.observe(row, paint, &release, false);
            assert!(!witness.accepts(true, false) && !witness.accepts(false, false));
            let mut safety = VoiceGate::new(Some(after.next.clone()), changed, 13, true, false);
            assert!(safety.observe(row, paint, &[
                w26_touch(2, Start, paint.rect.center()), w26_touch(2, End, paint.rect.center()),
            ], false).accepts(true, false)); // fresh Leave/revoke remains available
            // A flip back in the immediately following frame cannot resurrect
            // the old contact. Fresh paint + fresh touch still works.
            let mut returned = VoiceGate::new(Some(after.next), original, 13, true, false);
            assert!(!returned.observe(row, paint, &release, false).accepts(true, false));
            let mut fresh = VoiceGate::new(Some(returned.next), original, 14, true, false);
            assert!(fresh.observe(row, paint, &[
                w26_touch(2, Start, paint.rect.center()), w26_touch(2, End, paint.rect.center()),
            ], false).accepts(true, false));
        }
    }

    #[test]
    fn w26_voice_review_requires_whole_disclosure_and_whole_apply_row() {
        let paint = w26_paint();
        let row = voice_id("review-fixture");
        let clipped_text = Rect::from_min_max(pos2(20.0, -10.0), pos2(220.0, 15.0));
        let full_text = Rect::from_min_max(pos2(20.0, 1.0), pos2(220.0, 15.0));
        let settled = VoicePaint { review: Some(full_text), ..paint };
        let mut gate = VoiceGate::new(None, w26_surface(), 9, true, false);
        let clipped = [
            VoicePaint { review: Some(clipped_text), ..paint },
            VoicePaint { rect: paint.rect.translate(vec2(0.0, 100.0)), ..settled },
        ];
        for probe in clipped {
            assert!(!gate.observe(row, probe, &[], false).ready);
            assert!(!gate.next.rows.contains_key(&row));
        }
        assert!(!gate.observe(row, settled, &[], false).ready);
        let mut next = VoiceGate::new(Some(gate.next), w26_surface(), 10, true, false);
        assert!(next.observe(row, settled, &[], false).accepts(false, false));
    }

    #[test]
    fn w26_voice_gain_rail_rejects_stale_release_and_touch_pan_but_allows_horizontal_drag() {
        use egui::TouchPhase::{End, Move, Start};
        let paint = w26_paint();
        let row = voice_id("gain-rail-fixture");
        let origin = paint.rect.center();
        let down = w26_touch(1, Start, origin);
        let up = w26_touch(1, End, origin);
        assert!(voice_contact(&[up.clone()], row, paint.rect, None, true).1.is_none());
        let (held, _) = voice_contact(&[down.clone()], row, paint.rect, None, true);
        assert!(voice_contact(&[w26_touch(2, End, origin)], row, paint.rect, held, true).1.is_none());
        assert!(voice_contact(&[w26_touch(1, Move, origin + vec2(0.0, 20.0)), up.clone()],
            row, paint.rect, held, true).1.is_none());
        let endpoint = origin + vec2(60.0, 0.0);
        let horizontal = [down, w26_touch(1, Move, endpoint), w26_touch(1, End, endpoint)];
        assert_eq!(voice_contact(&horizontal, row, paint.rect, None, true).1, Some(endpoint));
        assert!(voice_contact(&horizontal, row, paint.rect, None, false).1.is_none());
        let mut f = VoiceGate::new(None, w26_surface(), 10, true, false);
        f.observe(row, paint, &[], true);
        let mut scroll = VoiceGate::new(Some(f.next), w26_surface(), 11, true, true);
        assert!(!scroll.observe(row, paint, &horizontal, true).released);
        let mut after = VoiceGate::new(Some(scroll.next), w26_surface(), 12, true, false);
        assert!(!after.observe(row, paint, &[up], true).released);
    }

    #[test]
    fn w26_voice_touch_cannot_transfer_between_adjacent_stable_controls() {
        use egui::TouchPhase::{End, Start};
        let left = w26_paint();
        let right = VoicePaint { rect: left.rect.translate(vec2(0.0, 64.0)), ..left };
        let a = voice_id("gain-minus-fixture");
        let b = voice_id("gain-plus-fixture");
        let mut first = VoiceGate::new(None, w26_surface(), 1, true, false);
        first.observe(a, left, &[], false);
        first.observe(b, right, &[], false);
        let mut contact = VoiceGate::new(Some(first.next), w26_surface(), 2, true, false);
        let down = [w26_touch(1, Start, left.rect.center())];
        assert!(contact.observe(a, left, &down, false).held);
        assert!(!contact.observe(b, right, &down, false).held);
        let mut next = VoiceGate::new(Some(contact.next), w26_surface(), 3, true, false);
        let up = [w26_touch(1, End, right.rect.center())];
        assert!(!next.observe(a, left, &up, false).released);
        assert!(!next.observe(b, right, &up, false).released);
    }

    fn w34_mouse(pressed: bool, pos: egui::Pos2) -> egui::Event {
        egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed,
            modifiers: egui::Modifiers::NONE }
    }

    #[test]
    fn ui_w34_voice_applied_between_down_and_up_cannot_invert_ptt() {
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        state.voice_settings.push_to_talk_key = "Mouse4".into();
        state.voice_settings.push_to_talk = true;
        let ptt = |state: &State| {
            let old = &state.voice_settings;
            SettingsBaseline::observed(state).unwrap().press(SettingsEdit::PushToTalk {
                original: old.push_to_talk, key: old.push_to_talk_key.clone(), desired: !old.push_to_talk,
            })
        };
        let surface = VoiceSurface { session: Some(session), call: Some(call), ..w26_surface() };
        let paint = w26_paint();
        let row = voice_id((session, "ptt"));
        let down = [w34_mouse(true, paint.rect.center())];
        let up = [w34_mouse(false, paint.rect.center())];
        let original = ptt(&state);
        let mut rendered = VoiceGate::new(None, surface, 10, true, false);
        rendered.observe_operation(row, paint, &[], false, Some(&original));
        let mut held = VoiceGate::new(Some(rendered.next), surface, 11, true, false);
        assert!(held.observe_operation(row, paint, &down, false, Some(&original)).held);

        state.voice_settings.readback.receipt = Some(model::voice::VoiceSettingsReceipt {
            ticket: VoiceSettingsTicket { session, call: Some(call), revision: original.baseline.revision, request: 42 },
            change: VoiceSettingsChange::PushToTalk(false),
            outcome: VoiceSettingsOutcome::Applied,
        });
        state.voice_settings.readback.revision += 1;
        state.voice_settings.push_to_talk = false;
        let new = ptt(&state);
        let mut release = VoiceGate::new(Some(held.next), surface, 12, true, false);
        let proof = release.observe_operation(row, paint, &up, false, Some(&new));
        assert!(!release.permit(&proof, true, false) && proof.released_settings.is_none());
        assert!(release.next.contact.is_none());
        assert!(route(&state, session, Intent::Settings(original), |_| false).is_none());

        // A real new press in the same call works, and a replay cannot dispatch twice.
        let mut new_down = VoiceGate::new(Some(release.next), surface, 13, true, false);
        assert!(new_down.observe_operation(row, paint, &down, false, Some(&new)).held);
        let mut new_up = VoiceGate::new(Some(new_down.next), surface, 14, true, false);
        let proof = new_up.observe_operation(row, paint, &up, false, Some(&new));
        assert!(new_up.permit(&proof, true, false));
        assert!(!new_up.permit(&proof, true, false));
        let accepted = proof.released_settings.unwrap();
        assert!(accepted == new);
        assert!(matches!(accepted.change(&state), Some(VoiceSettingsChange::PushToTalk(true))));
        let mut repainted = VoiceGate::new(Some(new_up.next), surface, 14, false, false);
        assert!(!repainted.observe_operation(row, paint, &up, false, Some(&new)).released);
    }

    #[test]
    fn ui_w34_voice_actor_ticket_keeps_original_revision_and_exact_gain() {
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        state.voice_settings.input_volume = 0.501;
        let baseline = SettingsBaseline::observed(&state).unwrap();
        let desired = 0.60;
        let press = baseline.press(SettingsEdit::gain(GainTarget::Input, 0.501, Some(desired)));
        assert!(matches!(route(&state, session, Intent::Settings(press.clone()), |_| false),
            Some(Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings {
                ticket, change: VoiceSettingsChange::InputGain(gain),
            })) if ticket.revision == baseline.revision && ticket.call == Some(call)
                && ticket.session == session && ticket.request != 0 && gain == desired));

        // The painted percentage would not distinguish these original values.
        state.voice_settings.input_volume = 0.504;
        assert!(route(&state, session, Intent::Settings(press.clone()), |_| false).is_none());
        state.voice_settings.input_volume = 0.501;
        state.voice_settings.readback.revision += 1;
        assert!(route(&state, session, Intent::Settings(press.clone()), |_| false).is_none());
        state.voice_settings.readback.revision = baseline.revision;
        state.voice_call_scope = Some(VoiceCallScope { generation: call.generation + 1, ..call });
        assert!(route(&state, session, Intent::Settings(press), |_| false).is_none());
    }

    #[test]
    fn ui_w34_voice_key_change_latches_stale_even_if_visible_label_recovers() {
        let (state, session, call) = w17_state(CallTarget::Friend(9));
        let base = SettingsBaseline::observed(&state).unwrap();
        let key = |original: &str, desired: &str| base.press(SettingsEdit::PushToTalkKey {
            original: original.into(), ptt: false, desired: desired.into(),
        });
        let before = key("fixture-old", "Mouse4");
        let other = key("fixture-replacement", "Mouse5");
        let surface = VoiceSurface { session: Some(session), call: Some(call), ..w26_surface() };
        let paint = w26_paint();
        let row = voice_id((session, "ptt-key"));
        let down = [w34_mouse(true, paint.rect.center())];
        let up = [w34_mouse(false, paint.rect.center())];
        let mut rendered = VoiceGate::new(None, surface, 1, true, false);
        rendered.observe_operation(row, paint, &[], false, Some(&before));
        let mut held = VoiceGate::new(Some(rendered.next), surface, 2, true, false);
        assert!(held.observe_operation(row, paint, &down, false, Some(&before)).held);
        let mut replaced = VoiceGate::new(Some(held.next), surface, 3, true, false);
        assert!(!replaced.observe_operation(row, paint, &[], false, Some(&other)).held);
        let mut restored = VoiceGate::new(Some(replaced.next), surface, 4, true, false);
        restored.observe_operation(row, paint, &[], false, Some(&before));
        let mut release = VoiceGate::new(Some(restored.next), surface, 5, true, false);
        let proof = release.observe_operation(row, paint, &up, false, Some(&before));
        assert!(!release.permit(&proof, true, false));
        assert!(proof.released_settings.is_none());
    }

    #[test]
    fn ui_w34_voice_member_gain_does_not_transfer_and_uses_its_own_release() {
        use egui::TouchPhase::{End, Start};
        let (state, session, call) = w17_state(CallTarget::Friend(9));
        let base = SettingsBaseline::observed(&state).unwrap();
        let surface = VoiceSurface { session: Some(session), call: Some(call), ..w26_surface() };
        let a = voice_id("member-a-rail");
        let b = voice_id("member-b-rail");
        let first = w26_paint();
        let second = VoicePaint { rect: first.rect.translate(vec2(0.0, 70.0)), ..first };
        let member_a = GainTarget::Member(10, 3);
        let member_b = GainTarget::Member(11, 5);
        let original_a = base.press(SettingsEdit::gain(member_a, member_a.original(&state), None));
        let original_b = base.press(SettingsEdit::gain(member_b, member_b.original(&state), None));
        let mut paint = VoiceGate::new(None, surface, 1, true, false);
        paint.observe_operation(a, first, &[], true, Some(&original_a));
        paint.observe_operation(b, second, &[], true, Some(&original_b));
        let mut held = VoiceGate::new(Some(paint.next), surface, 2, true, false);
        let down = [w26_touch(1, Start, first.rect.center())];
        assert!(held.observe_operation(a, first, &down, true, Some(&original_a)).held);
        assert!(!held.observe_operation(b, second, &down, true, Some(&original_b)).held);
        let mut wrong = VoiceGate::new(Some(held.next), surface, 3, true, false);
        let up = [w26_touch(1, End, second.rect.center())];
        assert!(!wrong.observe_operation(a, first, &up, true, Some(&original_a)).released);
        assert!(!wrong.observe_operation(b, second, &up, true, Some(&original_b)).released);

        let mut held_b = VoiceGate::new(Some(wrong.next), surface, 4, true, false);
        let down = [w26_touch(2, Start, second.rect.center())];
        assert!(held_b.observe_operation(b, second, &down, true, Some(&original_b)).held);
        let mut released_b = VoiceGate::new(Some(held_b.next), surface, 5, true, false);
        let endpoint = second.rect.center() + vec2(20.0, 0.0);
        let up = [w26_touch(2, End, endpoint)];
        let proof = released_b.observe_operation(b, second, &up, true, Some(&original_b));
        assert!(released_b.permit(&proof, true, false));
        assert_eq!(proof.release_pos, Some(endpoint));
        let press = proof.released_settings.unwrap().finish_rail(1.75).unwrap();
        assert!(matches!(press.clone().change(&state), Some(VoiceSettingsChange::PersonGain {
            who: 11, stream_revision: 5, gain,
        }) if gain == 1.75));
        // The synthetic call has no people: route still demands current unique membership.
        assert!(route(&state, session, Intent::Settings(press), |_| false).is_none());
    }

    #[test]
    fn ui_w08_voice_confirmation_rejects_switch_and_reconnect() {
        let original = scope(7, 1, 1);
        let pending = Pending { view: View::Friend(Some(9)), session: original.session,
            action: Confirm::Microphone(original, 1), visit: 5, armed_frame: 10, seen_frame: 10, origin: Id::NULL,
            room_members: None, microphone_fault_at_open: false, direct_input_at_open: None };
        assert!(pending.valid(View::Friend(Some(9)), Some(original.session), 5, 11));
        assert!(pending.accept(10).is_none());
        assert!(Pending { seen_frame: 11, ..pending.clone() }.accept(11).is_some());
        assert!(!pending.valid(View::Friend(Some(9)), Some(scope(7, 2, 1).session), 5, 11));
        assert!(!pending.valid(View::Friend(Some(9)), Some(scope(8, 1, 1).session), 5, 11));
        assert!(!pending.valid(View::Friend(Some(9)), None, 5, 11));
        assert!(!pending.valid(View::Group(9), Some(original.session), 5, 11));
        assert!(!pending.valid(View::Friend(Some(9)), Some(original.session), 6, 11));
        assert!(!pending.valid(View::Friend(Some(9)), Some(original.session), 5, 12));
    }
    #[test]
    fn ui_w13_voice_room_confirmation_does_not_refresh_lease_or_follow_focus() {
        let session = VoiceSessionScope { account: 7, epoch: 1 };
        let ticket = VoiceRoomTicket { session, group: 9, room: 8, lease: 10 };
        let pending = Pending { view: View::Group(9), session, action: Confirm::JoinRoom(ticket),
            visit: 4, armed_frame: 10, seen_frame: 10, origin: Id::NULL, room_members: None, microphone_fault_at_open: false, direct_input_at_open: None };
        let fresh = VoiceRoomTicket { lease: 11, ..ticket };
        assert!(pending.valid(View::Group(9), Some(session), 4, 11));
        assert!(pending.accept(10).is_none());
        assert!(!pending.valid(View::Group(9), None, 4, 11));
        assert!(!pending.valid(View::Group(9), Some(session), 5, 11));
        assert!(!pending.valid(View::Group(9), Some(VoiceSessionScope { epoch: 2, ..session }), 4, 11));
        assert_ne!(pending.action, Confirm::JoinRoom(fresh));
        assert!(!ticket.identifies(VoiceSessionScope { epoch: 2, ..session }));
        assert!(!(VoiceRoomTicket { lease: 0, ..ticket }).identifies(session));

        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = session.account;
        state.voice_session_scope = Some(session);
        state.chat_groups.insert(9, model::ChatGroup { id: 9,
            rooms: vec![model::ChatRoomChannel { id: 8, voice_allowed: true, ..Default::default() }],
            ..Default::default() });
        assert!(route(&state, session, Intent::Confirmed(Confirm::JoinRoom(ticket)), |_| true).is_none());
        let pending = Pending { seen_frame: 11, room_members: RoomMembership::read(&state, ticket), ..pending };
        let intent = || pending.accept(11).expect("reviewed roster");
        assert!(confirm_allowed(&state, pending.action, |shown| shown == ticket));
        assert!(!confirm_allowed(&state, pending.action, |shown| shown == fresh));
        assert!(matches!(route(&state, session, intent(), |shown| shown == ticket),
            Some(Command::VoiceRoomJoinScoped(sent)) if sent == ticket));
        assert!(route(&state, session, intent(), |shown| shown == fresh).is_none());
        assert!(route(&state, session, Intent::Confirmed(Confirm::Start(ticket.target())),
            |_| true).is_none());
        state.chat_groups.get_mut(&9).unwrap().rooms.push(model::ChatRoomChannel {
            id: 8, voice_allowed: false, ..Default::default()
        });
        assert!(route(&state, session, intent(), |_| true).is_none());
    }
    #[test]
    fn ui_w18_replaced_invite_does_not_arm_in_same_input_batch_or_repaint() {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let a = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
        let b = VoiceInviteTicket { voice_chat: 45, generation: 2, ..a };
        let view = View::Friend(Some(9));
        let shown_a = (view, 3, 8, vec![a], vec![a]);
        assert!(invite_armed_tickets(view, 3, 9, &[b], Some(&shown_a)).is_empty());
        let shown_b = (view, 3, 9, vec![b], vec![]);
        assert!(invite_armed_tickets(view, 3, 9, &[b], Some(&shown_b)).is_empty());
        assert_eq!(invite_armed_tickets(view, 3, 10, &[b], Some(&shown_b)), vec![b]);
        assert!(invite_armed_tickets(view, 4, 10, &[b], Some(&shown_b)).is_empty());
        let armed_b = (view, 3, 10, vec![b], vec![b]);
        assert_eq!(invite_armed_tickets(view, 3, 10, &[b], Some(&armed_b)), vec![b]);
        assert!(invite_armed_tickets(view, 3, 10, &[a], Some(&armed_b)).is_empty());
    }

    #[test]
    fn ui_w18_invite_confirmation_and_decline_never_follow_same_friend_replacement() {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let a = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
        let b = VoiceInviteTicket { voice_chat: 45, generation: 2, ..a };
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = session.account;
        state.voice_session_scope = Some(session);
        state.friends.insert(a.peer, Relationship::Friend);
        state.voice.incoming = vec![a.peer];
        state.voice.incoming_tickets = vec![a];
        assert!(confirm_allowed(&state, Confirm::Accept(a), |_| false));
        state.voice.incoming_tickets = vec![b];
        assert_ne!(voice_id((a, "accept")), voice_id((b, "accept")));
        assert_ne!(confirmation_id(Confirm::Accept(a), "confirm-apply"),
            confirmation_id(Confirm::Accept(b), "confirm-apply"));
        assert!(!confirm_allowed(&state, Confirm::Accept(a), |_| false));
        assert!(route(&state, session, Intent::Confirmed(Confirm::Accept(a)), |_| false).is_none());
        assert!(route(&state, session, Intent::Decline(a), |_| false).is_none());
        assert!(matches!(route(&state, session, Intent::Confirmed(Confirm::Accept(b)), |_| false),
            Some(Command::VoiceSessionScoped(actual, VoiceOp::Accept(sent))) if actual == session && sent == b));
        assert!(matches!(route(&state, session, Intent::Decline(b), |_| false),
            Some(Command::VoiceSessionScoped(actual, VoiceOp::Decline(sent))) if actual == session && sent == b));
        state.voice.incoming_tickets.clear();
        assert!(route(&state, session, Intent::Decline(b), |_| false).is_none());
    }

    #[test]
    fn w48_back_bookmark_never_claims_replaced_invitation_or_changed_view() {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let a = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
        let b = VoiceInviteTicket { voice_chat: 45, generation: 2, ..a };
        let view = View::Friend(Some(9));
        let origin = voice_id((a, "accept"));
        let dismissed = DismissedReview::Confirmation(Pending { view, session,
            action: Confirm::Accept(a), visit: 5, armed_frame: 10, seen_frame: 11, origin, room_members: None, microphone_fault_at_open: false, direct_input_at_open: None });
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = session.account;
        state.voice_session_scope = Some(session);
        state.friends.insert(a.peer, Relationship::Friend);
        state.voice.incoming = vec![a.peer];
        state.voice.incoming_tickets = vec![a];
        let requests = VoiceRequests::default();
        assert_eq!(dismissed.origin(), origin);
        assert!(dismissed.current(view, Some(session), 5, 12, &state, &requests, |_| false));
        let receiving = dismissed.clone().dismissed_at(12);
        assert!(DismissedReview::retained(12, 12) && DismissedReview::retained(12, 13));
        assert!(!DismissedReview::retained(12, 14));
        assert!(receiving.current(view, Some(session), 5, 13, &state, &requests, |_| false));
        assert!(!receiving.current(view, Some(session), 6, 13, &state, &requests, |_| false));
        assert!(!dismissed.current(View::Group(22), Some(session), 5, 12, &state, &requests, |_| false));
        assert!(!dismissed.current(view, Some(session), 6, 12, &state, &requests, |_| false));
        state.voice.incoming_tickets = vec![b];
        assert!(!receiving.current(view, Some(session), 5, 13, &state, &requests, |_| false));
        assert!(!dismissed.current(view, Some(session), 5, 12, &state, &requests, |_| false));
        assert_ne!(dismissed.origin(), voice_id((b, "accept")));
        assert!(confirm_allowed(&state, Confirm::Accept(b), |_| false));
    }

    #[test]
    fn ui_w08_voice_microphone_requires_exact_current_connected_generation() {
        let original = scope(7, 1, 1);
        assert!(may_grant(original.session, Some(original.session), original, Some(original), CallPhase::InCall, true));
        assert!(!may_grant(original.session, Some(original.session), original, Some(scope(7, 1, 2)), CallPhase::InCall, true));
        assert!(!may_grant(original.session, Some(scope(7, 2, 1).session), original, Some(original), CallPhase::InCall, true));
        assert!(!may_grant(original.session, Some(original.session), original, Some(original), CallPhase::Ringing, true));
        assert!(!may_grant(original.session, Some(original.session), original, Some(original), CallPhase::Reconnecting, true));
        assert!(!may_grant(original.session, Some(original.session), original, Some(original), CallPhase::InCall, false));
    }
    fn w40_mic_state(target: CallTarget) -> (State, VoiceSessionScope, VoiceCallScope, View) {
        let (mut state, session, scope) = w17_state(target);
        state.voice_settings.push_to_talk = true;
        state.voice_settings.push_to_talk_key = "V".into();
        let view = match target {
            CallTarget::Friend(id) => {
                state.friends.insert(id, Relationship::Friend);
                View::Friend(Some(id))
            }
            CallTarget::Room { group, room } => {
                state.chat_groups.insert(group, model::ChatGroup {
                    id: group, rooms: vec![model::ChatRoomChannel {
                        id: room, voice_allowed: true, ..Default::default()
                    }], ..Default::default()
                });
                View::Group(group)
            }
        };
        (state, session, scope, view)
    }

    #[test]
    fn ui_w40_microphone_waits_for_matching_capture_for_friend_and_group() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope, view) = w40_mic_state(target);
            assert_eq!(call_in_view(&state, view).unwrap().1, scope);
            let stale = VoiceCallScope { generation: scope.generation - 1, ..scope };
            let stale_session = VoiceSessionScope { epoch: session.epoch - 1, ..session };
            for (settings_session, capture) in [
                (Some(session), None),
                (Some(session), Some((stale, 0))),
                (Some(stale_session), Some((scope, 0))),
            ] {
                state.voice_settings.readback.session = settings_session;
                state.voice_settings.readback.capture = capture;
                let readiness = microphone_readiness(&state, scope).unwrap();
                assert_eq!(readiness, MicrophoneReadiness::WaitingForCapture);
                assert!(readiness.notice().is_some());
                assert_eq!(readiness.revision(), None);
                assert!(state.voice.call.as_ref().unwrap().mic_problem.is_none());
                let attempted = Confirm::Microphone(scope, 0);
                assert!(!confirm_allowed(&state, attempted, |_| false));
                assert!(route(&state, session, Intent::Confirmed(attempted), |_| false).is_none());
            }

            state.voice_settings.readback.session = Some(session);
            state.voice_settings.readback.capture = Some((scope, 0));
            state.voice_settings.push_to_talk_key = "unsupported-fixture-key".into();
            assert_eq!(microphone_readiness(&state, scope), Some(MicrophoneReadiness::UnsupportedKey));
            state.voice_settings.push_to_talk_key = "V".into();
            let readiness = microphone_readiness(&state, scope).unwrap();
            assert_eq!(readiness.revision(), Some(0)); // The actor can start at revision zero.
            assert!(readiness.notice().is_none());
            assert!(state.voice.call.as_ref().unwrap().muted); // Readback is not consent.

            let review = Confirm::Microphone(scope, 0);
            assert!(confirm_allowed(&state, review, |_| false));
            assert!(matches!(route(&state, session, Intent::Confirmed(review), |_| false),
                Some(Command::VoiceScoped(sent, VoiceOp::GrantMicrophone { capture_revision: 0 })) if sent == scope));

            // A new route, missing readback, or an ended/replaced call retires a review.
            for capture in [Some((scope, 1)), None] {
                state.voice_settings.readback.capture = capture;
                assert!(!confirm_allowed(&state, review, |_| false));
                assert!(route(&state, session, Intent::Confirmed(review), |_| false).is_none());
            }
            state.voice_settings.readback.capture = Some((scope, 0));
            let replacement = VoiceCallScope { generation: scope.generation + 1, ..scope };
            state.voice_call_scope = Some(replacement);
            assert_eq!(microphone_readiness(&state, replacement), Some(MicrophoneReadiness::WaitingForCapture));
            assert!(route(&state, session, Intent::Confirmed(review), |_| false).is_none());
            state.voice_call_scope = None;
            state.voice.call = None;
            assert!(call_in_view(&state, view).is_none());
            assert!(microphone_readiness(&state, scope).is_none());
            assert!(route(&state, session, Intent::Confirmed(review), |_| false).is_none());
        }
    }

    #[test]
    fn w52_voice_input_switch_retires_old_grant_before_muted_state_arrives() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, call, view) = w40_mic_state(target);
            state.voice_settings.push_to_talk = false;
            let ticket = VoiceSettingsTicket { session, call: Some(call), revision: 5, request: 2 };
            let own = model::voice::Participant { steam_id: session.account, talking: true,
                ..Default::default() };
            let peer = model::voice::Participant { steam_id: 9, stream_revision: 4, talking: true,
                ..Default::default() };
            let label = |s: &State, p: &model::voice::Participant| {
                participant_label(s, call, s.voice.call.as_ref().unwrap(), p)
            };
            state.voice.call.as_mut().unwrap().muted = false;
            state.voice_settings.readback.capture = Some((call, 7));
            state.voice_settings.readback.input_device.verified_route = Some((call, "a".into()));
            state.voice_settings.readback.output_device.verified_route = Some((call, "a".into()));
            assert!(microphone_permission_current(&state, call));
            assert_eq!(label(&state, &own), t!("Talking"));
            assert_eq!(label(&state, &peer), t!("Talking"));

            // Speaker selection cannot invalidate local microphone permission.
            state.voice_settings.readback.output_device.pending = Some((ticket, None));
            assert!(microphone_permission_current(&state, call));
            assert_eq!(label(&state, &own), t!("Talking"));
            state.voice_settings.readback.output_device.pending = None;

            // Actor-issued input pending precedes its independent muted State
            // and new capture revision. It isn't an active input grant.
            state.voice_settings.readback.input_device.verified_route = None;
            state.voice_settings.readback.input_device.pending = Some((ticket, None));
            assert!(!microphone_permission_current(&state, call));
            assert_eq!(label(&state, &own), t!("In voice chat"));
            assert_eq!(label(&state, &peer), t!("Talking"));

            state.voice.call.as_mut().unwrap().muted = true;
            let old = Confirm::Microphone(call, 7);
            assert_eq!(microphone_readiness(&state, call), Some(MicrophoneReadiness::WaitingForCapture));
            assert!(!confirm_allowed(&state, old, |_| false));
            assert!(route_visible(&state, view, session, Intent::Confirmed(old), |_| false).is_none());
            for action in [VoiceOp::Leave, VoiceOp::SetMuted(true)] {
                assert!(route_visible(&state, view, session, Intent::Scoped(call, action), |_| false).is_some());
            }

            state.voice_settings.readback.input_device.pending = None;
            state.voice_settings.readback.capture = Some((call, 8));
            assert!(!microphone_permission_current(&state, call));
            assert!(!confirm_allowed(&state, old, |_| false));
            assert!(confirm_allowed(&state, Confirm::Microphone(call, 8), |_| false));

            // A rejoin to the same friend/room cannot borrow the old capture
            // proof, nor can an old pending ticket block the new call.
            let replacement = VoiceCallScope { generation: call.generation + 1, ..call };
            state.voice_call_scope = Some(replacement);
            state.voice_settings.readback.input_device.pending = Some((ticket, None));
            assert_eq!(microphone_readiness(&state, replacement), Some(MicrophoneReadiness::WaitingForCapture));
            state.voice_settings.readback.capture = Some((replacement, 0));
            assert_eq!(microphone_readiness(&state, replacement), Some(MicrophoneReadiness::Ready(0)));
            assert!(!microphone_permission_current(&state, replacement));
            assert!(route_visible(&state, view, session, Intent::Confirmed(old), |_| false).is_none());
        }
    }

    #[test]
    fn ui_w40_microphone_refresh_needs_a_new_gesture_after_paint() {
        use egui::TouchPhase::{End, Start};
        let (mut state, session, scope, view) = w40_mic_state(w36_room());
        let surface = VoiceSurface { view, visit: 5, session: Some(session), call: Some(scope),
            call_presentation: Some((CallPhase::InCall, false)), room_lease: None, review: None };
        let paint = w26_paint();
        let pos = paint.rect.center();
        let waiting = VoiceGate::new(None, surface, 10, true, false);
        // A disabled row never registers an action or remembers a touch-down.
        assert_eq!(microphone_readiness(&state, scope).unwrap().revision(), None);
        assert!(waiting.next.rows.is_empty());

        state.voice_settings.readback.capture = Some((scope, 7));
        let revision = microphone_readiness(&state, scope).unwrap().revision();
        let row = microphone_row_id(scope, revision).with((t!("Microphone off"), Some(t!("Allow microphone"))));
        let mut refreshed = VoiceGate::new(Some(waiting.next), surface, 11, true, false);
        let stale = refreshed.observe(row, paint, &[w26_touch(1, End, pos)], false);
        assert!(!stale.accepts(true, false) && !stale.accepts(false, false));
        let mut down = VoiceGate::new(Some(refreshed.next), surface, 12, true, false);
        assert!(down.observe(row, paint, &[w26_touch(2, Start, pos)], false).held);
        let mut up = VoiceGate::new(Some(down.next), surface, 13, true, false);
        let fresh = up.observe(row, paint, &[w26_touch(2, End, pos)], false);
        assert!(up.permit(&fresh, true, false));
        assert!(!up.permit(&fresh, true, false));
        // This is only the opening gesture. The next action is a separate review.
        let review = Pending { view, session, action: Confirm::Microphone(scope, 7), visit: 5,
            armed_frame: 13, seen_frame: 13, origin: microphone_row_id(scope, revision), room_members: None, microphone_fault_at_open: false, direct_input_at_open: None };
        assert!(review.accept(13).is_none());
        assert!(Pending { seen_frame: 14, ..review.clone() }.accept(14).is_some());

        // A newer receipt during review cannot retarget even a later press.
        state.voice_settings.readback.capture = Some((scope, 8));
        assert!(!confirm_allowed(&state, review.action, |_| false));
        assert!(route(&state, session, Intent::Confirmed(review.action), |_| false).is_none());
    }

    #[test]
    fn ui_w15_microphone_dialog_cannot_survive_same_call_media_revision() {
        let scope = scope(7, 4, 2);
        let session = scope.session;
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(session);
        state.voice_call_scope = Some(scope);
        state.friends.insert(9, Relationship::Friend);
        state.voice.call = Some(Call { target: scope.target, phase: CallPhase::InCall, people: Vec::new(),
            muted: true, deaf: false, mic_problem: None, speaker_problem: None });
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.capture = Some((scope, 8));
        let old = Confirm::Microphone(scope, 7);
        let fresh = Confirm::Microphone(scope, 8);
        assert!(!confirm_allowed(&state, old, |_| false));
        assert!(route(&state, session, Intent::Confirmed(old), |_| false).is_none());
        assert!(matches!(route(&state, session, Intent::Confirmed(fresh), |_| false),
            Some(Command::VoiceScoped(_, VoiceOp::GrantMicrophone { capture_revision: 8 }))));
    }

    #[test]
    fn ui_w22_root_cycle_only_offers_native_publishable_keys() {
        assert_eq!(next_root_ptt_key("Mouse4"), Some("Mouse5"));
        let mut keys = std::collections::BTreeSet::from(["Mouse4"]);
        let mut current = "Mouse4";
        loop {
            let next = next_root_ptt_key(current).expect("multiple ROOT keys");
            assert!(client::voice::native_ptt_key_assignable(next));
            assert!(!client::voice::ptt::PAD_KEYS.contains(&next));
            if next == "Mouse4" { break; }
            assert!(keys.insert(next), "loop did not return to starting key");
            current = next;
        }
        assert!(keys.contains("V") && keys.contains("Mouse5"));
        assert!(keys.contains(next_root_ptt_key("unrecognized stored key").unwrap()));
        for key in ["A", "Space", "Tab", "F1", "F2"] {
            assert_eq!(keys.contains(key), !cfg!(target_os = "linux"), "{key}");
        }
    }

    #[test]
    fn ui_w22_ptt_permission_rechecks_key_and_rejects_late_scope() {
        let original = scope(7, 4, 2);
        let session = original.session;
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(session);
        state.voice_call_scope = Some(original);
        state.friends.insert(9, Relationship::Friend);
        state.voice.call = Some(Call { target: original.target, phase: CallPhase::InCall, people: Vec::new(),
            muted: true, deaf: false, mic_problem: None, speaker_problem: None });
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.capture = Some((original, 8));
        state.voice_settings.push_to_talk = true;
        state.voice_settings.push_to_talk_key = "Space".into();
        let old = Confirm::Microphone(original, 8);
        assert_eq!(confirm_allowed(&state, old, |_| false), !cfg!(target_os = "linux"));
        assert_eq!(route(&state, session, Intent::Confirmed(old), |_| false).is_some(), !cfg!(target_os = "linux"));
        assert!(settings_allowed(&state, &VoiceSettingsChange::PushToTalk(false)));
        assert_eq!(settings_allowed(&state, &VoiceSettingsChange::PushToTalkKey("A".into())), !cfg!(target_os = "linux"));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::PushToTalkKey("unknown".into())));
        for &key in client::voice::ptt::PAD_KEYS {
            assert_eq!(settings_allowed(&state, &VoiceSettingsChange::PushToTalkKey(key.into())),
                cfg!(all(target_os = "linux", target_arch = "aarch64")) || cfg!(not(target_os = "linux")));
        }
        for key in ["V", "Mouse4", "Mouse5"] {
            assert!(settings_allowed(&state, &VoiceSettingsChange::PushToTalkKey(key.into())));
        }

        // Simulate the actor readback after a supported replacement. The
        // previous confirmation is discarded even in the same call.
        state.voice_settings.push_to_talk_key = "V".into();
        state.voice_settings.readback.capture = Some((original, 9));
        assert!(!confirm_allowed(&state, old, |_| false));
        assert!(route(&state, session, Intent::Confirmed(old), |_| false).is_none());
        let fresh = Confirm::Microphone(original, 9);
        assert!(confirm_allowed(&state, fresh, |_| false));
        assert!(matches!(route(&state, session, Intent::Confirmed(fresh), |_| false),
            Some(Command::VoiceScoped(call, VoiceOp::GrantMicrophone { capture_revision: 9 })) if call == original));

        let replacement = scope(7, 4, 3);
        state.voice_call_scope = Some(replacement);
        state.voice_settings.readback.capture = Some((replacement, 10));
        assert!(!confirm_allowed(&state, fresh, |_| false));
        assert!(route(&state, session, Intent::Confirmed(fresh), |_| false).is_none());
        let relogin = scope(7, 5, 1);
        state.voice_session_scope = Some(relogin.session);
        state.voice_call_scope = Some(relogin);
        state.voice_settings.readback.session = Some(relogin.session);
        state.voice_settings.readback.capture = Some((relogin, 11));
        assert!(route(&state, session, Intent::Confirmed(fresh), |_| false).is_none());
        assert!(route(&state, relogin.session, Intent::Confirmed(fresh), |_| false).is_none());
    }

    #[test]
    fn ui_w08_voice_offline_or_unbound_session_dispatches_nothing() {
        let state = State::default();
        let original = scope(7, 1, 1);
        for intent in [
            Intent::Confirmed(Confirm::Start(CallTarget::Friend(9))),
            Intent::Confirmed(Confirm::Accept(VoiceInviteTicket { session: original.session, peer: 9, voice_chat: 44, generation: 1 })),
            Intent::Decline(VoiceInviteTicket { session: original.session, peer: 9, voice_chat: 44, generation: 1 }),
            Intent::Confirmed(Confirm::Microphone(original, 1)),
            Intent::Scoped(original, VoiceOp::SetMuted(false)),
            Intent::Scoped(original, VoiceOp::SetMuted(true)),
            Intent::Scoped(original, VoiceOp::Leave),
            Intent::Devices, Intent::Settings(SettingsBaseline {
                session: original.session, call: None, revision: 0,
            }.press(SettingsEdit::gain(GainTarget::Input, 1.0, Some(0.5)))),
        ] {
            assert!(route(&state, original.session, intent, |_| false).is_none());
        }
    }
    #[test]
    fn w52_processing_friend_and_room_edit_dies_on_revoke_exit_cancel_or_relogin() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, call, view) = w40_mic_state(target);
            state.voice_settings.readback.capture = Some((call, 3));
            let base = SettingsBaseline::observed(&state).unwrap();
            let current = state.voice_settings.noise_gate;
            let pick = base.press(SettingsEdit::NoiseGate { original: current,
                desired: VoiceGateLevel::Low, capture: Some(3) });
            assert!(matches!(route_visible(&state, view, session, Intent::Settings(pick.clone()), |_| false),
                Some(Command::VoiceSessionScoped(s, VoiceOp::ChangeSettings { ticket, change:
                    VoiceSettingsChange::NoiseGate { level: VoiceGateLevel::Low, capture: Some(3) } }))
                if s == session && ticket.call == Some(call)));
            let id = voice_id("gate-fixture");
            let popup = DevicePicker { view, visit: 1, session, call: Some(call), input: true, inventory: 0,
                origin: id, gate: Some((base, current, Some(3))), opened: 9, armed: 9, seen: 10, page: None };
            assert!(!popup.can_apply(9, &state));
            assert!(popup.can_apply(10, &state));
            assert!(!popup.same_visit(view, Some(session), 2, 10)); // cancelled visit cannot resume
            state.voice_settings.readback.capture = Some((call, 4));
            assert!(!popup.can_apply(10, &state));
            assert!(route_visible(&state, view, session, Intent::Settings(pick.clone()), |_| false).is_none());
            state.voice.call = None; state.voice_call_scope = None;
            assert!(route_visible(&state, view, session, Intent::Settings(pick.clone()), |_| false).is_none());
            let relog = VoiceSessionScope { epoch: session.epoch + 1, ..session };
            state.voice_session_scope = Some(relog);
            state.voice_settings.readback.session = Some(relog);
            assert!(route_visible(&state, view, relog, Intent::Settings(pick), |_| false).is_none());
            assert_eq!(state.voice_settings.noise_gate, current);
            assert!(!state.voice_settings.auto_gain_control);
            state.link = client::Link::Offline;
            assert!(processing_capture(&state).is_none());
        }
    }

    #[test]
    fn w52_processing_toggle_150_percent_preserves_original_touch_and_pad_witness() {
        let s = 1.5;
        let (mut state, _session, call, _) = w40_mic_state(CallTarget::Friend(9));
        state.voice_settings.readback.capture = Some((call, 7));
        let press = SettingsBaseline::observed(&state).unwrap().press(SettingsEdit::AutoGain {
            original: false, capture: Some(7) });
        let row = voice_id("agc-toggle-150");
        let rect = Rect::from_min_size(pos2(0., 0.), vec2(480. * s, 56. * s));
        let paint = VoicePaint { rect, clip: rect.expand(4.0), review: None };
        let surface = w26_surface();
        let mut old = VoiceGate::new(None, surface, 10, true, false);
        old.observe_operation(row, paint, &[], false, Some(&press));
        let mut pad = VoiceGate::new(Some(old.next.clone()), surface, 11, true, false);
        let edge = pad.observe_operation(row, paint, &[], false, Some(&press));
        assert!(pad.permit(&edge, false, false));
        assert!(!pad.permit(&edge, false, false)); // repeat pass cannot toggle twice
        let mut touch = VoiceGate::new(Some(old.next), surface, 11, true, false);
        touch.observe_operation(row, paint, &[w26_touch(1, egui::TouchPhase::Start, rect.center())], false, Some(&press));
        let mut finish = VoiceGate::new(Some(touch.next.clone()), surface, 12, true, false);
        let up = [w26_touch(1, egui::TouchPhase::End, rect.center())];
        let ok = finish.observe_operation(row, paint, &up, false, Some(&press));
        assert!(finish.permit(&ok, true, false));
        assert!(matches!(ok.released_settings.unwrap().change(&state),
            Some(VoiceSettingsChange::AutoGain { enabled: true, capture: Some(7) })));
        state.voice_settings.readback.capture = Some((call, 8));
        let changed = SettingsBaseline::observed(&state).unwrap().press(SettingsEdit::AutoGain {
            original: false, capture: Some(8) });
        let mut revoked = VoiceGate::new(Some(touch.next), surface, 12, true, false);
        let stale = revoked.observe_operation(row, paint, &up, false, Some(&changed));
        assert!(!revoked.permit(&stale, true, false));
    }

    #[test]
    fn w53_agc_pending_keeps_only_current_readout_focus_until_fresh_confirmation() {
        for (target, scale) in [(CallTarget::Friend(9), 1.0), (CallTarget::Friend(9), 1.5),
            (w36_room(), 1.0), (w36_room(), 1.5)] {
            let (mut state, session, call, view) = w40_mic_state(target);
            state.voice_settings.readback.capture = Some((call, 7));
            assert!(!state.voice_settings.auto_gain_control);
            let lease = match target {
                CallTarget::Room { group, room } => Some(VoiceRoomTicket { session, group, room, lease: 1 }),
                _ => None,
            };
            let visit = 5;
            let surface = VoiceSurface { view, visit, session: Some(session), call: Some(call),
                call_presentation: Some((CallPhase::InCall, false)), room_lease: lease, review: None };
            let original = auto_gain_row_id(surface, Some((Some(call), Some(7))));
            let fallback = voice_id(("agc-fallback", scale == 1.5));
            let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(520.0, 450.0));
            let ctx = egui::Context::default();
            let mut textures = crate::test_textures::FrameTextures::default();
            let mut bp = BigPicture::default();
            let mut previous = None;
            let mut render = |state: &State, surface: VoiceSurface, cover: bool, press: bool,
                events: Vec<egui::Event>, seed: bool| {
                let mut intent = None;
                let mut focused = None;
                let mut registered = false;
                let mut witnessed = false;
                let mut fallback_hit = false;
                let mut center = None;
                let mut output = ctx.run_ui(egui::RawInput {
                    screen_rect: Some(clip), events, ..Default::default()
                }, |ui| {
                    if seed { bp.focus.current = Some(original); }
                    bp.focus.begin(ui, None, press);
                    let frame = ui.ctx().cumulative_frame_nr();
                    let first = ui.ctx().current_pass_index() == 0;
                    let mut panel = Panel { reader_offer: None, left: 10.0, width: 460.0, y: 20.0,
                        scale, input_blocked: cover, clip, touch_scroll: false, scroll_key: String::new(),
                        member_manual_scroll: false, member_scroll_in_flight: false, group_member_focus: None,
                        gate: VoiceGate::new(previous.take(), surface, frame, first, false) };
                    let mut controls = Controls { view: surface.view, session: surface.session,
                        room_lease: surface.room_lease, visit: surface.visit, frame, key: Id::NULL,
                        pending: None, device_picker: None, requests: VoiceRequests::default(),
                        ptt_transition: false, block_panel: cover, intent: None, enabled: true };
                    processing_rows(&mut bp, ui, &mut panel, &mut controls, state,
                        SettingsBaseline::observed(state), true);
                    registered = bp.focus.exists(original);
                    center = bp.focus.focused().map(|(rect, _)| rect.center());
                    witnessed = panel.gate.next.rows.contains_key(&original);
                    fallback_hit = bp.focus.item(ui, fallback,
                        Rect::from_min_size(pos2(10.0, 310.0), vec2(460.0, 52.0)), clip, Place::Page).activated;
                    bp.focus.end(&[fallback], fallback);
                    focused = bp.focus.current;
                    intent = controls.intent;
                    previous = Some(panel.gate.next);
                });
                textures.finish(&mut output);
                let labels = output.shapes.iter().filter_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) => Some(text.galley.job.text.clone()), _ => None,
                }).collect::<Vec<_>>();
                assert!(!fallback_hit, "an old AGC edge must not move to the next action");
                (intent, focused, registered, witnessed, center, labels)
            };

            let (intent, focus, registered, witness, point, _) =
                render(&state, surface, false, false, vec![], true);
            assert!(intent.is_none() && registered && witness);
            assert_eq!(focus, Some(original));
            let point = point.expect("original AGC row is visible");
            let (intent, _, _, _, _, _) = render(&state, surface, false, true, vec![], false);
            let command = route_visible(&state, view, session, intent.expect("one new confirmation"), |_| false);
            let Some(Command::VoiceSessionScoped(seen, VoiceOp::ChangeSettings { ticket, change })) = command
            else { panic!("production AGC row did not route the edit"); };
            assert_eq!(seen, session);
            assert_eq!(change, VoiceSettingsChange::AutoGain { enabled: true, capture: Some(7) });

            let (intent, _, _, _, _, _) = render(&state, surface, false, false,
                vec![w26_touch(1, egui::TouchPhase::Start, point)], false);
            assert!(intent.is_none());
            state.voice_settings.readback.processing_pending = Some(ticket);
            for events in [vec![w26_touch(1, egui::TouchPhase::End, point)], vec![]] {
                let (intent, focus, registered, witness, _, labels) =
                    render(&state, surface, false, true, events, false);
                assert!(intent.is_none() && registered && !witness);
                assert_eq!(focus, Some(original));
                assert!(labels.iter().any(|label| label == processing_label(true)));
                assert!(labels.iter().any(|label| label == t!("Pending")));
                assert!(!state.voice_settings.auto_gain_control);
                // Other settings can be published while the processing ticket
                // is still current for this exact call and capture.
                state.voice_settings.readback.revision += 1;
            }

            // Scope changes and coverage cannot borrow that logical readout.
            let relog = VoiceSessionScope { account: session.account + 1, epoch: session.epoch + 1 };
            let replacement = VoiceCallScope { session: relog, generation: call.generation + 1, ..call };
            let mut relog_state = state.clone();
            relog_state.steam_id = relog.account;
            relog_state.voice_session_scope = Some(relog);
            relog_state.voice_call_scope = Some(replacement);
            relog_state.voice_settings.readback.session = Some(relog);
            relog_state.voice_settings.readback.capture = Some((replacement, 7));
            for (altered, foreign, cover) in [
                (relog_state, VoiceSurface { session: Some(relog), call: Some(replacement),
                    room_lease: lease.map(|lease| VoiceRoomTicket { session: relog, ..lease }),
                    ..surface }, false),
                (state.clone(), VoiceSurface { visit: visit + 1, ..surface }, false),
                (state.clone(), surface, true),
                ({
                    let mut changed = state.clone();
                    changed.voice_settings.readback.capture = Some((call, 8));
                    changed
                }, surface, false),
                ({
                    let mut changed = state.clone();
                    changed.voice_settings.readback.processing_pending = Some(VoiceSettingsTicket {
                        session: VoiceSessionScope { epoch: session.epoch + 1, ..session }, ..ticket
                    });
                    changed
                }, surface, false),
            ] {
                let (intent, focus, registered, witness, _, _) =
                    render(&altered, foreign, cover, true, vec![], true);
                assert!(intent.is_none() && !registered && !witness);
                assert_eq!(focus, Some(fallback));
            }
            let (intent, focus, registered, witness, _, _) =
                render(&state, surface, false, false, vec![], false);
            assert!(intent.is_none() && !registered && !witness);
            assert_eq!(focus, Some(fallback), "pending AGC is not a new navigation stop");

            // Resume with a current readback, but a retiring confirmation edge
            // from the disabled frame must not be treated as a second edit.
            let (_, focus, _, _, _, _) = render(&state, surface, false, false, vec![], true);
            assert_eq!(focus, Some(original));
            state.voice_settings.readback.processing_pending = None;
            state.voice_settings.readback.revision += 1;
            state.voice_settings.auto_gain_control = true;
            let (intent, _, _, witness, _, _) = render(&state, surface, false, true, vec![], false);
            assert!(intent.is_none() && witness);
            let (intent, _, _, _, _, _) = render(&state, surface, false, false, vec![], false);
            assert!(intent.is_none());
            let (intent, _, _, _, _, _) = render(&state, surface, false, true, vec![], false);
            let accepted = route_visible(&state, view, session, intent.expect("independent fresh confirmation"), |_| false);
            assert!(matches!(accepted,
                Some(Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings {
                    change: VoiceSettingsChange::AutoGain { enabled: false, capture: Some(7) }, ..
                }))));
        }
    }

    #[test]
    fn ui_w15_voice_settings_refuse_unbound_member_devices_and_nan() {
        let session = scope(7, 3, 1).session;
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(session);
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.revision = 4;
        let gain = VoiceSettingsChange::InputGain(0.5);
        assert!(settings_allowed(&state, &gain));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::InputGain(f32::NAN)));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::PersonGain { who: 71, stream_revision: 7, gain: 0.0 }));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::Input(Some("departed-device".into()))));
        let press = SettingsBaseline::observed(&state).unwrap().press(
            SettingsEdit::gain(GainTarget::Input, GainTarget::Input.original(&state), Some(0.5)));
        assert!(matches!(route(&state, session, Intent::Settings(press), |_| false),
            Some(Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings { ticket, .. }))
                if ticket.session == session && ticket.call.is_none() && ticket.revision == 4 && ticket.request != 0));
    }
    fn w17_state(target: CallTarget) -> (State, VoiceSessionScope, VoiceCallScope) {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let call = VoiceCallScope { session, generation: 9, target };
        let mut state = State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(session);
        state.voice_call_scope = Some(call);
        state.voice.call = Some(Call { target, phase: CallPhase::InCall, people: Vec::new(), muted: true,
            deaf: false, mic_problem: None, speaker_problem: None });
        let endpoints = || ["a", "b", "c"].into_iter()
            .map(|id| AudioDevice { id: id.into(), name: "Same name".into() }).collect();
        state.voice_devices = Some((endpoints(), endpoints()));
        state.voice_settings.input = Some("a".into());
        state.voice_settings.output = Some("a".into());
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.revision = 5;
        state.voice_settings.readback.inventory_revision = Some(5);
        (state, session, call)
    }

    #[test]
    fn m24k_friend_and_group_direction_events_revoke_old_media_and_navigation() {
        use client::Event;
        use model::voice::VoiceEvent;
        use CallPlaybackReadout::*;
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, call, view)=w40_mic_state(target);
            state.voice_settings.push_to_talk=false;
            state.phase=client::state::Phase::LoggedIn;
            state.account="synthetic".into();
            let mut settings=state.voice_settings.clone();
            settings.input_volume=1.0;
            settings.output_volume=1.0;
            settings.readback.capture=Some((call,9));
            settings.readback.input_device.verified_route=Some((call,"a".into()));
            settings.readback.output_device.verified_route=Some((call,"a".into()));
            state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
            let mut raw=state.voice.clone();
            raw.call.as_mut().unwrap().muted=false;
            raw.call.as_mut().unwrap().people=vec![
                model::voice::Participant{steam_id:session.account,talking:true,..Default::default()},
                model::voice::Participant{steam_id:9,stream_revision:4,talking:true,..Default::default()},
            ];
            state.apply(&Event::Voice(VoiceEvent::State(raw.clone())));
            assert_eq!(call_playback_readout(&state,call),Some(Ready));
            assert!(microphone_permission_current(&state,call));
            assert!(self_speaking(&state,call,state.voice.call.as_ref().unwrap()));
            let other=match view{View::Friend(_)=>View::Group(987),View::Group(_)=>View::Friend(Some(9))};
            assert!(call_in_view(&state,other).is_none());

            // Provider output switch/failure does not change the input grant.
            let ticket=VoiceSettingsTicket{session,call:Some(call),revision:5,request:8};
            settings.readback.output_device.pending=Some((ticket,Some("b".into())));
            state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
            assert_eq!(call_playback_readout(&state,call),Some(Pending));
            assert!(Pending.label().contains(t!("Pending")));
            assert!(microphone_permission_current(&state,call));
            assert!(activity_route_current(&state,call,true));
            settings.readback.output_device.pending=None;
            raw.call.as_mut().unwrap().speaker_problem=Some("synthetic output loss".into());
            state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
            state.apply(&Event::Voice(VoiceEvent::State(raw.clone())));
            assert_eq!(call_playback_readout(&state,call),Some(Unavailable));
            assert!(microphone_permission_current(&state,call));

            // Independent input fault, while playback recovers.
            raw.call.as_mut().unwrap().speaker_problem=None;
            raw.call.as_mut().unwrap().mic_problem=Some("synthetic mic loss".into());
            settings.output=Some("b".into());
            settings.readback.output_device.verified_route=Some((call,"b".into()));
            state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
            state.apply(&Event::Voice(VoiceEvent::State(raw.clone())));
            assert_eq!(call_playback_readout(&state,call),Some(Ready));
            assert!(!microphone_permission_current(&state,call));
            assert!(!activity_route_current(&state,call,true));
            assert_eq!(participant_label(&state,call,state.voice.call.as_ref().unwrap(),
                &raw.call.as_ref().unwrap().people[0]),t!("Microphone unavailable"));

            let visit=10;
            let origin=device_row_id(session,endpoint_scope(&state,view),visit,false);
            assert_ne!(origin,device_row_id(session,Some(call),visit,true));
            let picker=DevicePicker{view,visit,session,call:Some(call),input:false,inventory:5,origin,
                gate:None,opened:1,armed:1,seen:2,page:None};
            settings.readback.inventory_revision=None;
            state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
            assert!(!picker.can_apply(2,&state));
            assert!(picker.endpoint_return_current(&state));
            let bookmark=DismissedReview::Picker(picker).dismissed_at(2);
            assert!(bookmark.current(view,Some(session),visit,3,&state,&VoiceRequests::default(),|_|false));
            assert!(!bookmark.current(other,Some(session),visit,3,&state,&VoiceRequests::default(),|_|false));

            raw.call.as_mut().unwrap().phase=CallPhase::Reconnecting;
            raw.call.as_mut().unwrap().muted=true;
            state.apply(&Event::Voice(VoiceEvent::State(raw.clone())));
            assert!(!activity_route_current(&state,call,true)&&!activity_route_current(&state,call,false));
            assert!(call_playback_readout(&state,call).is_none());
            assert!(!microphone_permission_current(&state,call));
            assert!(picker.endpoint_return_current(&state),"same call can restore only the disabled row");
            assert!(!picker.can_apply(2,&state));

            // New authenticated session + late old Settings/participant state.
            let replacement_session=VoiceSessionScope{epoch:session.epoch+1,..session};
            state.apply(&Event::VoiceSessionScope(Some(replacement_session)));
            let replacement=VoiceCallScope{session:replacement_session,generation:call.generation+1,..call};
            raw.call.as_mut().unwrap().phase=CallPhase::InCall;
            raw.call.as_mut().unwrap().muted=false;
            raw.call.as_mut().unwrap().mic_problem=None;
            state.apply(&Event::Voice(VoiceEvent::State(raw.clone())));
            state.apply(&Event::VoiceScope(Some(replacement)));
            settings.output_volume=0.0;
            state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
            assert_ne!(origin,device_row_id(replacement_session,Some(replacement),visit,false));
            assert_eq!(call_playback_readout(&state,replacement),Some(Unverified));
            assert_eq!(scoped_phase_label(&state,replacement,CallPhase::InCall),t!("Not confirmed"));
            assert_eq!(participant_label(&state,replacement,state.voice.call.as_ref().unwrap(),
                &raw.call.as_ref().unwrap().people[1]),t!("Not confirmed"));
            assert!(!picker.endpoint_return_current(&state));
            let endpoints=devices(&[AudioDevice{id:"a".into(),name:"synthetic endpoint".into()}]);
            let feedback=device_route_feedback(&state,replacement_session,false,&endpoints);
            assert_eq!(feedback.status,DeviceRouteStatus::SelectedUnverified);
            assert_eq!(feedback.selection,t!("Not confirmed"));
            assert!(!feedback.selection_available);
            state.apply(&Event::Link(client::Link::Offline));
            assert!(call_playback_readout(&state,replacement).is_none());
        }
    }

    #[test]
    fn ui_w27_preference_and_no_mic_coexist_without_masking_playback() {
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        let options = devices(&state.voice_devices.as_ref().unwrap().0);
        state.voice.call.as_mut().unwrap().mic_problem = Some("fixture-no-mic".into());
        state.voice_settings.readback.capture = Some((call, 8));
        state.voice_settings.readback.input_device.receipt = Some(model::voice::VoiceSettingsReceipt {
            ticket: VoiceSettingsTicket { session, call: Some(call), revision: 5, request: 1 },
            change: VoiceSettingsChange::Input(Some("a".into())),
            outcome: VoiceSettingsOutcome::Preference,
        });
        // A stale optimistic proof must not defeat the real microphone fault.
        state.voice_settings.readback.input_device.verified_route = Some((call, "a".into()));
        state.voice_settings.readback.output_device.verified_route = Some((call, "a".into()));
        let before = state.voice_settings.clone();
        let input = device_route_feedback(&state, session, true, &options);
        assert_eq!(input.status, DeviceRouteStatus::SelectedUnverified);
        assert_eq!(input.receipt, Some(VoiceSettingsOutcome::Preference));
        assert!(input.problem && input.selection_available);
        let output = device_route_feedback(&state, session, false, &options);
        assert!(matches!(output.status, DeviceRouteStatus::Confirmed(_)));
        assert!(!output.problem);
        assert_eq!(state.voice_settings, before); // readback never issues a command
        assert!(state.voice.call.as_ref().unwrap().muted);
    }

    #[test]
    fn ui_w27_preselection_and_explicit_grant_need_a_separate_current_stream_proof() {
        let (mut state, session, call) = w17_state(CallTarget::Room { group: 11, room: 12 });
        let options = devices(&state.voice_devices.as_ref().unwrap().0);
        state.voice_settings.readback.capture = Some((call, 8));
        let ticket = VoiceSettingsTicket { session, call: Some(call), revision: 5, request: 1 };
        state.voice_settings.readback.input_device.receipt = Some(model::voice::VoiceSettingsReceipt {
            ticket, change: VoiceSettingsChange::Input(Some("a".into())), outcome: VoiceSettingsOutcome::Preference,
        });
        assert_eq!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::SelectedUnverified);
        // Selecting a device routes only a scoped settings change, never a
        // capture grant. Permission and the producer's opened-stream proof
        // are represented by subsequent independent fixture state.
        assert!(matches!(route(&state, session, Intent::Device { input: true, selected: Some("a".into()),
            inventory: 5, call: Some(call) }, |_| false),
            Some(Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings {
                change: VoiceSettingsChange::Input(_), .. }))));
        state.voice.call.as_mut().unwrap().muted = false;
        assert_eq!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::SelectedUnverified);
        state.voice_settings.readback.input_device.verified_route = Some((call, "a".into()));
        assert!(matches!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::Confirmed(name) if name == device_label(&options, &Some("a".into()))));
        state.voice.call.as_mut().unwrap().muted = true;
        assert_eq!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::SelectedUnverified);
    }

    #[test]
    fn m42b_direct_hotplug_retires_mic_review_but_fresh_device_selection_is_not_a_grant() {
        let (mut state, session, call, view) = w40_mic_state(CallTarget::Friend(9));
        // Voice publications are admitted only for a signed-in, non-demo session.
        state.phase = client::state::Phase::LoggedIn;
        state.account = "synthetic".into();
        state.voice_settings.readback.capture = Some((call, 7));
        let action = Confirm::Microphone(call, 7);
        let original = Pending { view, session, action, visit: 1, armed_frame: 1, seen_frame: 2,
            origin: microphone_row_id(call, Some(7)), room_members: None, microphone_fault_at_open: false,
            direct_input_at_open: Some(DirectInputReview::capture(&state)) };
        assert!(original.microphone_current(&state));
        let mut devices = state.voice_devices.clone().unwrap();
        devices.0 = vec![AudioDevice { id: "new".into(), name: "Same name".into() }];
        state.apply(&client::Event::Voice(model::voice::VoiceEvent::Devices { inputs: devices.0, outputs: devices.1 }));
        assert!(matches!(state.voice_devices.as_ref().map(|(inputs, _)| inputs.as_slice()),
            Some([device]) if device.id == "new" && device.name == "Same name"));
        // Devices can arrive first: the old capture ticket must already be unusable.
        assert_eq!(state.voice_settings.readback.inventory_revision, Some(5));
        assert!(!confirm_allowed(&state, action, |_| false));
        let mut updated = state.voice_settings.clone();
        updated.readback.inventory_revision = Some(6);
        updated.readback.revision = 6;
        state.apply(&client::Event::Voice(model::voice::VoiceEvent::Settings(updated)));
        assert_eq!(state.voice_settings.readback.inventory_revision, Some(6));
        assert!(!original.microphone_current(&state));
        assert!(!confirm_allowed(&state, action, |_| false));
        // Back dismisses the retired review once, without a route command. Restored
        // focus is not a second click, and selecting a replacement is not consent.
        let ctx = egui::Context::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Voice(session, VoiceRoute::Friends(Some(9))));
        let visit = bp.page_focus_epoch;
        let mut textures = FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let frame = ui.ctx().cumulative_frame_nr();
            let retired = Pending { visit, armed_frame: frame, seen_frame: frame, ..original.clone() };
            ui.ctx().data_mut(|d| d.insert_temp(voice_id("confirmation"), retired));
            assert!(cancel_pending(&mut bp, ui.ctx(), session, visit));
            assert!(!cancel_pending(&mut bp, ui.ctx(), session, visit));
            assert!(ui.ctx().data(|d| d.get_temp::<Pending>(voice_id("confirmation"))).is_none());
            assert_eq!(bp.focus.current, Some(original.origin));
            assert!(!bp.focus.controller_press_on(original.origin));
        });
        textures.finish(&mut out);
        assert!(state.voice.call.as_ref().unwrap().muted);
        let select = |id: Option<&str>, inventory| Intent::Device {
            input: true, selected: id.map(str::to_owned), inventory, call: Some(call),
        };
        assert!(route(&state, session, select(Some("new"), 5), |_| false).is_none());
        assert!(route(&state, session, select(Some("a"), 6), |_| false).is_none());
        for choice in [Some("new"), None] {
            assert!(matches!(route(&state, session, select(choice, 6), |_| false),
                Some(Command::VoiceSessionScoped(_, VoiceOp::ChangeSettings {
                    change: VoiceSettingsChange::Input(id), ..
                })) if id.as_deref() == choice));
        }
        state.voice_settings.input = None;
        let reviewed_default = Pending { direct_input_at_open: Some(DirectInputReview::capture(&state)), ..original };
        assert!(reviewed_default.microphone_current(&state));
        // Devices can arrive before the new Settings revision. Same label and
        // literal default do not transfer consent to the replacement.
        state.apply(&client::Event::Voice(model::voice::VoiceEvent::Devices {
            inputs: vec![AudioDevice { id: "different".into(), name: "Same name".into() }], outputs: vec![],
        }));
        assert!(!reviewed_default.microphone_current(&state));
        let fresh_default = Pending { direct_input_at_open: Some(DirectInputReview::capture(&state)), ..reviewed_default };
        assert!(fresh_default.microphone_current(&state));
        state.voice_settings.readback.inventory_revision = Some(7);
        assert!(!fresh_default.microphone_current(&state));
        assert!(state.voice.call.as_ref().unwrap().muted);
    }

    #[test]
    fn ui_w27_old_generation_and_replaced_device_cannot_confirm_new_selection() {
        let (mut state, session, old_call) = w17_state(CallTarget::Friend(9));
        let options = devices(&state.voice_devices.as_ref().unwrap().0);
        state.voice.call.as_mut().unwrap().muted = false;
        state.voice_settings.readback.capture = Some((old_call, 8));
        state.voice_settings.readback.input_device.verified_route = Some((old_call, "a".into()));
        let current = VoiceCallScope { generation: old_call.generation + 1, ..old_call };
        state.voice_call_scope = Some(current);
        assert_eq!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::SelectedUnverified);
        state.voice_settings.readback.input_device.verified_route = Some((current, "a".into()));
        assert_eq!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::SelectedUnverified); // capture still belongs to old call
        state.voice_settings.readback.capture = Some((current, 9));
        assert!(matches!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::Confirmed(_)));
        state.voice_settings.input = Some("b".into());
        assert_eq!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::SelectedUnverified);
        let replaced = devices(&[AudioDevice { id: "replacement".into(), name: "Same name".into() }]);
        state.voice_settings.input = Some("a".into());
        let feedback = device_route_feedback(&state, session, true, &replaced);
        assert_eq!(feedback.status, DeviceRouteStatus::SelectedUnverified);
        assert!(!feedback.selection_available);
        // Even the same backend ID is no proof after the producer retires
        // its serial-bound stream on a graph change.
        state.voice_settings.readback.input_device.verified_route = None;
        assert_eq!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::SelectedUnverified);
        let new_session = VoiceSessionScope { epoch: session.epoch + 1, ..session };
        state.voice_session_scope = Some(new_session);
        state.voice_settings.readback.input_device.verified_route = Some((current, "a".into()));
        assert_eq!(device_route_feedback(&state, new_session, true, &options).status,
            DeviceRouteStatus::SelectedUnverified);
    }

    #[test]
    fn ui_w27_default_output_confirmation_and_pending_receipt_scope_stay_independent() {
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        let options = devices(&state.voice_devices.as_ref().unwrap().1);
        state.voice_settings.output = None;
        state.voice_settings.readback.output_device.verified_route = Some((call, "b".into()));
        assert!(matches!(device_route_feedback(&state, session, false, &options).status,
            DeviceRouteStatus::Confirmed(name) if name == device_label(&options, &Some("b".into()))));
        let old = VoiceSettingsTicket { session, call: None, revision: 4, request: 1 };
        let current = VoiceSettingsTicket { session, call: Some(call), revision: 5, request: 2 };
        state.voice_settings.readback.output_device.pending = Some((old, Some("a".into())));
        assert!(matches!(device_route_feedback(&state, session, false, &options).status,
            DeviceRouteStatus::Confirmed(_)));
        state.voice_settings.readback.output_device.pending = Some((current, Some("a".into())));
        let pending = device_route_feedback(&state, session, false, &options);
        assert!(matches!(pending.status, DeviceRouteStatus::Pending(_)));
        assert!(pending.receipt.is_none());
        state.voice_settings.readback.output_device.pending = None;
        state.voice_settings.readback.inventory_revision = None;
        let unavailable = device_route_feedback(&state, session, false, &options);
        assert_eq!(unavailable.status, DeviceRouteStatus::SelectedUnverified);
        assert!(!unavailable.selection_available);
        state.voice_settings.readback.inventory_revision = Some(6);
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert_eq!(device_route_feedback(&state, session, false, &options).status,
            DeviceRouteStatus::SelectedUnverified);
    }

    #[test]
    fn w52_voice_default_reopen_never_borrows_the_previous_direction_proof() {
        let (mut state, session, call, _) = w40_mic_state(CallTarget::Friend(9));
        state.voice_settings.push_to_talk = false;
        let own = model::voice::Participant { steam_id: session.account, talking: true,
            ..Default::default() };
        let peer = model::voice::Participant { steam_id: 9, stream_revision: 4, talking: true,
            ..Default::default() };
        let label = |s: &State, person: &model::voice::Participant|
            participant_label(s, call, s.voice.call.as_ref().unwrap(), person);
        let inputs = devices(&state.voice_devices.as_ref().unwrap().0);
        let outputs = devices(&state.voice_devices.as_ref().unwrap().1);
        state.voice.call.as_mut().unwrap().muted = false;
        state.voice_settings.output = None;
        state.voice_settings.readback.capture = Some((call, 7));
        state.voice_settings.readback.input_device.verified_route = Some((call, "a".into()));
        state.voice_settings.readback.output_device.verified_route = Some((call, "a".into()));
        assert_eq!(label(&state, &own), t!("Talking"));
        assert_eq!(label(&state, &peer), t!("Talking"));

        let ticket = VoiceSettingsTicket { session, call: Some(call), revision: 5, request: 2 };
        let previous = VoiceSettingsTicket {
            call: Some(VoiceCallScope { generation: call.generation - 1, ..call }), ..ticket
        };
        state.voice_settings.readback.output_device.pending = Some((previous, None));
        assert_eq!(label(&state, &peer), t!("Talking"), "stale request must not hide a live route");
        state.voice_settings.readback.output_device.pending = Some((ticket, None));
        assert!(matches!(device_route_feedback(&state, session, false, &outputs).status,
            DeviceRouteStatus::Pending(_)));
        assert_eq!(label(&state, &peer), t!("In voice chat"));
        assert_eq!(label(&state, &own), t!("Talking"), "speaker proof is independent of capture");

        state.voice_settings.readback.output_device.verified_route = None;
        state.voice_settings.readback.output_device.pending = None;
        assert_eq!(label(&state, &peer), t!("In voice chat"));
        state.voice_settings.readback.output_device.verified_route = Some((call, "b".into()));
        assert_eq!(label(&state, &peer), t!("Talking"));
        state.voice_settings.readback.capture = Some((call, 0));
        assert_eq!(label(&state, &own), t!("In voice chat"));
        assert_eq!(device_route_feedback(&state, session, true, &inputs).status,
            DeviceRouteStatus::SelectedUnverified);
        assert_eq!(label(&state, &peer), t!("Talking"), "capture loss is independent of playback");
        state.voice_settings.readback.capture = Some((call, 8));
        assert!(matches!(device_route_feedback(&state, session, true, &inputs).status,
            DeviceRouteStatus::Confirmed(_)));
        assert_eq!(label(&state, &own), t!("Talking"));
    }

    #[test]
    fn ui_w17_picker_retries_same_preference_and_reaches_alternatives_in_both_call_views() {
        for target in [CallTarget::Friend(9), CallTarget::Room { group: 11, room: 12 }] {
            let (state, session, call) = w17_state(target);
            for input in [true, false] {
                for id in [Some("b"), Some("a"), Some("c"), None] {
                    let selected = id.map(str::to_owned);
                    let cmd = route(&state, session, Intent::Device { input, selected: selected.clone(),
                        inventory: 5, call: Some(call) }, |_| false);
                    let criterion = if input { VoiceSettingsChange::Input(selected) }
                        else { VoiceSettingsChange::Output(selected) };
                    assert!(matches!(cmd, Some(Command::VoiceSessionScoped(actual,
                        VoiceOp::ChangeSettings { ticket, change }))
                        if actual == session && ticket.session == session && ticket.call == Some(call)
                            && ticket.revision == 5 && change == criterion));
                }
            }
        }
    }

    #[test]
    fn ui_w18_retired_picker_and_invite_fence_survive_same_frame_second_pass() {
        let ctx=egui::Context::default();
        // A picker may come from a different login/visit; no new focus owner,
        // but the visible panel cannot accept the old edge on either pass.
        assert!(panel_input_fence(&ctx,5,true,true,false));
        assert!(panel_input_fence(&ctx,5,false,false,false));
        assert!(!panel_input_fence(&ctx,6,false,false,false));
        assert!(panel_input_fence(&ctx,6,false,false,true));
        assert!(panel_input_fence(&ctx,6,false,false,false));
        assert!(!panel_input_fence(&ctx,7,false,false,false));
        // The existing explicit B dismissal key is also honored without an old picker.
        ctx.data_mut(|d|d.insert_temp(voice_id("device-picker-dismissed"),7u64));
        assert!(panel_input_fence(&ctx,7,false,false,false));
        assert!(!panel_input_fence(&ctx,8,false,false,false));
    }

    #[test]
    fn ui_w17_picker_rejects_old_frame_list_hotplug_and_account_handoff() {
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        let view = View::Friend(Some(9));
        let picker = DevicePicker { view, visit: 2, session, call: Some(call), input: false, inventory: 5,
            origin: voice_id("test-origin"), gate: None, opened: 4, armed: 4, seen: 5, page: Some(0) };
        let options = devices(&state.voice_devices.as_ref().unwrap().1);
        assert_ne!(options[1].1, options[2].1);
        assert!(!picker.can_apply(4, &state));
        assert!(picker.can_apply(5, &state));
        assert!(picker.same_visit(view, Some(session), 2, 6));
        assert!(!picker.same_visit(view, Some(session), 2, 7));
        assert!(!picker.same_visit(view, Some(session), 3, 5));

        state.voice_devices.as_mut().unwrap().1[1].id = "replacement".into();
        state.voice_settings.readback.revision = 6;
        state.voice_settings.readback.inventory_revision = Some(6);
        assert!(!picker.can_apply(5, &state));
        let fresh = DevicePicker { inventory: 6, ..picker };
        assert_ne!(picker.id(("endpoint", Some("a"))), fresh.id(("endpoint", Some("a"))));
        let pick = |selected: &str, inventory| Intent::Device { input: false,
            selected: Some(selected.into()), inventory, call: Some(call) };
        assert!(route(&state, session, pick("replacement", 5), |_| false).is_none());
        assert!(route(&state, session, pick("b", 6), |_| false).is_none());
        assert!(route(&state, session, pick("replacement", 6), |_| false).is_some());
        let newer = VoiceSessionScope { epoch: session.epoch + 1, ..session };
        state.voice_session_scope = Some(newer);
        assert!(!picker.same_visit(view, Some(newer), 2, 5));
        assert!(!fresh.current(&state) && !fresh.can_apply(5, &state));
        assert!(route(&state, session, pick("replacement", 6), |_| false).is_none());
    }

    fn label_fixture(default: &str, unnamed: &str, unavailable: &str) -> Vec<AudioDevice> {
        [
            ("opaque-a", "Mic".to_owned()),
            ("opaque-b", "  Mic  ".to_owned()),
            ("opaque-c", "Mic (1)".to_owned()),
            ("opaque-d", "Mic (2)".to_owned()),
            ("opaque-default", default.to_owned()),
            ("opaque-default-literal", format!("{default} (1)")),
            ("opaque-blank", String::new()),
            ("opaque-space", " \t\n\u{2003} ".to_owned()),
            ("opaque-unnamed", unnamed.to_owned()),
            ("opaque-unnamed-literal", format!("{unnamed} (1)")),
            ("opaque-unavailable", unavailable.to_owned()),
            ("opaque-other", "Office   speaker".to_owned()),
            ("duplicate-id", "Mic".to_owned()),
            ("duplicate-id", "Other".to_owned()),
            ("", "Invalid".to_owned()),
        ].into_iter().map(|(id, name)| AudioDevice { id: id.into(), name }).collect()
    }

    #[test]
    fn w52_voice_device_options_reserve_default_and_all_literal_ordinals() {
        for (default, unnamed, unavailable) in [
            ("System default", "Audio device", "Current selection unavailable"),
            ("系统默认", "音频设备", "当前选项不可用"),
        ] {
            let mut list = label_fixture(default, unnamed, unavailable);
            let options = device_options(&list, default, unnamed, unavailable);
            assert_eq!(options[0], (None, default.to_owned()));
            assert_eq!(options.len(), 13, "12 exactly unique, nonempty provider IDs + default");
            let label = |id: &str| options.iter().find(|(key, _)| key.as_deref() == Some(id))
                .map(|(_, label)| label.as_str()).unwrap();
            assert_eq!(label("opaque-a"), "Mic (3)");
            assert_eq!(label("opaque-b"), "Mic (4)");
            assert_eq!(label("opaque-c"), "Mic (1)");
            assert_eq!(label("opaque-d"), "Mic (2)");
            assert_eq!(label("opaque-default"), format!("{default} (2)"));
            assert_eq!(label("opaque-default-literal"), format!("{default} (1)"));
            assert_eq!(label("opaque-blank"), format!("{unnamed} (2)"));
            assert_eq!(label("opaque-space"), format!("{unnamed} (3)"));
            assert_eq!(label("opaque-unnamed"), format!("{unnamed} (4)"));
            assert_eq!(label("opaque-unnamed-literal"), format!("{unnamed} (1)"));
            assert_eq!(label("opaque-unavailable"), format!("{unavailable} (1)"));
            assert_eq!(label("opaque-other"), "Office speaker");
            let mut seen = std::collections::HashSet::new();
            assert!(options.iter().all(|(id, label)| !label.trim().is_empty()
                && !label.contains("opaque-") && !label.contains("duplicate-id")
                && seen.insert(label) && id.as_deref() != Some("duplicate-id") && id.as_deref() != Some("")));
            list.reverse();
            assert_eq!(device_options(&list, default, unnamed, unavailable), options);
        }
    }

    #[test]
    fn w52_voice_device_collision_labels_match_picker_pending_and_confirmed_readback() {
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        let list = label_fixture(t!("System default"), t!("Audio device"), t!("Current selection unavailable"));
        state.voice_devices = Some((list.clone(), list));
        let options = devices(&state.voice_devices.as_ref().unwrap().0);
        let picker_options = devices(&state.voice_devices.as_ref().unwrap().1);
        assert_eq!(picker_options, options);
        state.voice.call.as_mut().unwrap().muted = false;
        state.voice_settings.readback.capture = Some((call, 8));
        let selected = Some("opaque-b".into());
        state.voice_settings.input = selected.clone();
        state.voice_settings.readback.input_device.verified_route = Some((call, "opaque-b".into()));
        let confirmed = device_route_feedback(&state, session, true, &options);
        let selected_label = device_label(&picker_options, &selected);
        assert_eq!(selected_label, "Mic (4)");
        assert_eq!(confirmed.selection, selected_label);
        assert_eq!(confirmed.status, DeviceRouteStatus::Confirmed(selected_label));
        let target = Some("opaque-c".into());
        state.voice_settings.readback.input_device.pending = Some((
            VoiceSettingsTicket { session, call: Some(call), revision: 5, request: 2 }, target.clone()));
        assert_eq!(device_route_feedback(&state, session, true, &options).status,
            DeviceRouteStatus::Pending(device_label(&picker_options, &target)));
        assert_eq!(device_label(&picker_options, &target), "Mic (1)");
        state.voice_settings.readback.input_device.pending = None;
        state.voice_settings.output = None;
        state.voice_settings.readback.output_device.verified_route = Some((call, "opaque-default".into()));
        let output = device_route_feedback(&state, session, false, &options);
        assert_eq!(output.selection, t!("System default"));
        let physical = device_label(&picker_options, &Some("opaque-default".into()));
        assert_ne!(physical, output.selection);
        assert_eq!(output.status, DeviceRouteStatus::Confirmed(physical));

        let duplicate = Some("duplicate-id".into());
        state.voice_settings.input = duplicate.clone();
        state.voice_settings.readback.input_device.verified_route = Some((call, "duplicate-id".into()));
        let feedback = device_route_feedback(&state, session, true, &options);
        assert!(!feedback.selection_available);
        assert_eq!(feedback.selection, t!("Current selection unavailable"));
        assert_eq!(feedback.status, DeviceRouteStatus::SelectedUnverified);
        assert!(route(&state, session, Intent::Device { input: true, selected: duplicate,
            inventory: 5, call: Some(call) }, |_| false).is_none());
    }

    #[test]
    fn ui_w08_voice_no_fabricated_devices_and_bounded_volume() {
        let list = devices(&[
            AudioDevice { id: "same".into(), name: "First".into() },
            AudioDevice { id: "same".into(), name: "Duplicate".into() },
            AudioDevice { id: "different".into(), name: "First".into() },
        ]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].0, None);
        assert_eq!(list[1].0.as_deref(), Some("different"));
        assert_eq!(step_volume(4.0, 1.0), 4.0);
        assert_eq!(step_volume(0.0, -1.0), 0.0);
        assert_eq!(sane_volume(f32::NAN), 1.0);
    }
    #[test]
    fn w38_wire_admission_blocks_duplicate_and_other_room_until_real_scope_or_failure() {
        let (mut state, session, call) = w17_state(CallTarget::Friend(9));
        let raw = state.voice.call.take().unwrap();
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        state.friends.insert(10, Relationship::Friend);
        let room = VoiceRoomTicket { session, group: 22, room: 8, lease: 3 };
        let mut requests = VoiceRequests::default();
        assert!(requests.reconcile(&state));
        assert!(requests.ordinary_ready());
        let start = Confirm::Start(CallTarget::Friend(9));
        requests.note_other(&Command::VoiceSessionScoped(session, VoiceOp::CallFriend(9)), None, &state, 10.0);
        assert!(!requests.allows_confirm(start));
        assert!(!requests.allows_confirm(Confirm::Start(CallTarget::Friend(10))));
        assert!(!requests.allows_confirm(Confirm::JoinRoom(room)));
        assert_eq!(request_label(34.0, 10.0), t!("Waiting for confirmation"));
        assert_eq!(request_label(35.0, 10.0), t!("Not confirmed"));
        // Merely rendering another visit, or reaching the display deadline,
        // cannot clear the request or synthesize admission.
        assert!(!requests.reconcile(&state));
        assert!(!requests.ordinary_ready());
        state.voice.call = Some(Call { phase: CallPhase::Connecting, ..raw });
        state.voice_problem = Some("an unrelated synthetic error".into());
        assert!(!requests.reconcile(&state));
        assert!(call_scope(&state).is_none());
        assert!(!requests.ordinary_ready());
        state.voice_call_scope = Some(call);
        assert!(requests.reconcile(&state));
        assert!(requests.ordinary_ready());
        assert_eq!(call_in_view(&state, View::Friend(Some(9))).unwrap().0.phase, CallPhase::Connecting);
        assert!(!can_start(&state, CallTarget::Friend(10)));
        assert!(!state.voice.call.as_ref().is_some_and(|c| !c.muted));
    }

    #[test]
    fn w51_ptt_wire_pending_blocks_cross_field_edits_and_grants_but_not_safety() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, call) = w17_state(target);
            let mut requests = VoiceRequests::default();
            requests.reconcile(&state);
            let baseline = SettingsBaseline::observed(&state).unwrap();
            let change = VoiceSettingsChange::PushToTalk(true);
            let ticket = VoiceSettingsTicket { session, call: Some(call), revision: baseline.revision, request: 42 };
            let old = Intent::Settings(baseline.press(SettingsEdit::PushToTalk {
                original: false, key: "Mouse4".into(), desired: true,
            }));
            let key = Intent::Settings(baseline.press(SettingsEdit::PushToTalkKey {
                original: "Mouse4".into(), ptt: false, desired: "Mouse5".into(),
            }));
            let input = Intent::Device { input: true, selected: Some("b".into()), inventory: 5, call: Some(call) };
            let output = Intent::Device { input: false, selected: Some("b".into()), inventory: 5, call: Some(call) };
            requests.note_other(&Command::VoiceSessionScoped(session, VoiceOp::ChangeSettings {
                ticket, change: change.clone(),
            }), None, &state, 1.0);
            assert!(!requests.allows_intent(&old));
            assert!(!requests.allows_intent(&key));
            assert!(!requests.allows_intent(&input));
            assert!(!requests.allows_confirm(Confirm::Microphone(call, 1)));
            assert!(requests.allows_intent(&output));
            assert!(requests.allows_intent(&Intent::Scoped(call, VoiceOp::Leave)));
            assert!(requests.allows_intent(&Intent::Scoped(call, VoiceOp::SetMuted(true))));
            assert_eq!(request_label(100.0, requests.ptt.unwrap().since), t!("Not confirmed"));
            state.voice_settings.readback.revision += 1;
            assert!(!requests.reconcile(&state), "revision alone does not settle the request");
            for other in [
                VoiceSettingsTicket { request: 41, ..ticket },
                VoiceSettingsTicket { call: Some(VoiceCallScope { generation: call.generation + 1, ..call }), request: 43, ..ticket },
                VoiceSettingsTicket { session: VoiceSessionScope { epoch: session.epoch + 1, ..session }, request: 43, ..ticket },
            ] {
                state.voice_settings.readback.receipt = Some(model::voice::VoiceSettingsReceipt {
                    ticket: other, change: change.clone(), outcome: VoiceSettingsOutcome::Applied,
                });
                assert!(!requests.reconcile(&state));
            }
            // Same-scope exact rejection is a terminal receipt even without
            // changing the preference, and cannot retroactively grant a mic.
            state.voice_settings.readback.receipt = Some(model::voice::VoiceSettingsReceipt {
                ticket, change: change.clone(), outcome: VoiceSettingsOutcome::Stale,
            });
            assert!(requests.reconcile(&state));
            assert!(requests.allows_intent(&key));
            assert!(state.voice.call.as_ref().unwrap().muted);
        }
    }

    #[test]
    fn w51_ptt_wire_reconnect_and_superseding_readback_never_transfer_permission() {
        let (mut state, session, call) = w17_state(w36_room());
        let mut requests = VoiceRequests::default();
        requests.reconcile(&state);
        let ticket = VoiceSettingsTicket { session, call: Some(call), revision: 5, request: 51 };
        let cmd = Command::VoiceSessionScoped(session, VoiceOp::ChangeSettings {
            ticket, change: VoiceSettingsChange::PushToTalkKey("Mouse5".into()),
        });
        requests.note_other(&cmd, None, &state, 1.0);
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert!(!requests.reconcile(&state));
        assert!(!requests.ptt_ready());
        // A later actor request with the same owner fences the older one,
        // but its unrelated outcome is not a receipt for the PTT key.
        state.voice_settings.readback.receipt = Some(model::voice::VoiceSettingsReceipt {
            ticket: VoiceSettingsTicket { request: 52, ..ticket },
            change: VoiceSettingsChange::OutputGain(0.5), outcome: VoiceSettingsOutcome::Applied,
        });
        assert!(requests.reconcile(&state));
        assert!(requests.ptt_ready());
        assert_ne!(state.voice_settings.push_to_talk_key, "Mouse5");
        assert!(state.voice.call.as_ref().unwrap().muted);
        assert!(!may_grant(session, Some(session), call, Some(call), CallPhase::Reconnecting, true));
        state.voice_settings.readback.receipt = None;
        requests.note_other(&cmd, None, &state, 2.0);
        state.voice_call_scope = None;
        assert!(!requests.reconcile(&state), "unbound raw State is not a replacement call");
        state.voice_ended = Some(CallEnd::Finished);
        assert!(requests.reconcile(&state));
        assert!(requests.ptt_ready());
        state.voice.call = None;
        requests.note_other(&Command::VoiceSessionScoped(session, VoiceOp::ChangeSettings {
            ticket: VoiceSettingsTicket { call: None, request: 53, ..ticket },
            change: VoiceSettingsChange::PushToTalk(false),
        }), None, &state, 3.0);
        state.link = client::Link::Offline;
        assert!(requests.reconcile(&state));
        assert!(requests.ptt.is_none());
    }

    #[test]
    fn w51_ptt_inert_readout_cannot_carry_a_contact_through_receipt_repaint() {
        let (state, session, call) = w17_state(w36_room());
        let row = voice_id((session, "ptt"));
        let paint = w26_paint();
        let surface = VoiceSurface { session: Some(session), call: Some(call), ..w26_surface() };
        let press = SettingsBaseline::observed(&state).unwrap().press(SettingsEdit::PushToTalk {
            original: false, key: "Mouse4".into(), desired: true,
        });
        let down = [w34_mouse(true, paint.rect.center())];
        let up = [w34_mouse(false, paint.rect.center())];
        let mut old = VoiceGate::new(None, surface, 10, true, false);
        old.observe_operation(row, paint, &[], false, Some(&press));
        let mut held = VoiceGate::new(Some(old.next), surface, 11, true, false);
        assert!(held.observe_operation(row, paint, &down, false, Some(&press)).held);
        // The waiting/selected navigation row does not call observe_operation.
        let inert = VoiceGate::new(Some(held.next), surface, 12, true, false);
        assert!(!inert.next.rows.contains_key(&row) && inert.next.contact.is_none());
        let mut returned = VoiceGate::new(Some(inert.next), surface, 13, true, false);
        let proof = returned.observe_operation(row, paint, &up, false, Some(&press));
        assert!(!returned.permit(&proof, true, false));
        assert!(!returned.permit(&proof, false, false));
        let mut fresh = VoiceGate::new(Some(returned.next), surface, 14, true, false);
        assert!(fresh.observe_operation(row, paint, &down, false, Some(&press)).held);
        let mut release = VoiceGate::new(Some(fresh.next), surface, 15, true, false);
        let proof = release.observe_operation(row, paint, &up, false, Some(&press));
        assert!(release.permit(&proof, true, false));
    }

    #[test]
    fn w38_wire_rejection_requires_new_readback_not_old_failure_or_clock() {
        let (mut state, session, _) = w17_state(CallTarget::Friend(9));
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        state.voice_problem = Some("old synthetic rejection".into());
        state.voice_ended = Some(CallEnd::Declined);
        let mut requests = VoiceRequests::default();
        requests.reconcile(&state);
        let cmd = Command::VoiceSessionScoped(session, VoiceOp::CallFriend(9));
        requests.note_other(&cmd, None, &state, 1.0);
        assert!(!requests.reconcile(&state));
        assert!(!requests.ordinary_ready());
        assert_eq!(request_label(100.0, 1.0), t!("Not confirmed"));
        state.voice_problem = Some("new synthetic rejection".into());
        assert!(requests.reconcile(&state));
        // Only a new explicit consent may use the re-enabled action.
        assert!(requests.allows_confirm(Confirm::Start(CallTarget::Friend(9))));
        assert!(state.voice.call.is_none());
        requests.note_other(&cmd, None, &state, 101.0);
        state.voice_problem = None;
        state.voice_ended = None;
        requests.reconcile(&state);
        assert!(!requests.ordinary_ready());
        state.voice_ended = Some(CallEnd::Failed("fixture stream failure".into()));
        assert!(requests.reconcile(&state));
        assert!(requests.ordinary_ready());
    }

    #[test]
    fn w52_chat_audio_only_arms_actually_presented_current_invitations() {
        let (mut state, old_session, _) = w17_state(CallTarget::Friend(9));
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        let old = VoiceInviteTicket { session: old_session, peer: 9, voice_chat: 44, generation: 1 };
        let session = VoiceSessionScope { account: 8, epoch: old_session.epoch + 1 };
        state.steam_id = session.account;
        state.voice_session_scope = Some(session);
        // The other account knew the same friend. A raw compatibility peer
        // is not evidence of a call to this account, even if a stale ticket
        // rode in the same snapshot.
        state.voice.incoming = vec![9];
        state.voice.incoming_tickets = vec![old];
        let view = View::Friend(Some(9));
        let (cards, peers, awaiting) = incoming_friend_rows(&state, view);
        assert!(cards.is_empty() && awaiting && peers.contains(&9));
        assert!(!can_start(&state, CallTarget::Friend(9)));
        assert!(route_visible(&state, view, session, Intent::Confirmed(Confirm::Accept(old)), |_| false).is_none());
        assert!(route_visible(&state, view, session, Intent::Decline(old), |_| false).is_none());

        let ticket = VoiceInviteTicket { session, generation: 2, ..old };
        let not_painted = VoiceInviteTicket { voice_chat: 45, generation: 3, ..ticket };
        state.voice.incoming_tickets = vec![old, ticket, not_painted];
        let (shown, _, awaiting) = incoming_friend_rows(&state, view);
        assert_eq!(shown, vec![ticket]);
        assert!(!awaiting);
        assert!(route_visible(&state, view, session, Intent::Decline(ticket), |_| false).is_some());
        let previous = (view, 1, 9, shown, Vec::new());
        state.voice.incoming_tickets = vec![not_painted];
        let (replacement, _, _) = incoming_friend_rows(&state, view);
        assert_eq!(replacement, vec![not_painted]);
        assert!(invite_armed_tickets(view, 1, 10, &replacement, Some(&previous)).is_empty());
        assert!(route_visible(&state, view, session, Intent::Decline(ticket), |_| false).is_none());

        state.friends.remove(&9);
        let (revoked, peers, awaiting) = incoming_friend_rows(&state, view);
        assert!(revoked.is_empty() && peers.is_empty() && !awaiting);
        assert!(route_visible(&state, view, session, Intent::Confirmed(Confirm::Accept(not_painted)), |_| false).is_none());
        assert!(route_visible(&state, view, session, Intent::Decline(not_painted), |_| false).is_none());
    }

    #[test]
    fn w38_wire_decline_and_answer_are_bound_to_exact_new_invitation() {
        let (mut state, session, _) = w17_state(CallTarget::Friend(9));
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        let a = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
        let b = VoiceInviteTicket { voice_chat: 45, generation: 2, ..a };
        state.voice.incoming = vec![9];
        state.voice.incoming_tickets = vec![a];
        let mut requests = VoiceRequests::default();
        requests.reconcile(&state);
        requests.note_other(&Command::VoiceSessionScoped(session, VoiceOp::Decline(a)), None, &state, 2.0);
        assert!(!requests.allows_intent(&Intent::Decline(a)));
        assert!(!requests.allows_confirm(Confirm::Accept(a)));
        state.voice.incoming_tickets = vec![b];
        assert!(requests.reconcile(&state));
        assert!(requests.allows_confirm(Confirm::Accept(b)));
        assert!(!confirm_allowed(&state, Confirm::Accept(a), |_| false));
        assert!(confirm_allowed(&state, Confirm::Accept(b), |_| false));
        requests.note_other(&Command::VoiceSessionScoped(session, VoiceOp::Accept(b)), None, &state, 3.0);
        assert!(!requests.allows_confirm(Confirm::Accept(b)));
        assert!(!requests.allows_intent(&Intent::Decline(b)));
        // A cancellation that removes the original invitation with no call
        // retires it, not the next same-peer invitation.
        state.voice.incoming_tickets.clear();
        state.voice.incoming.clear();
        assert!(requests.reconcile(&state));
        assert!(requests.ordinary_ready());
        let c = VoiceInviteTicket { voice_chat: 46, generation: 3, ..b };
        state.voice.incoming = vec![9];
        state.voice.incoming_tickets = vec![c];
        assert!(requests.allows_confirm(Confirm::Accept(c)));
        assert!(route(&state, session, Intent::Confirmed(Confirm::Accept(b)), |_| false).is_none());
    }

    #[test]
    fn w38_wire_leave_is_exact_room_call_and_fresh_session_never_inherits_latch() {
        let (mut state, session, old) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        let mut requests = VoiceRequests::default();
        requests.reconcile(&state);
        requests.note_other(&Command::VoiceScoped(old, VoiceOp::Leave), None, &state, 4.0);
        assert!(!requests.allows_intent(&Intent::Scoped(old, VoiceOp::Leave)));
        assert!(requests.allows_intent(&Intent::Scoped(old, VoiceOp::SetMuted(true))));
        assert!(!requests.allows_confirm(Confirm::Microphone(old, 4)));
        let other = VoiceRoomTicket { session, group: 22, room: 9, lease: 2 };
        assert!(!requests.allows_confirm(Confirm::JoinRoom(other)));
        // State may remain visible until Scope retires; never optimistic join.
        assert!(!requests.reconcile(&state));
        state.voice.call = None;
        state.voice_call_scope = None;
        assert!(requests.reconcile(&state));
        assert!(requests.allows_confirm(Confirm::JoinRoom(other)));
        requests.note_admission(Confirm::JoinRoom(other), None, &state, 5.0);
        let reviewed = RoomMembership::read(&state, other).unwrap();
        state.voice_session_scope = Some(VoiceSessionScope { epoch: session.epoch + 1, ..session });
        assert!(requests.reconcile(&state));
        assert!(requests.ordinary_ready());
        assert!(route(&state, session, Intent::JoinReviewed(other, reviewed), |_| true).is_none());
    }

    #[test]
    fn m29d_friends_back_cancel_is_bound_to_painted_attempt_not_peer() {
        let (mut state, session, scope) = w17_state(CallTarget::Friend(9));
        state.friends.insert(9, Relationship::Friend);
        state.voice.call.as_mut().unwrap().phase = CallPhase::Ringing;
        let view = View::Friend(Some(9));
        let visit = 11;
        let origin = leave_row_id(scope, visit);
        let surface = VoiceSurface { view, visit, session: Some(session), call: Some(scope),
            call_presentation: Some((CallPhase::Ringing, false)), review: None, room_lease: None };
        let paint = w26_paint();
        let mut previous = VoiceGate::new(None, surface, 20, true, false);
        previous.observe(origin.with((t!("Cancel"), None::<&str>)), paint, &[], false);
        assert!(painted_friend_cancel(&previous.next, view, session, visit, 20, Some(origin)).is_none());
        assert!(painted_friend_cancel(&previous.next, view, session, visit, 22, Some(origin)).is_none());
        assert!(painted_friend_cancel(&previous.next, view, session, visit, 21, None).is_none());
        assert!(painted_friend_cancel(&previous.next, view, session, visit + 1, 21, Some(origin)).is_none());
        let cancel = painted_friend_cancel(&previous.next, view, session, visit, 21, Some(origin)).unwrap();
        let clipped = VoicePaint { clip: Rect::from_min_size(paint.rect.min, vec2(1.0, 1.0)), ..paint };
        assert!(cancel.intent(&state, view, visit, Some(clipped)).is_none());
        assert!(cancel.intent(&state, view, visit + 1, Some(paint)).is_none());
        assert!(cancel.intent(&state, View::Friend(None), visit, Some(paint)).is_none());
        let intent = cancel.intent(&state, view, visit, Some(paint)).unwrap();
        assert!(matches!(route_visible(&state, view, session, intent, |_| false),
            Some(Command::VoiceScoped(call, VoiceOp::Leave)) if call == scope));

        state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
        assert!(cancel.intent(&state, view, visit, Some(paint)).is_none(), "B no longer cancels an established call");
        state.voice.call.as_mut().unwrap().phase = CallPhase::Connecting;
        state.voice_call_scope = None;
        assert!(cancel.intent(&state, view, visit, Some(paint)).is_none(), "unbound raw state");
        state.voice_call_scope = Some(VoiceCallScope { generation: scope.generation + 1, ..scope });
        assert!(cancel.intent(&state, view, visit, Some(paint)).is_none(), "same peer, different attempt");
    }

    #[test]
    fn m29d_friends_late_live_snapshot_does_not_settle_exact_leave() {
        let (mut state, session, scope) = w17_state(CallTarget::Friend(9));
        let mut requests = VoiceRequests::default();
        requests.reconcile(&state);
        requests.note_other(&Command::VoiceScoped(scope, VoiceOp::Leave), None, &state, 1.0);
        state.voice.call.as_mut().unwrap().muted = false;
        state.voice_settings.readback.capture = Some((scope, 7));
        assert!(!requests.reconcile(&state));
        assert!(requests.call_leaving(scope), "late positive raw + capture is not a Leave receipt");
        assert!(!requests.allows_confirm(Confirm::Microphone(scope, 7)));
        assert!(requests.allows_intent(&Intent::Scoped(scope, VoiceOp::SetMuted(true))));
        assert!(!requests.allows_intent(&Intent::Scoped(scope, VoiceOp::Leave)));
        assert_eq!(EndNotice::Finished.label_after_leave(Some(scope), |id| {
            (id == scope).then_some(LeaveStatus::ProcessedLocally)
        }), room_left_locally());
        assert_eq!(EndNotice::Finished.label_after_leave(Some(scope), |_| Some(LeaveStatus::Unconfirmed)),
            t!("Not confirmed"));

        let fresh = VoiceCallScope { generation: scope.generation + 1, ..scope };
        assert!(!requests.call_leaving(fresh));
        state.voice_call_scope = Some(fresh);
        assert!(requests.reconcile(&state));
        assert!(!requests.call_leaving(scope));
        assert!(requests.ordinary_ready());
        assert!(route_visible(&state, View::Friend(Some(9)), session,
            Intent::Scoped(scope, VoiceOp::SetMuted(true)), |_| false).is_none());
    }

    #[test]
    fn w52_voice_pending_leave_preserves_current_focus_but_never_arms_retry() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let call = scope(7, 3, 9);
        let leave = leave_row_id(call, 11);
        let other_visit = leave_row_id(call, 12);
        let replacement = leave_row_id(VoiceCallScope { generation: 10, ..call }, 11);
        let fallback = Id::new("voice-fallback");
        let mut focus = Focus::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            focus.begin(ui, None, true);
            focus.current = Some(leave);
            let rect = Rect::from_min_size(ui.min_rect().min, vec2(260.0, 70.0));
            let clip = ui.clip_rect();
            let _ = focus.item(ui, fallback, rect.translate(vec2(0.0, 74.0)), clip, Place::Page);
            assert!(!keep_voice_readout_focus(&mut focus, ui, replacement, rect, clip));
            assert!(!keep_voice_readout_focus(&mut focus, ui, other_visit, rect, clip));
            assert!(!focus.exists(replacement) && !focus.exists(other_visit));
            assert!(keep_voice_readout_focus(&mut focus, ui, leave, rect, clip));
            assert!(focus.exists(leave));
            assert!(!focus.end(&[fallback], fallback));
            assert_eq!(focus.current, Some(leave));
            assert!(!focus.controller_press_on(leave));
        });
        textures.finish(&mut output);

        let surface = VoiceSurface { visit: 11, call: Some(call), ..w26_surface() };
        let waiting = VoiceGate::new(None, surface, 20, true, false);
        // The readout registered navigation only, not a press/release proof.
        let mut receipt = VoiceGate::new(Some(waiting.next), surface, 21, true, false);
        let proof = receipt.observe(leave, w26_paint(), &[], false);
        assert!(!receipt.permit(&proof, false, false));
        let mut settled = VoiceGate::new(Some(receipt.next), surface, 22, true, false);
        let proof = settled.observe(leave, w26_paint(), &[], false);
        assert!(settled.permit(&proof, false, false));
    }

    #[test]
    fn w53_m33v_voice_panel_reader_separates_failed_switch_from_live_playback() {
        use crate::app::SteamApp;
        use crate::bigpicture::{PictureSurface, focus::reader, steam_skin_switch::ActiveSkin};
        use model::voice::VoiceSettingsReceipt;
        const CHILD: &str = "AURORA_M33V_PANEL_OUTPUT_NOTICE";
        const DONE: &str = "M33V_PANEL_OUTPUT_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::w53_m33v_voice_panel_reader_separates_failed_switch_from_live_playback");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &name, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] { child.env(key, home.path()); }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();
        fn capture(shape: &egui::Shape, lines: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(t) => lines.push(t.galley.job.text.clone()),
                egui::Shape::Vec(shapes) => for shape in shapes { capture(shape, lines); },
                _ => {}
            }
        }

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            for (s, size) in [(1.0, vec2(1180.0, 920.0)), (1.5, vec2(1000.0, 920.0))] {
                let ctx = egui::Context::default();
                let mut textures = FrameTextures::default();
                let mut app = SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
                assert!(app.demo && app.local.games.is_empty());
                app.demo = false; // only the preview app's synthetic state is replaced
                app.registry = extensions::Registry::default();
                ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                i18n::set_language(lang);
                let (state, session, scope, view) = w52_member_direction_fixture(CallTarget::Friend(9));
                app.state = state;
                let mut bp = BigPicture { active: true, ..Default::default() };
                bp.surface = PictureSurface::Launcher;
                bp.skin.set_skin(ActiveSkin::SteamGameMode);
                bp.stack = vec![Page::Voice(session, VoiceRoute::Friends(Some(9)))];
                bp.page_focus_epoch += 1;
                let sound = voice_id((scope, "deaf"));
                let leave = leave_row_id(scope, bp.page_focus_epoch);
                let owner = Some(reader::Scope { owner: session.account, login: session.epoch,
                    visit: bp.page_focus_epoch, layer: reader::Layer::Page });
                let rect = Rect::from_min_size(pos2(0., 0.), size);
                let mut clock = 2.0;
                let explicit_a = std::cell::Cell::new(false);
                let mut frame = |app: &mut SteamApp, session_entry: bool| {
                    let mut spoken = None;
                    let mut focused = None;
                    let mut actions = Vec::new();
                    let mut safety = false;
                    clock += 0.05;
                    let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect), time: Some(clock),
                        focused: true, ..Default::default() }, |ui| {
                        reader::begin(ui.ctx(), true);
                        reader::begin_layer(ui.ctx(), owner);
                        bp.focus.begin(ui, None, session_entry || explicit_a.replace(false));
                        bp.focus.current = Some(sound);
                        bp.focus.by_pointer = false;
                        let mut f = Frame { app: &mut *app, actions: &mut actions, t: ui::Theme::default(),
                            s, view: rect, pad: 20., now: clock, x: false, y: false, lt: false, rt: false,
                            lb: false, rb: false, start: false, stick_scroll: 0. };
                        show_voice(&mut bp, ui, &mut f, 0.0, view);
                        focused = bp.focus.reader_visible_focus(ui.ctx());
                        safety = bp.focus.exists(leave);
                        reader::select_public(ui.ctx(), owner, bp.focus.current, focused);
                        if let reader::Effect::Speak(label) | reader::Effect::RecoverClipped(label) =
                            reader::end(ui.ctx(), true) { spoken = Some(label); }
                    });
                    textures.finish(&mut out);
                    assert!(actions.is_empty(), "rendering readback is not a settings write");
                    if session_entry {
                        assert!(!safety && focused.is_none() && spoken.is_none(),
                            "the login fence must not reuse a stale sound press or speech");
                    } else {
                        assert!(safety && focused == Some(sound), "safety and sound focus survive receipt layout");
                    }
                    let mut lines = Vec::new();
                    for shape in &out.shapes { capture(&shape.shape, &mut lines); }
                    (lines, spoken)
                };
                let fail = t!("Device or stream unavailable. Kept the previous setting.");
                let contains = |lines: &[String], label: &str| lines.iter().any(|text| text.contains(label));
                let ticket = VoiceSettingsTicket { session, call: Some(scope),
                    revision: app.state.voice_settings.readback.revision, request: 7 };
                app.state.voice_settings.readback.output_device.pending =
                    Some((ticket, Some("private-replacement".into())));
                // The first retained paint binds the session to VoiceRequests.
                // It deliberately retires input for that frame, even if the
                // previous sound focus still carries an A edge. Start the
                // same-session receipt assertions on the next real paint.
                frame(&mut app, true);
                let (pending, _) = frame(&mut app, false);
                assert!(contains(&pending, t!("Pending")) && !contains(&pending, fail));
                app.state.voice_settings.readback.output_device.pending = None;
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
                drop(rx);
                let saved_client = std::mem::replace(&mut app.client, client::Client::from_sender(tx));
                // Repaint after the endpoint status changes before an independent A.
                frame(&mut app, false);
                explicit_a.set(true);
                frame(&mut app, false);
                let (rejected, spoken) = frame(&mut app, false);
                app.client = saved_client;
                let mut requests = ctx.data(|d| d.get_temp::<VoiceRequests>(voice_id("wire-requests"))).unwrap();
                assert_eq!(requests.deaf_not_queued, Some(scope));
                assert!(requests.deaf_pending(scope).is_none());
                assert!(contains(&rejected, t!("Request not queued")));
                assert!(!contains(&rejected, t!("Waiting for confirmation")));
                assert!(spoken.unwrap().contains(t!("Request not queued")));
                assert!(!app.state.voice.call.as_ref().unwrap().deaf);
                requests.note_deaf_delivery(scope, true, 2.0, true);
                ctx.data_mut(|d| d.insert_temp(voice_id("wire-requests"), requests));
                let (waiting, spoken) = frame(&mut app, false);
                assert!(contains(&waiting, t!("Waiting for confirmation")));
                assert!(spoken.unwrap().contains(t!("Waiting for confirmation")));
                assert!(ctx.data(|d| d.get_temp::<VoiceRequests>(voice_id("wire-requests")))
                    .unwrap().deaf_pending(scope).is_some());
                app.state.voice.call.as_mut().unwrap().deaf = true;
                let (_, spoken) = frame(&mut app, false);
                assert!(spoken.unwrap().contains(t!("Sound off")));
                assert!(ctx.data(|d| d.get_temp::<VoiceRequests>(voice_id("wire-requests")))
                    .unwrap().deaf_pending(scope).is_none());
                app.state.voice.call.as_mut().unwrap().deaf = false;

                let receipt = VoiceSettingsReceipt { ticket, change: VoiceSettingsChange::Output(Some("private-replacement".into())),
                    outcome: VoiceSettingsOutcome::Unavailable };
                app.state.voice_settings.readback.output_device.receipt = Some(receipt.clone());
                let (visible, spoken) = frame(&mut app, false);
                assert!(contains(&visible, fail) && !contains(&visible, t!("Speakers unavailable")));
                let spoken = spoken.unwrap();
                assert!(spoken.contains(fail) && spoken.contains(&CallPlaybackReadout::Ready.label()));
                assert!(!spoken.contains("private-replacement") && !spoken.contains("fixture"));
                assert_eq!(member_edit_route(&app.state, scope, 9, 4), Ok("a"));

                app.state.voice_settings.output_volume = 0.;
                let (zero, spoken) = frame(&mut app, false);
                assert!(contains(&zero, fail) && spoken.unwrap().contains("0%"));
                app.state.voice_settings.output_volume = 1.;
                app.state.voice.call.as_mut().unwrap().deaf = true;
                let (off, spoken) = frame(&mut app, false);
                assert!(contains(&off, fail) && spoken.unwrap().contains(t!("Sound off")));
                app.state.voice.call.as_mut().unwrap().deaf = false;
                app.state.voice.call.as_mut().unwrap().speaker_problem = Some("synthetic fault".into());
                let (actual_fault, spoken) = frame(&mut app, false);
                assert!(contains(&actual_fault, t!("Speakers unavailable")) && contains(&actual_fault, fail));
                assert!(spoken.unwrap().contains(t!("Speakers unavailable")));
                app.state.voice.call.as_mut().unwrap().speaker_problem = None;

                let next = VoiceSettingsTicket { request: 8, ..ticket };
                app.state.voice_settings.readback.output_device.pending = Some((next, None));
                assert!(!contains(&frame(&mut app, false).0, fail));
                app.state.voice_settings.readback.output_device.pending = None;
                app.state.voice_settings.readback.output_device.receipt = Some(VoiceSettingsReceipt {
                    ticket: next, outcome: VoiceSettingsOutcome::Applied, ..receipt.clone()
                });
                assert!(!contains(&frame(&mut app, false).0, fail));
                app.state.voice_settings.readback.output_device.receipt = Some(VoiceSettingsReceipt {
                    ticket: VoiceSettingsTicket { call: Some(VoiceCallScope { generation: scope.generation - 1, ..scope }), ..ticket },
                    ..receipt.clone()
                });
                assert!(!contains(&frame(&mut app, false).0, fail));
                let retired = VoiceSessionScope { epoch: session.epoch - 1, ..session };
                app.state.voice_settings.readback.output_device.receipt = Some(VoiceSettingsReceipt {
                    ticket: VoiceSettingsTicket { session: retired, ..ticket }, ..receipt
                });
                assert!(!contains(&frame(&mut app, false).0, fail));
            }
        }
        println!("{DONE}");
    }

    #[test]
    fn m30a_group_page_pending_leave_hides_late_live_media() {
        use crate::app::SteamApp;
        use crate::bigpicture::{PictureSurface, focus::reader, steam_skin_switch::ActiveSkin};
        // Use the same isolated preview subprocess as the other actual SteamApp
        // frame tests. No ordinary store, profile, OS voice devices or network.
        const CHILD: &str = "AURORA_M30A_GROUP_LEAVE_REPLAY";
        const DONE: &str = "M30A_GROUP_LEAVE_REPLAY_OK";
        if std::env::var_os(CHILD).is_none() {
            let home = tempfile::tempdir().unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let name = format!("{module}::m30a_group_page_pending_leave_hides_late_live_media");
            let mut child = std::process::Command::new(std::env::current_exe().unwrap());
            child.args(["--exact", &name, "--nocapture", "--skip", "--demo",
                "--skip", "--no-local", "--skip", "--no-auto-login"])
                .env(CHILD, "1").env("AURORA_WAYLAND_PROBE", "1").env("RUST_MIN_STACK", "8388608");
            for key in ["HOME", "USERPROFILE", "APPDATA", "LOCALAPPDATA", "XDG_CONFIG_HOME",
                "XDG_DATA_HOME", "XDG_CACHE_HOME", "STEAM_ROOT"] { child.env(key, home.path()); }
            let out = child.output().unwrap();
            assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains(DONE), "{out:?}");
            return;
        }
        let _profile = client::store::begin_demo_preview(std::env::args_os()).unwrap().unwrap();
        store::disable_for_preview().unwrap();

        fn text(shape: &egui::Shape, into: &mut Vec<String>) {
            match shape {
                egui::Shape::Text(run) => into.push(run.galley.job.text.clone()),
                egui::Shape::Vec(shapes) => { for child in shapes { text(child, into); } }
                _ => {}
            }
        }

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            for (s, size) in [(1.0_f32, vec2(1353.0, 761.0)), (1.5, vec2(1040.0, 761.0))] {
                for qam in [false, true] {
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let mut app = SteamApp::new(&eframe::CreationContext::_new_kittest(ctx.clone()), None);
                    assert!(app.demo && app.local.games.is_empty());
                    app.demo = false; // grant the synthetic client UI, not a transport or device
                    app.registry = extensions::Registry::default();
                    ctx.options_mut(|o| o.max_passes = 1.try_into().unwrap());
                    i18n::set_language(lang);
                    let mut bp = BigPicture { active: true, ..Default::default() };
                    bp.surface = PictureSurface::Launcher;
                    bp.skin.set_skin(ActiveSkin::SteamGameMode);
                    let rect = Rect::from_min_size(pos2(0.0, 0.0), size);
                    let mut old_leave = None;
                    let mut clock = 2.0;
                    client::voice::replay_group_page_leave(|step, client, scope| {
                        let CallTarget::Room { group, room } = scope.target else { panic!("group fixture"); };
                        let (mut state, _, _, view) = w52_member_direction_fixture(scope.target);
                        state.steam_id = scope.session.account;
                        state.voice_session_scope = Some(scope.session);
                        state.voice_call_scope = Some(scope);
                        state.voice_settings.readback.session = Some(scope.session);
                        state.voice_settings.readback.capture = Some((scope, 9));
                        state.voice_settings.readback.output_device.verified_route = Some((scope, "a".into()));
                        state.voice_settings.readback.input_device.verified_route = Some((scope, "a".into()));
                        state.voice_settings.push_to_talk = false;
                        let call = state.voice.call.as_mut().unwrap();
                        call.muted = false;
                        call.people[0].talking = true;
                        assert_eq!(participant_activity(&state, scope, state.voice.call.as_ref().unwrap(),
                            &state.voice.call.as_ref().unwrap().people[0]), ParticipantActivity::Talking);
                        assert!(microphone_permission_current(&state, scope));
                        let live_name = format!("M30A-room-{group}");
                        state.chat_groups.get_mut(&group).unwrap().rooms[0].name = live_name.clone();
                        app.state = state;
                        app.client = client.clone();
                        if step == "submit" || step == "replacement" {
                            bp.stack = vec![Page::Voice(scope.session, VoiceRoute::Group(group))];
                            bp.page_focus_epoch += 1;
                        }
                        let leave = leave_row_id(scope, bp.page_focus_epoch);
                        let label = t!("Leave voice chat");
                        let leave_witness = leave.with((label, Option::<&str>::None));
                        let mut speech = Vec::new();
                        let mut frame = |bp: &mut BigPicture, press: bool, transfer_from_qam: bool| {
                            let mut spoken = None;
                            let mut hit = false;
                            let mut focused = None;
                            let mut member_row = false;
                            clock += 0.025;
                            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(rect),
                                time: Some(clock), focused: true, ..Default::default() }, |ui| {
                                if transfer_from_qam {
                                    // The QAM's shared, typed ticket boundary, not a guessed status.
                                    let receipt = client.try_leave_voice_call(scope).expect("real queued receipt");
                                    ui.ctx().data_mut(|d| d.insert_temp(shared_leave_attempt_id(),
                                        (scope, Some(receipt), clock)));
                                }
                                let owner = Some(reader::Scope { owner: scope.session.account,
                                    login: scope.session.epoch, visit: bp.page_focus_epoch, layer: reader::Layer::Page });
                                reader::begin(ui.ctx(), true);
                                reader::begin_layer(ui.ctx(), owner);
                                bp.focus.begin(ui, None, press);
                                let mut actions = Vec::new();
                                let mut f = Frame { app: &mut app, actions: &mut actions, t: ui::Theme::default(),
                                    s, view: rect, pad: 20.0, now: clock, x: false, y: false, lt: false,
                                    rt: false, lb: false, rb: false, start: false, stick_scroll: 0.0 };
                                show_voice(bp, ui, &mut f, 0.0, view);
                                assert!(actions.is_empty());
                                focused = bp.focus.reader_visible_focus(ui.ctx());
                                member_row = bp.focus.exists(group_member_origin(scope, bp.page_focus_epoch, 9));
                                reader::select_public(ui.ctx(), owner, bp.focus.current, focused);
                                if let reader::Effect::Speak(v) | reader::Effect::RecoverClipped(v) =
                                    reader::end(ui.ctx(), true) { spoken = Some(v); }
                                let paint = ui.ctx().data(|d|
                                    d.get_temp::<VoicePaintFrame>(voice_id("visible-actions"))).unwrap();
                                hit = paint.rows.contains_key(&leave_witness)
                                    || [t!("Waiting for confirmation"), t!("Not confirmed"),
                                        t!("Leave request processed locally. Remote departure not confirmed.")]
                                        .into_iter().any(|status| paint.rows.contains_key(&leave.with((label, Some(status)))));
                                bp.focus.end(&[leave], leave);
                            });
                            if let Some(v) = spoken { speech.push(v); }
                            let mut labels = Vec::new();
                            for shape in &out.shapes { text(&shape.shape, &mut labels); }
                            textures.finish(&mut out);
                            (labels, hit, focused, member_row)
                        };
                        let has = |labels: &[String], value: &str| labels.iter().any(|v| v.contains(value));
                        match step {
                            "submit" | "retry" => {
                                bp.focus.current = Some(leave); bp.focus.by_pointer = false;
                                frame(&mut bp, false, false);
                                let (labels, hit, _, member) = frame(&mut bp, false, false);
                                assert!(hit && member && has(&labels, &live_name) && has(&labels, t!("In voice chat")));
                                assert!(has(&labels, t!("Microphone allowed for this call")));
                                let shared = step == "submit" && qam;
                                frame(&mut bp, !shared, shared);
                                old_leave = Some(leave);
                            }
                            "queued" | "processed" | "revoked" => {
                                // First transition can fence input. A repeated A edge on the settled
                                // readout must be inert, even while the same old InCall is still present.
                                frame(&mut bp, false, false);
                                let (labels, hit, focused, member) = frame(&mut bp, true, false);
                                assert!(!hit && !member && focused == Some(leave));
                                let status = if step == "queued" { t!("Waiting for confirmation") }
                                    else { t!("Leave request processed locally. Remote departure not confirmed.") };
                                assert!(has(&labels, status) && has(&labels, label));
                                assert_eq!(has(&labels, &live_name), step != "revoked");
                                for stale in [t!("In voice chat"), t!("People in voice chat"), t!("Talking"),
                                    t!("Microphone allowed for this call")] { assert!(!has(&labels, stale), "{step}: {stale}"); }
                                if step == "revoked" {
                                    // Back and a fresh visit cannot inherit the previous page's
                                    // focus/witness, even with the identical stale raw target.
                                    let last = ctx.input(|i| i.time);
                                    bp.back_with_odin_motion_reader(last, || (None, 0));
                                    bp.open(Page::Voice(scope.session, VoiceRoute::Group(group)), last + 0.001);
                                    assert_ne!(leave, leave_row_id(scope, bp.page_focus_epoch));
                                    let (fresh, old_hit, selected, member) = frame(&mut bp, true, false);
                                    assert!(!old_hit && !member && selected != Some(leave));
                                    assert!(!has(&fresh, &live_name) && !has(&fresh, t!("In voice chat")));
                                } else {
                                    assert!(has(&speech, status), "{lang:?}/{s}/{qam}/{step}: {speech:?}");
                                }
                            }
                            "rejected" => {
                                frame(&mut bp, false, false);
                                let (labels, hit, _, member) = frame(&mut bp, false, false);
                                assert!(hit && member && has(&labels, t!("Voice request rejected. Check the current session and retry.")));
                                assert!(has(&labels, t!("In voice chat")) && has(&labels, &live_name));
                            }
                            "replacement" => {
                                assert_eq!(room, 8);
                                assert_ne!(Some(leave), old_leave);
                                let (labels, _, _, _) = frame(&mut bp, false, false);
                                assert!(has(&labels, &live_name) && has(&labels, t!("In voice chat")));
                                assert!(!has(&labels, "M30A-room-22"));
                                assert!(!has(&labels, t!("Leave request processed locally. Remote departure not confirmed.")));
                                let last = ctx.input(|i| i.time);
                                bp.back_with_odin_motion_reader(last, || (None, 0));
                                bp.open(Page::Voice(scope.session, VoiceRoute::Group(group)), last + 0.001);
                                assert_ne!(leave, leave_row_id(scope, bp.page_focus_epoch));
                                let (labels, _, _, _) = frame(&mut bp, false, false);
                                assert!(has(&labels, &live_name) && !has(&labels, t!("Waiting for confirmation")));
                            }
                            _ => panic!("unexpected replay stage {step}"),
                        }
                    });
                }
            }
        }
        println!("{DONE}");
    }

    #[test]
    fn w52_group_leave_focus_needs_processed_exact_receipt_and_empty_slot() {
        let (mut state, session, call) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        let ticket = VoiceRoomTicket { session, group: 22, room: 8, lease: 4 };
        let place = FeedbackPlace { view: View::Group(22), session, visit: 11, frame: 30 };
        let first = RoomLeaveFocus { place, call, ticket, step: RoomLeaveStep::Wait };
        let next = FeedbackPlace { frame: 31, ..place };
        let leave = Some(leave_row_id(call, place.visit));
        let join = Some(room_row_id(Some(session), ticket.group, ticket.room, Some(ticket)));
        assert_eq!(first.observe(next, &state, Some(ticket), LeaveStatus::Queued, leave), Some(RoomLeaveStep::Wait));

        // Either half alone keeps the presentation inert, not a restored Join.
        let raw = state.voice.call.take().unwrap();
        assert_eq!(first.observe(next, &state, Some(ticket), LeaveStatus::ProcessedLocally, leave), Some(RoomLeaveStep::Wait));
        state.voice.call = Some(raw);
        state.voice_call_scope = None;
        assert_eq!(first.observe(next, &state, Some(ticket), LeaveStatus::ProcessedLocally, leave), Some(RoomLeaveStep::Wait));
        state.voice_call_scope = Some(VoiceCallScope { generation: call.generation + 1, ..call });
        assert_eq!(first.observe(next, &state, Some(ticket), LeaveStatus::ProcessedLocally, leave), None);
        state.voice.call = None;
        state.voice_call_scope = None;

        for status in [LeaveStatus::Rejected, LeaveStatus::Unconfirmed] {
            assert_eq!(first.observe(next, &state, Some(ticket), status, leave), None);
        }
        let settled = FeedbackPlace { frame: 32, ..next };
        let fenced = RoomLeaveFocus { place: next, step: RoomLeaveStep::EmptyFence, ..first };
        for pending in [LeaveStatus::Queued, LeaveStatus::Processing] {
            assert_eq!(first.observe(next, &state, Some(ticket), pending, leave), Some(RoomLeaveStep::EmptyFence));
            assert_eq!(fenced.observe(next, &state, Some(ticket), pending, leave), Some(RoomLeaveStep::EmptyFence));
            assert_eq!(fenced.observe(settled, &state, Some(ticket), pending, leave), None);
        }
        assert_eq!(fenced.observe(settled, &state, Some(ticket), LeaveStatus::ProcessedLocally, leave),
            Some(RoomLeaveStep::Return));
        for unsafe_ticket in [None, Some(VoiceRoomTicket { room: 9, ..ticket }), Some(VoiceRoomTicket { lease: 5, ..ticket })] {
            assert_eq!(first.observe(next, &state, unsafe_ticket, LeaveStatus::ProcessedLocally, leave), None);
        }
        for elsewhere in [FeedbackPlace { visit: 12, ..next }, FeedbackPlace { view: View::Group(23), ..next },
            FeedbackPlace { frame: 32, ..next }] {
            assert_eq!(first.observe(elsewhere, &state, Some(ticket), LeaveStatus::ProcessedLocally, leave), None);
        }
        assert_eq!(first.observe(next, &state, Some(ticket), LeaveStatus::ProcessedLocally, join), None);
        assert_eq!(first.observe(next, &state, Some(ticket), LeaveStatus::ProcessedLocally, leave), Some(RoomLeaveStep::Return));
        let returned = RoomLeaveFocus { place: next, step: RoomLeaveStep::Return, ..first };
        assert_eq!(returned.observe(next, &state, Some(ticket), LeaveStatus::ProcessedLocally, join), Some(RoomLeaveStep::Return));
        assert_eq!(returned.observe(FeedbackPlace { frame: 32, ..next },
            &state, Some(ticket), LeaveStatus::ProcessedLocally, join), None);
        state.chat_groups.remove(&ticket.group);
        assert_eq!(first.observe(next, &state, Some(ticket), LeaveStatus::ProcessedLocally, leave), None);
    }

    #[test]
    fn w52_same_group_busy_room_returns_only_to_current_leave() {
        let (mut state, session, scope) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        let place = w36_place(session);
        let other = VoiceRoomTicket { session, group: 22, room: 9, lease: 12 };
        for phase in [CallPhase::InCall, CallPhase::Reconnecting] {
            state.voice.call.as_mut().unwrap().phase = phase;
            let occupied = SameGroupRoomReturn::observe(&state, place, other).unwrap();
            assert_eq!(occupied.destination(&state, place, |t| t == other),
                Some(leave_row_id(scope, place.visit)));
            assert!(occupied.destination(&state, place, |_| false).is_none(), "expired target lease");
            assert!(!confirm_allowed(&state, Confirm::JoinRoom(other), |_| true));
            assert!(SameGroupRoomReturn::observe(&state, place, VoiceRoomTicket { room: 8, ..other }).is_none());
            assert!(SameGroupRoomReturn::observe(&state, place, VoiceRoomTicket { group: 99, ..other }).is_none());
            assert!(SameGroupRoomReturn::observe(&state, place, VoiceRoomTicket { lease: 0, ..other }).is_none());
            assert!(occupied.destination(&state, FeedbackPlace { visit: place.visit + 1, ..place }, |_| true).is_none());
        }
        let stale = SameGroupRoomReturn::observe(&state, place, other).unwrap();
        state.voice_call_scope = None;
        assert!(stale.destination(&state, place, |_| true).is_none(), "split retirement");
        assert!(!confirm_allowed(&state, Confirm::JoinRoom(other), |_| true));
        state.voice_call_scope = Some(VoiceCallScope { generation: 10, ..scope });
        assert!(stale.destination(&state, place, |_| true).is_none(), "replacement call");
        state.link = client::Link::Reconnecting { attempt: 1, retry_in: 2 };
        assert!(SameGroupRoomReturn::observe(&state, place, other).is_none(), "unverified connection");
        state.link = client::Link::Online;
        let replacement = VoiceSessionScope { account: 15, epoch: 8 };
        state.steam_id = replacement.account;
        state.voice_session_scope = Some(replacement);
        state.voice_call_scope = Some(VoiceCallScope { session: replacement, generation: 1, ..scope });
        assert!(stale.destination(&state, place, |_| true).is_none(), "account change");
        assert!(!confirm_allowed(&state, Confirm::JoinRoom(other), |_| true));
    }

    #[test]
    fn w52_same_group_return_cannot_reuse_contact_after_target_refresh() {
        let (state, session, call) = w17_state(w36_room());
        let place = w36_place(session);
        let ticket = VoiceRoomTicket { session, group: 22, room: 9, lease: 1 };
        // UI gate uses the exact row key even if the next room/lease is
        // painted at the identical geometry.
        let key = SameGroupRoomReturn { current: call, other: ticket, visit: place.visit };
        let refreshed = SameGroupRoomReturn { other: VoiceRoomTicket { lease: 2, ..ticket }, ..key };
        assert_ne!(key.row(), refreshed.row());
        assert_ne!(key.row(), key.leave_row());
        assert_ne!(key.row(), room_row_id(Some(session), 22, 9, Some(ticket)));
        assert!(key.destination(&state, place, |_| true).is_none(), "missing current room roster");
        let surface = VoiceSurface { view: place.view, session: Some(session), visit: place.visit,
            call: Some(call), ..w26_surface() };
        let paint = w26_paint();
        let mut previous = VoiceGate::new(None, surface, 10, true, false);
        previous.observe(key.row(), paint, &[], false);
        let mut down = VoiceGate::new(Some(previous.next), surface, 11, true, false);
        assert!(down.observe(key.row(), paint,
            &[w26_touch(7, egui::TouchPhase::Start, paint.rect.center())], false).held);
        let mut release = VoiceGate::new(Some(down.next.clone()), surface, 12, true, false);
        let end = [w26_touch(7, egui::TouchPhase::End, paint.rect.center())];
        assert!(!release.observe(refreshed.row(), paint, &end, false).accepts(true, false));
        let moved = VoiceSurface { call_presentation: Some((CallPhase::Reconnecting, false)), ..surface };
        let mut release = VoiceGate::new(Some(down.next.clone()), moved, 12, true, false);
        assert!(!release.observe(key.row(), paint, &end, false).accepts(true, false));
        let mut release = VoiceGate::new(Some(down.next), surface, 12, true, false);
        let proof = release.observe(key.row(), paint, &end, false);
        assert!(release.permit(&proof, true, false));
        assert!(!release.permit(&proof, true, false), "one gesture cannot activate a second action");
    }

    #[test]
    fn w52_same_group_return_reveals_real_leave_without_carrying_confirm() {
        let (_, session, call) = w17_state(w36_room());
        let place = w36_place(session);
        let occupied = SameGroupRoomReturn { current: call,
            other: VoiceRoomTicket { session, group: 22, room: 9, lease: 1 }, visit: place.visit };
        let (source, destination) = (occupied.row(), occupied.leave_row());
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let screen = Rect::from_min_size(pos2(0.0, 0.0), vec2(480.0, 320.0));
        let rom = Rect::from_min_size(pos2(20.0, 120.0), vec2(360.0, 55.0));
        let leave = rom.translate(vec2(0.0, -240.0));
        let mut focus = Focus::default();
        let raw = || egui::RawInput { screen_rect: Some(screen), ..Default::default() };
        let mut out = ctx.run_ui(raw(), |ui| {
            focus.begin(ui, None, false);
            focus.item(ui, source, rom, screen, Place::Page);
            focus.current = Some(source);
            assert!(!focus_existing_leave(&mut focus, destination));
            focus.item(ui, destination, leave, screen, Place::Page);
            assert!(!focus.end(&[source], source));
        });
        textures.finish(&mut out);
        let mut out = ctx.run_ui(raw(), |ui| {
            focus.begin(ui, None, true);
            focus.item(ui, destination, leave, screen, Place::Page);
            focus.item(ui, source, rom, screen, Place::Page);
            assert!(focus_existing_leave(&mut focus, destination));
            assert_eq!(focus.current, Some(destination));
            assert!(focus.moved, "the real page reveal follows the existing Leave row");
            assert!(!focus.controller_press_on(destination));
            assert!(!focus.take_press());
        });
        textures.finish(&mut out);
    }

    #[test]
    fn w52_room_admission_retry_anchor_requires_original_row_lease_and_visit_at_150_percent() {
        let (mut state, session, original) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        let place = w36_place(session);
        let ticket = VoiceRoomTicket { session, group: 22, room: 8, lease: 4 };
        let other = VoiceRoomTicket { room: 9, ..ticket };
        let replacement = VoiceRoomTicket { lease: 5, ..ticket };
        assert!(AdmissionAwait::owns_room_focus(Some(RoomJoinStatus::Submitted(original)), original));
        assert!(!AdmissionAwait::owns_room_focus(Some(RoomJoinStatus::Rejected(Some(original))),
            VoiceCallScope { generation: original.generation + 1, ..original }));
        assert!(!AdmissionAwait::owns_room_focus(Some(RoomJoinStatus::Unconfirmed(original)), original));
        assert!(AdmissionAwait::owns_failure(Some(RoomJoinStatus::Unconfirmed(original)), original));
        assert!(!AdmissionAwait::owns_failure(Some(RoomJoinStatus::Rejected(Some(original))),
            VoiceCallScope { generation: original.generation + 1, ..original }));
        assert!(AdmissionAwait::needs_room_wake(Some(RoomJoinStatus::Rejected(None))));
        assert!(!AdmissionAwait::needs_room_wake(Some(RoomJoinStatus::Unconfirmed(original))));
        state.voice.call = None;
        state.voice_call_scope = None;
        let mut requests = VoiceRequests::default();
        requests.reconcile(&state);
        requests.note_admission(Confirm::JoinRoom(ticket), Some(place), &state, 1.0);
        // The real projection must not unlock on opaque failure/transport loss. Only the
        // precise receipt is supplied by the caller (queue/actor fixtures exercise its identity).
        state.voice_problem = Some("unrelated fixture".into());
        for status in [RoomJoinStatus::Queued, RoomJoinStatus::Submitted(original), RoomJoinStatus::Unconfirmed(original)] {
            requests.reconcile_admission(&state, |_| Some(status));
            assert!(!requests.allows_confirm(Confirm::JoinRoom(ticket)));
        }
        assert!(!requests.admission.as_ref().unwrap().terminal(&state, Some(RoomJoinStatus::Unconfirmed(original)), |_| false));
        assert!(requests.admission.as_ref().unwrap().terminal(&state, Some(RoomJoinStatus::Unconfirmed(original)), |call| call == original));
        requests.reconcile_admission(&state, |_| Some(RoomJoinStatus::Rejected(Some(original))));
        assert!(requests.allows_confirm(Confirm::JoinRoom(ticket)));
        let same = |candidate| candidate == ticket;
        assert!(requests.refusal_for(place, &state, ticket, same).is_some());
        assert!(requests.refusal_for(place, &state, other, same).is_none());
        assert!(requests.refusal_for(place, &state, replacement, same).is_none());
        assert!(requests.refusal_for(FeedbackPlace { visit: place.visit + 1, ..place }, &state, ticket, same).is_none());
        assert!(requests.refusal_for(place, &state, ticket, |_| false).is_none());
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut out = ctx.run_ui(egui::RawInput::default(), |ui| {
            let name = "Synthetic room name with a very long title ".repeat(8);
            let id = room_row_id(Some(session), 22, 8, Some(ticket));
            assert_ne!(id, room_row_id(Some(session), 22, 8, Some(replacement)));
            let card = VoiceCardLayout::new(ui, 360.0, 384.0, 1.5, &name, None, Some(t!("Join voice")));
            assert!(card.height <= 384.0 && card.height >= paint::MIN_HIT_TARGET_PX);
            assert!(!card.value.as_ref().unwrap().elided);
        });
        textures.finish(&mut out);
        requests.note_admission(Confirm::JoinRoom(ticket), Some(place), &state, 2.0);
        assert!(requests.refusal_for(place, &state, ticket, same).is_none());
        assert!(!requests.allows_confirm(Confirm::JoinRoom(ticket)));
    }

    #[test]
    fn w52_room_admission_local_leave_never_claims_remote_confirmation() {
        let (mut state, session, original) = w17_state(w36_room());
        let at = w36_place(session);
        let (prior, _, _) = VoiceFeedback::observe(at, None, &state);
        state.voice_call_scope = None;
        state.voice_ended = Some(CallEnd::Finished);
        let (next, end, _) = VoiceFeedback::observe(FeedbackPlace { frame: at.frame + 1, ..at }, prior, &state);
        let ended = end.expect("an observed call retired");
        let call = next.unwrap().call;
        for status in [LeaveStatus::Queued, LeaveStatus::Processing, LeaveStatus::Unconfirmed] {
            assert_eq!(ended.label_after_leave(call, |scope| (scope == original).then_some(status)), t!("Not confirmed"));
        }
        let local = |scope| (scope == original).then_some(LeaveStatus::ProcessedLocally);
        assert_eq!(ended.label_after_leave(call, local), room_left_locally());
        assert_eq!(EndNotice::Failed.label_after_leave(call, local), room_left_locally());
        assert_eq!(ended.label_after_leave(Some(VoiceCallScope { generation: original.generation + 1, ..original }), local),
            ended.label());
        assert_eq!(ended.label_after_leave(call, |_| Some(LeaveStatus::Rejected)), ended.label());
        state.link = client::Link::Offline;
        assert!(VoiceFeedback::observe(FeedbackPlace { frame: at.frame + 2, ..at }, next, &state).1.is_none());
    }

    #[test]
    fn w52_group_leave_only_exact_rejection_reopens_manual_leave() {
        let (mut state, session, call) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        let mut requests = VoiceRequests::default();
        requests.reconcile(&state);
        requests.submit_leave(call, 1.0, None);
        assert_eq!(requests.leave_rejected, Some(call));
        assert!(requests.allows_intent(&Intent::Scoped(call, VoiceOp::Leave)));
        assert_eq!(call_scope(&state), Some(call));

        let replacement = VoiceCallScope { generation: call.generation + 1, ..call };
        requests.note_other(&Command::VoiceScoped(call, VoiceOp::Leave), None, &state, 2.0);
        requests.observe_leave(replacement, LeaveStatus::Rejected);
        for status in [LeaveStatus::Queued, LeaveStatus::Processing,
            LeaveStatus::Unconfirmed, LeaveStatus::ProcessedLocally] {
            requests.observe_leave(call, status);
            assert!(!requests.allows_intent(&Intent::Scoped(call, VoiceOp::Leave)));
            assert!(!requests.ordinary_ready());
            assert!(requests.allows_intent(&Intent::Scoped(call, VoiceOp::SetMuted(true))));
        }
        requests.observe_leave(call, LeaveStatus::Rejected);
        assert!(requests.allows_intent(&Intent::Scoped(call, VoiceOp::Leave)));
        assert_eq!(call_scope(&state), Some(call));
        state.voice_call_scope = Some(replacement);
        assert!(requests.reconcile(&state));
        assert!(requests.leave_rejected.is_none());
        requests.submit_leave(replacement, 3.0, None);
        state.voice_session_scope = Some(VoiceSessionScope { epoch: session.epoch + 1, ..session });
        assert!(requests.reconcile(&state));
        assert!(requests.leave_rejected.is_none() && requests.leaving.is_none());
    }

    #[test]
    fn w52_group_leave_retains_unknown_across_split_state_and_same_epoch_transport_loss() {
        let (mut state, session, old) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        let mut requests=VoiceRequests::default();
        requests.reconcile(&state);
        requests.note_other(&Command::VoiceScoped(old, VoiceOp::Leave),None,&state,1.0);
        let raw=state.voice.call.take().unwrap();
        // Scope can still be present after raw State emptied, or vice versa.
        assert!(!requests.reconcile(&state));
        assert!(!call_slot_empty(&state));
        assert!(!requests.ordinary_ready());
        let other = VoiceRoomTicket { session, group: 22, room: 9, lease: 4 };
        let reviewed = RoomMembership::read(&state, other).unwrap();
        assert!(route(&state, session, Intent::JoinReviewed(other, reviewed), |_| true).is_none());
        assert!(SettingsBaseline::observed(&state).is_none());
        state.voice.call=Some(raw);
        state.voice_call_scope=None;
        state.voice_problem=Some("unmatched synthetic error".into());
        assert!(!requests.reconcile(&state));
        assert!(!requests.allows_intent(&Intent::Scoped(old,VoiceOp::Leave)));
        state.link=client::Link::Offline;
        requests.reconcile(&state);
        assert!(!requests.ordinary_ready());
        assert!(route(&state,session,Intent::Scoped(old,VoiceOp::Leave),|_|false).is_none());
        state.link=client::Link::Online;
        state.voice_call_scope=Some(old);
        assert!(!requests.reconcile(&state));
        assert!(!requests.allows_intent(&Intent::Scoped(old,VoiceOp::Leave)));
        assert!(requests.allows_intent(&Intent::Scoped(old,VoiceOp::SetMuted(true))));
        // A matched replacement has no authority to inherit the old action.
        let next=VoiceCallScope {generation:old.generation+1,target:CallTarget::Room {group:22,room:9},..old};
        state.voice_call_scope=Some(next);
        assert!(!requests.reconcile(&state)); // new Scope alone is not a settled replacement
        let raw=state.voice.call.take().unwrap();
        state.voice.call=Some(Call {target:next.target,..raw});
        assert!(requests.reconcile(&state));
        assert!(requests.ordinary_ready());
        assert!(route(&state,session,Intent::Scoped(old,VoiceOp::Leave),|_|false).is_none());
        assert!(route(&state,session,Intent::Scoped(next,VoiceOp::Leave),|_|false).is_some());
        state.voice_call_scope=None;
        state.voice.call=None;
        assert!(call_slot_empty(&state));
    }

    #[test]
    fn w52_group_join_unmatched_failure_and_old_local_rejection_cannot_claim_new_room() {
        let (mut state, session, _) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        state.voice.call=None;
        state.voice_call_scope=None;
        let ticket=VoiceRoomTicket {session,group:22,room:8,lease:3};
        let next_ticket=VoiceRoomTicket {room:9,lease:4,..ticket};
        let place=w36_place(session);
        let mut requests=VoiceRequests::default();
        requests.reconcile(&state);
        requests.note_admission(Confirm::JoinRoom(ticket),Some(place),&state,1.0);
        let prior=Some(VoiceFeedback::new(place,ticket.target(),None,&state,true));
        state.voice_problem=Some("unmatched room error".into());
        state.voice_ended=Some(CallEnd::Failed("unmatched end".into()));
        assert!(!requests.reconcile(&state));
        assert!(!requests.allows_confirm(Confirm::JoinRoom(next_ticket)));
        let later=FeedbackPlace{frame:place.frame+1,..place};
        let (marker,end,rejected)=VoiceFeedback::observe(later,prior,&state);
        assert!(marker.is_some());
        assert!(end.is_none() && !rejected);
        assert_eq!(request_label(100.0,1.0),t!("Not confirmed"));
        use super::super::group_voice::JoinNotice;
        let local=RoomJoinRejection {place,ticket,review_changed:false};
        let notice = |snapshot: &State, latest: Option<VoiceRoomTicket>, at, pending| {
            local.visible(at, snapshot, pending, |expected|
                latest == Some(expected) && target_allowed(snapshot, expected.target()))
        };
        assert_eq!(notice(&state, Some(ticket), later, false), Some(JoinNotice::Rejected));
        assert_eq!(notice(&state, Some(ticket), later, true), None);
        assert_eq!(notice(&state, Some(ticket), FeedbackPlace{frame:place.frame+2,..place}, false), None);
        assert_eq!(notice(&state, Some(ticket), FeedbackPlace{visit:place.visit+1,..place}, false), None);
        assert_eq!(notice(&state, Some(ticket), FeedbackPlace{view:View::Group(23),..place}, false), None);
        for replacement in [None, Some(next_ticket), Some(VoiceRoomTicket{lease:5,..ticket})] {
            assert_eq!(notice(&state, replacement, place, false), Some(JoinNotice::RoomChanged));
            assert_eq!(notice(&state, replacement, later, false), None);
        }
        // Permissions can be revoked in the published roster before the
        // client retires the old lease. Neither half alone proves current.
        let original = state.chat_groups.get_mut(&ticket.group).unwrap().rooms.iter_mut()
            .find(|room| room.id == ticket.room).unwrap();
        original.voice_allowed = false;
        assert_eq!(notice(&state, Some(ticket), place, false), Some(JoinNotice::RoomChanged));
        assert_eq!(notice(&state, Some(ticket), later, false), None);
        state.link = client::Link::Offline;
        assert_eq!(notice(&state, Some(ticket), place, false), None);
        state.link = client::Link::Online;
        state.voice_session_scope=Some(VoiceSessionScope{epoch:session.epoch+1,..session});
        assert!(requests.reconcile(&state));
        assert!(requests.ordinary_ready());
        assert_eq!(notice(&state, Some(ticket), later, false), None);
    }

    #[test]
    fn w52_group_mic_and_settings_do_not_reuse_old_channel_or_missing_roster() {
        let (mut state, session, old)=w17_state(w36_room());
        w52_current_rooms(&mut state);
        let view=View::Group(22);
        state.voice.call.as_mut().unwrap().muted=false;
        state.voice_settings.readback.capture=Some((old,0));
        assert!(microphone_permission_current(&state,old));
        let replacement=VoiceCallScope{generation:old.generation+1,..old};
        state.voice_call_scope=Some(replacement);
        assert!(!microphone_permission_current(&state,replacement));
        assert!(call_settings_in_view(&state,view));
        state.voice_settings.readback.capture=Some((replacement,0));
        assert!(microphone_permission_current(&state,replacement));
        state.chat_groups.get_mut(&22).unwrap().rooms.retain(|r|r.id!=8);
        assert!(!microphone_permission_current(&state,replacement));
        assert!(!call_settings_in_view(&state,view));
        assert!(route_visible(&state,view,session,Intent::Devices,|_|false).is_none());
        assert!(route_visible(&state,view,session,Intent::Scoped(replacement,VoiceOp::SetDeaf(true)),|_|false).is_none());
        assert!(route_visible(&state,view,session,Intent::Scoped(replacement,VoiceOp::Leave),|_|false).is_some());
        assert!(route_visible(&state,view,session,Intent::Scoped(replacement,VoiceOp::SetMuted(true)),|_|false).is_some());
        assert_eq!(room_member_caption(None),None);
        assert_eq!(room_member_caption(Some(7)),Some(t!("{n} people in voice",n=7).to_string()));
        assert_eq!(room_member_caption(Some(0)),Some(t!("{n} people in voice",n=0).to_string()));
    }

    #[test]
    fn w53_voice_room_caption_waits_for_exact_roster_receipt_not_newer_lease() {
        use model::{ChatGroup, ChatRoomChannel};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client=client::Client::from_sender(tx);
        let session=VoiceSessionScope {account:7,epoch:9};
        let group=|members| vec![ChatGroup{id:22,rooms:vec![ChatRoomChannel{id:8,voice_allowed:true,
            members_in_voice:members,..Default::default()}],..Default::default()}];
        let mut state=State::default();
        state.link=client::Link::Online;
        state.phase=client::state::Phase::LoggedIn;
        state.steam_id=session.account;
        state.voice_session_scope=Some(session);
        let display=|s:&State,ticket| current_room_member_caption(s,&client,ticket);
        state.apply(&client.test_publish_voice_roster(session,group(vec![4,4,0,5])).unwrap());
        let first=client.voice_room_ticket(session,22,8).unwrap();
        assert_eq!(display(&state,Some(first)),Some(t!("{n} people in voice",n=2).to_string()));
        let next=client.test_publish_voice_roster(session,group(vec![])).unwrap();
        assert_eq!(client.voice_room_ticket(session,22,8),Some(first));
        assert_eq!(display(&state,Some(first)),None);
        state.apply(&next);
        assert_eq!(display(&state,Some(first)),Some(t!("{n} people in voice",n=0).to_string()));
        let leave=client.test_publish_voice_roster(session,vec![]).unwrap();
        let again=client.test_publish_voice_roster(session,group(vec![])).unwrap();
        let newer=client.voice_room_ticket(session,22,8).unwrap();
        assert_ne!(newer,first);
        assert_eq!(display(&state,Some(newer)),None);
        state.apply(&leave);
        state.apply(&again);
        assert_eq!(display(&state,Some(newer)),Some(t!("{n} people in voice",n=0).to_string()));
        assert_eq!(display(&state,Some(first)),None);
        assert_eq!(display(&state,None),None);
        // Duplicate roster row means no trustworthy State basis.
        let duplicate=state.chat_groups[&22].rooms[0].clone();
        state.chat_groups.get_mut(&22).unwrap().rooms.push(duplicate);
        assert_eq!(display(&state,Some(newer)),None);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn m43b_room_join_and_remote_signal_follow_confirmed_occupants() {
        use model::{ChatGroup, ChatRoomChannel, Persona};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let (mut state, session, call_scope, _) = w40_mic_state(w36_room());
        state.phase = client::state::Phase::LoggedIn;
        state.account = "synthetic".into();
        state.voice_settings.readback.output_device.verified_route = Some((call_scope, "a".into()));
        let old = model::voice::Participant { steam_id: 9, stream_revision: 4, talking: true,
            deaf: true, ..Default::default() };
        let next = model::voice::Participant { steam_id: 10, stream_revision: 7, talking: true,
            ..Default::default() };
        // Same captions must never become the member or room identity.
        state.personas.insert(old.steam_id, Persona { name: "Same".into(), ..Default::default() });
        state.personas.insert(next.steam_id, Persona { name: "Same".into(), ..Default::default() });
        let groups = |members| vec![ChatGroup { id: 22, rooms: vec![
            ChatRoomChannel { id: 8, name: "Same".into(), voice_allowed: true, members_in_voice: members,
                ..Default::default() },
            ChatRoomChannel { id: 9, name: "Same".into(), voice_allowed: true, members_in_voice: vec![9],
                ..Default::default() },
        ], ..Default::default() }];
        state.apply(&client.test_publish_voice_roster(session, groups(vec![9])).unwrap());
        let ticket = client.voice_room_ticket(session, 22, 8).unwrap();
        let other = client.voice_room_ticket(session, 22, 9).unwrap();
        assert_eq!(state.persona(old.steam_id).display_name(), state.persona(next.steam_id).display_name());
        assert!(!RoomMembership::read(&state, ticket).unwrap().current(&state, other),
            "equal names and identical occupants do not transfer a Join review");
        let scope = call_scope;
        let peer_status = |s: &State, person| {
            let room = confirmed_room_roster(s, &client, ticket).map(|(room, _)| room);
            visible_participant_status(s, scope, s.voice.call.as_ref().unwrap(), person, room)
        };
        assert_eq!(peer_status(&state, &old), (t!("Talking"), Some(t!("Sound off"))));
        let changed = client.test_publish_voice_roster(session, groups(vec![10])).unwrap();
        assert_eq!(client.voice_room_ticket(session, 22, 8), Some(ticket), "same lease and headcount");
        assert_eq!(peer_status(&state, &old), (t!("Not confirmed"), None));
        // This is a full roster publication: room 9 keeps its occupants and
        // lease, but its old State row is not a receipt for the new snapshot.
        assert_eq!(client.voice_room_ticket(session, 22, 9), Some(other));
        assert!(confirmed_room_roster(&state, &client, other).is_none());
        assert_eq!(peer_status(&state, &next), (t!("Not confirmed"), None));
        state.apply(&changed);
        let sibling = confirmed_room_roster(&state, &client, other);
        assert!(sibling.is_some(), "unrelated identical-name room");
        let (sibling, count) = sibling.unwrap();
        assert_eq!((sibling.id, count, sibling.members_in_voice.as_slice()), (other.room, 1, &[9][..]));
        assert_eq!(visible_participant_status(&state, scope, state.voice.call.as_ref().unwrap(),
            &old, Some(sibling)), (t!("Not confirmed"), None),
            "a current sibling cannot vouch for a late signal in the active room");
        assert_eq!(peer_status(&state, &old), (t!("Not confirmed"), None), "late old media record");
        assert_eq!(peer_status(&state, &next), (t!("Talking"), None));
        state.voice_settings.people_muted.insert(next.steam_id);
        assert_eq!(peer_status(&state, &next), (t!("In voice chat"), None));
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert_eq!(peer_status(&state, &next), (call_phase_label(CallPhase::Reconnecting), None));

        // A passive leave may publish only one half of the cleared slot.
        let place = FeedbackPlace { view: View::Group(22), session, visit: 3, frame: 5 };
        let reviewing = RoomMembership::read(&state, ticket).unwrap();
        let open = |s: &State| confirm_allowed(s, Confirm::JoinRoom(ticket),
            |t| confirmed_room_roster(s, &client, t).is_some());
        let activate = |s: &State| route_visible(s, place.view, session,
            Intent::JoinReviewed(ticket, reviewing.clone()),
            |t| confirmed_room_roster(s, &client, t).is_some());
        state.voice_call_scope = None;
        assert!(!open(&state) && activate(&state).is_none());
        state.voice.call = None;
        assert!(open(&state));
        assert!(matches!(activate(&state), Some(Command::VoiceRoomJoinScoped(t)) if t == ticket));

        let pending = Pending { view: place.view, session, action: Confirm::JoinRoom(ticket),
            visit: place.visit, armed_frame: 3, seen_frame: 4, origin: room_row_id(Some(session), 22, 8, Some(ticket)),
            room_members: Some(reviewing.clone()), microphone_fault_at_open: false, direct_input_at_open: None };
        let left = client.test_publish_voice_roster(session, groups(vec![])).unwrap();
        assert!(pending.members_current(&state), "compatibility State still holds the old review");
        assert!(!open(&state) && activate(&state).is_none(), "registry published before State or repeated A");
        state.apply(&left);
        assert!(!pending.members_current(&state));
        assert!(open(&state) && activate(&state).is_none(), "new visit must review the verified empty room");
        let current = RoomMembership::read(&state, ticket).unwrap();
        assert!(matches!(route_visible(&state, place.view, session, Intent::JoinReviewed(ticket, current),
            |t| confirmed_room_roster(&state, &client, t).is_some()), Some(Command::VoiceRoomJoinScoped(t)) if t == ticket));
        assert!(rx.try_recv().is_err(), "routing fixture never sends a voice command");
    }

    #[test]
    fn w42_voice_reentry_does_not_claim_another_view_or_visit_admission() {
        let (mut state, session, _) = w17_state(CallTarget::Friend(9));
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        let old = VoiceInviteTicket { session, peer: 9, voice_chat: 40, generation: 2 };
        let new = VoiceInviteTicket { voice_chat: 41, generation: 3, ..old };
        state.voice.incoming_tickets = vec![old];
        let origin = FeedbackPlace { view: View::Friend(Some(9)), session, visit: 7, frame: 10 };
        let mut requests = VoiceRequests::default();
        requests.reconcile(&state);
        requests.note_admission(Confirm::Accept(old), Some(origin), &state, 1.0);
        assert!(requests.visible_admission(FeedbackPlace { frame: 11, ..origin }, &state, |_| false).is_some());
        for other in [
            FeedbackPlace { view: View::Group(22), ..origin },
            FeedbackPlace { view: View::Friend(None), ..origin },
            FeedbackPlace { visit: 8, ..origin },
        ] {
            assert!(requests.visible_admission(other, &state, |_| false).is_none());
        }
        assert!(!requests.ordinary_ready()); // Hiding feedback does not fake release.
        state.voice.incoming_tickets = vec![new];
        assert!(requests.visible_admission(origin, &state, |_| false).is_none());
        assert!(route_visible(&state, origin.view, session, Intent::Confirmed(Confirm::Accept(old)), |_| false).is_none());
        assert!(route_visible(&state, View::Group(22), session, Intent::Decline(new), |_| false).is_none());
        assert!(requests.reconcile(&state));
        assert!(requests.ordinary_ready());
        assert!(route_visible(&state, origin.view, session, Intent::Decline(new), |_| false).is_some());
    }

    #[test]
    fn w42_voice_actions_stay_in_displayed_room_and_call_generation() {
        let (mut state, session, old) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        let shown = View::Group(22);
        let foreign = View::Group(23);
        let setting = || SettingsBaseline::observed(&state).unwrap().press(
            SettingsEdit::gain(GainTarget::Input, state.voice_settings.input_volume, Some(0.5)));
        assert!(route_visible(&state, shown, session, Intent::Settings(setting()), |_| false).is_some());
        assert!(route_visible(&state, foreign, session, Intent::Settings(setting()), |_| false).is_none());
        assert!(route_visible(&state, View::Friend(None), session, Intent::Scoped(old, VoiceOp::Leave), |_| false).is_none());
        assert!(route_visible(&state, shown, session, Intent::Scoped(old, VoiceOp::Leave), |_| false).is_some());
        let replacement = VoiceCallScope { generation: old.generation + 1, ..old };
        state.voice_call_scope = Some(replacement);
        assert!(route_visible(&state, shown, session, Intent::Scoped(old, VoiceOp::SetMuted(true)), |_| false).is_none());
        assert!(matches!(
            route_visible(&state, shown, session, Intent::Scoped(replacement, VoiceOp::SetMuted(true)), |_| false),
            Some(Command::VoiceScoped(scope, VoiceOp::SetMuted(true))) if scope == replacement));
        state.voice_call_scope = None;
        assert!(!call_settings_in_view(&state, shown));
    }

    #[test]
    fn w42_voice_cancel_and_retirement_never_rearm_another_row_in_the_same_frame() {
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let view = View::Group(22);
        let ticket = VoiceRoomTicket { session, group: 22, room: 8, lease: 4 };
        let action = Confirm::JoinRoom(ticket);
        let pending = Pending { view, session, action, visit: 8, armed_frame: 9, seen_frame: 10,
            origin: voice_id((ticket, "room")), room_members: None, microphone_fault_at_open: false, direct_input_at_open: None };
        let page = Page::Voice(session, VoiceRoute::Group(22));
        assert_eq!(View::from_voice_page(page, session), Some(view));
        assert_eq!(View::from_voice_page(Page::Voice(session, VoiceRoute::Friends(Some(9))),
            VoiceSessionScope { epoch: 4, ..session }), None);
        assert!(!pending.valid(View::Group(23), Some(session), 8, 10));
        assert!(!pending.valid(view, Some(session), 9, 10));
        assert!(pending.valid(view, Some(session), 8, 10));
        assert_ne!(confirmation_id(action, "confirm-apply"),
            confirmation_id(Confirm::JoinRoom(VoiceRoomTicket { lease: 5, ..ticket }), "confirm-apply"));
        let ctx = egui::Context::default();
        assert!(panel_input_fence(&ctx, 10, false, false, true));
        assert!(panel_input_fence(&ctx, 10, false, false, false));
        assert!(!panel_input_fence(&ctx, 11, false, false, false));
        ctx.data_mut(|d| d.insert_temp(voice_id("confirmation-dismissed"), 11u64));
        assert!(panel_input_fence(&ctx, 11, false, false, false));
        assert!(!panel_input_fence(&ctx, 12, false, false, false));
    }

    #[test]
    fn w52_voice_participant_back_and_withdrawal_restore_exact_friend_without_activate() {
        let (mut state, session, _) = w17_state(CallTarget::Friend(9));
        state.phase = client::state::Phase::LoggedIn;
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        state.friends.insert(7_009, Relationship::Friend);
        let ticket = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
        let action = Confirm::Accept(ticket);
        let origin = voice_id((ticket, "accept"));
        let view = View::Friend(None); // side-by-side with another eligible friend
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        bp.stack.push(Page::Voice(session, VoiceRoute::Friends(None)));
        let visit = bp.page_focus_epoch;
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            let frame = ui.ctx().cumulative_frame_nr();
            let pending = Pending { view, session, action, visit, armed_frame: frame, seen_frame: frame,
                origin, room_members: None, microphone_fault_at_open: false, direct_input_at_open: None };
            ui.ctx().data_mut(|d| d.insert_temp(voice_id("confirmation"), pending));
            bp.focus.current = Some(confirmation_id(action, "confirm-cancel"));
            assert!(cancel_pending(&mut bp, ui.ctx(), session, visit));
            assert!(panel_input_fence(ui.ctx(), frame, false, false, false));
            let (_, bookmark) = ui.ctx().data(|d| d.get_temp::<(u64, DismissedReview)>(
                voice_id("dismissed-review-origin"))).unwrap();
            assert_eq!(bp.focus.current, Some(origin));
            let current = |state: &State, view, visit, frame, focus|
                bookmark.withdrawn_friend(view, Some(session), visit, frame, state, focus);
            assert!(current(&state, view, visit+1, frame, Some(origin)).is_none());
            assert!(current(&state, View::Friend(Some(7_009)), visit, frame, Some(origin)).is_none());
            assert!(current(&state, view, visit, frame+2, Some(origin)).is_none());
            assert!(current(&state, view, visit, frame, Some(Id::new("other"))).is_none());
            let mut split = state.clone();
            split.voice.incoming = vec![9];
            assert!(current(&split, view, visit, frame, Some(origin)).is_none());
            split.voice.incoming.clear();
            split.voice.incoming_tickets = vec![VoiceInviteTicket { generation: 2, ..ticket }];
            assert!(current(&split, view, visit, frame, Some(origin)).is_none());
            let mut removed = state.clone();
            removed.friends.remove(&9);
            assert!(current(&removed, view, visit, frame, Some(origin)).is_none());
            let prior = current(&state, view, visit, frame, bp.focus.current).unwrap();
            assert!(prior.observe(prior.place, &state, Some(origin), false, |_| false).is_none());
            let returned = prior.observe(prior.place, &state, Some(origin), true, |_| false).unwrap();
            let row = friend_start_row_id(Some(session), 9);
            assert!(keep_voice_return(&mut bp, ui, row, Some(returned)));
            assert_eq!(bp.focus.current, Some(row));
            assert!(!bp.focus.controller_press_on(row));
            assert!(route_visible(&state, view, session, Intent::Confirmed(action), |_| false).is_none());
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w53_friend_reconnecting_and_input_switch_match_safety_mute_and_pending_readout() {
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::Russian] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.42, 1.5] {
                    let (mut state, session, scope, view) = w40_mic_state(CallTarget::Friend(9));
                    state.phase = client::state::Phase::LoggedIn;
                    state.account = "synthetic".into();
                    state.voice_settings.output_volume = 1.0;
                    state.voice_settings.readback.output_device.verified_route = Some((scope, "a".into()));
                    state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let mut bp = BigPicture::default();
                    let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 900.0));
                    let mut render = |state: &State, leaving: bool| {
                        let call = state.voice.call.as_ref().unwrap();
                        let mut bounds = None;
                        let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                            bp.focus.begin(ui, None, true);
                            let frame = ui.ctx().cumulative_frame_nr();
                            let surface = VoiceSurface { view, visit: 1, session: Some(session), call: Some(scope),
                                call_presentation: Some((call.phase, call.deaf)), room_lease: None, review: None };
                            let mut requests = VoiceRequests::default();
                            if leaving { requests.leaving = Some((scope, 1.0)); }
                            let mut controls = Controls { view, session: Some(session), room_lease: None,
                                frame, visit: 1, key: Id::NULL, pending: None, device_picker: None, requests,
                                ptt_transition: false, block_panel: false, intent: None, enabled: true };
                            let mut panel = Panel { reader_offer: None, left: 10.0, width: 460.0, y: 20.0, scale,
                                input_blocked: false, clip, gate: VoiceGate::new(None, surface, frame, true, false),
                                touch_scroll: false, scroll_key: String::new(), member_manual_scroll: false,
                                member_scroll_in_flight: false, group_member_focus: None };
                            render_call_safety(&mut bp, ui, state, 1.1, &mut panel, &mut controls, call, scope, false);
                            let rows = &panel.gate.next.rows;
                            let leave = leave_row_id(scope, 1).with((t!("Leave voice chat"), None::<&str>));
                            let revoke = voice_id((scope, "revoke")).with((t!("Mute and revoke microphone permission"), None::<&str>));
                            bounds = rows.get(&leave).zip(rows.get(&revoke)).map(|(l, r)| (l.paint.rect, r.paint.rect));
                            assert!(controls.intent.is_none()); // no real operation
                        });
                        textures.finish(&mut output);
                        let texts = output.shapes.iter().filter_map(|shape| match &shape.shape {
                            egui::Shape::Text(text) => Some((text.galley.job.text.clone(), text.pos.y)), _ => None,
                        }).collect::<Vec<_>>();
                        (bounds, texts)
                    };
                    let contains = |texts: &[(String, f32)], label: &str| texts.iter().any(|(text, _)| text == label);
                    state.voice.call.as_mut().unwrap().muted = false;
                    let (original, labels) = render(&state, false);
                    assert!(original.is_some() && !contains(&labels, t!("Muted")) && !contains(&labels, t!("Sound off")));
                    let call = state.voice.call.as_mut().unwrap();
                    call.muted = true;
                    call.deaf = true;
                    let (safety, labels) = render(&state, false);
                    assert_eq!(safety, original, "fallback labels below both safety cards must not move activation bounds");
                    let (_, revoke) = safety.unwrap();
                    for label in [t!("Muted"), t!("Sound off")] {
                        let y = labels.iter().find(|(text, _)| text == label).expect("actual painted local safety label").1;
                        assert!(y >= revoke.bottom());
                    }
                    let (_, labels) = render(&state, true);
                    assert!(!contains(&labels, t!("Muted")) && !contains(&labels, t!("Sound off")), "leaving hides stale local state");

                    let call = state.voice.call.as_mut().unwrap();
                    call.phase = CallPhase::InCall;
                    call.deaf = false;
                    call.mic_problem = Some("synthetic old input fault".into());
                    let (_, labels) = render(&state, false);
                    assert!(contains(&labels, t!("Microphone unavailable")));
                    let ticket = VoiceSettingsTicket { session, call: Some(scope), request: 2, revision: 5 };
                    state.voice_settings.readback.input_device.pending = Some((ticket, Some("b".into())));
                    let (_, labels) = render(&state, false);
                    assert!(!contains(&labels, t!("Microphone unavailable")));
                    assert!(!microphone_permission_current(&state, scope));
                }
            });
        }
    }

    #[test]
    fn w53_microphone_switch_retires_review_and_keeps_passive_readout_without_old_fault() {
        for lang in [i18n::Lang::SimplifiedChinese, i18n::Lang::English, i18n::Lang::Russian] {
            crate::builtin::with_language(lang, || {
                for scale in [1.0, 1.42, 1.5] {
                    let (mut state, session, scope, view) = w40_mic_state(CallTarget::Friend(9));
                    state.phase = client::state::Phase::LoggedIn;
                    state.account = "synthetic".into();
                    state.voice_settings.readback.capture = Some((scope, 7));
                    let action = Confirm::Microphone(scope, 7);
                    let place = FeedbackPlace { view, session, visit: 1, frame: 10 };
                    let old_row = microphone_row_id(scope, Some(7));
                    let pending_row = microphone_row_id(scope, None);
                    let review = Pending { view, session, action, visit: place.visit, origin: old_row,
                        armed_frame: 9, seen_frame: 9, room_members: None, microphone_fault_at_open: false,
                        direct_input_at_open: Some(DirectInputReview::capture(&state)) };
                    let apply = confirmation_id(action, "confirm-apply");
                    assert!(review.microphone_current(&state));
                    state.voice.call.as_mut().unwrap().mic_problem = Some("synthetic fault".into());
                    assert!(!review.microphone_current(&state), "fault can arrive before a capture revision update");
                    let ticket = VoiceSettingsTicket { session, call: Some(scope), request: 2, revision: 5 };
                    state.voice_settings.readback.input_device.pending = Some((ticket, Some("b".into())));
                    let bookmark = Some((FeedbackPlace { frame: 9, ..place }, scope, None, old_row));
                    assert_eq!(microphone_focus_destination(&state, place, scope, None, apply, None, Some(&review)), Some(pending_row));
                    assert_eq!(microphone_focus_destination(&state, place, scope, None, old_row, bookmark, None), Some(pending_row));
                    assert_eq!(microphone_focus_destination(&state, FeedbackPlace { visit: 2, ..place }, scope,
                        None, apply, bookmark, Some(&review)), None);
                    assert!(route_visible(&state, view, session, Intent::Confirmed(action), |_| false).is_none());

                    let ctx = egui::Context::default();
                    let mut textures = FrameTextures::default();
                    let mut bp = BigPicture::default();
                    let mut observed = (false, false, false, false);
                    let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(900.0, 620.0));
                    let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                        bp.focus.current = Some(pending_row);
                        bp.focus.begin(ui, None, true);
                        let frame = ui.ctx().cumulative_frame_nr();
                        let mut controls = Controls { view, session: Some(session), room_lease: None, frame,
                            visit: place.visit, key: Id::NULL, pending: None, device_picker: None,
                            requests: VoiceRequests::default(), ptt_transition: false, block_panel: false,
                            intent: None, enabled: true };
                        let surface = VoiceSurface { view, visit: place.visit, session: Some(session), call: Some(scope),
                            call_presentation: Some((CallPhase::InCall, false)), room_lease: None, review: None };
                        let mut panel = Panel { reader_offer: None, left: 10.0, width: 370.0, y: 20.0,
                            scale, input_blocked: false, clip, gate: VoiceGate::new(None, surface, frame, true, false),
                            touch_scroll: false, scroll_key: String::new(), member_manual_scroll: false,
                            member_scroll_in_flight: false, group_member_focus: None };
                        if let Some(call) = state.voice.call.as_ref() {
                            render_microphone_details(&mut bp, ui, &state, &mut panel, &mut controls, call, scope, true);
                        }
                        observed = (bp.focus.focused().is_some(), panel.gate.next.rows.is_empty(),
                            controls.pending.is_none() && controls.intent.is_none(),
                            matches!(panel.reader_offer, Some((id, call, VoiceReaderControl::MicrophonePending))
                                if id == pending_row && call == scope));
                    });
                    textures.finish(&mut output);
                    assert_eq!(observed, (true, true, true, true));
                    let labels = output.shapes.iter().filter_map(|shape| match &shape.shape {
                        egui::Shape::Text(text) => Some(text.galley.job.text.as_str()), _ => None,
                    }).collect::<Vec<_>>();
                    assert!(labels.contains(&t!("Pending")));
                    assert!(!labels.contains(&t!("Microphone unavailable")));
                    let spoken = voice_reader_label(&state, view, scope, VoiceReaderControl::MicrophonePending).unwrap();
                    assert!(spoken.contains(t!("Pending")) && !spoken.contains(t!("Microphone unavailable")));

                    state.voice.call.as_mut().unwrap().muted = false;
                    assert_eq!(microphone_focus_destination(&state, place, scope, None, apply, None, Some(&review)),
                        Some(leave_row_id(scope, place.visit)));
                }
            });
        }
    }

    #[test]
    fn w53_friend_refusal_holds_exact_fenced_row_without_new_admission() {
        for accept in [false, true] {
            let (mut state, session, _) = w17_state(CallTarget::Friend(9));
            state.voice.call = None;
            state.voice_call_scope = None;
            state.friends.insert(9, Relationship::Friend);
            let view = View::Friend(Some(9));
            let place = FeedbackPlace { view, session, visit: 1, frame: 10 };
            let ticket = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
            if accept {
                state.voice.incoming = vec![9];
                state.voice.incoming_tickets = vec![ticket];
            }
            let action = if accept { Confirm::Accept(ticket) } else { Confirm::Start(CallTarget::Friend(9)) };
            let row = if accept { voice_id((ticket, "accept")) } else { friend_start_row_id(Some(session), 9) };
            let mut requests = VoiceRequests { session: Some(session), ..Default::default() };
            state.voice_problem = Some("existing diagnostic".into());
            requests.note_admission(action, Some(place), &state, 0.0);
            assert!(!requests.reconcile(&state), "prior problem cannot settle the attempt");
            state.voice_problem = Some("new synthetic rejection".into());
            assert!(requests.reconcile(&state));
            let next = FeedbackPlace { frame: 11, ..place };
            assert!(requests.friend_refusal_for(FeedbackPlace { visit: 2, ..next }, &state, action).is_none());
            assert!(requests.friend_refusal_for(next, &state, Confirm::Start(CallTarget::Friend(10))).is_none());

            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            let clip = Rect::from_min_size(pos2(0.0, 0.0), vec2(850.0, 600.0));
            let mut observed = (false, false, false);
            let mut output = ctx.run_ui(egui::RawInput { screen_rect: Some(clip), ..Default::default() }, |ui| {
                bp.focus.current = Some(row);
                bp.focus.begin(ui, None, true);
                let controls = Controls { view, session: Some(session), room_lease: None, frame: next.frame,
                    visit: next.visit, key: Id::NULL, pending: None, device_picker: None, requests: requests.clone(),
                    ptt_transition: false, block_panel: true, intent: None, enabled: true };
                let surface = VoiceSurface { view, visit: next.visit, session: Some(session), call: None,
                    call_presentation: None, room_lease: None, review: None };
                let mut panel = Panel { reader_offer: None, left: 10.0, width: 410.0, y: 20.0, scale: 1.42,
                    input_blocked: true, clip, gate: VoiceGate::new(None, surface, next.frame, true, false),
                    touch_scroll: false, scroll_key: String::new(), member_manual_scroll: false,
                    member_scroll_in_flight: false, group_member_focus: None };
                let refusal = controls.requests.friend_refusal_for(next, &state, action);
                let retained = keep_admission_origin(&mut bp, &controls, row, refusal);
                let activated = panel.card_with_readout_focus(&mut bp, ui, row, "Synthetic", None, None, false, true, retained);
                observed = (bp.focus.focused().is_some(), !activated, panel.gate.next.rows.is_empty());
            });
            textures.finish(&mut output);
            assert_eq!(observed, (true, true, true));
            if accept {
                state.voice.incoming_tickets.clear();
                assert!(requests.friend_refusal_for(next, &state, action).is_none(), "retired invite cannot retain another peer row");
            }
        }
    }

    #[test]
    fn w52_voice_participant_long_name_reserves_both_real_safety_cards_at_150() {
        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let name = "SyntheticLongVoiceParticipant".repeat(20);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            for width in [250.0, 370.0] {
                for height in [260.0, 360.0] {
                    let phase_height = |s| voice_wrapped_text(ui, "In voice chat", w::font_medium(17.0*s),
                        width, 8).size().y + 22.0*s;
                    let leave = ("Leave voice chat", None);
                    let revoke = "Mute and revoke microphone permission";
                    let height_used = |title: &VoiceGalley, s| title.size().y + phase_height(s)
                        + VoiceCardLayout::new(ui, width, height, s, leave.0, None, leave.1).height
                        + VoiceCardLayout::new(ui, width, height, s, revoke, None, None).height + 32.0*s;
                    let old = voice_wrapped_text(ui, &name, w::font_bold(36.0), width, 8);
                    assert!(height_used(&old, 1.5) > height);
                    let (title, s) = voice_pair_heading(ui, width, height, 1.5, &name, leave, revoke, phase_height);
                    assert!(height_used(&title, s) <= height + 0.01);
                    for label in [leave.0, revoke] {
                        let card = VoiceCardLayout::new(ui, width, height, s, label, None, None);
                        assert!(card.height >= paint::MIN_HIT_TARGET_PX && !card.title.elided);
                    }
                }
            }
            let (short, scale) = voice_pair_heading(ui, 600.0, 600.0, 1.5, "Ada",
                ("Leave voice chat", None), "Mute and revoke microphone permission", |s| 45.0 * s);
            assert!(!short.elided);
            assert_eq!(scale, 1.5);
        });
        textures.finish(&mut output);
    }

    #[test]
    fn w52_voice_retire_withdrawn_invite_returns_navigation_only_to_original_friend() {
        let (mut state, session, _) = w17_state(CallTarget::Friend(9));
        state.phase = client::state::Phase::LoggedIn;
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        let ticket = VoiceInviteTicket { session, peer: 9, voice_chat: 44, generation: 1 };
        state.voice.incoming = vec![9];
        state.voice.incoming_tickets = vec![ticket];
        let place = FeedbackPlace { view: View::Friend(Some(9)), ..w36_place(session) };
        let next = FeedbackPlace { frame: place.frame + 1, ..place };
        let destination = friend_start_row_id(Some(session), 9);
        let action = Confirm::Accept(ticket);
        for origin in [voice_id((ticket, "accept")), voice_id((ticket, "decline")),
            confirmation_id(action, "confirm-cancel"), confirmation_id(action, "confirm-apply")] {
            let prior = VoiceFocusReturn::new(place, origin, VoiceFocusOwner::Invitation(ticket));
            assert!(prior.observe(next, &state, Some(origin), true, |_| false).is_none(), "still incoming");

            // The actor publishes the ticket removal via State, with no Ended event.
            let mut cancelled = state.voice.clone();
            cancelled.incoming.clear();
            cancelled.incoming_tickets.clear();
            let mut frame = state.clone();
            frame.apply(&client::Event::Voice(model::voice::VoiceEvent::State(cancelled)));
            assert!(frame.voice_ended.is_none());
            let step = |frame: &State, place, focus, idle| {
                prior.observe(place, frame, focus, idle, |_| false).map(|p| p.step)
            };
            assert_eq!(step(&frame, next, Some(origin), true), Some(VoiceFocusStep::Returned(destination)));
            assert_eq!(step(&frame, next, Some(origin), false), None, "new navigation wins");
            assert_eq!(step(&frame, next, Some(Id::new("different")), true), None);
            assert_eq!(step(&frame, FeedbackPlace { visit: next.visit + 1, ..next }, Some(origin), true), None);
            assert_eq!(step(&frame, FeedbackPlace { view: View::Friend(None), ..next }, Some(origin), true), None);
            assert!(route_visible(&frame, next.view, session, Intent::Confirmed(action), |_| false).is_none());

            frame.voice.incoming = vec![9]; // compatibility peer before a published replacement ticket
            assert_eq!(step(&frame, next, Some(origin), true), None);
            let replacement = VoiceInviteTicket { generation: 2, voice_chat: 45, ..ticket };
            frame.voice.incoming_tickets = vec![replacement];
            assert_eq!(step(&frame, next, Some(origin), true), None, "no handoff to a new invitation");
            assert!(route_visible(&frame, next.view, session, Intent::Confirmed(action), |_| false).is_none());
            let mut requests = VoiceRequests::default();
            requests.reconcile(&frame);
            requests.note_admission(Confirm::Accept(replacement), Some(next), &frame, 1.0);
            assert!(!requests.allows_confirm(Confirm::Accept(replacement)), "existing single-flight answer");
        }
    }

    #[test]
    fn w52_voice_retire_remote_end_in_split_preserves_only_the_original_leave_focus() {
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope) = w17_state(target);
            state.phase = client::state::Phase::LoggedIn;
            w52_current_rooms(&mut state);
            state.friends.insert(9, Relationship::Friend);
            let (view, ticket, destination) = match target {
                CallTarget::Friend(peer) => (View::Friend(Some(peer)), None, friend_start_row_id(Some(session), peer)),
                CallTarget::Room { group, room } => {
                    let t = VoiceRoomTicket { session, group, room, lease: 4 };
                    (View::Group(group), Some(t), room_row_id(Some(session), group, room, Some(t)))
                }
            };
            let place = FeedbackPlace { view, ..w36_place(session) };
            let next = FeedbackPlace { frame: place.frame + 1, ..place };
            let empty = FeedbackPlace { frame: place.frame + 2, ..place };
            let origin = leave_row_id(scope, place.visit);
            let prior = VoiceFocusReturn::new(place, origin, VoiceFocusOwner::Call(scope, ticket));
            let live = |t| Some(t) == ticket;

            state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
            assert!(prior.observe(next, &state, Some(origin), true, live).is_none(), "current Leave remains current");
            assert!(call_playback_readout(&state, scope).is_none());
            assert!(matches!(route_visible(&state, view, session, Intent::Scoped(scope, VoiceOp::SetMuted(true)), live),
                Some(Command::VoiceScoped(owner, VoiceOp::SetMuted(true))) if owner == scope));

            // The reducer publishes Ended before the matching empty snapshot.
            state.apply(&client::Event::Voice(model::voice::VoiceEvent::Ended(CallEnd::Finished)));
            assert!(!call_slot_empty(&state));
            assert!(route_visible(&state, view, session, Intent::Scoped(scope, VoiceOp::Leave), live).is_none());
            let held = prior.observe(next, &state, Some(origin), true, live).unwrap();
            assert_eq!(held.step, VoiceFocusStep::Split);
            assert_eq!(held.observe(next, &state, Some(origin), true, live).unwrap().step, VoiceFocusStep::Split);
            assert!(held.observe(empty, &state, Some(origin), true, live).is_none(), "no indefinite ghost focus");

            let mut replaced = state.clone();
            let replacement = VoiceCallScope { generation: scope.generation + 1, ..scope };
            replaced.apply(&client::Event::VoiceScope(Some(replacement)));
            assert!(held.observe(empty, &replaced, Some(origin), true, live).is_none());
            assert!(route_visible(&replaced, view, session, Intent::Scoped(scope, VoiceOp::Leave), live).is_none());
            replaced.voice.call.as_mut().unwrap().target = CallTarget::Room { group: 23, room: 8 };
            replaced.voice_call_scope = None; // raw first: matching room number is not matching target
            assert!(held.observe(empty, &replaced, Some(origin), true, live).is_none());

            state.apply(&client::Event::VoiceScope(None));
            let mut cleared = state.voice.clone();
            cleared.call = None;
            state.apply(&client::Event::Voice(model::voice::VoiceEvent::State(cleared)));
            let returned = held.observe(empty, &state, Some(origin), true, live).unwrap();
            assert_eq!(returned.step, VoiceFocusStep::Returned(destination));
            assert_eq!(returned.observe(empty, &state, Some(destination), false, live).unwrap().step, returned.step);
            assert!(returned.observe(FeedbackPlace { frame: empty.frame + 1, ..empty }, &state,
                Some(destination), true, live).is_none());
            if ticket.is_some() {
                assert!(held.observe(empty, &state, Some(origin), true, |_| false).is_none(), "room lease replaced");
            }
            assert!(held.observe(FeedbackPlace { visit: empty.visit + 1, ..empty }, &state,
                Some(origin), true, live).is_none());
            state.link = client::Link::Reconnecting { attempt: 1, retry_in: 2 };
            assert!(held.observe(empty, &state, Some(origin), true, live).is_none(), "no stale recovery bookmark");
        }
    }

    #[test]
    fn w52_voice_retire_return_cannot_reuse_a_press_or_repeat_pass() {
        let (mut state, session, scope) = w17_state(CallTarget::Friend(9));
        state.friends.insert(9, Relationship::Friend);
        let place = FeedbackPlace { view: View::Friend(Some(9)), ..w36_place(session) };
        let origin = leave_row_id(scope, place.visit);
        let destination = friend_start_row_id(Some(session), 9);
        state.voice.call = None;
        state.voice_call_scope = None;
        let prior = VoiceFocusReturn::new(place, origin, VoiceFocusOwner::Call(scope, None));
        let next = FeedbackPlace { frame: place.frame + 1, ..place };
        let returned = prior.observe(next, &state, Some(origin), true, |_| false).unwrap();

        let ctx = egui::Context::default();
        let mut textures = FrameTextures::default();
        let mut bp = BigPicture::default();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
            bp.focus.begin(ui, None, true);
            bp.focus.current = Some(origin);
            assert!(keep_voice_return(&mut bp, ui, destination, Some(returned)));
            assert_eq!(bp.focus.current, Some(destination));
            let rect = Rect::from_min_size(ui.min_rect().min, vec2(260.0, 70.0));
            assert!(keep_voice_readout_focus(&mut bp.focus, ui, destination, rect, ui.clip_rect()));
            assert!(!bp.focus.controller_press_on(destination));
            let other = Id::new("other-navigation");
            bp.focus.current = Some(other);
            let replay = VoiceFocusReturn::take(ui.ctx()).unwrap();
            assert!(keep_voice_return(&mut bp, ui, destination, Some(replay)));
            assert_eq!(bp.focus.current, Some(other), "a repeated pass cannot steal focus back");
        });
        textures.finish(&mut output);

        let surface = VoiceSurface { view: place.view, visit: place.visit, session: Some(session),
            call: None, call_presentation: None, room_lease: None, review: None };
        let inert = VoiceGate::new(None, surface, next.frame, true, false);
        assert!(!inert.next.rows.contains_key(&destination));
        let mut first = VoiceGate::new(Some(inert.next), surface, next.frame + 1, true, false);
        let proof = first.observe(destination, w26_paint(), &[w34_mouse(false, w26_paint().rect.center())], false);
        assert!(!first.permit(&proof, false, false));
        assert!(!first.permit(&proof, true, false));
        let mut fresh = VoiceGate::new(Some(first.next), surface, next.frame + 2, true, false);
        let proof = fresh.observe(destination, w26_paint(), &[], false);
        assert!(fresh.permit(&proof, false, false));
    }

    #[test]
    fn w52_voice_cancel_delay_same_lease_member_replacement_requires_a_fresh_review() {
        let (mut state, session, _) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        state.voice.call = None;
        state.voice_call_scope = None;
        let ticket = VoiceRoomTicket { session, group: 22, room: 8, lease: 4 };
        let place = w36_place(session);
        let roster = |state: &mut State, ids| state.chat_groups.get_mut(&22).unwrap()
            .channel_mut(8).unwrap().members_in_voice = ids;
        roster(&mut state, vec![55, 44, 0, 44]);
        let pending = Pending { view: place.view, session, visit: place.visit, action: Confirm::JoinRoom(ticket),
            origin: room_row_id(Some(session), 22, 8, Some(ticket)), armed_frame: place.frame - 1,
            seen_frame: place.frame, room_members: RoomMembership::read(&state, ticket), microphone_fault_at_open: false, direct_input_at_open: None };
        let intent = || pending.accept(place.frame).unwrap();
        let submit = |state: &State, intent: Intent| route_visible(state, place.view, session, intent, |t| t == ticket);
        roster(&mut state, vec![44, 55]);
        assert!(pending.members_current(&state));
        assert!(matches!(submit(&state, intent()), Some(Command::VoiceRoomJoinScoped(t)) if t == ticket));

        roster(&mut state, vec![44, 66]); // same headcount, distinct participant
        assert!(confirm_allowed(&state, pending.action, |t| t == ticket)); // ticket alone is unchanged
        assert!(!pending.members_current(&state));
        assert!(submit(&state, intent()).is_none());
        let changed = RoomJoinRejection { place, ticket, review_changed: true };
        assert_eq!(changed.visible(place, &state, false, |_| true),
            Some(super::super::group_voice::JoinNotice::RoomChanged));
        let next_place = FeedbackPlace { frame: place.frame + 1, ..place };
        assert_eq!(changed.visible(next_place, &state, false, |_| true),
            Some(super::super::group_voice::JoinNotice::RoomChanged));
        assert_eq!(changed.visible(next_place, &state, true, |_| true), None);
        assert_eq!(changed.visible(FeedbackPlace { visit: place.visit + 1, ..next_place },
            &state, false, |_| true), None);
        let fresh = Pending { armed_frame: next_place.frame, seen_frame: next_place.frame + 1,
            room_members: RoomMembership::read(&state, ticket), ..pending.clone() };
        assert!(fresh.accept(next_place.frame).is_none());
        assert!(matches!(submit(&state, fresh.accept(fresh.seen_frame).unwrap()),
            Some(Command::VoiceRoomJoinScoped(t)) if t == ticket));

        let canceled = DismissedReview::Confirmation(pending);
        assert!(canceled.current(place.view, Some(session), place.visit, place.frame, &state,
            &VoiceRequests::default(), |t| t == ticket)); // same live row, navigation only
        let new_lease = VoiceRoomTicket { lease: ticket.lease + 1, ..ticket };
        assert!(!canceled.current(place.view, Some(session), place.visit, place.frame, &state,
            &VoiceRequests::default(), |t| t == new_lease));
        state.chat_groups.get_mut(&22).unwrap().rooms.retain(|r| r.id != ticket.room);
        assert!(submit(&state, fresh.accept(fresh.seen_frame).unwrap()).is_none());
        assert!(!canceled.current(place.view, Some(session), place.visit, place.frame, &state,
            &VoiceRequests::default(), |_| true)); // removed room even if lease projection momentarily lags
    }

    #[test]
    fn w52_voice_cancel_delay_reconnect_or_membership_retires_named_wait_but_not_wire_latch() {
        let (mut state, session, _) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        let ticket = VoiceRoomTicket { session, group: 22, room: 8, lease: 4 };
        let friend = Confirm::Start(CallTarget::Friend(9));
        for reason in ["reconnecting", "channel removed", "room roster changed", "friend removed"] {
            w52_current_rooms(&mut state);
            state.friends.insert(9, Relationship::Friend);
            state.link = client::Link::Online;
            state.voice_session_scope = Some(session);
            let base = w36_place(session);
            let (action, place) = if reason == "friend removed" {
                (friend, FeedbackPlace { view: View::Friend(Some(9)), ..base })
            } else { (Confirm::JoinRoom(ticket), base) };
            let live_room = |t| t == ticket;
            let mut requests = VoiceRequests::default();
            requests.reconcile_presentation(&state, live_room);
            requests.note_admission(action, Some(place), &state, 1.0);
            assert!(requests.visible_admission(place, &state, live_room).is_some());
            match reason {
                "reconnecting" => state.link = client::Link::Reconnecting { attempt: 1, retry_in: 2 },
                "channel removed" => state.chat_groups.get_mut(&22).unwrap().rooms.retain(|r| r.id != 8),
                "room roster changed" => state.chat_groups.get_mut(&22).unwrap().channel_mut(8).unwrap()
                    .members_in_voice = vec![66],
                "friend removed" => { state.friends.remove(&9); }
                _ => unreachable!(),
            }
            requests.reconcile_presentation(&state, live_room);
            assert!(!requests.ordinary_ready());
            assert!(!requests.allows_confirm(action));
            assert!(requests.visible_admission(place, &state, live_room).is_none());
            w52_current_rooms(&mut state);
            state.friends.insert(9, Relationship::Friend);
            state.link = client::Link::Online;
            requests.reconcile_presentation(&state, live_room);
            assert!(requests.visible_admission(place, &state, live_room).is_none());
            assert!(!requests.ordinary_ready()); // no duplicate, even if old projection returns
            state.voice_session_scope = Some(VoiceSessionScope { epoch: session.epoch + 1, ..session });
            requests.reconcile_presentation(&state, |_| false);
            assert!(requests.ordinary_ready());
            assert!(requests.visible_admission(place, &state, live_room).is_none());
        }
    }

    #[test]
    fn w52_voice_cancel_delay_b_and_wait_transfer_are_navigation_only() {
        let (mut state, session, _) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        let ticket = VoiceRoomTicket { session, group: 22, room: 8, lease: 4 };
        for (route, action, origin) in [
            (VoiceRoute::Group(22), Confirm::JoinRoom(ticket), room_row_id(Some(session), 22, 8, Some(ticket))),
            (VoiceRoute::Friends(Some(9)), Confirm::Start(CallTarget::Friend(9)), voice_id((Some(session), 9u64, "call"))),
        ] {
            let ctx = egui::Context::default();
            let mut textures = FrameTextures::default();
            let mut bp = BigPicture::default();
            bp.stack.push(Page::Voice(session, route));
            let visit = bp.page_focus_epoch;
            let view = View::from_voice_page(bp.page(), session).unwrap();
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let frame = ui.ctx().cumulative_frame_nr();
                let pending = Pending { session, view, visit, action, origin, armed_frame: frame, seen_frame: frame,
                    room_members: RoomMembership::read(&state, ticket), microphone_fault_at_open: false, direct_input_at_open: None };
                ui.ctx().data_mut(|d| d.insert_temp(voice_id("confirmation"), pending));
                assert!(cancel_pending(&mut bp, ui.ctx(), session, visit));
                assert!(!cancel_pending(&mut bp, ui.ctx(), session, visit));
                assert!(panel_input_fence(ui.ctx(), frame, false, false, false));
                assert_eq!(bp.focus.current, Some(origin));
                let (_, bookmark) = ui.ctx().data(|d| d.get_temp::<(u64, DismissedReview)>(
                    voice_id("dismissed-review-origin"))).unwrap();
                assert!(bookmark.current(view, Some(session), visit, frame, &state,
                    &VoiceRequests::default(), |t| t == ticket));
                assert!(!bookmark.current(view, Some(session), visit + 1, frame, &state,
                    &VoiceRequests::default(), |t| t == ticket));
            });
            textures.finish(&mut output);

            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                let fallback = voice_id("cancel-delay-fixture-fallback");
                bp.focus.begin(ui, None, true);
                bp.focus.current = Some(fallback);
                bp.preferred = None; // host clears it before the receiving paint
                let frame = ui.ctx().cumulative_frame_nr().max(1);
                let place = FeedbackPlace { view, session, visit, frame: frame - 1 };
                let mut requests = VoiceRequests::default();
                requests.reconcile_presentation(&state, |t| t == ticket);
                requests.note_admission(action, Some(place), &state, 1.0);
                let mut controls = Controls { view, session: Some(session), room_lease: None, frame, visit, key: Id::NULL,
                    pending: None, device_picker: None, requests, ptt_transition: false,
                    block_panel: false, intent: None, enabled: true };
                let visible = controls.requests.visible_admission(controls.feedback_place().unwrap(), &state,
                    |t| t == ticket).unwrap();
                controls.visit += 1;
                assert!(!keep_admission_origin(&mut bp, &controls, origin, Some(&visible)));
                assert_eq!(bp.focus.current, Some(fallback));
                controls.visit = visit;
                assert!(keep_admission_origin(&mut bp, &controls, origin, Some(&visible)));
                let rect = Rect::from_min_size(ui.min_rect().min, vec2(260.0, 70.0));
                let clip = ui.clip_rect();
                assert!(keep_voice_readout_focus(&mut bp.focus, ui, origin, rect, clip));
                assert_eq!(bp.focus.current, Some(origin));
                assert!(!bp.focus.controller_press_on(origin));
                assert!(!controls.requests.allows_confirm(action));
            });
            textures.finish(&mut output);
        }
    }

    fn w52_member_direction_fixture(target: CallTarget) -> (State, VoiceSessionScope, VoiceCallScope, View) {
        let (mut state, session, scope, view) = w40_mic_state(target);
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.voice_settings.output_volume = 1.0;
        state.voice_settings.readback.output_device.verified_route = Some((scope, "a".into()));
        state.voice.call.as_mut().unwrap().people = vec![model::voice::Participant {
            steam_id: 9, stream_revision: 4, ..Default::default()
        }];
        (state, session, scope, view)
    }

    fn w52_member_direction_presses(state: &State, scope: VoiceCallScope) -> [SettingsPress; 2] {
        let base = SettingsBaseline::observed(state).unwrap();
        let route = member_edit_route(state, scope, 9, 4).ok();
        let gain = GainTarget::Member(9, 4);
        let original = state.voice_settings.muted_for_me(9);
        [
            base.press(SettingsEdit::gain(gain, gain.original(state), Some(0.5))).with_member_route(route),
            base.press(SettingsEdit::PersonMute { who: 9, stream_revision: 4,
                original, desired: !original }).with_member_route(route),
        ]
    }

    fn w52_member_direction_assert(state: &State, session: VoiceSessionScope, scope: VoiceCallScope,
        view: View, expected: Result<&str, MemberEditUnavailable>) {
        assert_eq!(member_edit_route(state, scope, 9, 4), expected);
        for press in w52_member_direction_presses(state, scope) {
            let change = press.clone().change(state).unwrap();
            assert_eq!(settings_allowed(state, &change), expected.is_ok());
            let command = route_visible(state, view, session, Intent::Settings(press), |_| false);
            if expected.is_ok() {
                assert!(matches!(command, Some(Command::VoiceSessionScoped(owner,
                    VoiceOp::ChangeSettings { ticket, .. })) if owner == session
                    && ticket.session == session && ticket.call == Some(scope)));
            } else {
                assert!(command.is_none());
            }
        }
    }

    #[test]
    fn w52_voice_member_direction_deafen_zero_gain_and_recovery_do_not_disable_master() {
        use MemberEditUnavailable::Playback;
        use CallPlaybackReadout::{Off, ZeroGain};
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope, view) = w52_member_direction_fixture(target);
            let saved_gain = state.voice_settings.volume_of(9);
            let saved_mute = state.voice_settings.muted_for_me(9);
            w52_member_direction_assert(&state, session, scope, view, Ok("a"));
            state.voice.call.as_mut().unwrap().deaf = true;
            w52_member_direction_assert(&state, session, scope, view, Err(Playback(Off)));
            assert!(settings_allowed(&state, &VoiceSettingsChange::OutputGain(0.5)));
            assert!(route_visible(&state, view, session, Intent::Scoped(scope, VoiceOp::SetDeaf(false)),
                |_| false).is_some());
            state.voice.call.as_mut().unwrap().deaf = false;
            state.voice_settings.output_volume = 0.0;
            w52_member_direction_assert(&state, session, scope, view, Err(Playback(ZeroGain)));
            let base = SettingsBaseline::observed(&state).unwrap();
            assert!(route_visible(&state, view, session, Intent::Settings(base.press(
                SettingsEdit::gain(GainTarget::Output, 0.0, Some(1.0)))), |_| false).is_some());
            state.voice_settings.output_volume = 1.0;
            w52_member_direction_assert(&state, session, scope, view, Ok("a"));
            assert_eq!(state.voice_settings.volume_of(9), saved_gain);
            assert_eq!(state.voice_settings.muted_for_me(9), saved_mute);
        }
    }

    #[test]
    fn w52_voice_member_direction_pending_failed_and_unverified_output_only() {
        use MemberEditUnavailable::Playback;
        use CallPlaybackReadout::{Pending, Unavailable, Unverified};
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope, view) = w52_member_direction_fixture(target);
            let ticket = VoiceSettingsTicket { session, call: Some(scope), revision: 5, request: 2 };
            state.voice_settings.readback.input_device.pending = Some((ticket, None));
            state.voice.call.as_mut().unwrap().mic_problem = Some("fixture input fault".into());
            w52_member_direction_assert(&state, session, scope, view, Ok("a"));
            state.voice_settings.readback.output_device.pending = Some((ticket, Some("a".into())));
            w52_member_direction_assert(&state, session, scope, view, Err(Playback(Pending)));
            assert!(settings_allowed(&state, &VoiceSettingsChange::OutputGain(0.5)));
            state.voice_settings.readback.output_device.pending = None;
            state.voice.call.as_mut().unwrap().speaker_problem = Some("fixture output fault".into());
            w52_member_direction_assert(&state, session, scope, view, Err(Playback(Unavailable)));
            state.voice.call.as_mut().unwrap().speaker_problem = None;
            state.voice_settings.readback.output_device.verified_route = None;
            w52_member_direction_assert(&state, session, scope, view, Err(Playback(Unverified)));
            state.voice_settings.readback.output_device.verified_route =
                Some((VoiceCallScope { generation: scope.generation + 1, ..scope }, "a".into()));
            w52_member_direction_assert(&state, session, scope, view, Err(Playback(Unverified)));
            state.voice_settings.readback.output_device.verified_route = Some((scope, "b".into()));
            w52_member_direction_assert(&state, session, scope, view, Err(Playback(Unverified)));
            state.voice_settings.readback.output_device.verified_route = Some((scope, "a".into()));
            w52_member_direction_assert(&state, session, scope, view, Ok("a"));
        }
    }

    #[test]
    fn w52_voice_member_direction_requires_real_current_owner_and_unique_stream() {
        use MemberEditUnavailable::{Stream, Unverified};
        for target in [CallTarget::Friend(9), w36_room()] {
            let (mut state, session, scope, view) = w52_member_direction_fixture(target);
            let old = w52_member_direction_presses(&state, scope);
            assert_eq!(member_edit_route(&state, scope, 9, 0), Err(Stream));
            assert_eq!(member_edit_route(&state, scope, session.account, 4), Err(Stream));
            state.voice.call.as_mut().unwrap().people[0].stream_revision = 5;
            w52_member_direction_assert(&state, session, scope, view, Err(Stream));
            state.voice.call.as_mut().unwrap().people[0].stream_revision = 4;
            let duplicate = state.voice.call.as_ref().unwrap().people[0].clone();
            state.voice.call.as_mut().unwrap().people.push(duplicate);
            w52_member_direction_assert(&state, session, scope, view, Err(Stream));
            state.voice.call.as_mut().unwrap().people.pop();
            state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
            w52_member_direction_assert(&state, session, scope, view, Err(Unverified));
            state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
            let next = VoiceCallScope { generation: scope.generation + 1, ..scope };
            state.voice_call_scope = Some(next);
            state.voice_settings.readback.output_device.verified_route = Some((next, "a".into()));
            for press in old {
                assert!(route_visible(&state, view, session, Intent::Settings(press), |_| false).is_none());
            }
            w52_member_direction_assert(&state, session, next, view, Ok("a"));
            state.voice_session_scope = Some(VoiceSessionScope { epoch: session.epoch + 1, ..session });
            assert_eq!(member_edit_route(&state, next, 9, 4), Err(Unverified));
        }
    }

    #[test]
    fn w52_voice_member_direction_old_contact_or_changed_route_requires_fresh_paint() {
        use egui::TouchPhase::{End, Start};
        let (mut state, session, scope, view) = w52_member_direction_fixture(CallTarget::Friend(9));
        let base = SettingsBaseline::observed(&state).unwrap();
        // Default endpoint may change while settings revision remains exact.
        state.voice_settings.output = None;
        let old = w52_member_direction_presses(&state, scope);
        state.voice_settings.readback.output_device.verified_route = Some((scope, "b".into()));
        assert!(SettingsBaseline::observed(&state) == Some(base));
        for press in old {
            assert!(route_visible(&state, view, session, Intent::Settings(press), |_| false).is_none());
        }
        w52_member_direction_assert(&state, session, scope, view, Ok("b"));
        let paint = w26_paint();
        let surface = VoiceSurface { session: Some(session), call: Some(scope), ..w26_surface() };
        let row = member_controls_id(scope, surface.visit, 9).with("mute");
        let [_, press] = w52_member_direction_presses(&state, scope);
        let mut first = VoiceGate::new(None, surface, 1, true, false);
        first.observe_operation(row, paint, &[], false, Some(&press));
        let mut held = VoiceGate::new(Some(first.next), surface, 2, true, false);
        let down = [w26_touch(1, Start, paint.rect.center())];
        assert!(held.observe_operation(row, paint, &down, false, Some(&press)).held);
        state.voice_settings.output_volume = 0.0;
        assert!(!press.member_route_current(&state));
        let disabled = VoiceGate::new(Some(held.next), surface, 3, true, false);
        // Disabled paint retains focus, but gain_slider/member_settings_card do
        // not record an operation row or contact in the next frame.
        assert!(!disabled.next.rows.contains_key(&row) && disabled.next.contact.is_none());
        state.voice_settings.output_volume = 1.0;
        let [_, fresh] = w52_member_direction_presses(&state, scope);
        assert!(fresh.member_route_current(&state));
        let mut restored = VoiceGate::new(Some(disabled.next), surface, 4, true, false);
        let up = [w26_touch(1, End, paint.rect.center())];
        let proof = restored.observe_operation(row, paint, &up, false, Some(&fresh));
        assert!(!restored.permit(&proof, true, false));
        assert!(!restored.permit(&proof, false, false));
        let mut armed = VoiceGate::new(Some(restored.next), surface, 5, true, false);
        let down = [w26_touch(2, Start, paint.rect.center())];
        assert!(armed.observe_operation(row, paint, &down, false, Some(&fresh)).held);
        let mut release = VoiceGate::new(Some(armed.next), surface, 6, true, false);
        let up = [w26_touch(2, End, paint.rect.center())];
        let proof = release.observe_operation(row, paint, &up, false, Some(&fresh));
        assert!(release.permit(&proof, true, false));
        assert!(route_visible(&state, view, session,
            Intent::Settings(proof.released_settings.unwrap()), |_| false).is_some());
        assert!(!release.permit(&VoiceWitness::default(), true, false));
    }

    #[test]
    fn w42_voice_member_requires_one_identity_and_the_exact_stream_incarnation() {
        let (mut state, session, call) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        state.phase = client::state::Phase::LoggedIn;
        state.account = "fixture".into();
        state.voice_settings.output_volume = 1.0;
        state.voice_settings.readback.output_device.verified_route = Some((call, "a".into()));
        let member = model::voice::Participant { steam_id: 9, stream_revision: 4, ..Default::default() };
        state.voice.call.as_mut().unwrap().people = vec![member.clone()];
        let mute = |state: &State| {
            let baseline = SettingsBaseline::observed(state).unwrap();
            let press = baseline.press(SettingsEdit::PersonMute { who: 9, stream_revision: 4,
                original: false, desired: true }).with_member_route(member_edit_route(state, call, 9, 4).ok());
            route_visible(state, View::Group(22), session, Intent::Settings(press), |_| false)
        };
        assert!(mute(&state).is_some());
        state.voice.call.as_mut().unwrap().people.push(model::voice::Participant {
            stream_revision: 5, ..member
        });
        assert!(mute(&state).is_none());
        state.voice.call.as_mut().unwrap().people.remove(0);
        assert!(mute(&state).is_none());
    }

    #[test]
    fn w38_observed_busy_presence_does_not_claim_a_call_or_disable_fresh_consent() {
        let (mut state, _, _) = w17_state(CallTarget::Friend(9));
        state.voice.call = None;
        state.voice_call_scope = None;
        state.friends.insert(9, Relationship::Friend);
        assert_eq!(friend_presence(&state, 9), None);
        state.personas.insert(9, model::Persona { steam_id: 9, state: model::PersonaState::Busy, ..Default::default() });
        assert_eq!(friend_presence(&state, 9), Some(t!("Busy")));
        assert!(can_start(&state, CallTarget::Friend(9)));
        assert!(state.voice.call.is_none());
        state.personas.get_mut(&9).unwrap().state = model::PersonaState::Offline;
        assert_eq!(friend_presence(&state, 9), Some(t!("Offline")));
    }

    #[test]
    fn m52h_expired_invite_and_split_same_group_switch_never_restore_old_action() {
        let (mut state, session, a) = w17_state(w36_room());
        w52_current_rooms(&mut state);
        let old_ticket = VoiceRoomTicket { session, group:22, room:8, lease:4 };
        let next_ticket = VoiceRoomTicket { session, group:22, room:9, lease:5 };
        let place = w36_place(session);
        let leave = leave_row_id(a, place.visit);
        let waiting = RoomLeaveFocus { place,call:a,ticket:old_ticket,step:RoomLeaveStep::Wait };
        let return_to_a = SameGroupRoomReturn::observe(&state,place,next_ticket).unwrap();
        assert_eq!(return_to_a.destination(&state,place,|ticket| ticket==next_ticket),Some(leave));
        let b = VoiceCallScope {target:next_ticket.target(),generation:a.generation+1,..a};
        // Scope can change before the raw State; reject both stale and premature actions.
        state.voice_call_scope=Some(b);
        assert!(!fresh_snapshot(session,session_scope(&state),a,call_scope(&state)));
        assert!(!fresh_snapshot(session,session_scope(&state),b,call_scope(&state)));
        let next = FeedbackPlace {frame:place.frame+1,..place};
        assert_eq!(waiting.observe(next,&state,Some(old_ticket),LeaveStatus::ProcessedLocally,Some(leave)),None);
        assert!(return_to_a.destination(&state,place,|_| true).is_none());
        state.voice.call.as_mut().unwrap().target=b.target;
        assert!(fresh_snapshot(session,session_scope(&state),b,call_scope(&state)));
        assert!(!fresh_snapshot(session,session_scope(&state),a,call_scope(&state)));
        assert_ne!(leave_row_id(b,place.visit),leave);
        // Direct invitation is withdrawn while B is still current; no redial,
        // no old Accept permission and no automatic focus handoff.
        let peer=77;
        state.friends.insert(peer, Relationship::Friend);
        let invite=VoiceInviteTicket {session,peer,voice_chat:81,generation:1};
        let friend_place=FeedbackPlace {view:View::Friend(Some(peer)),visit:place.visit+1,frame:next.frame,..place};
        let origin=voice_id((invite,"accept"));
        let handoff=VoiceFocusReturn::new(friend_place,origin,VoiceFocusOwner::Invitation(invite));
        state.voice.incoming=vec![peer];
        state.voice.incoming_tickets=vec![invite];
        assert!(current_invite(&state,invite));
        state.voice.incoming.clear();
        state.voice.incoming_tickets.clear();
        assert!(!current_invite(&state,invite));
        assert!(handoff.observe(friend_place,&state,Some(origin),true,|_| false).is_none());
        // Old room member refresh after expiry cannot turn B into the
        // originally reviewed A room. A stale Leave must not return to it.
        state.chat_groups.get_mut(&22).unwrap().rooms[0].members_in_voice=vec![77];
        assert_eq!(waiting.observe(next,&state,Some(old_ticket),LeaveStatus::ProcessedLocally,Some(leave)),None);
        state.voice.call=None;
        state.voice_call_scope=None;
        state.friends.remove(&peer);
        assert!(handoff.observe(friend_place,&state,Some(origin),true,|_| false).is_none(),
            "returning friend conversation disappeared");
        state.friends.insert(peer, Relationship::Friend);
        let replacement=VoiceInviteTicket {generation:2,..invite};
        state.voice.incoming_tickets=vec![replacement];
        state.voice.incoming=vec![peer];
        assert!(current_invite(&state,replacement));
        assert!(!current_invite(&state,invite));
        assert!(handoff.observe(friend_place,&state,Some(origin),true,|_| false).is_none(),
            "same peer's new invitation does not adopt prior return");
        // Positive: an actually available original peer, empty call slot and
        // no current invitation allow navigation only; not an Accept.
        state.voice.incoming.clear();
        state.voice.incoming_tickets.clear();
        assert_eq!(handoff.observe(friend_place,&state,Some(origin),true,|_| false).unwrap().step,
            VoiceFocusStep::Returned(friend_start_row_id(Some(session),peer)));
        assert!(!current_invite(&state,invite));
        assert!(handoff.observe(FeedbackPlace {visit:friend_place.visit+1,..friend_place},
            &state,Some(origin),true,|_| false).is_none());
    }

    #[test]
    fn m52h_stale_room_member_with_new_output_proof_cannot_edit() {
        use model::voice::Participant;
        let (mut state, _session, old_scope)=w17_state(w36_room());
        state.phase=client::state::Phase::LoggedIn; state.account="fixture".into();
        w52_current_rooms(&mut state);
        let old=model::account_to_steam_id(9);
        let new=model::account_to_steam_id(10);
        state.chat_groups.get_mut(&22).unwrap().rooms[0].members_in_voice=vec![9];
        state.chat_groups.get_mut(&22).unwrap().rooms[1].members_in_voice=vec![10];
        let scope=VoiceCallScope {target:CallTarget::Room {group:22,room:9},generation:old_scope.generation+1,..old_scope};
        state.voice_call_scope=Some(scope);
        let call=state.voice.call.as_mut().unwrap();
        call.target=scope.target;
        call.people=vec![Participant{steam_id:old,stream_revision:4,..Default::default()},
            Participant{steam_id:new,stream_revision:5,..Default::default()}];
        state.voice_settings.output_volume=1.0;
        state.voice_settings.readback.output_device.verified_route=Some((scope,"a".into()));
        assert_eq!(call_playback_readout(&state,scope),Some(CallPlaybackReadout::Ready));
        let room=super::super::group_voice::current_room(&state,22,9);
        assert_eq!(member_edit_route_for_room(&state,scope,new,5,room),Ok("a"));
        assert!(member_edit_route_for_room(&state,scope,old,4,room).is_err(),
            "old A member must not gain B's current output proof");
        let make_press=|who,stream_revision| Intent::Settings(SettingsPress {
            baseline:SettingsBaseline {session:scope.session,call:Some(scope),revision:5},
            edit:SettingsEdit::PersonMute {who,stream_revision,original:false,desired:true},
            member_route:Some("a".into()),
        });
        assert!(member_intent_roster_current(&state,&make_press(new,5),room));
        assert!(!member_intent_roster_current(&state,&make_press(old,4),room));
        assert!(!member_intent_roster_current(&state,&make_press(new,5),None));
        assert!(member_edit_route_for_room(&state,scope,new,5,None).is_err(),
            "a lease alone is not a fresh roster");
        assert!(member_edit_route_for_room(&state,scope,old,4,
            super::super::group_voice::current_room(&state,22,8)).is_err(),"same group sibling is not current");
        state.voice.call.as_mut().unwrap().target=CallTarget::Friend(new);
        let direct=VoiceCallScope {target:CallTarget::Friend(new),generation:scope.generation+1,..scope};
        state.voice_call_scope=Some(direct);
        state.friends.insert(new,Relationship::Friend);
        state.voice_settings.readback.output_device.verified_route=Some((direct,"a".into()));
        assert_eq!(member_edit_route_for_room(&state,direct,new,5,None),Ok("a"));
        assert!(member_edit_route_for_room(&state,direct,old,4,None).is_err());
    }

    #[test]
    fn m27u_voice_room_handoff_late_leave_old_member_volume_and_held_ptt() {
        use model::voice::{Participant, VoicePttActivity};
        use MemberEditUnavailable::Stream;

        // 1. Old room member lingering with saved volume/talking cannot be active or editable in a friend call.
        let (mut state, session, friend_scope, friend_view) = w52_member_direction_fixture(CallTarget::Friend(9));
        let old_room_member = 77;
        state.voice_settings.set_volume(old_room_member, 1.5);
        state.voice.call.as_mut().unwrap().people.push(Participant {
            steam_id: old_room_member, stream_revision: 8, talking: true, ..Default::default()
        });
        assert_eq!(member_edit_route(&state, friend_scope, old_room_member, 8), Err(Stream));
        assert_eq!(participant_activity(&state, friend_scope, state.voice.call.as_ref().unwrap(),
            &state.voice.call.as_ref().unwrap().people[1]), ParticipantActivity::Unverified);
        assert_eq!(member_edit_route(&state, friend_scope, 9, 4), Ok("a"));
        assert!(!settings_allowed(&state, &VoiceSettingsChange::PersonGain {
            who: old_room_member, stream_revision: 8, gain: 0.5,
        }));

        // 2. Late leave status labels and shared QAM/full-page handoff.
        assert_eq!(VoiceRequests::leave_status_label_for(Some(LeaveStatus::ProcessedLocally), 2.0, 1.0),
            t!("Leave request processed locally. Remote departure not confirmed."));
        assert_eq!(VoiceRequests::leave_status_label_for(Some(LeaveStatus::Unconfirmed), 2.0, 1.0),
            t!("Not confirmed"));
        assert_eq!(VoiceRequests::leave_status_label_for(Some(LeaveStatus::Queued), 2.0, 1.0),
            t!("Waiting for confirmation"));
        let mut requests = VoiceRequests { session: Some(session), ..Default::default() };
        let (adopted, clear) = requests.sync_shared_leave(&state, Some((friend_scope, None, 3.0)));
        assert!(adopted && clear);
        assert_eq!(requests.leave_rejected, Some(friend_scope));
        assert!(requests.leaving.is_none());
        let room_scope = VoiceCallScope { generation: friend_scope.generation + 1, target: w36_room(), ..friend_scope };
        let (adopted_stale, clear_stale) = requests.sync_shared_leave(&state, Some((room_scope, None, 4.0)));
        assert!(!adopted_stale && clear_stale, "late leave from another call is discarded");

        // 3. Held PTT from friend call does not survive leaving and entering a group room.
        w52_current_rooms(&mut state);
        state.voice_call_scope = Some(room_scope);
        let call = state.voice.call.as_mut().unwrap();
        call.target = room_scope.target;
        call.muted = true;
        call.people = vec![Participant {
            steam_id: session.account, talking: true,
            local_ptt_activity: Some(VoicePttActivity {
                call: friend_scope, capture_revision: 5, key: "V", key_epoch: 11,
            }),
            ..Default::default()
        }];
        state.voice_settings.push_to_talk = true;
        state.voice_settings.push_to_talk_key = "V".into();
        state.voice_settings.input_volume = 1.0;
        state.voice_settings.readback.capture = Some((room_scope, 6));
        state.voice_settings.readback.input_device.verified_route = Some((room_scope, "a".into()));
        assert!(!self_speaking(&state, room_scope, state.voice.call.as_ref().unwrap()));
        state.voice.call.as_mut().unwrap().muted = false;
        assert!(!ptt_speech_current(&state, room_scope, &state.voice.call.as_ref().unwrap().people[0],
            |_, _, _| true), "held PTT from prior friend call cannot authenticate room speech");
        assert!(!self_speaking(&state, room_scope, state.voice.call.as_ref().unwrap()));
        assert!(route_visible(&state, friend_view, session,
            Intent::Scoped(room_scope, VoiceOp::SetMuted(true)), |_| false).is_none(),
            "friend view cannot dispatch scoped ops for an active group room");
    }

}
