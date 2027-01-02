// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SteamInRust contributors
// Ported from madonchik123/SteamInRust at 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8.
// Full MIT notice is distributed with the voice integration (J0).

//! The steps of a call, the same ones Steam's own client takes, with no
//! network or audio in here: it takes what happened and says what to do.
//!
//! 1. Get the audio connection up (`Connect`, `StartEngine`) and wait until
//!    both our side and Steam say it works.
//! 2. Join: a channel directly; a friend by ringing them, or by having
//!    answered their call first.
//! 3. Tell Steam which audio connection belongs to the call (`Report`).
//!    Transmission also needs a fresh, explicit microphone grant for that call.

use model::voice::{
    Call, CallEnd, CallPhase, CallTarget, Participant, VoiceCallScope, VoiceInviteTicket, VoiceOp, VoiceSessionScope,
    VoicePttActivity, VoiceSettings, VoiceState,
};
use model::{SteamId, account_to_steam_id, steam_id_to_account};
use std::collections::{BTreeMap, BTreeSet};
use voice::engine::{EngineEvent, ME, ReceiveMember, Roster, TalkingGeneration};

/// Where the audio connection runs (Steam wants this back).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Session {
    pub ssrc: u32,
    pub client_ip: u32,
    pub client_port: u32,
    pub server_ip: u32,
    pub server_port: u32,
}

/// A voice notification from Steam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    SessionConnected(Session),
    /// Who's on which audio stream changed.
    Remote { kind: String, version: u64, streams: Vec<(u32, u32)> },
    CallRequested { voice_chat: u64, from: SteamId },
    CallResponse { voice_chat: u64, from: SteamId, accepted: bool },
    UserJoined { voice_chat: u64, user: SteamId },
    UserLeft { voice_chat: u64, user: SteamId },
    // Absence is not a negative acknowledgement from this participant.
    Status { voice_chat: u64, user: SteamId, muted: Option<bool>, deaf: Option<bool>, no_mic: Option<bool> },
    Ended { voice_chat: u64 },
    Rejoin { group: u64, room: u64 },
}

/// The answer to something we asked Steam.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// The server's answer to our offer.
    Offer(Result<String, String>),
    /// We told Steam we picked up.
    Answered(Result<(), String>),
    Joined(Result<u64, String>),
    Requested(Result<u64, String>),
    Reported(Result<(), String>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum Input {
    Op(VoiceOp),
    Notice(Notice),
    Engine(EngineEvent),
    Reply(Reply),
    /// Nobody picked up in time.
    RingTimeout,
    /// The Steam connection dropped.
    Disconnected,
}

/// What to do next.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Make an offer and send it to Steam.
    Connect,
    StartEngine { answer: String },
    StopEngine,
    JoinRoom { group: u64, room: u64 },
    /// Retire this exact generation. The runner, not the local machine, knows
    /// whether its group membership needs a remote Leave.
    RetireRoom(VoiceCallScope),
    RoomEndedWithoutReceipt(VoiceCallScope),
    RequestCall(SteamId),
    AnswerCall { friend: SteamId, voice_chat: u64, accept: bool },
    // Peer-only End must never acquire the identity of a replacement call.
    EndCall(VoiceCallScope),
    FriendEndedRemotely(VoiceCallScope),
    Report { voice_chat: u64, session: Session },
    SendStatus { voice_chat: u64, muted: bool, deaf: bool, no_mic: bool },
    Acknowledge { version: u64, session: Session },
    Transmit(bool),
    Mute(bool),
    Deaf(bool),
    /// Recompute one complete authenticated receive policy from the current machine.
    RefreshReceive,
    InputGain(f32),
    OutputGain(f32),
    PushToTalk(Option<String>),
    InputDevice(Option<String>),
    OutputDevice(Option<String>),
    Ring(bool),
    /// Start the timer for nobody picking up.
    RingTimer,
    SaveSettings,
    Ended(CallEnd),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Awaiting {
    Offer,
    Answered,
    Joined,
    Requested,
    Reported,
}

struct Active {
    target: CallTarget,
    phase: CallPhase,
    voice_chat: Option<u64>,
    /// We picked up their call (so there's no ringing step).
    answered: bool,
    engine_up: bool,
    media_lost: bool,
    session: Option<Session>,
    join_started: bool,
    joined: bool,
    awaiting: Option<Awaiting>,
    early_responses: BTreeMap<u64, bool>,
    // Never evict a known accept to remember a different chat's refusal.
    // If even the bounded refusal spill fills, an untracked ID is ambiguous.
    extra_refusals: BTreeSet<u64>,
    untracked_refusal: bool,
    remote_version: Option<u64>,
    people: BTreeMap<SteamId, Participant>,
    // An account-level membership/status notice has no per-member sequence.
    // After a leave, an unversioned join or status cannot identify a new
    // incarnation. Require the current transport's strictly newer, unique
    // roster binding before re-admitting that member.
    departed: BTreeSet<SteamId>,
    roster: Roster,
    streams: BTreeMap<SteamId, (u32, u64)>,
    next_stream_revision: u64,
    no_mic: Option<String>,
    no_speakers: Option<String>,
}

// Same effective receive order and cap as voice::engine::ReceivePolicy::replace.
const RECEIVE_MEMBER_LIMIT: usize = 64;
const EARLY_RESPONSE_LIMIT: usize = 8;

impl Active {
    fn allows_member(&self, me: SteamId, who: SteamId) -> bool {
        who != 0 && match self.target {
            CallTarget::Friend(peer) => who == me || who == peer,
            CallTarget::Room { .. } => true,
        }
    }

    // Keep the full authenticated room roster and member revisions intact.
    // Only the effective receive policy is bounded, in SSRC order (not ID or
    // arrival order), just as the engine's bounded Mixer maps are.
    fn receive_projection(&self, me: SteamId) -> Vec<(SteamId, u64, u32)> {
        let mut members: Vec<_> = self.streams.iter().filter_map(|(&who, &(ssrc, revision))| {
            (who != me && self.allows_member(me, who) && ssrc != 0 && revision != 0
                && self.roster.account(ssrc).map(person) == Some(who))
                .then_some((who, revision, ssrc))
        }).collect();
        members.sort_unstable_by_key(|member| member.2);
        members.truncate(RECEIVE_MEMBER_LIMIT);
        members
    }

    fn retire_changed_talking(&mut self, me: SteamId, previous: &[(SteamId, u64, u32)]) {
        // A participant can keep its identity/SSRC but fall out of the
        // effective 64 streams when a lower SSRC arrives. Neither that old
        // lamp nor a previously excluded member's lamp is carried across.
        let retained: BTreeSet<_> = self.receive_projection(me).into_iter()
            .filter(|binding| previous.contains(binding)).collect();
        let streams = &self.streams;
        for p in self.people.values_mut().filter(|p| p.steam_id != me) {
            if !streams.get(&p.steam_id).is_some_and(|&(ssrc, revision)|
                p.stream_revision == revision && retained.contains(&(p.steam_id, revision, ssrc))) {
                p.talking = false;
            }
        }
    }
}

fn person(account: u32) -> SteamId {
    account_to_steam_id(account)
}

fn account(id: SteamId) -> u32 {
    steam_id_to_account(id)
}

pub struct Machine {
    me: SteamId,
    /// Bumped per call, so late answers about an old call are ignored.
    generation: u64,
    session: Option<VoiceSessionScope>,
    highest_epoch: u64,
    microphone_grant: Option<VoiceCallScope>,
    active: Option<Active>,
    incoming: Vec<VoiceInviteTicket>,
    // A local decline or expiry suppresses retransmissions of that exact
    // invitation until the authenticated session changes.
    retired_invites: BTreeSet<(SteamId, u64)>,
    next_invite_generation: u64,
    muted: bool,
    deaf: bool,
    ringing: bool,
    pub settings: VoiceSettings,
}

impl Machine {
    pub fn new(me: SteamId, settings: VoiceSettings) -> Self {
        Self {
            me, generation: 0, session: None, highest_epoch: 0, microphone_grant: None,
            active: None, incoming: Vec::new(), retired_invites: BTreeSet::new(),
            next_invite_generation: 0, muted: true, deaf: false, ringing: false, settings,
        }
    }

    /// Compatibility for unscoped callers with no live call. The production
    /// runner must use bind_session and execute its returned teardown actions.
    pub fn set_me(&mut self, me: SteamId) {
        if self.highest_epoch == 0 && self.active.is_none() && self.incoming.is_empty() {
            self.me = me;
        }
    }

    /// Bind an authenticated connection. The owner supplies monotonically
    /// increasing epochs, including on same-account reconnect. Rebinding
    /// stops the old engine locally without sending old actions to the new account.
    pub fn bind_session(&mut self, scope: VoiceSessionScope) -> Vec<Action> {
        if scope.account == 0 || scope.epoch <= self.highest_epoch {
            return Vec::new();
        }
        let out = self.dispatch(Input::Disconnected);
        self.me = scope.account;
        self.highest_epoch = scope.epoch;
        self.session = Some(scope);
        out
    }

    pub fn session_scope(&self) -> Option<VoiceSessionScope> {
        self.session
    }

    pub fn call_scope(&self) -> Option<VoiceCallScope> {
        Some(VoiceCallScope {
            session: self.session?,
            generation: self.generation,
            target: self.active.as_ref()?.target,
        })
    }

    /// Late disconnects must not terminate a replacement session.
    pub fn revoke_session(&mut self, scope: VoiceSessionScope) -> Vec<Action> {
        if self.session != Some(scope) {
            return Vec::new();
        }
        self.session = None;
        self.dispatch(Input::Disconnected)
    }

    /// UI operations and account-level notifications carry the connection
    /// identity captured at their origin. Unkeyed media notices are call-bound.
    pub fn handle_session(&mut self, scope: VoiceSessionScope, input: Input) -> Vec<Action> {
        if self.session != Some(scope) {
            return Vec::new();
        }
        match input {
            Input::Disconnected => self.revoke_session(scope),
            Input::Op(_) | Input::Notice(
                Notice::CallRequested { .. } | Notice::CallResponse { .. }
                | Notice::UserJoined { .. } | Notice::UserLeft { .. }
                | Notice::Status { .. } | Notice::Ended { .. } | Notice::Rejoin { .. }
            ) => self.dispatch(input),
            _ => Vec::new(),
        }
    }

    /// The runner captures this scope when scheduling an RPC, timer or engine.
    /// Correlate media notices to that transport before delivery, never stamp an
    /// unidentified notice with whichever call happens to be current. A scoped
    /// SetMuted(false) is reserved for a fresh, explicit microphone confirmation.
    pub fn handle_call(&mut self, scope: VoiceCallScope, input: Input) -> Vec<Action> {
        if self.call_scope() != Some(scope) {
            return Vec::new();
        }
        match input {
            Input::Op(VoiceOp::SetMuted(false)) => self.grant_microphone(scope),
            // The activity event's call ID is not a freshness witness.
            Input::Engine(EngineEvent::TalkingScoped { .. }) => Vec::new(),
            Input::Reply(_) | Input::Engine(_) | Input::RingTimeout
            | Input::Notice(Notice::SessionConnected(_) | Notice::Remote { .. }) => self.dispatch(input),
            _ => Vec::new(),
        }
    }

    /// A room can still have an acknowledged membership during a media
    /// outage. The UI then says Reconnecting, not InCall. Only the exact
    /// current admitted call may take a pinned server move in either state.
    pub(super) fn can_rejoin_room(&self, scope: VoiceCallScope) -> bool {
        self.call_scope() == Some(scope)
            && matches!(scope.target, CallTarget::Room { .. })
            && self.active.as_ref().is_some_and(|active| active.joined)
    }

    /// The actor must not bind a service chat ID before the reducer would
    /// accept that very receipt. A duplicate or wrong-stage reply can still
    /// carry the current turn's scope (the RPC generation alone is insufficient).
    pub(super) fn expects_chat_receipt(&self, scope: VoiceCallScope, joined: bool) -> bool {
        self.call_scope() == Some(scope) && self.active.as_ref().is_some_and(|active| {
            active.awaiting == Some(if joined { Awaiting::Joined } else { Awaiting::Requested })
        })
    }

    pub fn microphone_authorized(&self) -> bool {
        self.microphone_grant.is_some() && self.microphone_grant == self.call_scope()
    }

    /// Explicitly unmute this exact call after fresh user consent.
    /// Starting the transport and choosing a device are not consent.
    pub fn grant_microphone(&mut self, scope: VoiceCallScope) -> Vec<Action> {
        if self.call_scope() != Some(scope) || self.microphone_grant == Some(scope)
            || self.active.as_ref().is_none_or(|a| a.media_lost) {
            return Vec::new();
        }
        self.microphone_grant = Some(scope);
        self.muted = false;
        let mut out = Vec::new();
        if self.active.as_ref().is_some_and(|a| a.joined) {
            out.push(Action::Mute(false));
            out.push(Action::Transmit(true));
            self.send_status(&mut out);
        }
        out
    }

    /// Fail closed on withdrawal: end this call and stop the capture engine
    /// rather than assume a transmission mute also closes the microphone.
    pub fn revoke_microphone(&mut self, scope: VoiceCallScope) -> Vec<Action> {
        if self.call_scope() != Some(scope) || self.microphone_grant != Some(scope) {
            return Vec::new();
        }
        self.dispatch(Input::Op(VoiceOp::Leave))
    }

    pub fn me(&self) -> SteamId {
        self.me
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn muted(&self) -> bool {
        self.muted || !self.microphone_authorized()
    }

    fn reset_microphone(&mut self) {
        self.muted = true;
        self.microphone_grant = None;
        // A revoked local capture cannot leave its talk indicator latched.
        // The remote receive indicators and policy are independent.
        let me = self.me;
        if let Some(local) = self.active.as_mut().and_then(|a| a.people.get_mut(&me)) {
            local.talking = false;
            local.local_ptt_activity = None;
        }
    }

    /// Resolve a displayed member ticket against the same live call and
    /// unique authenticated transport stream, not the user's display name.
    pub fn participant_stream(&self, call: VoiceCallScope, who: SteamId, revision: u64) -> Option<u32> {
        let a = self.active.as_ref()?;
        if who == self.me || !a.allows_member(self.me, who) || revision == 0 || self.call_scope() != Some(call)
            || !a.joined || a.media_lost || a.people.get(&who)?.stream_revision != revision {
            return None;
        }
        let &(ssrc, current) = a.streams.get(&who)?;
        (current == revision && a.roster.account(ssrc).map(person) == Some(who)).then_some(ssrc)
    }

    pub fn receive_members(&self) -> Vec<ReceiveMember> {
        let Some(a) = self.active.as_ref().filter(|a| a.joined && !a.media_lost) else {
            return Vec::new();
        };
        a.receive_projection(self.me).into_iter().map(|(who, revision, ssrc)| ReceiveMember {
            who, revision, ssrc, gain: self.settings.volume_of(who), muted: self.settings.muted_for_me(who),
        }).collect()
    }

    pub fn confirmed_device(&mut self, scope: VoiceCallScope, input: bool) -> bool {
        // Selection/enumeration is never a microphone capture receipt.
        if input || self.call_scope() != Some(scope) { return false; }
        let Some(active) = &mut self.active else { return false; };
        if active.phase != CallPhase::InCall || active.media_lost { return false; }
        active.no_speakers = None;
        true
    }

    /// Only the actor calls this after exact live pinned stream, grant and
    /// key-epoch validation. The machine independently requires joined
    /// current explicit consent; merely choosing a device cannot clear a fault.
    pub(super) fn confirmed_input_capture(&mut self, scope: VoiceCallScope) -> Option<Vec<Action>> {
        if self.call_scope() != Some(scope) || self.muted() || !self.microphone_authorized() { return None; }
        let active = self.active.as_mut()?;
        if !active.joined || !active.engine_up || active.phase != CallPhase::InCall || active.media_lost { return None; }
        let changed = active.no_mic.take().is_some();
        let mut out = Vec::new();
        if changed { self.send_status(&mut out); }
        Some(out)
    }

    pub fn deaf(&self) -> bool {
        self.deaf
    }

    /// What the app shows.
    pub fn state(&self) -> VoiceState {
        let muted = self.muted();
        let call = self.active.as_ref().map(|a| Call {
            target: a.target,
            phase: if a.joined && a.media_lost { CallPhase::Reconnecting } else { a.phase },
            people: a.people.values().cloned().map(|mut person| {
                if person.steam_id == self.me {
                    person.muted = muted;
                }
                person
            }).collect(),
            muted,
            deaf: self.deaf,
            mic_problem: a.no_mic.clone(),
            speaker_problem: a.no_speakers.clone(),
        });
        VoiceState {
            call,
            incoming: self.incoming.iter().map(|ticket| ticket.peer).collect(),
            incoming_tickets: self.incoming.iter().copied().filter(|ticket|
                self.session.is_some_and(|scope| ticket.identifies(scope))).collect(),
        }
    }

    pub fn invitation(&self, peer: SteamId) -> Option<VoiceInviteTicket> {
        self.incoming.iter().copied().find(|ticket| ticket.peer == peer && self.matches_invite(*ticket))
    }

    pub fn matches_invite(&self, ticket: VoiceInviteTicket) -> bool {
        self.session.is_some_and(|scope| ticket.identifies(scope)) && self.incoming.contains(&ticket)
    }

    /// Legacy reducer entry point. Once an authenticated epoch is bound, no
    /// unscoped input (including a disconnect) can affect that session.
    pub fn handle(&mut self, input: Input) -> Vec<Action> {
        if self.highest_epoch != 0 {
            return Vec::new();
        }
        self.dispatch(input)
    }

    fn dispatch(&mut self, input: Input) -> Vec<Action> {
        let mut out = Vec::new();
        match input {
            Input::Op(op) => self.op(op, &mut out),
            Input::Notice(n) => self.notice(n, &mut out),
            Input::Engine(e) => self.engine(e, &mut out),
            Input::Reply(r) => self.reply(r, &mut out),
            Input::RingTimeout => {
                if self.active.as_ref().is_some_and(|a| a.phase == CallPhase::Ringing) {
                    self.finish(CallEnd::NoAnswer, true, &mut out);
                }
            }
            Input::Disconnected => {
                self.reset_microphone();
                self.incoming.clear();
                self.retired_invites.clear();
                if self.active.is_some() {
                    self.finish(CallEnd::Failed("The connection to Steam was lost".into()), false, &mut out);
                }
            }
        }
        self.update_ring(&mut out);
        out
    }

    /// Retire the exact locally dismissed/expired invitation only. A local
    /// expiry is not a remote Ended event and cannot terminate an active room.
    pub(super) fn retire_invite(&mut self, scope: VoiceSessionScope, ticket: VoiceInviteTicket) -> Vec<Action> {
        if self.session != Some(scope) || !self.matches_invite(ticket) { return Vec::new(); }
        self.incoming.retain(|current| *current != ticket);
        self.retired_invites.insert((ticket.peer, ticket.voice_chat));
        let mut out = Vec::new();
        self.update_ring(&mut out);
        out
    }

    fn update_ring(&mut self, out: &mut Vec<Action>) {
        // Ring while a friend is calling (and you're not already talking to
        // someone), or while you wait for them to pick up.
        let in_call = self.active.as_ref().is_some_and(|a| a.phase == CallPhase::InCall);
        let waiting = self.active.as_ref().is_some_and(|a| a.phase == CallPhase::Ringing);
        let ring = waiting || (!self.incoming.is_empty() && !in_call);
        if ring != self.ringing {
            self.ringing = ring;
            out.push(Action::Ring(ring));
        }
    }

    fn op(&mut self, op: VoiceOp, out: &mut Vec<Action>) {
        match op {
            VoiceOp::CallFriend(friend) => {
                // A pending incoming call requires its original explicit ticket;
                // an outgoing action cannot implicitly pick up a newer invitation.
                if self.incoming.iter().any(|ticket| ticket.peer == friend) {
                    return;
                }
                if self.active.as_ref().is_none_or(|a| a.target != CallTarget::Friend(friend)) {
                    self.start(CallTarget::Friend(friend), out);
                    out.push(Action::Connect);
                }
            }
            VoiceOp::JoinRoom { group, room } => {
                let target = CallTarget::Room { group, room };
                if self.active.as_ref().is_none_or(|a| a.target != target) {
                    self.start(target, out);
                    out.push(Action::Connect);
                }
            }
            VoiceOp::Accept(ticket) => {
                if self.active.is_none() && self.matches_invite(ticket) {
                    self.accept(ticket, out);
                }
            }
            VoiceOp::Decline(ticket) => {
                if self.matches_invite(ticket) {
                    self.incoming.retain(|current| *current != ticket);
                    self.retired_invites.insert((ticket.peer, ticket.voice_chat));
                    out.push(Action::AnswerCall { friend: ticket.peer, voice_chat: ticket.voice_chat, accept: false });
                }
            }
            VoiceOp::Leave => {
                if self.active.is_some() {
                    self.finish(CallEnd::Finished, true, out);
                }
            }
            VoiceOp::SetMuted(true) => {
                let was_authorized = self.microphone_authorized();
                self.reset_microphone();
                if was_authorized {
                    out.push(Action::Transmit(false));
                }
                out.push(Action::Mute(true));
                self.send_status(out);
            }
            // An account-scoped or legacy operation cannot reopen a microphone.
            VoiceOp::SetMuted(false) | VoiceOp::GrantMicrophone { .. } => {}
            VoiceOp::SetDeaf(deaf) => {
                self.deaf = deaf;
                // Local capture is independent. Clear receive marks at the
                // cut rather than letting a queued, pre-deafen mark linger.
                let me = self.me;
                if deaf && let Some(a) = &mut self.active {
                    for p in a.people.values_mut().filter(|p| p.steam_id != me) {
                        p.talking = false;
                    }
                }
                out.push(Action::Deaf(deaf));
                self.send_status(out);
            }
            VoiceOp::SetPersonVolume(who, volume) => {
                self.settings.set_volume(who, volume);
                if self.active.as_ref().and_then(|a| a.roster.ssrc_of(account(who))).is_some() {
                    out.push(Action::RefreshReceive);
                }
                out.push(Action::SaveSettings);
            }
            VoiceOp::SetSettings(mut new) => {
                // Legacy compatibility cannot replace the actor clock or mute.
                new.readback = self.settings.readback.clone();
                new.people_muted = self.settings.people_muted.clone();
                // Only a scoped, single-field edit can change processing. A legacy
                // bulk snapshot must not reset it, even across a concurrent edit.
                new.noise_gate = self.settings.noise_gate;
                new.auto_gain_control = self.settings.auto_gain_control;
                let old = std::mem::replace(&mut self.settings, new);
                if self.active.is_some() {
                    let s = &self.settings;
                    if s.input != old.input {
                        out.push(Action::InputDevice(s.input.clone()));
                    }
                    if s.output != old.output {
                        out.push(Action::OutputDevice(s.output.clone()));
                    }
                    if s.input_volume != old.input_volume {
                        out.push(Action::InputGain(s.input_volume));
                    }
                    if s.output_volume != old.output_volume {
                        out.push(Action::OutputGain(s.output_volume));
                    }
                    if (s.push_to_talk, &s.push_to_talk_key) != (old.push_to_talk, &old.push_to_talk_key) {
                        out.push(Action::PushToTalk(self.push_to_talk()));
                    }
                }
                out.push(Action::SaveSettings);
            }
            VoiceOp::ListDevices | VoiceOp::ChangeSettings { .. } => {}
        }
    }

    /// The configured push-to-talk key, even when it is not usable.
    /// Only an explicit disable is None; the backend rejects invalid keys.
    pub fn push_to_talk(&self) -> Option<String> {
        self.settings
            .push_to_talk
            .then(|| self.settings.push_to_talk_key.clone())
    }

    /// Replace any call with a new one.
    fn start(&mut self, target: CallTarget, out: &mut Vec<Action>) {
        if self.active.is_some() {
            self.finish(CallEnd::Finished, true, out);
        }
        self.generation += 1;
        self.reset_microphone();
        self.active = Some(Active {
            target,
            phase: CallPhase::Connecting,
            voice_chat: None,
            answered: false,
            engine_up: false,
            media_lost: false,
            session: None,
            join_started: false,
            joined: false,
            awaiting: Some(Awaiting::Offer),
            early_responses: BTreeMap::new(),
            extra_refusals: BTreeSet::new(),
            untracked_refusal: false,
            remote_version: None,
            people: BTreeMap::new(),
            departed: BTreeSet::new(),
            roster: Roster::default(),
            streams: BTreeMap::new(),
            next_stream_revision: 0,
            no_mic: None,
            no_speakers: None,
        });
    }

    /// Pick up: Steam hears first, then the audio connection is set up.
    fn accept(&mut self, ticket: VoiceInviteTicket, out: &mut Vec<Action>) {
        let VoiceInviteTicket { peer: friend, voice_chat, .. } = ticket;
        self.incoming.retain(|current| *current != ticket);
        self.start(CallTarget::Friend(friend), out);
        if let Some(a) = &mut self.active {
            a.voice_chat = Some(voice_chat);
            a.answered = true;
            a.awaiting = Some(Awaiting::Answered);
        }
        out.push(Action::AnswerCall { friend, voice_chat, accept: true });
    }

    /// End the call. `tell_steam` is false when it's already over there.
    fn finish(&mut self, why: CallEnd, tell_steam: bool, out: &mut Vec<Action>) {
        let old_call = self.call_scope();
        let Some(a) = self.active.take() else { return };
        self.generation += 1;
        self.reset_microphone();
        out.push(Action::Transmit(false));
        out.push(Action::StopEngine);
        if tell_steam {
            match a.target {
                CallTarget::Friend(_) => {
                    if let Some(original) = old_call.filter(|_| a.voice_chat.is_some() || a.join_started) {
                        out.push(Action::EndCall(original));
                    }
                }
                CallTarget::Room { .. } => {
                    if let Some(scope) = old_call {
                        out.push(Action::RetireRoom(scope));
                    }
                }
            }
        }
        if !tell_steam && matches!(&why, CallEnd::Finished)
            && let Some(scope) = old_call.filter(|call| matches!(call.target, CallTarget::Room { .. }))
        {
            out.push(Action::RoomEndedWithoutReceipt(scope));
        }
        if !tell_steam && matches!(&why, CallEnd::Finished)
            && let Some(original) = old_call.filter(|c| matches!(c.target, CallTarget::Friend(_)))
        {
            out.push(Action::FriendEndedRemotely(original));
        }
        out.push(Action::Ended(why));
    }

    fn fail(&mut self, why: String, out: &mut Vec<Action>) {
        self.finish(CallEnd::Failed(why), true, out);
    }

    /// The runner acquires the current engine's generation under its live
    /// gates. Call identity and the complete effective authenticated roster
    /// (the engine's SSRC-sorted 64-member projection) still have to match
    /// independently; neither a stale positive nor stale empty applies.
    pub(super) fn apply_current_talking(
        &mut self, scope: VoiceCallScope, event: EngineEvent, current: TalkingGeneration,
    ) -> bool {
        let EngineEvent::TalkingScoped { generation, roster, active, me: local } = event else {
            return false;
        };
        if generation != current || self.call_scope() != Some(scope) {
            return false;
        }
        let me = self.me;
        let local_may_talk = current.capture_live && self.microphone_authorized() && !self.muted();
        let receive_audible = !self.deaf;
        let expected: BTreeSet<_> = self.receive_members().into_iter()
            .map(|m| (m.who, m.revision, m.ssrc)).collect();
        let Some(a) = &mut self.active else { return false; };
        if !a.joined || !a.engine_up || a.media_lost || a.phase != CallPhase::InCall {
            return false;
        }
        let roster_set: BTreeSet<_> = roster.iter().copied().collect();
        let active_set: BTreeSet<_> = active.iter().copied().collect();
        if roster_set.len() != roster.len() || roster_set != expected
            || active_set.len() != active.len() || !active_set.is_subset(&roster_set) {
            return false;
        }
        let local_talking = local && local_may_talk && a.no_mic.is_none();
        let ptt_activity = if local_talking && self.settings.push_to_talk && current.key_epoch != 0 {
            let key = voice::ptt::KEYS.iter().copied()
                .find(|key| *key == self.settings.push_to_talk_key.as_str());
            let capture = self.settings.readback.capture
                .filter(|(owner, _)| *owner == scope);
            key.zip(capture).map(|(key, (_, capture_revision))| VoicePttActivity {
                call: scope, capture_revision, key, key_epoch: current.key_epoch,
            })
        } else {
            None
        };
        // The actor mode and engine key generation can change independently.
        // An inconsistent sample cannot relabel PTT speech as open mic.
        let local_talking = local_talking && if self.settings.push_to_talk {
            ptt_activity.is_some()
        } else {
            current.key_epoch == 0
        };
        for p in a.people.values_mut() {
            p.local_ptt_activity = if p.steam_id == me { ptt_activity } else { None };
            p.talking = if p.steam_id == me { local_talking } else {
                receive_audible && a.streams.get(&p.steam_id).is_some_and(|&(ssrc, revision)| {
                    p.stream_revision == revision && active_set.contains(&(p.steam_id, revision, ssrc))
                })
            };
        }
        true
    }

    fn engine(&mut self, e: EngineEvent, out: &mut Vec<Action>) {
        let me = self.me;
        let Some(a) = &mut self.active else { return };
        match e {
            EngineEvent::Connected => {
                a.engine_up = true;
                self.try_join(out);
            }
            EngineEvent::NoMic(why) => {
                // The engine may report the just-revoked grant immediately
                // after MediaLost; do not mislabel it as an unavailable device.
                if !a.media_lost {
                    a.no_mic = Some(why);
                    if let Some(local) = a.people.get_mut(&me) {
                        local.talking = false;
                        local.local_ptt_activity = None;
                    }
                    self.send_status(out);
                }
            }
            EngineEvent::NoSpeakers(why) => a.no_speakers = Some(why),
            EngineEvent::Talking(list) => {
                // Legacy reducer fixtures have no authenticated call context.
                // Production must never attribute an old unbound SSRC sample.
                if self.highest_epoch != 0 || a.media_lost { return; }
                let projection = a.receive_projection(me);
                let talking: Vec<SteamId> = list.iter().filter_map(|s| {
                    if *s == ME { Some(me) } else {
                        projection.iter().find(|member| member.2 == *s).map(|member| member.0)
                    }
                }).collect();
                for p in a.people.values_mut() {
                    p.talking = talking.contains(&p.steam_id);
                }
            }
            EngineEvent::TalkingScoped { .. } => {} // Only apply_current_talking accepts it.
            EngineEvent::MediaLost => {
                if a.media_lost { return; }
                a.media_lost = true;
                a.engine_up = false;
                for p in a.people.values_mut() { p.talking = false; }
                self.reset_microphone();
                out.push(Action::Transmit(false));
                self.send_status(out);
            }
            EngineEvent::MediaBack => {
                if !a.media_lost { return; }
                a.media_lost = false;
                a.engine_up = true;
                if a.joined { out.push(Action::RefreshReceive); }
                // Same transport may listen again, but needs a fresh grant to send.
                self.try_join(out);
                self.send_status(out);
            }
            EngineEvent::InputDeviceApplied { .. } | EngineEvent::OutputDeviceApplied { .. }
            | EngineEvent::InputCaptureOpened(_) | EngineEvent::InputCaptureClosed(_)
            | EngineEvent::InputCaptureFault { .. } => {}
            EngineEvent::Failed(why) => self.fail(why, out),
        }
    }

    /// Join once the audio connection works on both sides.
    fn try_join(&mut self, out: &mut Vec<Action>) {
        let Some(a) = &mut self.active else { return };
        let (true, Some(session), false) = (a.engine_up, a.session, a.join_started) else { return };
        a.join_started = true;
        match a.target {
            CallTarget::Room { group, room } => {
                a.awaiting = Some(Awaiting::Joined);
                out.push(Action::JoinRoom { group, room });
            }
            CallTarget::Friend(friend) => {
                if a.answered {
                    if let Some(voice_chat) = a.voice_chat {
                        a.awaiting = Some(Awaiting::Reported);
                        out.push(Action::Report { voice_chat, session });
                    }
                } else {
                    a.awaiting = Some(Awaiting::Requested);
                    a.phase = CallPhase::Ringing;
                    out.push(Action::RequestCall(friend));
                    out.push(Action::RingTimer);
                }
            }
        }
    }

    fn reply(&mut self, r: Reply, out: &mut Vec<Action>) {
        let expected = match &r {
            Reply::Offer(_) => Awaiting::Offer,
            Reply::Answered(_) => Awaiting::Answered,
            Reply::Joined(_) => Awaiting::Joined,
            Reply::Requested(_) => Awaiting::Requested,
            Reply::Reported(_) => Awaiting::Reported,
        };
        let Some(a) = &mut self.active else { return };
        if a.awaiting != Some(expected) {
            return;
        }
        a.awaiting = None;
        match r {
            Reply::Offer(Ok(answer)) => out.push(Action::StartEngine { answer }),
            Reply::Answered(Ok(())) => {
                a.awaiting = Some(Awaiting::Offer);
                out.push(Action::Connect);
            }
            Reply::Joined(Ok(0)) | Reply::Requested(Ok(0)) => {
                self.fail("Steam did not confirm the voice chat identity".into(), out);
            }
            Reply::Joined(Ok(voice_chat)) => {
                let Some(a) = &mut self.active else { return };
                a.voice_chat = Some(voice_chat);
                if let Some(session) = a.session {
                    a.awaiting = Some(Awaiting::Reported);
                    out.push(Action::Report { voice_chat, session });
                }
            }
            Reply::Requested(Ok(voice_chat)) => {
                a.voice_chat = Some(voice_chat);
                let accepted = if a.extra_refusals.contains(&voice_chat) { Some(false) }
                    else { a.early_responses.get(&voice_chat).copied() };
                let ambiguous = accepted.is_none() && a.untracked_refusal;
                a.early_responses.clear();
                a.extra_refusals.clear();
                a.untracked_refusal = false;
                if ambiguous {
                    self.fail("Could not verify the voice call response; please call again".into(), out);
                } else if let (CallTarget::Friend(from), Some(accepted)) = (a.target, accepted) {
                    self.notice(Notice::CallResponse { voice_chat, from, accepted }, out);
                }
            }
            Reply::Reported(Ok(())) => {
                let me = self.me;
                let Some(a) = &mut self.active else { return };
                a.phase = CallPhase::InCall;
                a.joined = true;
                a.people.entry(me).or_insert(Participant { steam_id: me, ..Default::default() });
                if !a.streams.is_empty() {
                    out.push(Action::RefreshReceive);
                }
                let transmit = !self.muted();
                if transmit {
                    out.push(Action::Mute(false));
                }
                out.push(Action::Transmit(transmit));
                self.send_status(out);
            }
            Reply::Offer(Err(e)) | Reply::Answered(Err(e)) | Reply::Joined(Err(e)) | Reply::Requested(Err(e)) | Reply::Reported(Err(e)) => self.fail(e, out),
        }
    }

    fn send_status(&self, out: &mut Vec<Action>) {
        if let Some(a) = &self.active
            && a.joined
            && let Some(voice_chat) = a.voice_chat
        {
            out.push(Action::SendStatus { voice_chat, muted: self.muted(), deaf: self.deaf, no_mic: a.no_mic.is_some() || !self.microphone_authorized() });
        }
    }

    /// Is this about the call we're in?
    fn is_ours(&self, voice_chat: u64) -> bool {
        voice_chat != 0 && self.active.as_ref().is_some_and(|a| a.voice_chat == Some(voice_chat))
    }

    fn notice(&mut self, n: Notice, out: &mut Vec<Action>) {
        match n {
            Notice::SessionConnected(session) => {
                if let Some(a) = &mut self.active
                    && a.session.is_none()
                {
                    a.session = Some(session);
                    self.try_join(out);
                }
            }
            Notice::Remote { kind, version, streams } => {
                let Some(a) = &mut self.active else { return };
                if a.remote_version.is_some_and(|old| version < old) {
                    return;
                }
                if a.remote_version == Some(version) {
                    // A retransmitted offer can still need its acknowledgement,
                    // but must not replay a roster update.
                    if kind == "offer"
                        && let Some(session) = a.session
                    {
                        out.push(Action::Acknowledge { version, session });
                    }
                    return;
                }
                a.remote_version = Some(version);
                let previous = a.receive_projection(self.me);
                let mut by_ssrc = BTreeMap::<u32, u32>::new();
                let mut conflicting = std::collections::BTreeSet::new();
                for (ssrc, account) in streams {
                    if ssrc == 0 || account == 0 { continue; }
                    // Preserve the room protocol's existing removal of its
                    // local echo. In a Friend transport even an out-of-scope
                    // member (including a local echo) must participate in
                    // collision detection before we restrict remote audio.
                    if person(account) == self.me && matches!(a.target, CallTarget::Room { .. }) { continue; }
                    if by_ssrc.insert(ssrc, account).is_some_and(|old| old != account) {
                        conflicting.insert(ssrc);
                    }
                }
                let mut counts = BTreeMap::<u32, usize>::new();
                for (&ssrc, &acct) in &by_ssrc {
                    if !conflicting.contains(&ssrc) { *counts.entry(acct).or_default() += 1; }
                }
                let pairs: Vec<_> = by_ssrc.into_iter().filter(|(ssrc, acct)|
                    !conflicting.contains(ssrc) && counts.get(acct) == Some(&1)
                    && person(*acct) != self.me && a.allows_member(self.me, person(*acct))).collect();
                let mut next_streams = BTreeMap::new();
                for p in a.people.values_mut() { p.stream_revision = 0; }
                for &(ssrc, acct) in &pairs {
                    let who = person(acct);
                    let bound = if let Some(&(old_ssrc, revision)) = a.streams.get(&who)
                        && old_ssrc == ssrc { revision } else {
                        let Some(next) = a.next_stream_revision.checked_add(1) else { continue };
                        a.next_stream_revision = next;
                        next
                    };
                    next_streams.insert(who, (ssrc, bound));
                    // This is a new version from the pinned transport, with
                    // one unambiguous stream. Only it can clear a leave fence.
                    a.departed.remove(&who);
                    a.people.entry(who).or_insert(Participant { steam_id: who, ..Default::default() })
                        .stream_revision = bound;
                }
                a.streams = next_streams;
                let routed: Vec<_> = pairs.into_iter().filter(|(ssrc, acct)|
                    a.streams.get(&person(*acct)).is_some_and(|(active, _)| active == ssrc)).collect();
                a.roster.set(routed);
                // Binding/revision changes AND effective receive displacement
                // retire old lights immediately, independently of the next
                // mixer callback. Membership outside the cap remains visible.
                a.retire_changed_talking(self.me, &previous);
                out.push(Action::RefreshReceive);
                if kind == "offer"
                    && let Some(session) = a.session
                {
                    out.push(Action::Acknowledge { version, session });
                }
            }
            Notice::CallRequested { voice_chat, from } => {
                // Authenticate the slot before issuing a new, nonreusable ticket.
                // Unbound reducer display remains compatible, but no public
                // actionable tickets are projected without a session.
                if from == 0 || from == self.me || voice_chat == 0
                    || self.session.is_some() && self.active.is_some()
                    || self.retired_invites.contains(&(from, voice_chat))
                    || self.incoming.iter().any(|ticket| ticket.peer == from || ticket.voice_chat == voice_chat)
                { return; }
                let Some(generation) = self.next_invite_generation.checked_add(1) else { return; };
                self.next_invite_generation = generation;
                let session = self.session.unwrap_or(VoiceSessionScope { account: self.me, epoch: 0 });
                self.incoming.push(VoiceInviteTicket { session, peer: from, voice_chat, generation });
            }
            Notice::CallResponse { voice_chat, from, accepted } => {
                let Some(a) = &mut self.active else { return };
                if voice_chat == 0 || a.target != CallTarget::Friend(from) {
                    return;
                }
                // The same outgoing invitation can still be refused while
                // the accepted response is waiting for its Report receipt.
                // Do not apply a response to an incoming or established call,
                // or to another chat while the current handshake settles.
                if !accepted && !a.answered && a.phase == CallPhase::Connecting
                    && a.awaiting == Some(Awaiting::Reported) && a.voice_chat == Some(voice_chat)
                {
                    self.finish(CallEnd::Declined, true, out);
                    return;
                }
                if a.phase != CallPhase::Ringing { return; }
                if a.voice_chat != Some(voice_chat) {
                    if a.awaiting == Some(Awaiting::Requested) {
                        if let Some(previous) = a.early_responses.get_mut(&voice_chat) {
                            // This chat is not assigned yet. Conflicting early
                            // replies for it must fail closed; a late/replayed
                            // accept cannot revive an observed refusal.
                            *previous &= accepted;
                        } else if a.early_responses.len() < EARLY_RESPONSE_LIMIT {
                            a.early_responses.insert(voice_chat, accepted);
                        } else if !accepted && !a.extra_refusals.contains(&voice_chat) {
                            if a.extra_refusals.len() < EARLY_RESPONSE_LIMIT {
                                a.extra_refusals.insert(voice_chat);
                            } else {
                                a.untracked_refusal = true;
                            }
                        }
                    }
                    return;
                }
                if accepted {
                    a.phase = CallPhase::Connecting;
                    if let Some(session) = a.session {
                        a.awaiting = Some(Awaiting::Reported);
                        out.push(Action::Report { voice_chat, session });
                    }
                } else {
                    self.finish(CallEnd::Declined, true, out);
                }
            }
            Notice::UserJoined { voice_chat, user } => {
                if self.is_ours(voice_chat)
                    && let Some(a) = &mut self.active
                    && a.allows_member(self.me, user)
                    && !a.departed.contains(&user)
                {
                    a.people.entry(user).or_insert(Participant { steam_id: user, ..Default::default() });
                }
            }
            Notice::UserLeft { voice_chat, user } => {
                if self.is_ours(voice_chat)
                    && user != self.me
                    && let Some(a) = &mut self.active
                    && a.allows_member(self.me, user)
                {
                    let previous = a.receive_projection(self.me);
                    // Retire even when Leave precedes the first Join/status
                    // or when the member did not have a stream yet.
                    a.departed.insert(user);
                    a.people.remove(&user);
                    if let Some((ssrc, _)) = a.streams.remove(&user) {
                        let remaining: Vec<_> = a.roster.ssrcs().into_iter().filter(|id| *id != ssrc)
                            .filter_map(|id| a.roster.account(id).map(|acct| (id, acct))).collect();
                        a.roster.set(remaining);
                        a.retire_changed_talking(self.me, &previous);
                        out.push(Action::RefreshReceive);
                    }
                }
            }
            Notice::Status { voice_chat, user, muted, deaf, no_mic } => {
                // Non-voice fields alone neither admit a member nor establish
                // a current mute state after a media interruption.
                if muted.is_none() && deaf.is_none() && no_mic.is_none() { return; }
                if self.is_ours(voice_chat)
                    && let Some(a) = &mut self.active
                    && a.allows_member(self.me, user)
                    && !a.departed.contains(&user)
                {
                    let p = a.people.entry(user).or_insert(Participant { steam_id: user, ..Default::default() });
                    let previous_mic = (p.muted, p.no_mic);
                    if let Some(value) = muted { p.muted = value; }
                    if let Some(value) = deaf { p.deaf = value; }
                    if let Some(value) = no_mic { p.no_mic = value; }
                    // A status change is not a speech sample. In particular an
                    // unmute cannot uncover a cached pre-mute speaking light.
                    if user != self.me && previous_mic != (p.muted, p.no_mic) {
                        p.talking = false;
                    }
                }
            }
            Notice::Ended { voice_chat } => {
                self.incoming.retain(|ticket| ticket.voice_chat != voice_chat);
                if self.is_ours(voice_chat) {
                    self.finish(CallEnd::Finished, false, out);
                }
            }
            Notice::Rejoin { group, room } => {
                let target = CallTarget::Room { group, room };
                if self.active.as_ref().is_some_and(|a| a.target == target && a.joined) {
                    // Steam moved the channel to a new voice session. This is
                    // a new call generation; it must not inherit mic consent.
                    self.active = None;
                    out.push(Action::Transmit(false));
                    out.push(Action::StopEngine);
                    self.start(target, out);
                    out.push(Action::Connect);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME_ID: SteamId = account_to_steam_id(1);
    const FRIEND: SteamId = account_to_steam_id(2);
    const OTHER: SteamId = account_to_steam_id(3);
    const SESSION: Session = Session { ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4 };
    const ROOM: CallTarget = CallTarget::Room { group: 10, room: 20 };

    fn machine() -> Machine {
        Machine::new(ME_ID, VoiceSettings::default())
    }

    fn op(m: &mut Machine, o: VoiceOp) -> Vec<Action> {
        match m.session_scope() {
            Some(scope) => m.handle_session(scope, Input::Op(o)),
            None => m.handle(Input::Op(o)),
        }
    }

    fn notice(m: &mut Machine, n: Notice) -> Vec<Action> {
        match m.session_scope() {
            Some(_) if matches!(n, Notice::SessionConnected(_) | Notice::Remote { .. }) =>
                m.handle_call(m.call_scope().unwrap(), Input::Notice(n)),
            Some(scope) => m.handle_session(scope, Input::Notice(n)),
            None => m.handle(Input::Notice(n)),
        }
    }

    fn reply(m: &mut Machine, r: Reply) -> Vec<Action> {
        match m.call_scope() {
            Some(scope) => m.handle_call(scope, Input::Reply(r)),
            None => m.handle(Input::Reply(r)),
        }
    }

    fn scoped_machine() -> Machine {
        let mut m = machine();
        m.bind_session(VoiceSessionScope { account: ME_ID, epoch: 1 });
        m
    }

    /// Answer and audio up, both sides.
    fn link_up(m: &mut Machine) -> Vec<Action> {
        let a = reply(m, Reply::Offer(Ok("answer".into())));
        assert_eq!(a, [Action::StartEngine { answer: "answer".into() }]);
        let actions = match m.call_scope() {
            Some(scope) => m.handle_call(scope, Input::Engine(EngineEvent::Connected)),
            None => m.handle(Input::Engine(EngineEvent::Connected)),
        };
        assert!(actions.is_empty(), "waits for Steam to confirm too");
        notice(m, Notice::SessionConnected(SESSION))
    }

    fn in_room(m: &mut Machine) {
        assert_eq!(op(m, VoiceOp::JoinRoom { group: 10, room: 20 }), [Action::Connect]);
        assert_eq!(link_up(m), [Action::JoinRoom { group: 10, room: 20 }]);
        assert_eq!(reply(m, Reply::Joined(Ok(77))), [Action::Report { voice_chat: 77, session: SESSION }]);
        reply(m, Reply::Reported(Ok(())));
    }

    fn phase(m: &Machine) -> Option<CallPhase> {
        m.state().call.map(|c| c.phase)
    }

    #[test]
    fn ui_w17_route_confirmation_is_current_call_only_and_never_regrants_mic() {
        let mut m = machine();
        let session = VoiceSessionScope { account: ME_ID, epoch: 1 };
        m.bind_session(session);
        m.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 10, room: 20 }));
        let call = m.call_scope().unwrap();
        m.handle_call(call, Input::Reply(Reply::Offer(Ok("fake answer".into()))));
        m.handle_call(call, Input::Engine(EngineEvent::Connected));
        m.handle_call(call, Input::Notice(Notice::SessionConnected(SESSION)));
        m.handle_call(call, Input::Reply(Reply::Joined(Ok(77))));
        m.handle_call(call, Input::Reply(Reply::Reported(Ok(()))));
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        let later = VoiceCallScope { generation: call.generation + 1, ..call };
        m.handle_call(call, Input::Engine(EngineEvent::NoSpeakers("fake graph unavailable".into())));
        assert!(!m.confirmed_device(later, false));
        assert!(m.state().call.unwrap().speaker_problem.is_some());
        assert!(m.confirmed_device(call, false));
        assert!(m.state().call.unwrap().speaker_problem.is_none());

        m.handle_call(call, Input::Engine(EngineEvent::NoMic("input not yet opened".into())));
        m.grant_microphone(call);
        assert!(m.microphone_authorized());
        assert!(!m.confirmed_device(call, true));
        assert!(m.state().call.unwrap().mic_problem.is_some());
        assert!(m.confirmed_input_capture(later).is_none());
        assert!(m.confirmed_input_capture(call).is_some());
        assert!(m.state().call.unwrap().mic_problem.is_none());
        assert!(m.handle_session(session, Input::Op(VoiceOp::SetMuted(true))).contains(&Action::Transmit(false)));
        assert!(!m.microphone_authorized());
        assert!(!m.confirmed_device(call, true));
        assert!(m.confirmed_input_capture(call).is_none());
        assert!(!m.microphone_authorized());
        m.handle_call(call, Input::Engine(EngineEvent::MediaLost));
        assert!(!m.confirmed_device(call, true));
        assert!(m.confirmed_input_capture(call).is_none());
        m.handle_call(call, Input::Engine(EngineEvent::MediaBack));
        assert!(!m.microphone_authorized());
    }

    #[test]
    fn joining_a_channel_goes_step_by_step() {
        let mut m = machine();
        assert_eq!(op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 }), [Action::Connect]);
        assert_eq!(phase(&m), Some(CallPhase::Connecting));
        assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
        assert_eq!(reply(&mut m, Reply::Joined(Ok(77))), [Action::Report { voice_chat: 77, session: SESSION }]);
        let a = reply(&mut m, Reply::Reported(Ok(())));
        assert_eq!(a, [Action::Transmit(false), Action::SendStatus { voice_chat: 77, muted: true, deaf: false, no_mic: true }]);
        let c = m.state().call.unwrap();
        assert_eq!((c.phase, c.target), (CallPhase::InCall, ROOM));
        assert_eq!(c.people.len(), 1, "you're in it");
    }

    #[test]
    fn the_order_steam_confirms_in_doesnt_matter() {
        let mut m = machine();
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        reply(&mut m, Reply::Offer(Ok("answer".into())));
        assert!(notice(&mut m, Notice::SessionConnected(SESSION)).is_empty());
        assert_eq!(m.handle(Input::Engine(EngineEvent::Connected)), [Action::JoinRoom { group: 10, room: 20 }]);
    }

    #[test]
    fn calling_a_friend_rings_until_they_pick_up() {
        let mut m = machine();
        assert_eq!(op(&mut m, VoiceOp::CallFriend(FRIEND)), [Action::Connect]);
        let a = link_up(&mut m);
        assert_eq!(a, [Action::RequestCall(FRIEND), Action::RingTimer, Action::Ring(true)]);
        assert_eq!(phase(&m), Some(CallPhase::Ringing));
        assert!(reply(&mut m, Reply::Requested(Ok(55))).is_empty());
        // No microphone goes out while it rings.
        let a = notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true });
        assert_eq!(a, [Action::Report { voice_chat: 55, session: SESSION }, Action::Ring(false)]);
        let a = reply(&mut m, Reply::Reported(Ok(())));
        assert!(a.contains(&Action::Transmit(false)), "no microphone without an explicit grant");
        assert_eq!(phase(&m), Some(CallPhase::InCall));
    }

    #[test]
    fn w26_friend_retire_stops_local_audio_before_peer_cleanup_without_mic_regrant() {
        let mut m = scoped_machine();
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        let first = m.call_scope().unwrap();
        assert!(link_up(&mut m).contains(&Action::RequestCall(FRIEND)));
        reply(&mut m, Reply::Requested(Ok(55)));
        notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true });
        reply(&mut m, Reply::Reported(Ok(())));
        assert!(m.grant_microphone(first).contains(&Action::Transmit(true)));
        let actions = op(&mut m, VoiceOp::Leave);
        assert_eq!(&actions[..3], &[Action::Transmit(false), Action::StopEngine, Action::EndCall(first)]);
        assert!(!m.microphone_authorized());
        assert!(m.call_scope().is_none());
        op(&mut m, VoiceOp::CallFriend(OTHER));
        let replacement = m.call_scope().unwrap();
        assert_ne!(first, replacement);
        assert!(m.handle_call(first, Input::Reply(Reply::Requested(Ok(55)))).is_empty());
        assert_eq!(m.call_scope(), Some(replacement));
        assert!(!m.microphone_authorized());
        assert!(m.grant_microphone(first).is_empty());
    }

    #[test]
    fn a_declined_call_ends() {
        let mut m = scoped_machine();
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        let original = m.call_scope().unwrap();
        link_up(&mut m);
        reply(&mut m, Reply::Requested(Ok(55)));
        let a = notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: false });
        assert!(a.contains(&Action::EndCall(original)));
        assert!(a.contains(&Action::StopEngine));
        assert!(a.contains(&Action::Ended(CallEnd::Declined)));
        assert!(a.contains(&Action::Ring(false)));
        assert!(m.state().call.is_none());
    }

    #[test]
    fn nobody_picks_up() {
        let mut m = scoped_machine();
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        let original = m.call_scope().unwrap();
        link_up(&mut m);
        reply(&mut m, Reply::Requested(Ok(55)));
        let a = m.handle_call(original, Input::RingTimeout);
        assert!(a.contains(&Action::Ended(CallEnd::NoAnswer)));
        assert!(a.contains(&Action::EndCall(original)));
    }

    #[test]
    fn a_ring_timeout_doesnt_end_a_call_in_progress() {
        let mut m = machine();
        in_room(&mut m);
        assert!(m.handle(Input::RingTimeout).is_empty());
        assert_eq!(phase(&m), Some(CallPhase::InCall));
    }

    #[test]
    fn someone_elses_answer_is_ignored() {
        let mut m = machine();
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        link_up(&mut m);
        reply(&mut m, Reply::Requested(Ok(55)));
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: OTHER, accepted: true }).is_empty());
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 66, from: FRIEND, accepted: true }).is_empty());
        assert_eq!(phase(&m), Some(CallPhase::Ringing));
    }

    #[test]
    fn picking_up_tells_steam_first() {
        let mut m = scoped_machine();
        let a = notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        assert_eq!(a, [Action::Ring(true)]);
        assert_eq!(m.state().incoming, [FRIEND]);
        let ticket = m.invitation(FRIEND).unwrap();
        let a = op(&mut m, VoiceOp::Accept(ticket));
        assert_eq!(a, [Action::AnswerCall { friend: FRIEND, voice_chat: 55, accept: true }, Action::Ring(false)]);
        assert!(op(&mut m, VoiceOp::Accept(ticket)).is_empty());
        assert!(!m.microphone_authorized());
        assert!(m.state().incoming.is_empty());
        assert_eq!(reply(&mut m, Reply::Answered(Ok(()))), [Action::Connect]);
        assert_eq!(link_up(&mut m), [Action::Report { voice_chat: 55, session: SESSION }], "no ringing step");
        reply(&mut m, Reply::Reported(Ok(())));
        assert_eq!(phase(&m), Some(CallPhase::InCall));
    }

    #[test]
    fn declining_only_answers_steam() {
        let mut m = scoped_machine();
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        let ticket = m.invitation(FRIEND).unwrap();
        let a = op(&mut m, VoiceOp::Decline(ticket));
        assert!(op(&mut m, VoiceOp::Decline(ticket)).is_empty());
        assert_eq!(a, [Action::AnswerCall { friend: FRIEND, voice_chat: 55, accept: false }, Action::Ring(false)]);
        assert!(m.state().call.is_none() && m.state().incoming.is_empty());
    }

    #[test]
    fn w37_declined_invite_stays_quiet_without_blocking_a_new_invite() {
        let mut m = scoped_machine();
        let request = Notice::CallRequested { voice_chat: 55, from: FRIEND };
        assert_eq!(notice(&mut m, request.clone()), [Action::Ring(true)]);
        let declined = m.invitation(FRIEND).unwrap();
        assert_eq!(op(&mut m, VoiceOp::Decline(declined)), [
            Action::AnswerCall { friend: FRIEND, voice_chat: 55, accept: false },
            Action::Ring(false),
        ]);

        assert!(notice(&mut m, request.clone()).is_empty());
        assert!(notice(&mut m, Notice::Ended { voice_chat: 55 }).is_empty());
        assert!(notice(&mut m, request.clone()).is_empty());
        assert!(m.state().incoming.is_empty());

        assert_eq!(notice(&mut m, Notice::CallRequested { voice_chat: 56, from: FRIEND }), [
            Action::Ring(true),
        ]);
        let fresh = m.invitation(FRIEND).unwrap();
        assert_eq!(fresh.voice_chat, 56);
        assert!(op(&mut m, VoiceOp::Accept(declined)).is_empty());
        assert_eq!(m.invitation(FRIEND), Some(fresh));

        let new_session = VoiceSessionScope { epoch: declined.session.epoch + 1, ..declined.session };
        assert_eq!(m.bind_session(new_session), [Action::Ring(false)]);
        assert!(m.handle_session(declined.session, Input::Notice(request.clone())).is_empty());
        assert_eq!(notice(&mut m, request), [Action::Ring(true)]);
        assert_eq!(m.invitation(FRIEND).unwrap().session, new_session);
    }

    #[test]
    fn w37_cancel_and_accept_cannot_answer_or_revive_the_wrong_invite() {
        for accepted_first in [false, true] {
            let mut m = scoped_machine();
            notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
            let stale = m.invitation(FRIEND).unwrap();
            let old_call = if accepted_first {
                assert_eq!(op(&mut m, VoiceOp::Accept(stale)), [
                    Action::AnswerCall { friend: FRIEND, voice_chat: 55, accept: true },
                    Action::Ring(false),
                ]);
                Some(m.call_scope().unwrap())
            } else {
                None
            };
            let cancelled = notice(&mut m, Notice::Ended { voice_chat: 55 });
            if let Some(call) = old_call {
                assert_eq!(cancelled, [
                    Action::Transmit(false), Action::StopEngine,
                    Action::FriendEndedRemotely(call), Action::Ended(CallEnd::Finished),
                ]);
            } else {
                assert_eq!(cancelled, [Action::Ring(false)]);
            }
            assert!(m.call_scope().is_none());

            notice(&mut m, Notice::CallRequested { voice_chat: 99, from: OTHER });
            notice(&mut m, Notice::CallRequested { voice_chat: 56, from: FRIEND });
            let other = m.invitation(OTHER).unwrap();
            let fresh = m.invitation(FRIEND).unwrap();
            assert!(op(&mut m, VoiceOp::Accept(stale)).is_empty());
            assert!(op(&mut m, VoiceOp::Decline(stale)).is_empty());
            assert_eq!(m.invitation(OTHER), Some(other));
            assert_eq!(m.invitation(FRIEND), Some(fresh));
            assert_eq!(op(&mut m, VoiceOp::Accept(fresh)), [
                Action::AnswerCall { friend: FRIEND, voice_chat: 56, accept: true },
            ]);

            let current = m.call_scope().unwrap();
            if let Some(call) = old_call {
                assert!(m.handle_call(call, Input::Reply(Reply::Answered(Ok(())))).is_empty());
            }
            assert!(notice(&mut m, Notice::Ended { voice_chat: 55 }).is_empty());
            assert_eq!(m.call_scope(), Some(current));
            assert_eq!(m.invitation(OTHER), Some(other));
            assert!(!m.microphone_authorized());
            assert_eq!(reply(&mut m, Reply::Answered(Ok(()))), [Action::Connect]);
        }
    }

    #[test]
    fn m43h_friend_reconnect_ignores_old_answer_failure_and_same_chat_cancel() {
        let mut m = scoped_machine();
        let old_session = m.session_scope().unwrap();
        notice(&mut m, Notice::CallRequested { voice_chat: 54, from: FRIEND });
        let declined = m.invitation(FRIEND).unwrap();
        assert_eq!(op(&mut m, VoiceOp::Decline(declined)), [
            Action::AnswerCall { friend: FRIEND, voice_chat: 54, accept: false },
            Action::Ring(false),
        ]);
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        let cancelled = m.invitation(FRIEND).unwrap();
        assert!(op(&mut m, VoiceOp::Decline(declined)).is_empty());
        assert_eq!(m.invitation(FRIEND), Some(cancelled));
        assert_eq!(op(&mut m, VoiceOp::Accept(cancelled)), [
            Action::AnswerCall { friend: FRIEND, voice_chat: 55, accept: true },
            Action::Ring(false),
        ]);
        let old_call = m.call_scope().unwrap();
        assert_eq!(notice(&mut m, Notice::Ended { voice_chat: 55 }), [
            Action::Transmit(false), Action::StopEngine,
            Action::FriendEndedRemotely(old_call), Action::Ended(CallEnd::Finished),
        ]);
        assert!(m.revoke_session(old_session).is_empty());
        let session = VoiceSessionScope { epoch: old_session.epoch + 1, ..old_session };
        assert!(m.bind_session(session).is_empty());

        // A new authenticated connection can present the same peer and wire
        // chat ID. The old cancel and ticket must not acquire its identity.
        let request = Input::Notice(Notice::CallRequested { voice_chat: 55, from: FRIEND });
        assert!(m.handle_session(old_session, request.clone()).is_empty());
        assert_eq!(m.handle_session(session, request), [Action::Ring(true)]);
        let fresh = m.invitation(FRIEND).unwrap();
        assert_ne!(fresh, cancelled);
        assert!(op(&mut m, VoiceOp::Accept(cancelled)).is_empty());
        assert!(op(&mut m, VoiceOp::Decline(cancelled)).is_empty());
        assert!(m.handle_session(old_session, Input::Notice(Notice::Ended { voice_chat: 55 })).is_empty());
        assert_eq!(m.invitation(FRIEND), Some(fresh));
        assert!(m.call_scope().is_none());

        assert_eq!(op(&mut m, VoiceOp::Accept(fresh)), [
            Action::AnswerCall { friend: FRIEND, voice_chat: 55, accept: true },
            Action::Ring(false),
        ]);
        let current = m.call_scope().unwrap();
        let failure = Input::Reply(Reply::Answered(Err("synthetic answer failure".into())));
        // Both were incoming Answer RPCs; only the exact live scope may fail.
        assert!(m.handle_call(old_call, failure.clone()).is_empty());
        assert!(m.handle_session(old_session, Input::Notice(Notice::Ended { voice_chat: 55 })).is_empty());
        assert!(notice(&mut m, Notice::Ended { voice_chat: 54 }).is_empty());
        assert_eq!(m.call_scope(), Some(current));
        assert!(m.muted() && !m.microphone_authorized());
        assert_eq!(m.handle_call(current, failure), [
            Action::Transmit(false), Action::StopEngine, Action::EndCall(current),
            Action::Ended(CallEnd::Failed("synthetic answer failure".into())),
        ]);

        assert_eq!(notice(&mut m, Notice::CallRequested { voice_chat: 56, from: FRIEND }), [
            Action::Ring(true),
        ]);
        let retry = m.invitation(FRIEND).unwrap();
        assert!(op(&mut m, VoiceOp::Accept(fresh)).is_empty());
        assert_eq!(op(&mut m, VoiceOp::Accept(retry)), [
            Action::AnswerCall { friend: FRIEND, voice_chat: 56, accept: true },
            Action::Ring(false),
        ]);
        assert_eq!(reply(&mut m, Reply::Answered(Ok(()))), [Action::Connect]);
        assert_eq!(link_up(&mut m), [Action::Report { voice_chat: 56, session: SESSION }]);
        assert_eq!(reply(&mut m, Reply::Reported(Ok(()))), [
            Action::Transmit(false),
            Action::SendStatus { voice_chat: 56, muted: true, deaf: false, no_mic: true },
        ]);
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        assert!(!m.microphone_authorized());
    }


    #[test]
    fn a_caller_who_gives_up_stops_the_ringing() {
        let mut m = machine();
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        assert_eq!(notice(&mut m, Notice::Ended { voice_chat: 55 }), [Action::Ring(false)]);
        assert!(m.state().incoming.is_empty());
    }

    #[test]
    fn outgoing_action_cannot_pick_up_an_incoming_call() {
        let mut m = scoped_machine();
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        let ticket = m.invitation(FRIEND).unwrap();
        assert!(op(&mut m, VoiceOp::CallFriend(FRIEND)).is_empty());
        assert_eq!(m.invitation(FRIEND), Some(ticket));
    }

    #[test]
    fn simultaneous_ring_does_not_implicitly_answer() {
        let mut m = scoped_machine();
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        link_up(&mut m);
        let a = notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        assert!(a.is_empty());
        assert!(m.invitation(FRIEND).is_none());
    }

    #[test]
    fn a_call_while_youre_talking_doesnt_ring_or_interrupt() {
        let mut m = machine();
        in_room(&mut m);
        assert!(notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND }).is_empty());
        assert_eq!(m.state().incoming, [FRIEND]);
        assert_eq!(phase(&m), Some(CallPhase::InCall));
    }

    #[test]
    fn m28k_local_invite_retirement_is_not_a_room_end_or_microphone_regrant() {
        let mut m = scoped_machine();
        let session = m.session_scope().unwrap();
        // Even an overlapping chat ID in this pure reducer fixture cannot
        // turn a local ticket's expiry into a server Ended for the live room.
        notice(&mut m, Notice::CallRequested { voice_chat: 77, from: FRIEND });
        let expired = m.invitation(FRIEND).unwrap();
        in_room(&mut m);
        let room = m.call_scope().unwrap();
        assert!(m.retire_invite(session, expired).is_empty());
        assert!(m.invitation(FRIEND).is_none());
        assert_eq!(m.call_scope(), Some(room));
        assert!(m.muted() && !m.microphone_authorized());

        let actions = notice(&mut m, Notice::Rejoin { group: 10, room: 20 });
        assert!(actions.contains(&Action::Transmit(false)));
        let retry = m.call_scope().unwrap();
        assert_ne!(room, retry);
        assert!(m.retire_invite(session, expired).is_empty());
        assert!(m.handle_call(room, Input::Reply(Reply::Joined(Ok(77)))).is_empty());
        assert!(m.handle_call(room, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert_eq!(m.call_scope(), Some(retry));
        assert!(m.muted() && !m.microphone_authorized());
        assert!(reply(&mut m, Reply::Offer(Err("synthetic refused".into())))
            .iter().any(|action| matches!(action, Action::Ended(CallEnd::Failed(_)))));
        assert!(m.call_scope().is_none());

        // The retired exact invitation cannot reappear after a failed room
        // connection. A distinct chat from the same peer remains eligible.
        assert!(notice(&mut m, Notice::CallRequested { voice_chat: 77, from: FRIEND }).is_empty());
        assert_eq!(notice(&mut m, Notice::CallRequested { voice_chat: 78, from: FRIEND }), [Action::Ring(true)]);
        let new = m.invitation(FRIEND).unwrap();
        assert_eq!(m.revoke_session(session), [Action::Ring(false)]);
        let recovered = VoiceSessionScope { epoch: session.epoch + 1, ..session };
        m.bind_session(recovered);
        assert!(m.handle_session(session, Input::Op(VoiceOp::Accept(new))).is_empty());
        assert!(m.handle_session(session, Input::Notice(Notice::CallRequested { voice_chat: 78, from: FRIEND })).is_empty());
        assert!(m.state().incoming_tickets.is_empty());
        assert!(m.call_scope().is_none() && m.muted() && !m.microphone_authorized());
    }

    #[test]
    fn pending_accept_does_not_replace_an_active_room() {
        let mut m = scoped_machine();
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        let ticket = m.invitation(FRIEND).unwrap();
        in_room(&mut m);
        assert!(op(&mut m, VoiceOp::Accept(ticket)).is_empty());
        assert_eq!(m.state().call.unwrap().target, ROOM);
        assert!(!m.microphone_authorized());
    }

    #[test]
    fn ui_w18_old_invite_does_not_answer_decline_or_erase_replacement() {
        let mut m = scoped_machine();
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        notice(&mut m, Notice::CallRequested { voice_chat: 99, from: OTHER });
        let old = m.invitation(FRIEND).unwrap();
        let other = m.invitation(OTHER).unwrap();
        notice(&mut m, Notice::Ended { voice_chat: 55 });
        // Even a reused wire ID in this scoped reducer has a fresh generation.
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        let fresh = m.invitation(FRIEND).unwrap();
        assert_ne!(old, fresh);
        for action in [VoiceOp::Accept(old), VoiceOp::Decline(old)] {
            assert!(op(&mut m, action).is_empty());
            assert_eq!(m.invitation(FRIEND), Some(fresh));
            assert_eq!(m.invitation(OTHER), Some(other));
            assert!(m.state().call.is_none());
            assert!(!m.microphone_authorized());
        }
        assert!(op(&mut m, VoiceOp::Accept(fresh)).contains(&Action::AnswerCall {
            friend: FRIEND, voice_chat: 55, accept: true,
        }));
        assert!(op(&mut m, VoiceOp::Accept(fresh)).is_empty());
        assert!(!m.microphone_authorized());
    }

    #[test]
    fn ui_w18_invite_ticket_does_not_cross_relogin() {
        let mut m = scoped_machine();
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        let old = m.invitation(FRIEND).unwrap();
        let next = VoiceSessionScope { epoch: old.session.epoch + 1, ..old.session };
        m.bind_session(next);
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        let fresh = m.invitation(FRIEND).unwrap();
        assert_ne!(old, fresh);
        assert!(op(&mut m, VoiceOp::Accept(old)).is_empty());
        assert!(op(&mut m, VoiceOp::Decline(old)).is_empty());
        assert_eq!(m.invitation(FRIEND), Some(fresh));
        assert!(op(&mut m, VoiceOp::Decline(fresh)).contains(&Action::AnswerCall {
            friend: FRIEND, voice_chat: 55, accept: false,
        }));
    }

    #[test]
    fn leaving_a_channel_stops_audio_and_retires_the_original_scope() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let old = m.call_scope().unwrap();
        let a = op(&mut m, VoiceOp::Leave);
        assert_eq!(a, [Action::Transmit(false), Action::StopEngine, Action::RetireRoom(old), Action::Ended(CallEnd::Finished)]);
        assert!(m.state().call.is_none());
        assert!(!m.microphone_authorized());
        assert!(op(&mut m, VoiceOp::Leave).is_empty());
    }

    #[test]
    fn hanging_up_before_joining_stops_audio_and_only_makes_a_local_retire_intent() {
        let mut m = scoped_machine();
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        let old = m.call_scope().unwrap();
        let a = op(&mut m, VoiceOp::Leave);
        assert_eq!(a, [Action::Transmit(false), Action::StopEngine, Action::RetireRoom(old), Action::Ended(CallEnd::Finished)]);
        // The runner's room fence has no Join to settle in this case.
    }

    #[test]
    fn w21_room_retire_captures_pending_join_scope_before_clearing_call() {
        let mut m = scoped_machine();
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
        let original = m.call_scope().unwrap();
        let stop = op(&mut m, VoiceOp::Leave);
        assert_eq!(stop, [
            Action::Transmit(false), Action::StopEngine,
            Action::RetireRoom(original), Action::Ended(CallEnd::Finished),
        ]);
        assert!(m.call_scope().is_none());
        assert!(!m.microphone_authorized());
        assert!(m.handle_call(original, Input::Reply(Reply::Joined(Ok(77)))).is_empty());
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        assert_ne!(m.call_scope(), Some(original));
        assert!(!m.microphone_authorized());
    }

    #[test]
    fn late_replies_after_leaving_do_nothing() {
        let mut m = machine();
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        op(&mut m, VoiceOp::Leave);
        assert!(reply(&mut m, Reply::Offer(Ok("answer".into()))).is_empty());
        assert!(reply(&mut m, Reply::Joined(Ok(77))).is_empty());
    }

    #[test]
    fn each_call_gets_a_new_generation() {
        let mut m = machine();
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        let g = m.generation();
        op(&mut m, VoiceOp::Leave);
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        assert!(m.generation() > g);
    }

    #[test]
    fn who_is_who_comes_from_steam() {
        let mut m = machine();
        in_room(&mut m);
        notice(&mut m, Notice::UserJoined { voice_chat: 77, user: FRIEND });
        let a = notice(&mut m, Notice::Remote { kind: "offer".into(), version: 3, streams: vec![(500, 2)] });
        assert_eq!(a, [Action::RefreshReceive, Action::Acknowledge { version: 3, session: SESSION }]);
        assert_eq!(m.receive_members(), vec![ReceiveMember { who: FRIEND, revision: 1, ssrc: 500, gain: 1.0, muted: false }]);
        m.handle(Input::Engine(EngineEvent::Talking(vec![ME, 500])));
        let c = m.state().call.unwrap();
        assert!(c.people.iter().all(|p| p.talking), "{:?}", c.people);
        m.handle(Input::Engine(EngineEvent::Talking(vec![500])));
        let c = m.state().call.unwrap();
        assert!(!c.people.iter().find(|p| p.steam_id == ME_ID).unwrap().talking);
    }

    fn marked(m: &Machine, who: SteamId) -> bool {
        m.state().call.unwrap().people.iter().any(|person| person.steam_id == who && person.talking)
    }

    const TEST_TALK_GENERATION: TalkingGeneration = TalkingGeneration {
        capture_generation: 2, key_epoch: 0, receive_revision: 4, capture_live: true,
    };

    fn scoped_talking(m: &mut Machine, call: VoiceCallScope, roster: Vec<(u64,u64,u32)>,
        active: Vec<(u64,u64,u32)>, me: bool) {
        m.apply_current_talking(call, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster, active, me,
        }, TEST_TALK_GENERATION);
    }

    fn speaking_roster(m: &Machine) -> Vec<(u64,u64,u32)> {
        m.receive_members().into_iter().map(|r| (r.who,r.revision,r.ssrc)).collect()
    }

    fn in_friend(m: &mut Machine) {
        assert_eq!(op(m, VoiceOp::CallFriend(FRIEND)), [Action::Connect]);
        assert!(link_up(m).contains(&Action::RequestCall(FRIEND)));
        reply(m, Reply::Requested(Ok(55)));
        assert!(notice(m, Notice::CallResponse {
            voice_chat: 55, from: FRIEND, accepted: true,
        }).contains(&Action::Report { voice_chat: 55, session: SESSION }));
        reply(m, Reply::Reported(Ok(())));
        assert_eq!(phase(m), Some(CallPhase::InCall));
    }

    #[test]
    fn w52_friend_speaker_scope_checks_collisions_before_peer_filter() {
        let mut m = scoped_machine();
        in_friend(&mut m);
        let call = m.call_scope().unwrap();
        let remote = |version, streams| Notice::Remote { kind: "answer".into(), version, streams };
        for n in [
            Notice::UserJoined { voice_chat: 55, user: OTHER },
            Notice::Status { voice_chat: 55, user: OTHER, muted: Some(true), deaf: Some(true), no_mic: Some(true) },
            Notice::UserLeft { voice_chat: 55, user: OTHER },
        ] {
            assert!(notice(&mut m, n).is_empty());
        }
        assert!(!m.active.as_ref().unwrap().people.contains_key(&OTHER));
        assert!(!m.active.as_ref().unwrap().departed.contains(&OTHER));
        notice(&mut m, Notice::UserJoined { voice_chat: 55, user: FRIEND });
        notice(&mut m, Notice::UserJoined { voice_chat: 55, user: ME_ID });
        assert_eq!(m.active.as_ref().unwrap().people.len(), 2);
        assert!(m.receive_members().is_empty());
        notice(&mut m, remote(1, vec![(500, 2), (600, 3), (700, 1)]));
        let old = speaking_roster(&m);
        assert_eq!(old, vec![(FRIEND, 1, 500)]);
        assert_eq!(m.active.as_ref().unwrap().people.len(), 2);
        assert!(m.participant_stream(call, ME_ID, 1).is_none());
        assert!(m.participant_stream(call, OTHER, 1).is_none());
        scoped_talking(&mut m, call, old.clone(), old.clone(), true);
        assert!(marked(&m, FRIEND) && !marked(&m, ME_ID));
        assert!(!marked(&m, OTHER));
        // A forged third-party member cannot be adopted as the current event.
        let extra = [old[0], (OTHER, 9, 600)];
        assert!(!m.apply_current_talking(call, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: extra.to_vec(), active: extra.to_vec(), me: true,
        }, TEST_TALK_GENERATION));
        assert!(marked(&m, FRIEND) && !marked(&m, OTHER) && !marked(&m, ME_ID));

        // The rejected outsider must still poison an ambiguous SSRC, in
        // either order. Similarly a same-SSRC self echo is not remote audio.
        for (version, streams) in [
            (2, vec![(500,2),(500,3)]),
            (3, vec![(500,3),(500,2)]),
            (4, vec![(500,1),(500,2)]),
        ] {
            notice(&mut m, remote(version, streams));
            assert!(m.receive_members().is_empty());
            assert!(!marked(&m, FRIEND));
            assert!(!m.active.as_ref().unwrap().people.contains_key(&OTHER));
        }
        notice(&mut m, remote(5, vec![(500,2),(600,3)]));
        let fresh = speaking_roster(&m);
        assert_eq!(fresh.len(), 1);
        assert_ne!(fresh[0].1, old[0].1);
        scoped_talking(&mut m, call, old.clone(), old, false);
        assert!(!marked(&m, FRIEND));
        // Peer and local control notices remain admissible, but only a fresh
        // granted capture can set the local speaking indicator.
        notice(&mut m, Notice::Status { voice_chat: 55, user: FRIEND, muted: Some(true), deaf: Some(true), no_mic: Some(true) });
        notice(&mut m, Notice::Status { voice_chat: 55, user: ME_ID, muted: Some(false), deaf: Some(true), no_mic: Some(false) });
        assert!(m.active.as_ref().unwrap().people[&FRIEND].deaf);
        assert!(m.active.as_ref().unwrap().people[&ME_ID].deaf);
        assert!(m.muted());
        scoped_talking(&mut m, call, fresh.clone(), fresh.clone(), true);
        assert!(!marked(&m, ME_ID));
        m.grant_microphone(call);
        scoped_talking(&mut m, call, fresh.clone(), fresh.clone(), true);
        assert!(marked(&m, FRIEND) && marked(&m, ME_ID));
        // The same peer's unversioned late Join/Status cannot reopen a
        // departed stream; the local capture grant is independent.
        notice(&mut m, Notice::UserLeft { voice_chat: 55, user: FRIEND });
        notice(&mut m, Notice::UserJoined { voice_chat: 55, user: FRIEND });
        notice(&mut m, Notice::Status { voice_chat: 55, user: FRIEND, muted: Some(true), deaf: Some(true), no_mic: Some(true) });
        notice(&mut m, remote(5, vec![(500,2)]));
        assert!(m.receive_members().is_empty());
        assert!(!m.active.as_ref().unwrap().people.contains_key(&FRIEND));
        assert!(marked(&m, ME_ID));
        assert!(!m.apply_current_talking(call, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: fresh.clone(), active: fresh, me: true,
        }, TEST_TALK_GENERATION));
        notice(&mut m, remote(6, vec![(500,2)]));
        assert_eq!(m.receive_members().len(), 1);
        assert!(!marked(&m, FRIEND));
    }

    #[test]
    fn w52_room_speaker_projection_keeps_all_members_and_retires_displaced_lights() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let call = m.call_scope().unwrap();
        // Reverse account order vs SSRC to explicitly avoid account-sorted
        // truncation. The room roster itself must retain every participant.
        let mut pairs: Vec<_> = (0..65u32).map(|i| (1000+i, 1000-i)).collect();
        pairs.reverse();
        let remote = |version, streams| Notice::Remote { kind: "answer".into(), version, streams };
        notice(&mut m, remote(1, pairs.clone()));
        let first = speaking_roster(&m);
        assert_eq!(first.len(), 64);
        assert_eq!(first.iter().map(|x| x.2).collect::<Vec<_>>(), (1000..1064).collect::<Vec<u32>>());
        assert_eq!(m.active.as_ref().unwrap().streams.len(), 65);
        assert_eq!(m.state().call.unwrap().people.len(), 66);
        let displaced = first[63];
        let promoted = person(936);
        assert_ne!(displaced.0, promoted);
        assert!(m.apply_current_talking(call, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: first.clone(), active: first.clone(), me: true,
        }, TEST_TALK_GENERATION));
        assert!(marked(&m, displaced.0) && marked(&m, first[0].0));
        assert!(!marked(&m, promoted) && !marked(&m, ME_ID));
        // Full membership cannot be substituted for the engine's actual
        // effective roster, nor may a malformed event clear valid marks.
        let excluded = m.active.as_ref().unwrap().streams[&promoted];
        let mut forged = first.clone();
        forged.push((promoted, excluded.1, excluded.0));
        assert!(!m.apply_current_talking(call, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: forged, active: vec![], me: false,
        }, TEST_TALK_GENERATION));
        assert!(marked(&m, displaced.0));

        // Move the 65th member to a lower SSRC. The unchanged highest
        // previously admitted binding is now excluded, with its row/revision
        // intact but its old speaking mark cleared synchronously.
        pairs.iter_mut().find(|pair| pair.1 == 936).unwrap().0 = 999;
        notice(&mut m, remote(2, pairs));
        let next = speaking_roster(&m);
        assert_eq!((next.len(), next[0].0, next[0].2), (64, promoted, 999));
        assert!(!next.contains(&displaced));
        assert_eq!(m.state().call.unwrap().people.len(), 66);
        assert_eq!(m.active.as_ref().unwrap().streams[&displaced.0], (displaced.2, displaced.1));
        assert!(!marked(&m, displaced.0) && !marked(&m, promoted) && marked(&m, first[0].0));
        assert!(!m.apply_current_talking(call, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: first.clone(), active: first, me: false,
        }, TEST_TALK_GENERATION));
        assert!(m.apply_current_talking(call, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: next.clone(), active: next.clone(), me: false,
        }, TEST_TALK_GENERATION));
        assert!(marked(&m, promoted) && !marked(&m, displaced.0));
        notice(&mut m, Notice::UserLeft { voice_chat: 77, user: promoted });
        let returned = speaking_roster(&m);
        assert!(returned.contains(&displaced));
        assert!(!marked(&m, displaced.0));
        assert_eq!(m.state().call.unwrap().people.len(), 65);
        assert!(m.apply_current_talking(call, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: returned, active: vec![displaced], me: false,
        }, TEST_TALK_GENERATION));
        assert!(marked(&m, displaced.0));
    }

    #[test]
    fn w52_speaker_scope_old_room_packets_cannot_enter_replacement_friend() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let room = m.call_scope().unwrap();
        let remote = |version, streams| Notice::Remote { kind: "answer".into(), version, streams };
        notice(&mut m, remote(1, vec![(500,2),(600,3)]));
        let old = speaking_roster(&m);
        scoped_talking(&mut m, room, old.clone(), old.clone(), false);
        assert!(marked(&m, OTHER));
        op(&mut m, VoiceOp::Leave);
        in_friend(&mut m);
        let friend = m.call_scope().unwrap();
        assert_ne!(friend, room);
        assert!(m.handle_call(room, Input::Notice(remote(2, vec![(600,3)]))).is_empty());
        for n in [
            Notice::UserJoined { voice_chat: 77, user: OTHER },
            Notice::Status { voice_chat: 77, user: FRIEND, muted: Some(true), deaf: Some(true), no_mic: Some(true) },
            Notice::UserLeft { voice_chat: 77, user: FRIEND },
        ] { assert!(notice(&mut m, n).is_empty()); }
        assert!(!m.apply_current_talking(room, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: old.clone(), active: old, me: true,
        }, TEST_TALK_GENERATION));
        assert!(m.receive_members().is_empty());
        assert_eq!(m.state().call.unwrap().people.len(), 1);
        notice(&mut m, remote(1, vec![(500,2),(600,3)]));
        let live = speaking_roster(&m);
        assert_eq!(live, vec![(FRIEND,1,500)]);
        scoped_talking(&mut m, friend, live.clone(), live, false);
        assert!(marked(&m, FRIEND) && !marked(&m, OTHER) && !marked(&m, ME_ID));
    }

    #[test]
    fn w31_same_ssrc_replacement_rejects_stale_talk_and_stale_empty_snapshot() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let call = m.call_scope().unwrap();
        let remote = |version, streams| Notice::Remote { kind: "answer".into(), version, streams };
        notice(&mut m, remote(1, vec![(500, 2)]));
        let old = speaking_roster(&m);
        assert_eq!(old, vec![(FRIEND,1,500)]);
        scoped_talking(&mut m, call, old.clone(), old.clone(), false);
        assert!(marked(&m, FRIEND));

        notice(&mut m, remote(2, vec![(500, 3)]));
        assert!(!marked(&m, FRIEND));
        assert!(!marked(&m, OTHER), "replacement must wait for its own sample");
        let fresh = speaking_roster(&m);
        assert_eq!(fresh, vec![(OTHER,2,500)]);
        scoped_talking(&mut m, call, old.clone(), old.clone(), false);
        assert!(!marked(&m, OTHER));
        scoped_talking(&mut m, call, fresh.clone(), fresh.clone(), false);
        assert!(marked(&m, OTHER), "first sample with same SSRC but new identity must take effect");
        scoped_talking(&mut m, call, old, vec![], false);
        assert!(marked(&m, OTHER), "old empty sample cannot clear replacement");
        scoped_talking(&mut m, call, fresh, vec![], false);
        assert!(!marked(&m, OTHER), "current-roster empty sample does clear it");
    }

    #[test]
    fn w31_full_roster_subset_and_incarnation_are_validated_before_any_marks_change() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let call = m.call_scope().unwrap();
        let remote = |version, streams| Notice::Remote { kind: "answer".into(), version, streams };
        notice(&mut m, remote(1, vec![(500, 2), (600, 3)]));
        let first = speaking_roster(&m);
        let friend = *first.iter().find(|r| r.0 == FRIEND).unwrap();
        let other = *first.iter().find(|r| r.0 == OTHER).unwrap();
        scoped_talking(&mut m, call, vec![other, friend], vec![friend], false);
        assert!(marked(&m, FRIEND));
        scoped_talking(&mut m, call, vec![friend], vec![], false);
        scoped_talking(&mut m, call, first.clone(), vec![(OTHER,999,600)], true);
        scoped_talking(&mut m, call, vec![friend, friend, other], vec![], false);
        assert!(marked(&m, FRIEND) && !marked(&m, OTHER) && !marked(&m, ME_ID));

        // Existing unchanged binding retains evidence; the departed
        // incarnation is replaced by a new revision even if SSRC is identical.
        notice(&mut m, remote(2, vec![(500,2),(601,3)]));
        assert!(marked(&m, FRIEND));
        notice(&mut m, Notice::UserLeft { voice_chat: 77, user: FRIEND });
        notice(&mut m, remote(3, vec![(500,2),(601,3)]));
        assert!(!marked(&m, FRIEND));
        let current = speaking_roster(&m);
        assert_ne!(current.iter().find(|r| r.0 == FRIEND).unwrap().1, friend.1);
        scoped_talking(&mut m, call, first, vec![friend], false);
        assert!(!marked(&m, FRIEND));
        m.handle_call(call, Input::Engine(EngineEvent::Talking(vec![500, ME])));
        assert!(!marked(&m, FRIEND) && !marked(&m, ME_ID));
    }

    #[test]
    fn w31_talk_is_call_scoped_media_live_and_local_grant_only() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let call = m.call_scope().unwrap();
        notice(&mut m, Notice::Remote { kind: "answer".into(), version: 1, streams: vec![(500,2)] });
        let roster = speaking_roster(&m);
        scoped_talking(&mut m, call, roster.clone(), roster.clone(), true);
        assert!(marked(&m, FRIEND) && !marked(&m, ME_ID), "receive does not grant transmit");
        m.grant_microphone(call);
        scoped_talking(&mut m, call, roster.clone(), roster.clone(), true);
        assert!(marked(&m, ME_ID));
        op(&mut m, VoiceOp::SetMuted(true));
        assert!(!marked(&m, ME_ID) && marked(&m, FRIEND));
        scoped_talking(&mut m, call, roster.clone(), roster.clone(), true);
        assert!(!marked(&m, ME_ID) && marked(&m, FRIEND));
        m.handle_call(call, Input::Engine(EngineEvent::MediaLost));
        assert!(!marked(&m, FRIEND));
        scoped_talking(&mut m, call, roster.clone(), roster.clone(), true);
        assert!(!marked(&m, FRIEND) && !marked(&m, ME_ID));
        m.handle_call(call, Input::Engine(EngineEvent::MediaBack));
        scoped_talking(&mut m, call, roster.clone(), roster.clone(), true);
        assert!(marked(&m, FRIEND) && !marked(&m, ME_ID));
        op(&mut m, VoiceOp::Leave);
        in_room(&mut m);
        let next = m.call_scope().unwrap();
        notice(&mut m, Notice::Remote { kind: "answer".into(), version: 1, streams: vec![(500,2)] });
        assert_eq!(speaking_roster(&m),roster);
        scoped_talking(&mut m, call, roster.clone(), roster.clone(), true);
        assert!(!marked(&m, FRIEND) && !marked(&m, ME_ID));
        scoped_talking(&mut m, next, roster.clone(), roster.clone(), false);
        assert!(marked(&m, FRIEND));
        m.revoke_session(next.session);
        assert!(m.state().call.is_none());
        assert!(!m.apply_current_talking(next, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: roster.clone(), active: roster, me: true,
        }, TEST_TALK_GENERATION));
        assert!(m.state().call.is_none());
    }

    #[test]
    fn w46_same_call_same_roster_rejects_old_activity_after_media_cuts() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let call = m.call_scope().unwrap();
        notice(&mut m, Notice::Remote {
            kind: "answer".into(), version: 1, streams: vec![(500,2)],
        });
        let roster = speaking_roster(&m);
        let old = TEST_TALK_GENERATION;
        let sample = |generation, active, me| EngineEvent::TalkingScoped {
            generation, roster: roster.clone(), active, me,
        };
        m.grant_microphone(call);
        assert!(m.apply_current_talking(call, sample(old, roster.clone(), true), old));
        assert!(marked(&m, FRIEND) && marked(&m, ME_ID));
        op(&mut m, VoiceOp::SetMuted(true));
        m.grant_microphone(call);
        let capture = TalkingGeneration { capture_generation: old.capture_generation + 1, ..old };
        assert!(!m.apply_current_talking(call, sample(old, roster.clone(), true), capture));
        assert!(!marked(&m, ME_ID));
        assert!(m.apply_current_talking(call, sample(capture, roster.clone(), true), capture));
        assert!(marked(&m, ME_ID));
        op(&mut m, VoiceOp::SetDeaf(true));
        assert!(!marked(&m, FRIEND) && marked(&m, ME_ID));
        op(&mut m, VoiceOp::SetDeaf(false));
        let resumed = TalkingGeneration { receive_revision: capture.receive_revision + 1, ..capture };
        assert_eq!(speaking_roster(&m), roster);
        assert!(!m.apply_current_talking(call, sample(capture, roster.clone(), false), resumed));
        assert!(!marked(&m, FRIEND) && marked(&m, ME_ID));
        // An exact call with no live-generation check may not set activity.
        m.handle_call(call, Input::Engine(sample(resumed, roster.clone(), false)));
        assert!(!marked(&m, FRIEND) && marked(&m, ME_ID));
        assert!(m.apply_current_talking(call, sample(resumed, roster.clone(), true), resumed));
        assert!(!m.apply_current_talking(call, sample(capture, vec![], false), resumed));
        assert!(marked(&m, FRIEND) && marked(&m, ME_ID));
        assert!(m.apply_current_talking(call, sample(resumed, vec![], false), resumed));
        assert!(!marked(&m, FRIEND) && !marked(&m, ME_ID));
    }

    #[test]
    fn m25f_actor_publishes_only_exact_local_ptt_sample_and_revokes_on_mute() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let call = m.call_scope().unwrap();
        m.settings.push_to_talk = true;
        m.settings.push_to_talk_key = "V".into();
        m.settings.readback.capture = Some((call, 8));
        m.grant_microphone(call);
        let actual = TalkingGeneration { key_epoch: 3, ..TEST_TALK_GENERATION };
        let next = TalkingGeneration { key_epoch: 5, ..actual };
        let sample = |generation| EngineEvent::TalkingScoped {
            generation, active: vec![], roster: vec![], me: true,
        };
        let receipt = |m: &Machine| m.state().call.unwrap().people.into_iter()
            .find(|person| person.steam_id == ME_ID).unwrap().local_ptt_activity;
        assert!(m.apply_current_talking(call, sample(actual), actual));
        assert_eq!(receipt(&m), Some(VoicePttActivity {
            call, capture_revision: 8, key: "V", key_epoch: 3,
        }));
        assert!(!m.apply_current_talking(call, sample(actual), next));
        assert_eq!(receipt(&m).unwrap().key_epoch, 3);
        assert!(m.apply_current_talking(call, sample(next), next));
        assert_eq!(receipt(&m).unwrap().key_epoch, 5);
        op(&mut m, VoiceOp::SetMuted(true));
        assert_eq!(receipt(&m), None);
        assert!(m.apply_current_talking(call, sample(next), next));
        assert!(!marked(&m, ME_ID));
        assert_eq!(receipt(&m), None);
    }

    #[test]
    fn saved_volumes_apply_when_someone_shows_up() {
        let mut s = VoiceSettings::default();
        s.set_volume(FRIEND, 2.0);
        s.people_muted.insert(FRIEND);
        let mut m = Machine::new(ME_ID, s);
        in_room(&mut m);
        let a = notice(&mut m, Notice::Remote { kind: "answer".into(), version: 1, streams: vec![(500, 2)] });
        assert_eq!(a, [Action::RefreshReceive]);
        assert_eq!(m.receive_members(), vec![ReceiveMember { who: FRIEND, revision: 1, ssrc: 500, gain: 2.0, muted: true }]);
        assert!(!a.iter().any(|x| matches!(x, Action::Acknowledge { .. })), "only an offer gets confirmed");
    }

    #[test]
    fn changing_a_persons_volume_applies_right_away() {
        let mut m = machine();
        in_room(&mut m);
        notice(&mut m, Notice::Remote { kind: "answer".into(), version: 1, streams: vec![(500, 2)] });
        let a = op(&mut m, VoiceOp::SetPersonVolume(FRIEND, 0.5));
        assert_eq!(a, [Action::RefreshReceive, Action::SaveSettings]);
        assert_eq!(m.receive_members()[0].gain, 0.5);
        assert_eq!(m.settings.volume_of(FRIEND), 0.5);
    }

    #[test]
    fn ui_w15_voice_loss_without_grant_and_restoration_are_listen_only() {
        let mut m = machine();
        in_room(&mut m);
        let lost = m.handle(Input::Engine(EngineEvent::MediaLost));
        assert_eq!(phase(&m), Some(CallPhase::Reconnecting));
        assert!(lost.contains(&Action::Transmit(false)));
        assert!(!m.microphone_authorized());
        m.handle(Input::Engine(EngineEvent::NoMic("revoked by media loss".into())));
        let back = m.handle(Input::Engine(EngineEvent::MediaBack));
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        assert!(m.state().call.unwrap().mic_problem.is_none());
        assert!(!m.microphone_authorized());
        assert!(!back.contains(&Action::Transmit(true)));
    }

    #[test]
    fn ui_w15_voice_member_reentry_and_ambiguous_rebinding_retire_old_ticket() {
        let mut m = machine();
        in_room(&mut m);
        let remote = |version, streams| Notice::Remote { kind: "answer".into(), version, streams };
        notice(&mut m, remote(1, vec![(500, 2)]));
        let old = m.state().call.unwrap().people.into_iter().find(|p| p.steam_id == FRIEND).unwrap().stream_revision;
        assert_ne!(old, 0);
        notice(&mut m, Notice::UserLeft { voice_chat: 77, user: FRIEND });
        notice(&mut m, Notice::UserJoined { voice_chat: 77, user: FRIEND });
        notice(&mut m, remote(2, vec![(500, 2)]));
        let fresh = m.state().call.unwrap().people.into_iter().find(|p| p.steam_id == FRIEND).unwrap().stream_revision;
        assert_ne!(old, fresh);
        let actions = notice(&mut m, remote(3, vec![(500, 2), (500, 3)]));
        assert_eq!(actions, [Action::RefreshReceive]);
        assert!(m.receive_members().is_empty());
    }

    #[test]
    fn w41_out_of_order_member_notices_cannot_resurrect_departed_incarnation() {
        let mut m = scoped_machine();
        in_room(&mut m);
        let call = m.call_scope().unwrap();
        let remote = |version, streams| Notice::Remote { kind: "answer".into(), version, streams };
        assert_eq!(notice(&mut m, remote(2, vec![(500,2),(600,3)])), [Action::RefreshReceive]);
        let old = m.state().call.unwrap().people.into_iter().find(|p| p.steam_id == FRIEND).unwrap().stream_revision;
        assert_eq!(m.participant_stream(call, FRIEND, old), Some(500));
        assert_eq!(notice(&mut m, Notice::UserLeft { voice_chat:77, user:FRIEND }), [Action::RefreshReceive]);
        assert!(notice(&mut m, Notice::UserLeft { voice_chat:77, user:FRIEND }).is_empty());
        let status = || Notice::Status { voice_chat:77, user:FRIEND, muted:Some(true), deaf:Some(true), no_mic:Some(true) };
        let joined = || Notice::UserJoined { voice_chat:77, user:FRIEND };
        // Duplicate old notifications can arrive in either order. Neither is
        // evidence of a fresh member, even though the room is still current.
        for n in [status(), joined(), joined(), status()] { assert!(notice(&mut m,n).is_empty()); }
        assert!(!m.state().call.unwrap().people.iter().any(|p| p.steam_id == FRIEND));
        assert_eq!(m.participant_stream(call, FRIEND, old), None);
        assert_eq!(m.receive_members().iter().map(|p|p.who).collect::<Vec<_>>(), vec![OTHER]);
        assert!(notice(&mut m, remote(1, vec![(500,2),(600,3)])).is_empty());
        assert!(notice(&mut m, remote(2, vec![(500,2),(600,3)])).is_empty());
        assert_eq!(notice(&mut m, remote(3, vec![(600,3)])), [Action::RefreshReceive]);
        assert!(notice(&mut m, status()).is_empty());
        assert!(!m.state().call.unwrap().people.iter().any(|p|p.steam_id==FRIEND));
        assert_eq!(notice(&mut m, remote(4, vec![(500,2),(500,3)])), [Action::RefreshReceive]);
        assert!(notice(&mut m, joined()).is_empty());
        assert!(m.receive_members().is_empty());
        assert_eq!(notice(&mut m, remote(5, vec![(500,2),(600,3)])), [Action::RefreshReceive]);
        let fresh = m.state().call.unwrap().people.into_iter().find(|p|p.steam_id==FRIEND).unwrap();
        assert_ne!(fresh.stream_revision,old);
        assert!(!fresh.talking && !fresh.muted && !fresh.deaf);
        assert_eq!(m.participant_stream(call, FRIEND, fresh.stream_revision), Some(500));
        assert_eq!(m.participant_stream(call, FRIEND, old), None);
        assert!(notice(&mut m,status()).is_empty());
        let updated=m.state().call.unwrap().people.into_iter().find(|p|p.steam_id==FRIEND).unwrap();
        assert!(updated.muted && updated.deaf && updated.no_mic);
        assert!(!m.microphone_authorized());
        assert_eq!(m.call_scope(),Some(call));
    }

    #[test]
    fn w41_member_leave_before_first_announcement_is_fenced_only_for_that_call() {
        let mut m=scoped_machine();
        in_room(&mut m);
        let call=m.call_scope().unwrap();
        assert!(notice(&mut m,Notice::UserLeft{voice_chat:77,user:FRIEND}).is_empty());
        assert!(notice(&mut m,Notice::UserJoined{voice_chat:77,user:FRIEND}).is_empty());
        assert!(notice(&mut m,Notice::Status{voice_chat:77,user:FRIEND,muted:Some(false),deaf:Some(false),no_mic:Some(false)}).is_empty());
        assert!(notice(&mut m,Notice::UserJoined{voice_chat:77,user:0}).is_empty());
        assert!(!m.state().call.unwrap().people.iter().any(|p|p.steam_id==FRIEND || p.steam_id==0));
        assert!(notice(&mut m,Notice::UserJoined{voice_chat:77,user:OTHER}).is_empty());
        assert!(m.state().call.unwrap().people.iter().any(|p|p.steam_id==OTHER));
        op(&mut m,VoiceOp::Leave);
        assert_eq!(op(&mut m,VoiceOp::JoinRoom{group:10,room:20}),[Action::Connect]);
        assert_eq!(link_up(&mut m),[Action::JoinRoom{group:10,room:20}]);
        assert_eq!(reply(&mut m,Reply::Joined(Ok(78))),[Action::Report{voice_chat:78,session:SESSION}]);
        reply(&mut m,Reply::Reported(Ok(())));
        assert_ne!(m.call_scope(),Some(call));
        // Actual fresh service chat identity, not merely the same room name.
        assert!(notice(&mut m,Notice::UserJoined{voice_chat:77,user:FRIEND}).is_empty());
        assert!(notice(&mut m,Notice::Status{voice_chat:77,user:FRIEND,muted:Some(true),deaf:Some(true),no_mic:Some(true)}).is_empty());
        assert!(notice(&mut m,Notice::Ended{voice_chat:77}).is_empty());
        assert!(!m.state().call.unwrap().people.iter().any(|p|p.steam_id==FRIEND));
        assert!(notice(&mut m,Notice::UserJoined{voice_chat:78,user:FRIEND}).is_empty());
        assert!(m.state().call.unwrap().people.iter().any(|p|p.steam_id==FRIEND));
        assert!(!m.microphone_authorized());
    }

    #[test]
    fn mute_and_deafen_are_announced_and_the_next_call_is_muted() {
        let mut m = machine();
        in_room(&mut m);
        let a = op(&mut m, VoiceOp::SetMuted(true));
        assert_eq!(a, [Action::Mute(true), Action::SendStatus { voice_chat: 77, muted: true, deaf: false, no_mic: true }]);
        let a = op(&mut m, VoiceOp::SetDeaf(true));
        assert_eq!(a, [Action::Deaf(true), Action::SendStatus { voice_chat: 77, muted: true, deaf: true, no_mic: true }]);
        op(&mut m, VoiceOp::Leave);
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        let c = m.state().call.unwrap();
        assert!(c.muted && c.deaf, "still muted in the next call");
    }

    #[test]
    fn muting_outside_a_call_sends_nothing_to_steam() {
        let mut m = machine();
        assert!(m.muted());
        assert!(op(&mut m, VoiceOp::SetMuted(false)).is_empty());
        assert!(m.muted());
        assert_eq!(op(&mut m, VoiceOp::SetMuted(true)), [Action::Mute(true)]);
    }

    #[test]
    fn other_peoples_status_shows() {
        let mut m = machine();
        in_room(&mut m);
        notice(&mut m, Notice::Status { voice_chat: 77, user: FRIEND, muted: Some(true), deaf: Some(true), no_mic: Some(false) });
        let c = m.state().call.unwrap();
        let p = c.people.iter().find(|p| p.steam_id == FRIEND).unwrap();
        assert!(p.muted && p.deaf);
        notice(&mut m, Notice::UserLeft { voice_chat: 77, user: FRIEND });
        assert_eq!(m.state().call.unwrap().people.len(), 1);
    }

    #[test]
    fn news_about_another_call_is_ignored() {
        let mut m = machine();
        in_room(&mut m);
        notice(&mut m, Notice::UserJoined { voice_chat: 999, user: FRIEND });
        notice(&mut m, Notice::Status { voice_chat: 999, user: OTHER, muted: Some(true), deaf: Some(false), no_mic: Some(false) });
        assert_eq!(m.state().call.unwrap().people.len(), 1);
        assert!(notice(&mut m, Notice::Ended { voice_chat: 999 }).is_empty());
        assert_eq!(phase(&m), Some(CallPhase::InCall));
    }

    #[test]
    fn steam_ending_the_call_stops_it_without_answering_back() {
        let mut m = machine();
        in_room(&mut m);
        let a = notice(&mut m, Notice::Ended { voice_chat: 77 });
        assert_eq!(a, [Action::Transmit(false), Action::StopEngine, Action::Ended(CallEnd::Finished)]);
    }

    #[test]
    fn steam_moving_a_channel_rejoins_it() {
        let mut m = machine();
        in_room(&mut m);
        let a = notice(&mut m, Notice::Rejoin { group: 10, room: 20 });
        assert_eq!(a, [Action::Transmit(false), Action::StopEngine, Action::Connect]);
        assert_eq!(phase(&m), Some(CallPhase::Connecting));
        assert!(notice(&mut m, Notice::Rejoin { group: 1, room: 2 }).is_empty());
    }

    #[test]
    fn a_failed_connection_ends_the_call_with_the_reason() {
        let mut m = machine();
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        let a = reply(&mut m, Reply::Offer(Err("refused".into())));
        assert!(a.contains(&Action::Ended(CallEnd::Failed("refused".into()))));
        assert!(m.state().call.is_none());
    }

    #[test]
    fn losing_steam_ends_the_call_quietly() {
        let mut m = machine();
        in_room(&mut m);
        notice(&mut m, Notice::CallRequested { voice_chat: 55, from: FRIEND });
        let a = m.handle(Input::Disconnected);
        assert!(!a.iter().any(|x| matches!(x, Action::RetireRoom(_))), "can't reach Steam anyway");
        assert!(a.iter().any(|x| matches!(x, Action::Ended(CallEnd::Failed(_)))));
        assert!(m.state().incoming.is_empty());
    }

    #[test]
    fn no_microphone_is_reported_to_others() {
        let mut m = machine();
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        m.handle(Input::Engine(EngineEvent::NoMic("none".into())));
        link_up(&mut m);
        reply(&mut m, Reply::Joined(Ok(77)));
        let a = reply(&mut m, Reply::Reported(Ok(())));
        assert!(a.contains(&Action::SendStatus { voice_chat: 77, muted: true, deaf: false, no_mic: true }));
        assert_eq!(m.state().call.unwrap().mic_problem.as_deref(), Some("none"));
    }

    #[test]
    fn w52_processing_legacy_bulk_cannot_reset_gate_or_grant_capture() {
        let mut m = machine();
        m.settings.noise_gate = model::voice::VoiceGateLevel::High;
        m.settings.auto_gain_control = true;
        let old = VoiceSettings { input_volume: 0.25, ..VoiceSettings::default() };
        let out = op(&mut m, VoiceOp::SetSettings(old));
        assert_eq!(out, [Action::SaveSettings]);
        assert_eq!((m.settings.noise_gate, m.settings.auto_gain_control),
            (model::voice::VoiceGateLevel::High, true));
        assert_eq!(m.settings.input_volume, 0.25);
    }

    #[test]
    fn settings_changes_reach_a_running_call() {
        let mut m = machine();
        in_room(&mut m);
        let mut s = m.settings.clone();
        s.input = Some("mic2".into());
        s.output_volume = 0.5;
        s.push_to_talk = true;
        s.push_to_talk_key = "F13".into();
        let a = op(&mut m, VoiceOp::SetSettings(s));
        assert_eq!(a, [Action::InputDevice(Some("mic2".into())), Action::OutputGain(0.5), Action::PushToTalk(Some("F13".into())), Action::SaveSettings]);
    }

    #[test]
    fn voice_scope_rejects_late_reply_timer_and_disconnect_after_reconnect() {
        let mut m = machine();
        let old = VoiceSessionScope { account: ME_ID, epoch: 10 };
        let next = VoiceSessionScope { account: ME_ID, epoch: 11 };
        m.bind_session(old);
        assert_eq!(m.handle_session(old, Input::Op(VoiceOp::CallFriend(FRIEND))), [Action::Connect]);
        let first = m.call_scope().unwrap();
        assert!(m.grant_microphone(first).is_empty());
        assert!(m.microphone_authorized());
        assert!(!m.muted());

        let stop = m.bind_session(next);
        assert_eq!(&stop[..2], [Action::Transmit(false), Action::StopEngine]);
        assert_eq!(m.session_scope(), Some(next));
        assert!(m.bind_session(old).is_empty());
        assert!(m.revoke_session(old).is_empty());
        assert_eq!(m.handle_session(next, Input::Op(VoiceOp::CallFriend(FRIEND))), [Action::Connect]);
        let current = m.call_scope().unwrap();
        assert_ne!(current, first);
        assert!(m.state().call.unwrap().muted);
        assert!(!m.microphone_authorized());
        assert!(m.grant_microphone(first).is_empty());
        assert!(m.handle_session(old, Input::Notice(Notice::CallRequested { voice_chat: 42, from: OTHER })).is_empty());
        assert!(m.handle(Input::Disconnected).is_empty());
        assert!(m.handle_call(first, Input::RingTimeout).is_empty());
        assert!(m.handle_call(first, Input::Reply(Reply::Offer(Ok("old".into())))).is_empty());
        assert_eq!(m.handle_call(current, Input::Reply(Reply::Offer(Ok("fresh".into())))), [Action::StartEngine { answer: "fresh".into() }]);
        assert!(m.handle_call(current, Input::Reply(Reply::Offer(Ok("duplicate".into())))).is_empty());
        assert_eq!(m.call_scope(), Some(current));
        assert!(m.state().incoming.is_empty());

        let switched = VoiceSessionScope { account: OTHER, epoch: 12 };
        m.grant_microphone(current);
        assert!(!m.muted());
        let stop = m.bind_session(switched);
        assert_eq!(&stop[..2], [Action::Transmit(false), Action::StopEngine]);
        assert!(m.muted());
        assert!(!m.microphone_authorized());
        assert!(m.handle_call(current, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        m.handle_session(switched, Input::Op(VoiceOp::CallFriend(FRIEND)));
        assert!(m.state().call.unwrap().muted);
        assert_eq!(m.call_scope().unwrap().session, switched);
    }

    #[test]
    fn w40_same_friend_redial_and_room_switch_reject_old_scope_and_wrong_reply_phase() {
        let mut m = scoped_machine();
        let session = m.session_scope().unwrap();
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        let old = m.call_scope().unwrap();
        link_up(&mut m);
        assert!(m.expects_chat_receipt(old, false));
        assert!(!m.expects_chat_receipt(old, true));
        reply(&mut m, Reply::Requested(Ok(55)));
        assert!(!m.expects_chat_receipt(old, false));
        op(&mut m, VoiceOp::Leave);
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        let second = m.call_scope().unwrap();
        link_up(&mut m);
        assert!(m.expects_chat_receipt(second, false));
        assert!(!m.expects_chat_receipt(old, false));
        assert!(m.handle_call(old, Input::Reply(Reply::Requested(Ok(55)))).is_empty());
        assert!(m.handle_call(old, Input::RingTimeout).is_empty());
        assert!(!m.apply_current_talking(old, EngineEvent::TalkingScoped {
            generation: TEST_TALK_GENERATION, roster: vec![], active: vec![], me: true,
        }, TEST_TALK_GENERATION));
        assert!(m.handle_session(session, Input::Notice(Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true })).is_empty());
        reply(&mut m, Reply::Requested(Ok(56)));
        assert!(!m.expects_chat_receipt(second, false));
        assert!(m.handle_call(second, Input::Reply(Reply::Requested(Ok(99)))).is_empty());
        assert!(m.handle_session(session, Input::Notice(Notice::Ended { voice_chat: 55 })).is_empty());
        assert_eq!(m.call_scope(), Some(second));
        let actions = m.handle_session(session, Input::Notice(Notice::CallResponse { voice_chat: 56, from: FRIEND, accepted: true }));
        assert!(actions.contains(&Action::Report { voice_chat: 56, session: SESSION }));
        reply(&mut m, Reply::Reported(Ok(())));
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        op(&mut m, VoiceOp::Leave);
        in_room(&mut m);
        let room_a = m.call_scope().unwrap();
        op(&mut m, VoiceOp::Leave);
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 21 });
        let room_b = m.call_scope().unwrap();
        link_up(&mut m);
        assert!(m.expects_chat_receipt(room_b, true));
        assert!(m.handle_call(room_a, Input::Reply(Reply::Joined(Ok(77)))).is_empty());
        assert!(m.handle_call(second, Input::Engine(EngineEvent::Failed("old".into()))).is_empty());
        assert!(m.handle_session(session, Input::Notice(Notice::Ended { voice_chat: 77 })).is_empty());
        reply(&mut m, Reply::Joined(Ok(78)));
        reply(&mut m, Reply::Reported(Ok(())));
        assert_eq!(m.call_scope(), Some(room_b));
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        notice(&mut m, Notice::Remote { kind: "offer".into(), version: 1, streams: vec![(500, 2)] });
        let current_roster = vec![(FRIEND, 1, 500)];
        scoped_talking(&mut m, room_b, current_roster.clone(), current_roster.clone(), false);
        assert!(marked(&m, FRIEND));
        scoped_talking(&mut m, room_a, current_roster, vec![], false);
        assert!(marked(&m, FRIEND), "old empty speaking snapshot cannot clear current mark");
    }

    #[test]
    fn m42i_same_friend_redial_drops_old_failure_during_new_report_and_leaves_once() {
        for peer_declines in [false, true] {
            let mut m = scoped_machine();
            let session = m.session_scope().unwrap();
            assert_eq!(op(&mut m, VoiceOp::CallFriend(FRIEND)), [Action::Connect]);
            let old = m.call_scope().unwrap();
            link_up(&mut m);
            reply(&mut m, Reply::Requested(Ok(55)));
            assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true })
                .contains(&Action::Report { voice_chat: 55, session: SESSION }));
            // The Report RPC and engine are still outstanding when the first call closes.
            let closed = if peer_declines {
                notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: false })
            } else {
                op(&mut m, VoiceOp::Leave)
            };
            let why = if peer_declines { CallEnd::Declined } else { CallEnd::Finished };
            assert_eq!(closed, [Action::Transmit(false), Action::StopEngine, Action::EndCall(old), Action::Ended(why)]);

            assert_eq!(op(&mut m, VoiceOp::CallFriend(FRIEND)), [Action::Connect]);
            let new = m.call_scope().unwrap();
            assert_eq!((old.session, old.target), (new.session, new.target));
            assert_ne!(old.generation, new.generation);
            assert!(link_up(&mut m).contains(&Action::RingTimer));
            // Still ringing: checking only the current phase would time out this redial.
            assert!(m.handle_call(old, Input::RingTimeout).is_empty());
            assert_eq!(phase(&m), Some(CallPhase::Ringing));
            reply(&mut m, Reply::Requested(Ok(56)));
            assert!(notice(&mut m, Notice::CallResponse { voice_chat: 56, from: FRIEND, accepted: true })
                .contains(&Action::Report { voice_chat: 56, session: SESSION }));
            // Both attempts actually reached Report; the verb, account and peer all match.
            assert!(m.handle_call(old, Input::Reply(Reply::Reported(Err("late old report".into())))).is_empty());
            assert!(m.handle_session(session, Input::Notice(Notice::Ended { voice_chat: 55 })).is_empty());
            assert_eq!(m.call_scope(), Some(new));
            assert_eq!(phase(&m), Some(CallPhase::Connecting));
            assert!(m.handle_call(new, Input::Reply(Reply::Reported(Ok(())))).contains(&Action::Transmit(false)));
            assert_eq!(phase(&m), Some(CallPhase::InCall));
            assert!(m.handle_call(old, Input::Engine(EngineEvent::Failed("late old transport".into()))).is_empty());
            assert_eq!(m.call_scope(), Some(new));
            assert!(m.muted() && !m.microphone_authorized());
            assert_eq!(op(&mut m, VoiceOp::Leave), [
                Action::Transmit(false), Action::StopEngine, Action::EndCall(new), Action::Ended(CallEnd::Finished),
            ]);
            assert!(m.call_scope().is_none() && op(&mut m, VoiceOp::Leave).is_empty());
        }
    }

    #[test]
    fn m42i_friend_callback_after_timeout_or_connected_hangup_honors_only_current_failure() {
        for answered in [false, true] {
            let mut m = scoped_machine();
            if answered {
                in_friend(&mut m);
            } else {
                op(&mut m, VoiceOp::CallFriend(FRIEND));
                link_up(&mut m);
                reply(&mut m, Reply::Requested(Ok(55)));
            }
            let old = m.call_scope().unwrap();
            if answered {
                assert!(m.grant_microphone(old).contains(&Action::Transmit(true)));
                assert!(op(&mut m, VoiceOp::Leave).contains(&Action::EndCall(old)));
            } else {
                assert!(m.handle_call(old, Input::RingTimeout).contains(&Action::Ended(CallEnd::NoAnswer)));
            }
            assert!(m.call_scope().is_none() && !m.microphone_authorized());

            assert_eq!(notice(&mut m, Notice::CallRequested { from: FRIEND, voice_chat: 56 }), [Action::Ring(true)]);
            let fresh = m.invitation(FRIEND).unwrap();
            assert!(op(&mut m, VoiceOp::Accept(fresh)).contains(&Action::AnswerCall {
                friend: FRIEND, voice_chat: 56, accept: true,
            }));
            let new = m.call_scope().unwrap();
            assert_ne!(new.generation, old.generation);
            assert_eq!(reply(&mut m, Reply::Answered(Ok(()))), [Action::Connect]);
            assert_eq!(link_up(&mut m), [Action::Report { voice_chat: 56, session: SESSION }]);
            assert!(reply(&mut m, Reply::Reported(Ok(()))).contains(&Action::Transmit(false)));
            assert!(notice(&mut m, Notice::Ended { voice_chat: 55 }).is_empty());
            let failure = Input::Engine(EngineEvent::Failed("transport closed".into()));
            assert!(m.handle_call(old, failure.clone()).is_empty());
            assert_eq!(m.call_scope(), Some(new));
            assert_eq!(phase(&m), Some(CallPhase::InCall));
            assert!(m.muted() && !m.microphone_authorized());
            // Same input, current generation: a genuine failure must still tear down.
            assert_eq!(m.handle_call(new, failure), [
                Action::Transmit(false), Action::StopEngine, Action::EndCall(new),
                Action::Ended(CallEnd::Failed("transport closed".into())),
            ]);
            assert!(m.call_scope().is_none());
        }
    }

    #[test]
    fn m42i_expired_or_declined_invite_cannot_end_reopened_same_room() {
        for expired in [false, true] {
            let mut m = scoped_machine();
            let session = m.session_scope().unwrap();
            assert_eq!(notice(&mut m, Notice::CallRequested { voice_chat: 54, from: FRIEND }), [Action::Ring(true)]);
            let invite = m.invitation(FRIEND).unwrap();
            if expired {
                assert_eq!(m.retire_invite(session, invite), [Action::Ring(false)]);
            } else {
                assert_eq!(op(&mut m, VoiceOp::Decline(invite)), [
                    Action::AnswerCall { friend: FRIEND, voice_chat: 54, accept: false }, Action::Ring(false),
                ]);
            }
            in_room(&mut m);
            let old = m.call_scope().unwrap();
            assert_eq!(op(&mut m, VoiceOp::Leave), [
                Action::Transmit(false), Action::StopEngine, Action::RetireRoom(old), Action::Ended(CallEnd::Finished),
            ]);
            assert_eq!(op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 }), [Action::Connect]);
            let new = m.call_scope().unwrap();
            assert_eq!((old.session, old.target), (new.session, new.target));
            assert_ne!(old.generation, new.generation);
            assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
            assert_eq!(reply(&mut m, Reply::Joined(Ok(78))), [Action::Report { voice_chat: 78, session: SESSION }]);
            assert!(notice(&mut m, Notice::Ended { voice_chat: invite.voice_chat }).is_empty());
            assert!(m.handle_call(old, Input::Engine(EngineEvent::Failed("old room".into()))).is_empty());
            assert!(m.handle_call(new, Input::Reply(Reply::Reported(Ok(())))).contains(&Action::Transmit(false)));
            assert!(notice(&mut m, Notice::Ended { voice_chat: 77 }).is_empty());
            assert_eq!(m.call_scope(), Some(new));
            assert_eq!(phase(&m), Some(CallPhase::InCall));
            assert!(m.state().incoming_tickets.is_empty() && m.muted() && !m.microphone_authorized());
            assert_eq!(op(&mut m, VoiceOp::Leave), [
                Action::Transmit(false), Action::StopEngine, Action::RetireRoom(new), Action::Ended(CallEnd::Finished),
            ]);
            assert!(m.call_scope().is_none() && op(&mut m, VoiceOp::Leave).is_empty());
        }
    }

    #[test]
    fn w40_zero_chat_identity_never_bind_or_report_and_can_explicitly_retry() {
        let mut m = scoped_machine();
        op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        let first = m.call_scope().unwrap();
        link_up(&mut m);
        let actions = reply(&mut m, Reply::Joined(Ok(0)));
        assert!(actions.contains(&Action::RetireRoom(first)));
        assert!(!actions.iter().any(|a| matches!(a, Action::Report { .. })));
        assert!(m.call_scope().is_none());
        assert_eq!(op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 }), [Action::Connect]);
    }

    #[test]
    fn voice_scope_only_fresh_explicit_grant_enables_transmission() {
        let mut m = machine();
        let session = VoiceSessionScope { account: ME_ID, epoch: 1 };
        m.bind_session(session);
        m.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 10, room: 20 }));
        let call = m.call_scope().unwrap();
        assert!(m.state().call.unwrap().muted);
        assert!(m.handle_session(session, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert!(m.handle_call(call, Input::Reply(Reply::Reported(Ok(())))).is_empty(), "unsolicited reply");
        m.handle_call(call, Input::Reply(Reply::Offer(Ok("answer".into()))));
        assert!(m.handle_session(session, Input::Notice(Notice::SessionConnected(SESSION))).is_empty(), "untagged media notice");
        assert!(m.handle_call(call, Input::Engine(EngineEvent::Connected)).is_empty());
        assert_eq!(m.handle_call(call, Input::Notice(Notice::SessionConnected(SESSION))), [Action::JoinRoom { group: 10, room: 20 }]);
        m.handle_call(call, Input::Reply(Reply::Joined(Ok(77))));
        assert_eq!(m.handle_call(call, Input::Reply(Reply::Reported(Ok(())))), [
            Action::Transmit(false),
            Action::SendStatus { voice_chat: 77, muted: true, deaf: false, no_mic: true },
        ]);
        assert!(m.state().call.unwrap().people.iter().find(|p| p.steam_id == ME_ID).unwrap().muted);
        assert!(m.handle_session(session, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert!(m.muted());
        assert_eq!(m.grant_microphone(call), [
            Action::Mute(false),
            Action::Transmit(true),
            Action::SendStatus { voice_chat: 77, muted: false, deaf: false, no_mic: false },
        ]);
        assert!(m.grant_microphone(call).is_empty());
        assert!(!m.muted());
        assert_eq!(m.handle_session(session, Input::Op(VoiceOp::SetMuted(true))), [
            Action::Transmit(false),
            Action::Mute(true),
            Action::SendStatus { voice_chat: 77, muted: true, deaf: false, no_mic: true },
        ]);
        assert!(m.muted());
        assert!(!m.microphone_authorized());
        assert!(m.handle_session(session, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert_eq!(phase(&m), Some(CallPhase::InCall)); // Muting leaves listening on.
        assert!(m.grant_microphone(call).contains(&Action::Transmit(true)));
        let stop = m.revoke_microphone(call);
        assert_eq!(&stop[..2], [Action::Transmit(false), Action::StopEngine]);
        assert!(!m.microphone_authorized());
        assert!(m.call_scope().is_none());
    }

    #[test]
    fn voice_scope_room_rejoin_requires_fresh_consent() {
        let mut m = machine();
        let session = VoiceSessionScope { account: ME_ID, epoch: 1 };
        m.bind_session(session);
        m.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 10, room: 20 }));
        let first = m.call_scope().unwrap();
        assert!(m.handle_call(first, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert!(m.microphone_authorized());
        m.handle_call(first, Input::Reply(Reply::Offer(Ok("answer".into()))));
        m.handle_call(first, Input::Engine(EngineEvent::Connected));
        m.handle_call(first, Input::Notice(Notice::SessionConnected(SESSION)));
        m.handle_call(first, Input::Reply(Reply::Joined(Ok(77))));
        assert!(m.handle_call(first, Input::Reply(Reply::Reported(Ok(())))).contains(&Action::Transmit(true)));

        assert_eq!(m.handle_session(session, Input::Notice(Notice::Rejoin { group: 10, room: 20 })), [
            Action::Transmit(false), Action::StopEngine, Action::Connect,
        ]);
        let next = m.call_scope().unwrap();
        assert_ne!(next, first);
        assert!(m.state().call.unwrap().muted);
        assert!(!m.microphone_authorized());
        assert!(m.handle_call(first, Input::Engine(EngineEvent::Failed("stale".into()))).is_empty());
        assert!(m.grant_microphone(first).is_empty());
        assert!(m.handle_call(first, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert!(m.handle_session(session, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert!(m.muted());
        assert_eq!(m.call_scope(), Some(next));
        assert!(notice(&mut m, Notice::Ended { voice_chat: 77 }).is_empty());
        assert!(notice(&mut m, Notice::Rejoin { group: 10, room: 20 }).is_empty());
        assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
        assert_eq!(reply(&mut m, Reply::Joined(Ok(88))), [
            Action::Report { voice_chat: 88, session: SESSION },
        ]);
        reply(&mut m, Reply::Reported(Ok(())));
        assert!(notice(&mut m, Notice::Ended { voice_chat: 77 }).is_empty());
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        assert_eq!(m.call_scope(), Some(next));
        assert!(m.muted());
        let stop = m.revoke_session(session);
        assert_eq!(&stop[..2], [Action::Transmit(false), Action::StopEngine]);
        assert!(m.call_scope().is_none());
        assert!(m.bind_session(session).is_empty());
        assert!(m.session_scope().is_none());
    }

    #[test]
    fn friend_answer_can_arrive_before_request_ack_but_only_for_assigned_chat() {
        let mut m = machine();
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        link_up(&mut m);
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 42, from: FRIEND, accepted: false }).is_empty());
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true }).is_empty());
        assert_eq!(reply(&mut m, Reply::Requested(Ok(55))), [
            Action::Report { voice_chat: 55, session: SESSION },
            Action::Ring(false),
        ]);
        assert_eq!(phase(&m), Some(CallPhase::Connecting));
    }

    #[test]
    fn w53_ptt_switch_refusal_and_rejoin_cannot_reuse_a_held_talk_grant() {
        let mut m = scoped_machine();
        m.settings.push_to_talk = true;
        m.settings.push_to_talk_key = "V".into();
        in_room(&mut m);
        let first = m.call_scope().unwrap();
        let sample = |generation| EngineEvent::TalkingScoped {
            generation, active: vec![], roster: vec![], me: true,
        };
        let held = TalkingGeneration { key_epoch: 3, ..TEST_TALK_GENERATION };
        m.settings.readback.capture = Some((first, 8));
        assert!(m.grant_microphone(first).contains(&Action::Transmit(true)));
        assert!(m.apply_current_talking(first, sample(held), held) && marked(&m, ME_ID));

        // Leave an intermediate room during its Join; neither it nor the old
        // held talk can enable the outgoing call that replaces it.
        let switch = op(&mut m, VoiceOp::JoinRoom { group: 10, room: 21 });
        assert_eq!(&switch[..2], [Action::Transmit(false), Action::StopEngine]);
        let entering = m.call_scope().unwrap();
        assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 21 }]);
        let switch = op(&mut m, VoiceOp::CallFriend(FRIEND));
        assert_eq!(&switch[..2], [Action::Transmit(false), Action::StopEngine]);
        let refused = m.call_scope().unwrap();
        assert!(m.handle_call(entering, Input::Reply(Reply::Joined(Ok(77)))).is_empty());
        assert!(m.grant_microphone(first).is_empty());
        assert!(!m.apply_current_talking(first, sample(held), held));
        assert!(m.muted() && !m.microphone_authorized());
        assert!(link_up(&mut m).contains(&Action::RequestCall(FRIEND)));

        // A refusal for the eventual assigned ID arrives before its RPC
        // receipt, after eight other IDs have already filled the bounded map.
        for chat in 60..68 {
            notice(&mut m, Notice::CallResponse { voice_chat: chat, from: FRIEND, accepted: true });
        }
        for accepted in [false, false, true] {
            notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted });
        }
        let rejected = reply(&mut m, Reply::Requested(Ok(55)));
        let replay = notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true });
        assert!(!replay.iter().any(|a| matches!(a, Action::Report { .. })),
            "post-assignment accept revived the refused chat: {replay:?}");
        assert_eq!(rejected, [
            Action::Transmit(false), Action::StopEngine, Action::EndCall(refused),
            Action::Ended(CallEnd::Declined), Action::Ring(false),
        ], "the assigned, explicitly refused call must stop before any replayed accept can report it");
        assert!(m.call_scope().is_none());
        assert!(m.grant_microphone(refused).is_empty());
        assert!(m.handle_call(refused, Input::Reply(Reply::Reported(Ok(())))).is_empty());

        // The same peer can still be contacted afresh, but it is listen-only
        // until a current explicit grant. A late held sample is not consent.
        assert_eq!(op(&mut m, VoiceOp::CallFriend(FRIEND)), [Action::Connect]);
        let fresh = m.call_scope().unwrap();
        assert_eq!(fresh.target, refused.target);
        assert_ne!(fresh.generation, refused.generation);
        assert!(link_up(&mut m).contains(&Action::RequestCall(FRIEND)));
        reply(&mut m, Reply::Requested(Ok(56)));
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 56, from: FRIEND, accepted: true })
            .contains(&Action::Report { voice_chat: 56, session: SESSION }));
        assert!(reply(&mut m, Reply::Reported(Ok(()))).contains(&Action::Transmit(false)));
        assert!(m.muted() && !m.microphone_authorized());
        let new_edge = TalkingGeneration { capture_generation: 9, key_epoch: 7, ..held };
        assert!(!m.apply_current_talking(fresh, sample(held), new_edge));
        assert!(m.apply_current_talking(fresh, sample(new_edge), new_edge) && !marked(&m, ME_ID));
        m.settings.readback.capture = Some((fresh, 9));
        assert!(m.grant_microphone(fresh).contains(&Action::Transmit(true)));
        assert!(m.apply_current_talking(fresh, sample(new_edge), new_edge) && marked(&m, ME_ID));
        assert!(m.handle_call(fresh, Input::Engine(EngineEvent::MediaLost)).contains(&Action::Transmit(false)));
        assert!(!m.microphone_authorized() && !marked(&m, ME_ID));
        assert!(!m.handle_call(fresh, Input::Engine(EngineEvent::MediaBack)).contains(&Action::Transmit(true)));
        // The engine's current sample is no longer the pre-loss held edge.
        // Even an explicit regrant cannot make an old positive or release fresh.
        let after_loss = TalkingGeneration { capture_generation: 10, key_epoch: 11, ..new_edge };
        assert!(!m.apply_current_talking(fresh, sample(new_edge), after_loss));
        assert!(m.apply_current_talking(fresh, sample(after_loss), after_loss) && !marked(&m, ME_ID));
        m.settings.readback.capture = Some((fresh, 10));
        assert!(m.grant_microphone(fresh).contains(&Action::Transmit(true)));
        assert!(!m.apply_current_talking(fresh, sample(new_edge), after_loss));
        assert!(m.apply_current_talking(fresh, sample(after_loss), after_loss) && marked(&m, ME_ID));
        assert!(op(&mut m, VoiceOp::SetMuted(true)).contains(&Action::Transmit(false)));
        assert!(m.apply_current_talking(fresh, sample(after_loss), after_loss) && !marked(&m, ME_ID));
        assert!(m.muted() && !m.microphone_authorized());
    }

    #[test]
    fn w53_ptt_early_response_overflow_preserves_known_ids_and_rejects_ambiguity() {
        // Nonmatching negatives may not override a retained exact accept;
        // an unassigned positive alone does not create a refusal fence.
        for (negatives, assigned, expect_report, expect_failure) in [
            (vec![90, 91], 60, true, false),
            (vec![90], 56, false, false),
            (vec![], 56, false, false),
            (vec![90, 91], 56, false, false),
            ((90..99).collect(), 60, true, false),
            ((90..99).collect(), 56, false, true),
        ] {
            let mut m = scoped_machine();
            op(&mut m, VoiceOp::CallFriend(FRIEND));
            let call = m.call_scope().unwrap();
            link_up(&mut m);
            for chat in 60..68 {
                notice(&mut m, Notice::CallResponse { voice_chat: chat, from: FRIEND, accepted: true });
            }
            for chat in negatives {
                notice(&mut m, Notice::CallResponse { voice_chat: chat, from: FRIEND, accepted: false });
            }
            notice(&mut m, Notice::CallResponse { voice_chat: 99, from: FRIEND, accepted: true });
            let actions = reply(&mut m, Reply::Requested(Ok(assigned)));
            assert_eq!(actions.contains(&Action::Report { voice_chat: assigned, session: SESSION }), expect_report);
            assert_eq!(actions.iter().any(|a| matches!(a, Action::Ended(CallEnd::Failed(_)))), expect_failure);
            assert!(m.muted() && !m.microphone_authorized());
            if expect_failure {
                assert_eq!(&actions[..2], [Action::Transmit(false), Action::StopEngine]);
                assert!(m.call_scope().is_none() && m.grant_microphone(call).is_empty());
            } else if !expect_report {
                assert!(notice(&mut m, Notice::CallResponse { voice_chat: assigned, from: FRIEND, accepted: true })
                    .contains(&Action::Report { voice_chat: assigned, session: SESSION }));
            }
        }
    }

    #[test]
    fn m29d_refused_early_friend_response_cannot_be_revived_by_accept() {
        for first in [false, true] {
            let mut m = scoped_machine();
            assert_eq!(op(&mut m, VoiceOp::CallFriend(FRIEND)), [Action::Connect]);
            let scope = m.call_scope().unwrap();
            link_up(&mut m);
            assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: first }).is_empty());
            // The bounded holding area remains full; a refusal for a held
            // identity must still take effect without accepting additional IDs.
            for voice_chat in 60..67 {
                assert!(notice(&mut m, Notice::CallResponse { voice_chat, from: FRIEND, accepted: true }).is_empty());
            }
            assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: !first }).is_empty());
            assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true }).is_empty());
            let actions = reply(&mut m, Reply::Requested(Ok(55)));
            assert_eq!(actions, [
                Action::Transmit(false), Action::StopEngine, Action::EndCall(scope),
                Action::Ended(CallEnd::Declined), Action::Ring(false),
            ]);
            assert!(m.call_scope().is_none() && m.muted() && !m.microphone_authorized());
            assert!(m.handle_call(scope, Input::Reply(Reply::Reported(Ok(())))).is_empty());
            assert!(m.grant_microphone(scope).is_empty());
        }
    }

    #[test]
    fn m29d_friend_refusal_during_report_retires_only_the_exact_outgoing_attempt() {
        let mut m = scoped_machine();
        op(&mut m, VoiceOp::CallFriend(FRIEND));
        let old = m.call_scope().unwrap();
        link_up(&mut m);
        reply(&mut m, Reply::Requested(Ok(55)));
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true })
            .contains(&Action::Report { voice_chat: 55, session: SESSION }));
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 56, from: FRIEND, accepted: false }).is_empty());
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: OTHER, accepted: false }).is_empty());
        assert_eq!(phase(&m), Some(CallPhase::Connecting));
        assert_eq!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: false }), [
            Action::Transmit(false), Action::StopEngine, Action::EndCall(old), Action::Ended(CallEnd::Declined),
        ]);
        assert!(m.handle_call(old, Input::Reply(Reply::Reported(Ok(())))).is_empty());

        op(&mut m, VoiceOp::CallFriend(FRIEND));
        let fresh = m.call_scope().unwrap();
        link_up(&mut m);
        reply(&mut m, Reply::Requested(Ok(56)));
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: false }).is_empty());
        notice(&mut m, Notice::CallResponse { voice_chat: 56, from: FRIEND, accepted: true });
        reply(&mut m, Reply::Reported(Ok(())));
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 56, from: FRIEND, accepted: false }).is_empty());
        assert_eq!(m.call_scope(), Some(fresh));
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        assert!(!m.microphone_authorized());
    }

    #[test]
    fn voice_machine_ptt_start_preserves_the_configured_key() {
        let session = VoiceSessionScope { account: ME_ID, epoch: 1 };
        for (enabled, key, expected) in [
            (false, "Space", None),
            (false, "", None),
            (false, "Nope", None),
            (true, "Space", Some("Space")),
            (true, "", Some("")),
            (true, "Nope", Some("Nope")),
        ] {
            let settings = VoiceSettings {
                push_to_talk: enabled,
                push_to_talk_key: key.into(),
                ..VoiceSettings::default()
            };
            let mut m = Machine::new(ME_ID, settings);
            m.bind_session(session);
            assert_eq!(m.handle_session(session, Input::Op(VoiceOp::CallFriend(FRIEND))), [Action::Connect]);
            let call = m.call_scope().unwrap();
            assert_eq!(
                m.handle_call(call, Input::Reply(Reply::Offer(Ok("answer".into())))),
                [Action::StartEngine { answer: "answer".into() }],
            );
            assert_eq!(m.push_to_talk().as_deref(), expected, "enabled={enabled}, key={key:?}");
            assert!(m.muted());
            assert!(!m.microphone_authorized());
        }
    }

    #[test]
    fn voice_machine_ptt_settings_switch_without_unmuting() {
        let session = VoiceSessionScope { account: ME_ID, epoch: 1 };
        let mut m = Machine::new(ME_ID, VoiceSettings {
            push_to_talk: false,
            push_to_talk_key: "Space".into(),
            ..VoiceSettings::default()
        });
        m.bind_session(session);
        assert_eq!(m.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 10, room: 20 })), [Action::Connect]);
        let call = m.call_scope().unwrap();
        m.handle_call(call, Input::Reply(Reply::Offer(Ok("answer".into()))));
        m.handle_call(call, Input::Engine(EngineEvent::Connected));
        m.handle_call(call, Input::Notice(Notice::SessionConnected(SESSION)));
        m.handle_call(call, Input::Reply(Reply::Joined(Ok(77))));
        assert_eq!(m.handle_call(call, Input::Reply(Reply::Reported(Ok(())))), [
            Action::Transmit(false),
            Action::SendStatus { voice_chat: 77, muted: true, deaf: false, no_mic: true },
        ]);
        for (enabled, key, expected) in [
            (true, "Space", Some("Space")),
            (true, "Nope", Some("Nope")),
            (true, "", Some("")),
            (true, "Tab", Some("Tab")),
            (false, "Tab", None),
        ] {
            let mut settings = m.settings.clone();
            settings.push_to_talk = enabled;
            settings.push_to_talk_key = key.into();
            assert_eq!(
                m.handle_session(session, Input::Op(VoiceOp::SetSettings(settings))),
                [Action::PushToTalk(expected.map(str::to_owned)), Action::SaveSettings],
            );
            assert_eq!(m.push_to_talk().as_deref(), expected);
            assert_eq!(m.call_scope(), Some(call));
            assert!(m.muted());
            assert!(!m.microphone_authorized());
        }
    }

    #[test]
    fn voice_machine_ptt_replacement_rejects_stale_generation() {
        let session = VoiceSessionScope { account: ME_ID, epoch: 1 };
        let mut m = Machine::new(ME_ID, VoiceSettings {
            push_to_talk: true,
            push_to_talk_key: "Space".into(),
            ..VoiceSettings::default()
        });
        m.bind_session(session);
        m.handle_session(session, Input::Op(VoiceOp::CallFriend(FRIEND)));
        let old = m.call_scope().unwrap();
        m.grant_microphone(old);
        assert!(m.microphone_authorized());
        let left = m.handle_session(session, Input::Op(VoiceOp::Leave));
        assert_eq!(left, [Action::Transmit(false), Action::StopEngine, Action::Ended(CallEnd::Finished)]);

        let mut settings = m.settings.clone();
        settings.push_to_talk_key = "Nope".into();
        assert_eq!(
            m.handle_session(session, Input::Op(VoiceOp::SetSettings(settings))),
            [Action::SaveSettings],
        );
        assert_eq!(m.handle_session(session, Input::Op(VoiceOp::CallFriend(FRIEND))), [Action::Connect]);
        let next = m.call_scope().unwrap();
        assert_eq!((next.session, next.target), (old.session, old.target));
        assert!(next.generation > old.generation);
        assert!(m.handle_call(old, Input::Reply(Reply::Offer(Ok("stale".into())))).is_empty());
        assert!(m.handle_call(old, Input::Engine(EngineEvent::Connected)).is_empty());
        assert!(m.handle_call(old, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert_eq!(
            m.handle_call(next, Input::Reply(Reply::Offer(Ok("fresh".into())))),
            [Action::StartEngine { answer: "fresh".into() }],
        );
        assert_eq!(m.push_to_talk().as_deref(), Some("Nope"));
        assert!(m.muted());
        assert!(!m.microphone_authorized());
    }

    #[test]
    fn m46t_same_room_reentry_retires_old_report_and_keeps_local_mutes_after_output_loss() {
        let mut m = scoped_machine();
        let room = VoiceOp::JoinRoom { group: 10, room: 20 };
        m.settings.people_muted.insert(FRIEND);
        m.settings.set_volume(FRIEND, 0.5);

        assert_eq!(op(&mut m, room.clone()), [Action::Connect]);
        let old = m.call_scope().unwrap();
        assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
        assert_eq!(reply(&mut m, Reply::Joined(Ok(77))), [Action::Report { voice_chat: 77, session: SESSION }]);
        assert_eq!(op(&mut m, VoiceOp::Leave), [
            Action::Transmit(false), Action::StopEngine, Action::RetireRoom(old),
            Action::Ended(CallEnd::Finished),
        ]);

        assert_eq!(op(&mut m, room.clone()), [Action::Connect]);
        assert!(op(&mut m, room).is_empty(), "a repeated tap must not replace this attempt");
        let fresh = m.call_scope().unwrap();
        assert_eq!((fresh.session, fresh.target), (old.session, old.target));
        assert!(fresh.generation > old.generation);
        assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
        assert!(m.handle_call(old, Input::Reply(Reply::Joined(Ok(77)))).is_empty());
        assert!(m.expects_chat_receipt(fresh, true));
        assert_eq!(reply(&mut m, Reply::Joined(Ok(78))), [Action::Report { voice_chat: 78, session: SESSION }]);
        for stale in [
            Input::Reply(Reply::Reported(Ok(()))),
            Input::Reply(Reply::Reported(Err("old report failure".into()))),
            Input::Engine(EngineEvent::Failed("old engine closed".into())),
        ] {
            assert!(m.handle_call(old, stale).is_empty());
        }
        assert_eq!(phase(&m), Some(CallPhase::Connecting));
        assert!(m.muted() && !m.microphone_authorized());
        assert_eq!(reply(&mut m, Reply::Reported(Ok(()))), [
            Action::Transmit(false),
            Action::SendStatus { voice_chat: 78, muted: true, deaf: false, no_mic: true },
        ]);
        assert!(reply(&mut m, Reply::Reported(Ok(()))).is_empty());

        let member = ReceiveMember { who: FRIEND, revision: 1, ssrc: 500, gain: 0.5, muted: true };
        assert_eq!(notice(&mut m, Notice::Remote {
            kind: "answer".into(), version: 1, streams: vec![(500, 2)],
        }), [Action::RefreshReceive]);
        assert_eq!(m.receive_members(), [member.clone()]);

        m.handle_call(fresh, Input::Engine(EngineEvent::NoSpeakers("output unavailable".into())));
        assert!(m.handle_call(fresh, Input::Engine(EngineEvent::MediaLost)).contains(&Action::Transmit(false)));
        assert_eq!(phase(&m), Some(CallPhase::Reconnecting));
        assert!(m.receive_members().is_empty());
        assert!(!m.confirmed_device(old, false) && !m.confirmed_device(fresh, false));
        assert!(m.handle_call(old, Input::Engine(EngineEvent::MediaBack)).is_empty());
        assert_eq!(phase(&m), Some(CallPhase::Reconnecting));
        let back = m.handle_call(fresh, Input::Engine(EngineEvent::MediaBack));
        assert_eq!(back, [
            Action::RefreshReceive,
            Action::SendStatus { voice_chat: 78, muted: true, deaf: false, no_mic: true },
        ]);
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        assert!(!m.confirmed_device(old, false));
        assert_eq!(m.state().call.unwrap().speaker_problem.as_deref(), Some("output unavailable"));
        assert!(m.confirmed_device(fresh, false));
        assert!(m.state().call.unwrap().speaker_problem.is_none());
        assert_eq!(m.receive_members(), [member]);
        assert!(m.muted() && !m.microphone_authorized());

        let failure = Input::Engine(EngineEvent::Failed("current transport closed".into()));
        assert_eq!(m.handle_call(fresh, failure.clone()), [
            Action::Transmit(false), Action::StopEngine, Action::RetireRoom(fresh),
            Action::Ended(CallEnd::Failed("current transport closed".into())),
        ]);
        assert!(m.handle_call(fresh, failure).is_empty());
        assert!(m.call_scope().is_none() && m.settings.muted_for_me(FRIEND));
    }

    #[test]
    fn m51h_replacement_report_during_loss_recovers_receive_without_reviving_old_call() {
        let mut m = scoped_machine();
        let session = m.session_scope().unwrap();
        assert_eq!(op(&mut m, VoiceOp::CallFriend(FRIEND)), [Action::Connect]);
        let retired = m.call_scope().unwrap();
        assert!(link_up(&mut m).contains(&Action::RequestCall(FRIEND)));
        reply(&mut m, Reply::Requested(Ok(55)));
        assert!(notice(&mut m, Notice::CallResponse { voice_chat: 55, from: FRIEND, accepted: true })
            .contains(&Action::Report { voice_chat: 55, session: SESSION }));
        assert!(m.grant_microphone(retired).is_empty());
        assert!(m.microphone_authorized());
        let switched = op(&mut m, VoiceOp::JoinRoom { group: 10, room: 20 });
        assert_eq!(switched, [
            Action::Transmit(false), Action::StopEngine, Action::EndCall(retired),
            Action::Ended(CallEnd::Finished), Action::Connect,
        ]);

        let next = m.call_scope().unwrap();
        assert_eq!(next.target, ROOM);
        assert!(m.muted() && !m.microphone_authorized());
        assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
        assert_eq!(reply(&mut m, Reply::Joined(Ok(77))), [Action::Report { voice_chat: 77, session: SESSION }]);
        notice(&mut m, Notice::Remote {
            kind: "answer".into(), version: 1, streams: vec![(500, 2)],
        });
        assert!(m.grant_microphone(next).is_empty());
        assert!(m.microphone_authorized());
        assert_eq!(m.handle_call(next, Input::Engine(EngineEvent::MediaLost)), [Action::Transmit(false)]);
        for stale in [
            Input::Engine(EngineEvent::Connected), Input::Engine(EngineEvent::MediaBack),
            Input::Engine(EngineEvent::NoSpeakers("old output".into())),
            Input::Engine(EngineEvent::Failed("old terminal".into())),
            Input::Reply(Reply::Reported(Ok(()))),
        ] {
            assert!(m.handle_call(retired, stale).is_empty());
        }
        assert!(m.handle_session(session, Input::Notice(Notice::Ended { voice_chat: 55 })).is_empty());
        assert_eq!(m.call_scope(), Some(next));
        assert_eq!(phase(&m), Some(CallPhase::Connecting));
        assert!(m.state().call.unwrap().speaker_problem.is_none());
        assert!(m.receive_members().is_empty());
        assert!(m.muted() && !m.microphone_authorized());
        assert!(m.grant_microphone(next).is_empty());
        assert!(!m.microphone_authorized());

        let report = reply(&mut m, Reply::Reported(Ok(())));
        assert!(report.contains(&Action::Transmit(false)) && !report.contains(&Action::Transmit(true)));
        assert_eq!(phase(&m), Some(CallPhase::Reconnecting));
        assert!(m.receive_members().is_empty());
        assert!(!m.confirmed_device(next, false));
        assert_eq!(m.handle_call(next, Input::Engine(EngineEvent::MediaBack)), [
            Action::RefreshReceive,
            Action::SendStatus { voice_chat: 77, muted: true, deaf: false, no_mic: true },
        ]);
        assert_eq!(phase(&m), Some(CallPhase::InCall));
        assert_eq!(m.receive_members().iter().map(|m| m.ssrc).collect::<Vec<_>>(), [500]);
        assert!(m.confirmed_device(next, false));
        assert!(m.muted() && !m.microphone_authorized());

        let rejoin = m.handle_session(session, Input::Notice(Notice::Rejoin { group: 10, room: 20 }));
        assert_eq!(rejoin, [Action::Transmit(false), Action::StopEngine, Action::Connect]);
        let rejoined = m.call_scope().unwrap();
        assert_eq!(rejoined.target, next.target);
        assert_ne!(rejoined.generation, next.generation);
        assert!(m.handle_call(next, Input::Engine(EngineEvent::MediaLost)).is_empty());
        assert!(m.handle_call(next, Input::Engine(EngineEvent::MediaBack)).is_empty());
        assert!(m.handle_call(next, Input::Engine(EngineEvent::Failed("old room closed".into()))).is_empty());
        assert!(m.handle_session(session, Input::Notice(Notice::Ended { voice_chat: 77 })).is_empty());
        assert!(m.receive_members().is_empty());
        assert!(m.muted() && !m.microphone_authorized());
        assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
        assert_eq!(reply(&mut m, Reply::Joined(Ok(78))), [Action::Report { voice_chat: 78, session: SESSION }]);
        assert_eq!(reply(&mut m, Reply::Reported(Ok(()))), [
            Action::Transmit(false), Action::SendStatus { voice_chat: 78, muted: true, deaf: false, no_mic: true },
        ]);
        assert!(m.grant_microphone(rejoined).contains(&Action::Transmit(true)), "only fresh consent on the new visit can transmit");
    }
    #[test]
    fn m54w_crossed_end_timeout_and_device_receipts_cannot_retire_replacement() {
        // Each case uses the authenticated reducer, including exact terminal
        // actions. The runner settles peer cleanup and rejects unbound wire
        // IDs before dispatch; this test does not simulate such a receipt.
        for mode in 0..3 {
            let mut m = scoped_machine();
            let session = m.session_scope().unwrap();
            let old;
            if mode == 2 {
                assert_eq!(op(&mut m, VoiceOp::CallFriend(FRIEND)), [Action::Connect]);
                old = m.call_scope().unwrap();
                assert!(link_up(&mut m).contains(&Action::RingTimer));
                assert!(reply(&mut m, Reply::Requested(Ok(55))).is_empty());
                assert_eq!(phase(&m), Some(CallPhase::Ringing));
            } else {
                in_friend(&mut m);
                old = m.call_scope().unwrap();
                assert!(m.grant_microphone(old).contains(&Action::Transmit(true)));
                assert!(m.handle_call(old, Input::Engine(
                    EngineEvent::NoSpeakers("synthetic old route".into()))).is_empty());
            }

            let old_end = Notice::Ended { voice_chat: 55 };
            let closed = match mode {
                0 => op(&mut m, VoiceOp::Leave),
                1 => notice(&mut m, old_end.clone()),
                _ => m.handle_call(old, Input::RingTimeout),
            };
            let why = if mode == 2 { CallEnd::NoAnswer } else { CallEnd::Finished };
            let terminal = if mode == 1 { Action::FriendEndedRemotely(old) } else { Action::EndCall(old) };
            let mut expected = vec![
                Action::Transmit(false), Action::StopEngine, terminal, Action::Ended(why),
            ];
            if mode == 2 { expected.push(Action::Ring(false)); }
            assert_eq!(closed, expected);
            // The other side's hangup and an already queued timeout settle
            // only the original attempt. No second StopEngine or EndCall.
            assert!(op(&mut m, VoiceOp::Leave).is_empty());
            assert!(notice(&mut m, old_end.clone()).is_empty());
            assert!(m.handle_call(old, Input::RingTimeout).is_empty());
            assert!(m.call_scope().is_none() && !m.microphone_authorized());

            let retiring = Notice::CallRequested { voice_chat: 56, from: OTHER };
            let arriving = Notice::CallRequested { voice_chat: 57, from: FRIEND };
            assert_eq!(notice(&mut m, retiring.clone()), [Action::Ring(true)]);
            let expired = m.invitation(OTHER).unwrap();
            assert!(notice(&mut m, arriving).is_empty());
            let fresh = m.invitation(FRIEND).unwrap();
            assert!(m.retire_invite(session, expired).is_empty(),
                "expiring one invite must not silence its live neighbor");
            assert!(notice(&mut m, retiring).is_empty());
            assert!(m.invitation(OTHER).is_none());
            assert!(m.retire_invite(session, expired).is_empty());
            assert!(op(&mut m, VoiceOp::Accept(expired)).is_empty());
            assert!(op(&mut m, VoiceOp::Decline(expired)).is_empty());
            assert_eq!(m.invitation(FRIEND), Some(fresh));

            assert_eq!(op(&mut m, VoiceOp::Accept(fresh)), [
                Action::AnswerCall { friend: FRIEND, voice_chat: 57, accept: true },
                Action::Ring(false),
            ]);
            let new = m.call_scope().unwrap();
            assert_eq!((new.session, new.target), (old.session, old.target));
            assert_ne!(new.generation, old.generation);
            assert!(reply(&mut m, Reply::Reported(Ok(()))).is_empty(),
                "an Answer receipt is outstanding, not Report");
            assert_eq!(reply(&mut m, Reply::Answered(Ok(()))), [Action::Connect]);
            assert_eq!(link_up(&mut m), [Action::Report { voice_chat: 57, session: SESSION }]);
            for stale in [
                Input::Reply(Reply::Reported(Ok(()))),
                Input::Reply(Reply::Reported(Err("late report".into()))),
                Input::Engine(EngineEvent::Failed("late transport".into())),
                Input::Engine(EngineEvent::Connected),
                Input::RingTimeout,
            ] {
                assert!(m.handle_call(old, stale).is_empty());
            }
            assert!(notice(&mut m, old_end.clone()).is_empty());
            assert!(notice(&mut m, Notice::Ended { voice_chat: expired.voice_chat }).is_empty());
            assert!(notice(&mut m, Notice::CallResponse {
                voice_chat: 55, from: FRIEND, accepted: true,
            }).is_empty());
            assert_eq!(phase(&m), Some(CallPhase::Connecting));
            assert_eq!(m.call_scope(), Some(new));
            assert!(m.muted() && !m.microphone_authorized());
            assert_eq!(reply(&mut m, Reply::Reported(Ok(()))), [
                Action::Transmit(false),
                Action::SendStatus { voice_chat: 57, muted: true, deaf: false, no_mic: true },
            ]);

            // Real actor route-confirmation entry points, only synthetic
            // failures and fresh/old scopes, no physical audio engagement.
            assert!(m.handle_call(new, Input::Engine(
                EngineEvent::NoSpeakers("synthetic new route".into()))).is_empty());
            assert!(!m.confirmed_device(old, false));
            assert!(!m.confirmed_device(new, true));
            assert_eq!(m.state().call.unwrap().speaker_problem.as_deref(), Some("synthetic new route"));
            assert!(m.handle_call(old, Input::Engine(EngineEvent::NoSpeakers("late old route".into()))).is_empty());
            assert_eq!(m.state().call.unwrap().speaker_problem.as_deref(), Some("synthetic new route"));
            assert!(m.confirmed_device(new, false));
            assert!(m.state().call.unwrap().speaker_problem.is_none());
            assert!(m.confirmed_input_capture(old).is_none());
            assert!(m.confirmed_input_capture(new).is_none(), "a route is not capture consent");
            assert!(m.muted() && !m.microphone_authorized());
            assert!(m.grant_microphone(old).is_empty());

            // The actual current call can still end normally; a duplicate
            // remote terminal notification cannot acquire a second action.
            assert_eq!(notice(&mut m, Notice::Ended { voice_chat: 57 }), [
                Action::Transmit(false), Action::StopEngine, Action::FriendEndedRemotely(new),
                Action::Ended(CallEnd::Finished),
            ]);
            assert!(op(&mut m, VoiceOp::Leave).is_empty());
            assert!(m.handle_call(new, Input::RingTimeout).is_empty());
            assert!(m.call_scope().is_none() && m.state().incoming_tickets.is_empty());
        }
    }


    #[test]
    fn w53_m57f_room_attempt_terminal_is_not_media_recovery_or_consent() {
        let open = VoiceOp::JoinRoom { group: 10, room: 20 };
        for end in 0..3 {
            let mut m = scoped_machine();
            let origin = m.session_scope().unwrap();
            assert_eq!(op(&mut m, open.clone()), [Action::Connect]);
            let old = m.call_scope().unwrap();
            assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
            // A pending call can hold explicit intent for *itself* only.
            assert!(m.grant_microphone(old).is_empty());
            assert!(m.microphone_authorized());
            let stopped = match end {
                0 => m.handle_call(old, Input::Reply(Reply::Joined(Err("room rejected".into())))),
                1 => m.handle_session(origin, Input::Op(VoiceOp::Leave)),
                _ => m.handle_session(origin, Input::Disconnected),
            };
            let mut expected = vec![Action::Transmit(false), Action::StopEngine];
            if end < 2 { expected.push(Action::RetireRoom(old)); }
            expected.push(Action::Ended(match end {
                0 => CallEnd::Failed("room rejected".into()),
                1 => CallEnd::Finished,
                _ => CallEnd::Failed("The connection to Steam was lost".into()),
            }));
            assert_eq!(stopped, expected);
            assert_eq!(phase(&m), None);
            assert!(m.muted() && !m.microphone_authorized());
            assert!(m.handle_call(old, Input::Engine(EngineEvent::MediaBack)).is_empty());
            assert!(m.handle_session(origin, Input::Notice(Notice::Rejoin { group: 10, room: 20 })).is_empty());

            if end == 2 {
                let next = VoiceSessionScope { epoch: origin.epoch + 1, ..origin };
                assert!(m.bind_session(next).is_empty());
            }
            let session = m.session_scope().unwrap();
            assert_eq!(op(&mut m, open.clone()), [Action::Connect]);
            let current = m.call_scope().unwrap();
            assert_eq!(current.target, old.target);
            assert_ne!(current, old);
            assert_eq!(link_up(&mut m), [Action::JoinRoom { group: 10, room: 20 }]);
            assert!(m.grant_microphone(current).is_empty());
            assert!(m.microphone_authorized());
            assert_eq!(m.handle_call(current, Input::Engine(EngineEvent::MediaLost)), [Action::Transmit(false)]);
            assert!(m.handle_call(old, Input::Reply(Reply::Joined(Ok(77)))).is_empty());
            assert!(m.handle_call(old, Input::Reply(Reply::Joined(Err("late rejection".into())))).is_empty());
            assert!(m.expects_chat_receipt(current, true));
            assert_eq!(phase(&m), Some(CallPhase::Connecting));
            assert_eq!(m.handle_call(current, Input::Reply(Reply::Joined(Ok(78)))), [
                Action::Report { voice_chat: 78, session: SESSION },
            ]);
            assert!(m.handle_call(old, Input::Reply(Reply::Reported(Err("late report failure".into())))).is_empty());
            assert_eq!(m.handle_call(current, Input::Reply(Reply::Reported(Ok(())))), [
                Action::Transmit(false),
                Action::SendStatus { voice_chat: 78, muted: true, deaf: false, no_mic: true },
            ]);
            assert_eq!(phase(&m), Some(CallPhase::Reconnecting));
            assert!(m.handle_call(old, Input::Engine(EngineEvent::MediaBack)).is_empty());
            assert!(m.handle_call(old, Input::Op(VoiceOp::SetMuted(false))).is_empty());
            assert_eq!(phase(&m), Some(CallPhase::Reconnecting));
            assert!(m.muted() && !m.microphone_authorized());
            if end == 2 {
                assert!(m.handle_session(origin, Input::Disconnected).is_empty());
            }
            assert_eq!(m.handle_session(session, Input::Op(open.clone())), []);
            assert_eq!(m.handle_call(current, Input::Engine(EngineEvent::MediaBack)), [
                Action::RefreshReceive,
                Action::SendStatus { voice_chat: 78, muted: true, deaf: false, no_mic: true },
            ]);
            assert_eq!(phase(&m), Some(CallPhase::InCall));
            assert_eq!(m.call_scope(), Some(current));
            assert!(m.handle_call(current, Input::Engine(EngineEvent::MediaBack)).is_empty());
            assert!(m.muted() && !m.microphone_authorized());
            assert!(m.confirmed_input_capture(current).is_none());
            assert!(m.grant_microphone(current).contains(&Action::Transmit(true)));
            assert!(m.microphone_authorized());
        }
    }
}
