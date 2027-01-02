// SPDX-License-Identifier: MIT
// Ported from madonchik123/SteamInRust at 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8, crates/client/src/voice/mod.rs.
// Original MIT notice follows.
// MIT License
//
// Copyright (c) 2026 SteamInRust contributors
//
// Permission is hereby granted, free of charge, to any person obtaining a copy
// of this software and associated documentation files (the "Software"), to deal
// in the Software without restriction, including without limitation the rights
// to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
// copies of the Software, and to permit persons to whom the Software is
// furnished to do so, subject to the following conditions:
//
// The above copyright notice and this permission notice shall be included in all
// copies or substantial portions of the Software.
//
// THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
// IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
// FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
// AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
// LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
// OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
// SOFTWARE.
//
// Steam and the Steam logo are trademarks of Valve Corporation. SteamInRust is
// not affiliated with, endorsed or sponsored by Valve Corporation.

//! CM signalling for real Steam friend and room voice. No demo or probe.
//! Every asynchronous result belongs to its originating session and call.

mod machine;
mod duplex;
pub mod local_monitor;

pub use ::voice::ptt;

use crate::{Event, Sink, chat_groups::ActiveGroups};
use machine::{Action, Input, Machine, Notice, Reply, Session};
use model::SteamId;
use model::voice::{
    AudioDevice, CallEnd, CallPhase, CallTarget, VoiceCallScope, VoiceEvent, VoiceOp,
    VoiceInviteTicket, VoiceRoomTicket, VoiceSessionScope, VoiceSettings, VoiceSettingsChange,
    VoicePersistField, VoiceSettingsOutcome, VoiceSettingsReceipt, VoiceSettingsTicket, VoiceState,
};
use net::{Connection, Packet};
use proto::webui::*;
use proto::{
    CChatRoomJoinVoiceChatRequest, CChatRoomJoinVoiceChatResponse, CChatRoomLeaveVoiceChatRequest,
    CChatRoomLeaveVoiceChatResponse, CChatRoomNotifyShouldRejoinChatRoomVoiceChatNotification,
};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::net::Ipv4Addr;
use std::sync::{
    Arc, Mutex, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;
use tokio::sync::mpsc;
use voice::ring::Ringer;
use voice::{Description, Engine, EngineConfig, Link};
use voice::engine::{InputCaptureContext, InputCaptureProof, MemberMixReadback, ReceiveMember, TalkingGeneration};

const RING_TIMEOUT: Duration = Duration::from_secs(300);
const SETUP_TIMEOUT: Duration = Duration::from_secs(25);
const SAVE_DELAY: Duration = Duration::from_millis(500);
// One latest-only status notice; never a queue of historical toggles.
const STATUS_RETRY_MAX: u8 = 4; // first enqueue + at most three retries
const STATUS_RETRY_WINDOW: Duration = Duration::from_secs(2);
const STATUS_RETRY_BASE: Duration = Duration::from_millis(150);
const VOICE_TRANSPORT_LOST: &str = "The connection to Steam was lost";

fn voice_transport_live(conn: &Connection, scope: VoiceSessionScope) -> bool {
    !conn.is_closed() && conn.is_logged_on() && conn.steam_id() == scope.account
}
const MAX_INVITES: usize = 8;
const MAX_SUPERSEDED: usize = 64;
// Voice is re-created for each authenticated CM transport by J1.
static NEXT_SESSION_EPOCH: AtomicU64 = AtomicU64::new(0);

/// Local delivery only. Even a processed Leave is not a remote hangup
/// receipt. Authoritative call state and the room/friend wire barriers
/// continue to govern retirement and subsequent calls.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LeaveStatus {
    Queued,
    Rejected,
    Processing,
    Unconfirmed,
    ProcessedLocally,
}

/// Every click has its own channel, including retries of the same generation.
/// Only the non-cloneable delivery held by that command can publish to it.
#[derive(Clone)]
pub struct LeaveReceipt {
    call: VoiceCallScope,
    result: tokio::sync::watch::Receiver<LeaveStatus>,
}

impl PartialEq for LeaveReceipt {
    fn eq(&self, other: &Self) -> bool {
        self.call == other.call && self.result.same_channel(&other.result)
    }
}

impl LeaveReceipt {
    pub fn status_for(&self, call: VoiceCallScope) -> Option<LeaveStatus> {
        if self.call != call { return None; }
        // A closed channel before execution is a definite non-delivery.
        // Once execution starts, loss of the actor remains unconfirmed.
        let closed = self.result.has_changed().is_err();
        let status = *self.result.borrow();
        Some(match (closed, status) {
            (true, LeaveStatus::Queued) => LeaveStatus::Rejected,
            (true, LeaveStatus::Processing) => LeaveStatus::Unconfirmed,
            _ => status,
        })
    }
}

pub(crate) struct LeaveDelivery {
    pub(crate) call: VoiceCallScope,
    result: tokio::sync::watch::Sender<LeaveStatus>,
}

impl LeaveDelivery {
    pub(crate) fn new(call: VoiceCallScope) -> (Self, LeaveReceipt) {
        let (result, rx) = tokio::sync::watch::channel(LeaveStatus::Queued);
        (Self { call, result }, LeaveReceipt { call, result: rx })
    }

    fn process(self, machine: &mut Machine, leave: impl FnOnce(&mut Machine)) {
        if machine.call_scope() != Some(self.call) { return; }
        self.result.send_replace(LeaveStatus::Processing);
        leave(machine);
        self.result.send_replace(if machine.call_scope() == Some(self.call) {
            LeaveStatus::Rejected
        } else {
            LeaveStatus::ProcessedLocally
        });
    }
}

/// Fixed desktop regression trace. The queue has no runner, network, devices,
/// or user profile. Only the two explicit synthetic Leave clicks are consumed.
#[cfg(feature = "desktop-chat-roster-test")]
#[doc(hidden)]
pub fn replay_group_page_leave(mut draw: impl FnMut(&'static str, &crate::Client, VoiceCallScope)) {
    let session = VoiceSessionScope { account: 0x7f10_0001_0000_000b, epoch: 3 };
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut client = crate::Client::from_sender(tokio::sync::mpsc::unbounded_channel().0);
    client.tx = crate::ClientTx::Engine(tx, Default::default());
    let groups = ActiveGroups::default();
    groups.test_replace_voice_room(22, 8);
    client.voice_rooms.bind(session, groups.clone());
    let mut machine = Machine::new(session.account, VoiceSettings::default());
    machine.bind_session(session);
    machine.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 22, room: 8 }));
    let a = machine.call_scope().unwrap();
    draw("submit", &client, a);
    let first = rx.try_recv().expect("first click enqueued").voice_leave.expect("only a scoped Leave");
    assert_eq!(first.call, a);
    draw("queued", &client, a);
    assert!(rx.try_recv().is_err(), "queued Leave must not retry");
    first.process(&mut machine, |_| {}); // actor retains the same call: an exact rejection
    draw("rejected", &client, a);
    assert!(rx.try_recv().is_err(), "rejection alone must not retry");
    draw("retry", &client, a);
    let second = rx.try_recv().expect("fresh explicit retry").voice_leave.expect("only a scoped Leave");
    assert_eq!(second.call, a);
    second.process(&mut machine, |m| { m.handle_session(session, Input::Op(VoiceOp::Leave)); });
    assert!(machine.call_scope().is_none());
    draw("processed", &client, a); // stale UI still sees A as InCall
    groups.test_replace_voice_room(23, 8);
    draw("revoked", &client, a); // same stale UI, now without its lease
    machine.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 23, room: 8 }));
    let b = machine.call_scope().unwrap();
    assert_ne!(a, b);
    draw("replacement", &client, b);
    assert!(rx.try_recv().is_err(), "no duplicate Leave, rejoin or media command");
}

/// One originating room submission. A room lease alone can be reused by several explicit attempts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RoomJoinStatus {
    Queued,
    Preparing(VoiceCallScope),
    Submitted(VoiceCallScope),
    Admitted(VoiceCallScope),
    Rejected(Option<VoiceCallScope>),
    Retired(VoiceCallScope),
    Unconfirmed(VoiceCallScope),
}

#[derive(Clone)]
pub struct RoomJoinReceipt {
    ticket: VoiceRoomTicket,
    result: tokio::sync::watch::Receiver<RoomJoinStatus>,
}

impl PartialEq for RoomJoinReceipt {
    fn eq(&self, other: &Self) -> bool {
        self.ticket == other.ticket && self.result.same_channel(&other.result)
    }
}

impl RoomJoinReceipt {
    pub fn status_for(&self, ticket: VoiceRoomTicket) -> Option<RoomJoinStatus> {
        if self.ticket != ticket { return None; }
        let closed = self.result.has_changed().is_err();
        let status = *self.result.borrow();
        Some(match (closed, status) {
            // No sender reached the service, including pre-dispatch retirement.
            (true, RoomJoinStatus::Queued) => RoomJoinStatus::Rejected(None),
            (true, RoomJoinStatus::Preparing(call)) => RoomJoinStatus::Retired(call),
            // Lost after dispatch: ambiguity must never authorize a retry.
            (true, RoomJoinStatus::Submitted(call)) => RoomJoinStatus::Unconfirmed(call),
            _ => status,
        })
    }
}

pub(crate) struct RoomJoinDelivery {
    ticket: VoiceRoomTicket,
    result: tokio::sync::watch::Sender<RoomJoinStatus>,
}

impl RoomJoinDelivery {
    pub(crate) fn new(ticket: VoiceRoomTicket) -> (Self, RoomJoinReceipt) {
        let (result, rx) = tokio::sync::watch::channel(RoomJoinStatus::Queued);
        (Self { ticket, result }, RoomJoinReceipt { ticket, result: rx })
    }

    fn bind(self, call: VoiceCallScope) -> Option<Self> {
        if call.generation == 0 || !self.ticket.identifies(call.session) || self.ticket.target() != call.target {
            return None;
        }
        self.result.send_replace(RoomJoinStatus::Preparing(call));
        Some(self)
    }

    fn retire_before_wire(self, call: VoiceCallScope, failed: bool) {
        if *self.result.borrow() == RoomJoinStatus::Preparing(call) {
            self.result.send_replace(if failed { RoomJoinStatus::Rejected(Some(call)) } else { RoomJoinStatus::Retired(call) });
        }
    }

    fn submit(self, call: VoiceCallScope) -> Option<Self> {
        if *self.result.borrow() != RoomJoinStatus::Preparing(call) { return None; }
        self.result.send_replace(RoomJoinStatus::Submitted(call));
        Some(self)
    }

    fn settle(self, call: VoiceCallScope, wire: RoomJoinResult, current: bool, adopted_chat: Option<u64>) {
        if *self.result.borrow() != RoomJoinStatus::Submitted(call) { return; }
        self.result.send_replace(match wire {
            RoomJoinResult::Unknown => RoomJoinStatus::Unconfirmed(call),
            _ if !current => RoomJoinStatus::Retired(call),
            RoomJoinResult::NotSent | RoomJoinResult::Rejected => RoomJoinStatus::Rejected(Some(call)),
            RoomJoinResult::Joined(id) if adopted_chat == Some(id.get()) => RoomJoinStatus::Admitted(call),
            RoomJoinResult::Joined(_) => RoomJoinStatus::Rejected(Some(call)),
        });
    }
}

enum Msg {
    Connection(Connection, VoiceSessionScope),
    Disconnected(VoiceSessionScope),
    Groups(VoiceSessionScope, ActiveGroups),
    MembershipChanged(VoiceSessionScope),
    JoinRoom(VoiceRoomTicket, Option<RoomJoinDelivery>),
    RejoinRoom(VoiceCallScope, u64, u64),
    Op(VoiceSessionScope, VoiceOp),
    CallOp(VoiceCallScope, VoiceOp, u64, Option<LeaveDelivery>),
    RevokeFriend(VoiceSessionScope, SteamId),
    RevokeRoom(VoiceSessionScope, u64, Option<u64>),
    Notice(VoiceSessionScope, Wire, tokio::time::Instant),
    ForCall(VoiceCallScope, Input),
    EngineEvent(VoiceCallScope, u64, voice::EngineEvent),
    // A wake, not a historical endpoint or a Settings acknowledgement.
    OutputRouteChanged(VoiceCallScope, u64),
    ProcessingReadback(ProcessingStamp, Option<voice::engine::InputProcessingReadback>),
    MemberReadback(VoiceSettingsTicket, u64, bool),
    // Room RPCs outlive the local call; only their originating scope may
    // settle the room fence, never the currently displayed call.
    FriendOpened(VoiceCallScope, FriendOpen, FriendResult),
    FriendEnded(VoiceCallScope, bool),
    RoomJoinSettled(VoiceCallScope, RoomJoinResult, Option<RoomJoinDelivery>),
    RoomLeaveSettled(VoiceCallScope, bool),
    SetupTimeout(VoiceCallScope),
    SaveSettings(SettingsSave),
    DeviceList(VoiceSessionScope, u64, Option<DeviceLists>),
    OfflineDeviceChecked(VoiceSessionScope, u64, bool, Option<String>, bool),
    Shutdown,
}

enum Wire {
    Call(Notice),
    Remote {
        description: String,
        version: u64,
        streams: Vec<(u32, u32)>,
    },
}

#[derive(Default)]
struct Ingress {
    session: Option<VoiceSessionScope>,
    groups: Option<ActiveGroups>,
}

/// Synchronous stop handle: revoke before waiting for queued CM work.
#[derive(Default)]
struct CaptureControl {
    revision: AtomicU64,
    current: Mutex<Option<(VoiceCallScope, Weak<TrackedAudio<Engine>>)>>,
}

impl CaptureControl {
    fn revoke(&self, applies: impl FnOnce(VoiceCallScope) -> bool) {
        self.cut(applies, false);
    }

    // A terminal cut claims the registered call once, including while Leave is queued.
    fn retire(&self, applies: impl FnOnce(VoiceCallScope) -> bool) -> bool {
        self.cut(applies, true)
    }

    fn cut(&self, applies: impl FnOnce(VoiceCallScope) -> bool, terminal: bool) -> bool {
        let mut slot = self.current.lock().unwrap();
        if let Some((scope, engine)) = slot.as_ref()
            && applies(*scope)
        {
            self.revision.fetch_add(1, Ordering::AcqRel);
            if let Some(engine) = engine.upgrade() {
                if terminal { engine.retire_call(); } else { stop_capture(&engine); }
            }
            // A terminal cut also withdraws the call used to pin room moves.
            // A plain mute leaves that registration available.
            if terminal { *slot = None; }
            return true;
        }
        false
    }

    fn ticket(&self) -> u64 {
        self.revision.load(Ordering::Acquire)
    }
}

// A runner may still own a worker while an ingress Leave has already sealed
// its registration. Check that exact worker, not just the call's generation.
fn registered_audio_matches<T>(
    slot: Option<&(VoiceCallScope, Weak<T>)>, call: VoiceCallScope, engine: &Arc<T>,
) -> bool {
    slot.is_some_and(|(owner, weak)| *owner == call && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(engine)))
}

fn stop_capture(engine: &Engine) {
    // V7 synchronously clears consent, join, capture, PCM and egress permits.
    engine.revoke_microphone();
}

/// The session owner keeps this handle and routes only its authenticated CM.
pub struct Voice {
    tx: mpsc::UnboundedSender<Msg>,
    ingress: Mutex<Ingress>,
    epoch: Arc<AtomicU64>,
    capture: Arc<CaptureControl>,
}

impl Voice {
    pub fn spawn(sink: Sink) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let epoch = Arc::new(AtomicU64::new(0));
        let capture = Arc::new(CaptureControl::default());
        tokio::spawn(run(rx, tx.clone(), sink, epoch.clone(), capture.clone()));
        Self {
            tx,
            ingress: Mutex::default(),
            epoch,
            capture,
        }
    }

    /// Bind only a logged-on connection and keep the returned scope with that
    /// connection's packet loop. A same-account reconnect gets another epoch.
    pub fn set_connection(&self, conn: Connection, me: SteamId) -> Option<VoiceSessionScope> {
        if me == 0 || !conn.is_logged_on() || conn.steam_id() != me {
            return None;
        }
        let mut ingress = self.ingress.lock().unwrap();
        let previous = NEXT_SESSION_EPOCH
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_add(1))
            .ok()?;
        let scope = VoiceSessionScope {
            account: me,
            epoch: previous + 1,
        };
        ingress.groups = None;
        ingress.session = Some(scope);
        self.epoch.store(scope.epoch, Ordering::Release);
        self.capture.retire(|_| true);
        local_monitor::bind(scope);
        if self.tx.send(Msg::Connection(conn, scope)).is_err() {
            local_monitor::disconnect(scope);
            ingress.session = None;
            self.epoch.store(0, Ordering::Release);
            return None;
        }
        Some(scope)
    }

    pub fn set_groups(&self, groups: ActiveGroups) {
        let mut ingress = self.ingress.lock().unwrap();
        let Some(scope) = ingress.session else { return; };
        // bind installs exactly one authenticated membership source per transport.
        if ingress.groups.is_none() && self.tx.send(Msg::Groups(scope, groups.clone())).is_ok() {
            ingress.groups = Some(groups);
        }
    }

    /// Use the scoped form in code which may see a retired connection exit.
    pub fn disconnected(&self) {
        self.disconnect(None);
    }

    pub fn disconnected_for(&self, scope: VoiceSessionScope) {
        self.disconnect(Some(scope));
    }

    fn disconnect(&self, expected: Option<VoiceSessionScope>) {
        let mut ingress = self.ingress.lock().unwrap();
        if let Some(scope) = ingress.session
            && expected.is_none_or(|old| old == scope)
        {
            ingress.session = None;
            ingress.groups = None;
            self.epoch.store(0, Ordering::Release);
            self.capture.retire(|call| call.session == scope);
            local_monitor::disconnect(scope);
            let _ = self.tx.send(Msg::Disconnected(scope));
        }
    }

    fn current(&self, make: impl FnOnce(VoiceSessionScope) -> Msg) {
        if let Some(scope) = self.ingress.lock().unwrap().session {
            let _ = self.tx.send(make(scope));
        }
    }

    /// The unscoped front door allows only read or revoke, never placement,
    /// account settings, or microphone authorization.
    pub fn op(&self, op: VoiceOp) {
        if matches!(
            op,
            VoiceOp::Leave | VoiceOp::SetMuted(true) | VoiceOp::ListDevices
        ) {
            self.current(|scope| {
                if matches!(op, VoiceOp::Leave) {
                    self.capture.retire(|call| call.session == scope);
                } else if matches!(op, VoiceOp::SetMuted(true)) {
                    self.capture.revoke(|call| call.session == scope);
                }
                if matches!(&op, VoiceOp::ListDevices) { local_monitor::block(scope); }
                Msg::Op(scope, op)
            });
        }
    }

    /// J1 checks the current friend relationship before the selected action.
    pub fn op_session_scoped(&self, origin: VoiceSessionScope, op: VoiceOp) {
        let ingress = self.ingress.lock().unwrap();
        if ingress.session != Some(origin) { return; }
        if matches!(&op, VoiceOp::Accept(ticket) | VoiceOp::Decline(ticket) if !ticket.identifies(origin)) {
            return;
        }
        if matches!(
            op,
            VoiceOp::CallFriend(_)
                | VoiceOp::Accept(_)
                | VoiceOp::Decline(_)
                | VoiceOp::ListDevices
                | VoiceOp::ChangeSettings { .. }
        ) && ingress.session == Some(origin)
        {
            if matches!(&op, VoiceOp::CallFriend(_) | VoiceOp::Accept(_) | VoiceOp::ListDevices
                | VoiceOp::ChangeSettings { change: VoiceSettingsChange::Input(_) | VoiceSettingsChange::Output(_), .. }) {
                local_monitor::block(origin);
            }
            let _ = self.tx.send(Msg::Op(origin, op));
        }
    }

    /// Only a ticket frozen by the original explicit listening confirmation
    /// may enter the actor. Re-read the same authenticated registry, never
    /// replace an expired ticket with the current lease.
    pub fn join_room_scoped(&self, ticket: VoiceRoomTicket) -> bool {
        self.join_room_with_delivery(ticket, None)
    }

    pub(crate) fn join_room_with_delivery(&self, ticket: VoiceRoomTicket, delivery: Option<RoomJoinDelivery>) -> bool {
        if delivery.as_ref().is_some_and(|d| d.ticket != ticket) { return false; }
        let ingress = self.ingress.lock().unwrap();
        if ingress.session != Some(ticket.session)
            || !ingress.groups.as_ref().is_some_and(|groups|
                groups.matches_voice_ticket(ticket.session, ticket))
        {
            return false;
        }
        local_monitor::block(ticket.session);
        self.tx.send(Msg::JoinRoom(ticket, delivery)).is_ok()
    }

    /// Capture the scope when presenting an explicit confirmation, never
    /// when handling the eventual command. Neither joining nor settings
    /// can grant microphone access.
    pub fn op_scoped(&self, call: VoiceCallScope, op: VoiceOp) {
        self.op_scoped_with_leave(call, op, None);
    }

    pub(crate) fn op_scoped_with_leave(
        &self, call: VoiceCallScope, op: VoiceOp, leave: Option<LeaveDelivery>,
    ) {
        if leave.as_ref().is_some_and(|delivery|
            delivery.call != call || !matches!(op, VoiceOp::Leave)) { return; }
        let ingress = self.ingress.lock().unwrap();
        if matches!(
            op,
            VoiceOp::SetMuted(true)
                | VoiceOp::GrantMicrophone { .. }
                | VoiceOp::SetDeaf(_)
                | VoiceOp::Leave
        ) && ingress.session == Some(call.session)
        {
            if matches!(op, VoiceOp::Leave) {
                self.capture.retire(|active| active == call);
            } else if matches!(op, VoiceOp::SetMuted(true)) {
                self.capture.revoke(|active| active == call);
            }
            let _ = self.tx.send(Msg::CallOp(call, op, self.capture.ticket(), leave));
        }
    }

    pub fn revoke_friend(&self, friend: SteamId) {
        self.current(|scope| {
            self.capture
                .retire(|c| c.session == scope && c.target == CallTarget::Friend(friend));
            Msg::RevokeFriend(scope, friend)
        });
    }

    pub fn revoke_room(&self, group: u64, room: Option<u64>) {
        self.current(|scope| {
            self.capture.retire(|c| {
                c.session == scope
                    && matches!(c.target, CallTarget::Room { group: g, room: id }
                    if g == group && room.is_none_or(|r| r == id))
            });
            Msg::RevokeRoom(scope, group, room)
        });
    }

    pub fn route(&self, name: &str, p: &Packet, may_ring: impl Fn(SteamId) -> bool) -> bool {
        self.route_on(None, name, p, may_ring)
    }

    /// Scope comes from the original receiving loop, never the current
    /// account looked up after delivery.
    pub fn route_for(
        &self,
        scope: VoiceSessionScope,
        name: &str,
        p: &Packet,
        may_ring: impl Fn(SteamId) -> bool,
    ) -> bool {
        self.route_on(Some(scope), name, p, may_ring)
    }

    fn route_on(
        &self,
        expected: Option<VoiceSessionScope>,
        name: &str,
        p: &Packet,
        may_ring: impl Fn(SteamId) -> bool,
    ) -> bool {
        let method = name.split('#').next().unwrap_or(name);
        let Some(parsed) = parse(method, p) else {
            return false;
        };
        let Ok(notices) = parsed else {
            tracing::debug!("voice: malformed {method} notification");
            return true;
        };
        for notice in notices {
            let received = tokio::time::Instant::now();
            if let Wire::Call(Notice::CallRequested { from, .. }) = &notice
                && !may_ring(*from)
            {
                continue;
            }
            let ingress = self.ingress.lock().unwrap();
            if let Some(scope) = ingress.session
                && expected.is_none_or(|origin| origin == scope)
            {
                if let Wire::Call(Notice::Rejoin { group, room }) = &notice {
                    // The wire has no call ID. Pin it to the *receiving* active
                    // engine; never look up a replacement call at consumption.
                    if let Some((origin, _)) = self.capture.current.lock().unwrap().as_ref()
                        && origin.session == scope
                        && origin.target == (CallTarget::Room { group: *group, room: *room }) {
                        let _ = self.tx.send(Msg::RejoinRoom(*origin, *group, *room));
                    }
                } else {
                    let _ = self.tx.send(Msg::Notice(scope, notice, received));
                }
            }
        }
        true
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        local_monitor::disconnect_epoch(self.epoch.load(Ordering::Acquire));
        self.epoch.store(0, Ordering::Release);
        self.capture.retire(|_| true);
        let _ = self.tx.send(Msg::Shutdown);
    }
}

fn parse(method: &str, p: &Packet) -> Option<Result<Vec<Wire>, net::Error>> {
    let only = |notice| vec![Wire::Call(notice)];
    let status = |s: &CVoiceChatUserVoiceStatusNotification| Notice::Status {
        voice_chat: s.voice_chatid(),
        user: s.user_steamid(),
        muted: s.user_muted_mic_locally,
        deaf: s.user_muted_output_locally,
        no_mic: s.user_has_no_mic_for_session,
    };
    Some(match method {
        "WebRTCClientNotifications.NotifyWebRTCSessionConnected" => p
            .body::<CWebRtcWebRtcSessionConnectedNotification>()
            .map(|n| {
                only(Notice::SessionConnected(Session {
                    ssrc: n.ssrc(),
                    client_ip: n.client_ip(),
                    client_port: n.client_port(),
                    server_ip: n.server_ip(),
                    server_port: n.server_port(),
                }))
            }),
        "WebRTCClientNotifications.NotifyWebRTCUpdateRemoteDescription" => p
            .body::<CWebRtcWebRtcUpdateRemoteDescriptionNotification>()
            .map(|n| {
                n.remote_description_version
                    .map(|version| Wire::Remote {
                        description: n.remote_description().to_owned(),
                        version,
                        streams: n
                            .ssrcs_to_accountids
                            .iter()
                            .map(|m| (m.ssrc(), m.accountid()))
                            .collect(),
                    })
                    .into_iter()
                    .collect()
            }),
        "VoiceChatClient.NotifyOneOnOneChatRequested" => p
            .body::<CVoiceChatOneOnOneChatRequestedNotification>()
            .map(|n| {
                only(Notice::CallRequested {
                    voice_chat: n.voice_chatid(),
                    from: n.steamid_partner(),
                })
            }),
        "VoiceChatClient.NotifyOneOnOneChatResponse" => p
            .body::<CVoiceChatOneOnOneChatRequestResponseNotification>()
            .map(|n| {
                only(Notice::CallResponse {
                    voice_chat: n.voicechat_id(),
                    from: n.steamid_partner(),
                    accepted: n.accepted_request(),
                })
            }),
        "VoiceChatClient.NotifyUserJoinedVoiceChat" => p
            .body::<CVoiceChatUserJoinedVoiceChatNotification>()
            .map(|n| {
                only(Notice::UserJoined {
                    voice_chat: n.voice_chatid(),
                    user: n.user_steamid(),
                })
            }),
        "VoiceChatClient.NotifyUserLeftVoiceChat" => p
            .body::<CVoiceChatUserLeftVoiceChatNotification>()
            .map(|n| {
                only(Notice::UserLeft {
                    voice_chat: n.voice_chatid(),
                    user: n.user_steamid(),
                })
            }),
        "VoiceChatClient.NotifyUserVoiceStatus" => p
            .body::<CVoiceChatUserVoiceStatusNotification>()
            .map(|n| only(status(&n))),
        "VoiceChatClient.NotifyAllUsersVoiceStatus" => p
            .body::<CVoiceChatAllMembersStatusNotification>()
            .map(|n| {
                // A bulk status describes ONE chat. Do not let an inner ID
                // redirect a retired room's members into the active call.
                let chat = match n.voice_chatid {
                    Some(0) => return Vec::new(),
                    Some(id) => id,
                    None => {
                        // Older packets can be self-contained per row. Keep
                        // them only when the explicit row identities agree;
                        // never fill missing rows from a sibling/current call.
                        let mut ids = n.users.iter().filter_map(|s| s.voice_chatid.filter(|id| *id != 0));
                        let Some(id) = ids.next() else { return Vec::new() };
                        if ids.any(|other| other != id) { return Vec::new(); }
                        id
                    }
                };
                // The envelope constrains row authority; it never supplies a
                // missing per-member chat identity that the old path required.
                n.users.iter().filter(|s| s.voice_chatid == Some(chat))
                    .map(|s| Wire::Call(status(s))).collect()
            }),
        "VoiceChatClient.NotifyVoiceChatEnded" => {
            p.body::<CVoiceChatVoiceChatEndedNotification>().map(|n| {
                only(Notice::Ended {
                    voice_chat: n.voice_chatid(),
                })
            })
        }
        "ChatRoomClient.NotifyShouldRejoinChatRoomVoiceChat" => p
            .body::<CChatRoomNotifyShouldRejoinChatRoomVoiceChatNotification>()
            .map(|n| {
                only(Notice::Rejoin {
                    group: n.chat_group_id(),
                    room: n.chat_id(),
                })
            }),
        _ => return None,
    })
}

fn voice_event(sink: &Sink, event: VoiceEvent) {
    sink(Event::Voice(event));
}

fn settings_path(dir: std::path::PathBuf, user: SteamId) -> std::path::PathBuf {
    // Only device preferences; no consent, raw sessions or remote media.
    dir.join(format!("voice-{user}.json"))
}

fn clean_gain(gain: f32) -> f32 {
    if gain.is_finite() {
        gain.clamp(0.0, 4.0)
    } else {
        1.0
    }
}

/// None means deliberate open-mic mode to V7. Do not turn an unknown
/// enabled key into None, even if the machine's compatibility helper would.
fn configured_ptt(settings: &VoiceSettings) -> Option<String> {
    settings
        .push_to_talk
        .then(|| settings.push_to_talk_key.clone())
}

#[cfg(any(target_os = "linux", test))]
fn linux_ptt_key_assignable(key: &str, pad_route_supported: bool) -> bool {
    ptt::root_assignable(key) || (pad_route_supported && ptt::PAD_KEYS.contains(&key))
}

/// Linux native input only admits keys its ROOT or supported pad path can
/// publish. Outside Linux keep the existing protocol compatibility policy.
pub fn native_ptt_key_assignable(key: &str) -> bool {
    #[cfg(target_os = "linux")]
    {
        linux_ptt_key_assignable(key, cfg!(target_arch = "aarch64"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        ptt::known(key)
    }
}

/// Invalid enabled PTT is not open mic. This is shared by the actor's consent
/// check and the UI's affordance, without mutating the stored preference.
pub fn ptt_config_valid(settings: &VoiceSettings) -> bool {
    !settings.push_to_talk || native_ptt_key_assignable(&settings.push_to_talk_key)
}

/// Only validates the key/mode of a PTT edit. The caller still owns session,
/// call, revision and consent checks. Explicitly turning PTT off remains valid.
pub fn ptt_edit_valid(settings: &VoiceSettings, change: &VoiceSettingsChange) -> bool {
    match change {
        VoiceSettingsChange::PushToTalk(enabled) =>
            !*enabled || native_ptt_key_assignable(&settings.push_to_talk_key),
        VoiceSettingsChange::PushToTalkKey(key) => native_ptt_key_assignable(key),
        _ => false,
    }
}

fn sanitize_settings(mut settings: VoiceSettings) -> VoiceSettings {
    settings.input_volume = clean_gain(settings.input_volume);
    settings.output_volume = clean_gain(settings.output_volume);
    settings.people_muted.retain(|id| *id != 0);
    settings.people.retain(|id, gain| {
        *gain = clean_gain(*gain);
        *id != 0 && *gain != 1.0
    });
    settings
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SettingsSave {
    session: VoiceSessionScope,
    revision: u64,
}

#[derive(Default)]
struct SettingsSaves {
    revision: u64,
    dirty: Option<SettingsSave>,
    wake: Option<SettingsSave>,
}

impl SettingsSaves {
    fn note(&mut self, session: VoiceSessionScope) -> Option<SettingsSave> {
        // This clock tracks persistence, not the UI readback clock: even an
        // edit coalesced into an existing wake has a newer write revision.
        self.revision = self.revision.checked_add(1)?;
        let save = SettingsSave { session, revision: self.revision };
        self.dirty = Some(save);
        if self.wake.is_some_and(|wake| wake.session == session) {
            return None;
        }
        self.wake = Some(save);
        Some(save)
    }

    fn take_wake(&mut self, wake: SettingsSave) -> bool {
        if self.wake != Some(wake) {
            return false;
        }
        self.wake = None;
        true
    }

    fn take_dirty(&mut self, session: VoiceSessionScope) -> Option<SettingsSave> {
        if self.wake.is_some_and(|wake| wake.session == session) {
            self.wake = None;
        }
        if self.dirty.is_some_and(|save| save.session == session) {
            self.dirty.take()
        } else {
            None
        }
    }
}

// A retired CM actor can still be draining its terminal message while the
// replacement actor opens the same account. Hold the same lock across open +
// read and eligibility + atomic replace. No ingress or capture path takes it.
#[derive(Default)]
struct SettingsWrites(BTreeMap<SteamId, (u64, u64)>);

static SETTINGS_WRITES: Mutex<SettingsWrites> = Mutex::new(SettingsWrites(BTreeMap::new()));

/// The write gate may deliberately skip a retired or already persisted save.
/// Only Written is a new storage acknowledgement.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsWriteOutcome { Written, Skipped }

impl SettingsWrites {
    fn opened(&mut self, session: VoiceSessionScope) {
        let latest = self.0.entry(session.account).or_default();
        if session.epoch > latest.0 {
            *latest = (session.epoch, 0);
        }
    }

    fn replace(
        &mut self,
        save: SettingsSave,
        settings: &VoiceSettings,
        dir: impl FnOnce() -> std::path::PathBuf,
        write_private: impl FnOnce(&std::path::Path, &[u8]) -> std::io::Result<()>,
    ) -> std::io::Result<SettingsWriteOutcome> {
        let Some(latest) = self.0.get_mut(&save.session.account) else {
            return Ok(SettingsWriteOutcome::Skipped);
        };
        if save.session.account == 0
            || save.session.epoch == 0
            || latest.0 != save.session.epoch
            || latest.1 >= save.revision
            || settings.readback.session != Some(save.session)
        {
            return Ok(SettingsWriteOutcome::Skipped);
        }
        let bytes = serde_json::to_vec_pretty(settings).map_err(std::io::Error::other)?;
        write_private(&settings_path(dir(), save.session.account), &bytes)?;
        latest.1 = save.revision;
        Ok(SettingsWriteOutcome::Written)
    }
}

fn load_settings(session: VoiceSessionScope) -> VoiceSettings {
    let mut writes = SETTINGS_WRITES.lock().unwrap();
    writes.opened(session);
    let p = settings_path(crate::store::config_dir_for_read(), session.account);
    let settings = std::fs::read(p)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .map(sanitize_settings)
        .unwrap_or_default();
    drop(writes);
    settings
}

type DeviceLists = (Vec<AudioDevice>, Vec<AudioDevice>);

fn read_devices() -> Option<DeviceLists> {
    let devices = voice::audio::try_devices().ok()?;
    let convert = |list: Vec<voice::Device>| {
        list.into_iter().map(|d| AudioDevice { id: d.id, name: d.name }).collect()
    };
    Some((convert(devices.inputs), convert(devices.outputs)))
}

fn endpoint_is_listed(list: &[AudioDevice], selection: &Option<String>) -> bool {
    match selection {
        None => !list.is_empty(),
        Some(id) => list.iter().filter(|d| &d.id == id).count() == 1,
    }
}

/// Signed-out commands cannot acquire devices, connect, or synthesize a call.
pub(crate) fn offline(op: VoiceOp, sink: &Sink) {
    match op {
        VoiceOp::ListDevices => voice_event(
            sink,
            VoiceEvent::Devices {
                inputs: Vec::new(),
                outputs: Vec::new(),
            },
        ),
        VoiceOp::CallFriend(_) | VoiceOp::Accept(_) | VoiceOp::JoinRoom { .. } => {
            voice_event(
                sink,
                VoiceEvent::Ended(CallEnd::Failed("Sign in to use voice chat".into())),
            );
        }
        _ => {}
    }
}

/// An authenticated SDP answer identifies the ICE generation. Store no
/// password or raw description. Candidate addresses allow correlating CM
/// notices to the offer's generated SSRC, not merely the current call.
#[derive(PartialEq, Eq)]
struct RemoteKey {
    ufrag: String,
    fingerprint: String,
    endpoints: BTreeSet<(u32, u16)>,
}

impl RemoteKey {
    fn from_description(d: &Description) -> Option<Self> {
        let endpoints: BTreeSet<_> = d
            .candidates
            .iter()
            .filter_map(|candidate| {
                let mut f = candidate.split_ascii_whitespace();
                f.next()?;
                if f.next()? != "1" || !f.next()?.eq_ignore_ascii_case("udp") {
                    return None;
                }
                f.next()?; // priority
                let ip: Ipv4Addr = f.next()?.parse().ok()?;
                let port: u16 = f.next()?.parse().ok()?;
                (port != 0 && !ip.is_unspecified()).then_some((u32::from(ip), port))
            })
            .collect();
        if d.ufrag.is_empty() || d.fingerprint.is_empty() || endpoints.is_empty() {
            return None;
        }
        Some(Self {
            ufrag: d.ufrag.clone(),
            fingerprint: d.fingerprint.to_ascii_lowercase(),
            endpoints,
        })
    }

    fn contains_server(&self, session: Session) -> bool {
        let Ok(port) = u16::try_from(session.server_port) else {
            return false;
        };
        self.endpoints.contains(&(session.server_ip, port))
            || self
                .endpoints
                .contains(&(session.server_ip.swap_bytes(), port))
    }

    fn same_generation(&self, peer: &Self) -> bool {
        self.ufrag == peer.ufrag && self.fingerprint == peer.fingerprint
    }

    fn same_transport(&self, peer: &Self, session: Session) -> bool {
        self.same_generation(peer)
            && self.contains_server(session)
            && peer.contains_server(session)
    }
}

// Remote updates can precede either the authenticated SDP answer or the
// SessionConnected notice. Store only bounded parsed projection + transport
// key, never raw SDP/ICE password; it cannot authorize an engine or a roster.
const MAX_EARLY_REMOTE_UPDATES: usize = 16;
const MAX_EARLY_REMOTE_DESCRIPTION_BYTES: usize = 64 * 1024;
const MAX_EARLY_REMOTE_STREAMS: usize = 1024;
const MAX_EARLY_REMOTE_ENDPOINTS: usize = 64;
const MAX_EARLY_REMOTE_KEY_BYTES: usize = 512;

#[derive(PartialEq, Eq)]
struct RemoteUpdate {
    key: RemoteKey,
    kind: String,
    version: u64,
    streams: Vec<(u32, u32)>,
}

impl RemoteUpdate {
    fn parse(raw: &str, version: u64, streams: Vec<(u32, u32)>, unconfirmed: bool) -> Option<Self> {
        // Bound the temporary pre-confirmation parse as well as its retained
        // projections. The established live notification path is unchanged.
        if unconfirmed && (raw.len() > MAX_EARLY_REMOTE_DESCRIPTION_BYTES
            || streams.len() > MAX_EARLY_REMOTE_STREAMS) { return None; }
        let description = Description::from_json(raw).ok()?;
        if !matches!(description.kind.as_str(), "offer" | "answer") { return None; }
        let key = RemoteKey::from_description(&description)?;
        Some(Self { key, kind: description.kind, version, streams })
    }

    fn bounded(&self) -> bool {
        self.key.ufrag.len() <= MAX_EARLY_REMOTE_KEY_BYTES
            && self.key.fingerprint.len() <= MAX_EARLY_REMOTE_KEY_BYTES
            && self.key.endpoints.len() <= MAX_EARLY_REMOTE_ENDPOINTS
            && self.streams.len() <= MAX_EARLY_REMOTE_STREAMS
    }
}

struct Transport {
    scope: VoiceCallScope,
    ssrc: u32,
    remote: Option<RemoteKey>,
    early: Option<Session>,
    pending_remote: VecDeque<RemoteUpdate>,
    early_remote_retired: bool,
    confirmed: Option<Session>,
    engine_connected: bool,
}

impl Transport {
    fn bind_answer(&mut self, key: RemoteKey) {
        // A previously queued unbound/stale update cannot take the place of
        // an answer's actual ICE generation. Do not decide by version until
        // the selected server endpoint is independently confirmed.
        self.pending_remote.retain(|update| key.same_generation(&update.key));
        self.remote = Some(key);
    }

    fn queue_remote(&mut self, update: RemoteUpdate) {
        if self.confirmed.is_some() || self.early_remote_retired
            || self.remote.as_ref().is_some_and(|key| !key.same_generation(&update.key))
            || self.pending_remote.contains(&update) {
            return;
        }
        if !update.bounded() || self.pending_remote.len() >= MAX_EARLY_REMOTE_UPDATES {
            // A newer complete roster might have been lost at the cap.
            // Fail closed for this temporary window rather than replay a
            // known-incomplete prefix or evict a candidate using unbound keys.
            self.retire_early_remote();
            return;
        }
        // Keep arrival order; never select an unbound high version.
        // Exact retransmissions before any ACK need only one replay.
        self.pending_remote.push_back(update);
    }

    fn retire_early_remote(&mut self) {
        if self.confirmed.is_none() {
            self.pending_remote.clear();
            // A previously received version must not be replayed after an
            // intervening real leave/loss or be reminted by a retransmit
            // before confirmation. Resume only the ordinary live path.
            self.early_remote_retired = true;
        }
    }

    fn take_confirmed_remote(&mut self, call: VoiceCallScope) -> VecDeque<RemoteUpdate> {
        if self.scope != call || self.confirmed.is_none() || self.remote.is_none() {
            return VecDeque::new();
        }
        std::mem::take(&mut self.pending_remote)
    }

    fn verified_remote_notice(&self, call: VoiceCallScope, update: RemoteUpdate) -> Option<Notice> {
        if self.scope != call { return None; }
        let (Some(remote), Some(connected)) = (&self.remote, self.confirmed) else { return None };
        if !matches!(update.kind.as_str(), "offer" | "answer")
            || !remote.same_transport(&update.key, connected) {
            return None;
        }
        Some(Notice::Remote {
            kind: update.kind,
            version: update.version,
            streams: update.streams.into_iter().filter(|(ssrc, account)| {
                *ssrc != 0 && *account != 0 && *ssrc != self.ssrc
            }).collect(),
        })
    }

    fn session_notice(&mut self, n: Session) -> Option<Session> {
        if self.confirmed.is_some()
            || n.ssrc == 0
            || n.ssrc != self.ssrc
            || n.client_ip == 0
            || n.client_port == 0
            || u16::try_from(n.client_port).is_err()
            || n.server_ip == 0
            || n.server_port == 0
            || u16::try_from(n.server_port).is_err()
        {
            return None;
        }
        match &self.remote {
            None => self.early = Some(n),
            Some(remote) if remote.contains_server(n) => {
                self.confirmed = Some(n);
                return Some(n);
            }
            Some(_) => {}
        }
        None
    }
}

/// The wire room-move notice has no visit token, even on a replacement CM
/// connection. The production session creates a new voice actor on reconnect,
/// so remember prior admissions in memory, keyed by authenticated account.
/// No eviction may make an ambiguous notice eligible again. Capacity only
/// disables automatic moves; the explicit membership-checked join still works.
#[derive(Default)]
struct RoomMoveHistory {
    rooms: BTreeMap<SteamId, BTreeSet<(u64, u64)>>,
}
impl RoomMoveHistory {
    fn first_visit(&mut self, account: SteamId, group: u64, room: u64) -> bool {
        if account == 0 || (!self.rooms.contains_key(&account) && self.rooms.len() >= 8) {
            return false;
        }
        let rooms = self.rooms.entry(account).or_default();
        rooms.len() < 256 && rooms.insert((group, room))
    }
}

static ROOM_MOVE_HISTORY: Mutex<RoomMoveHistory> =
    Mutex::new(RoomMoveHistory { rooms: BTreeMap::new() });

#[derive(Default)]
struct RoomVisits {
    move_allowed: bool,
}
impl RoomVisits {
    fn begin(&mut self, history: &mut RoomMoveHistory, account: SteamId, group: u64, room: u64) {
        self.move_allowed = history.first_visit(account, group, room);
    }
    fn take_move(&mut self) -> bool { std::mem::take(&mut self.move_allowed) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessingStamp { call: VoiceCallScope, setup: u64, capture: u64, serial: u64 }

struct MemberEditRequest {
    ticket: VoiceSettingsTicket,
    setup: u64,
    before: ReceiveMember,
    change: VoiceSettingsChange,
    proof: MemberMixReadback,
}

struct ProcessingRequest {
    stamp: ProcessingStamp,
    expected: voice::InputProcessingConfig,
    edit: Option<(VoiceSettingsTicket, VoiceSettingsChange)>,
}

fn processing_config(gate: model::voice::VoiceGateLevel, agc: bool) -> voice::InputProcessingConfig {
    use model::voice::VoiceGateLevel as M;
    use voice::NoiseGateLevel as V;
    voice::InputProcessingConfig { noise_gate: match gate {
        M::Off => V::Off, M::Low => V::Low, M::Medium => V::Medium, M::High => V::High,
    }, auto_gain_control: agc }
}

fn processing_edit(settings: &VoiceSettings, change: &VoiceSettingsChange)
    -> Option<(model::voice::VoiceGateLevel, bool, Option<u64>)> {
    match change {
        VoiceSettingsChange::NoiseGate { level, capture } if *level != settings.noise_gate =>
            Some((*level, settings.auto_gain_control, *capture)),
        VoiceSettingsChange::AutoGain { enabled, capture } if *enabled != settings.auto_gain_control =>
            Some((settings.noise_gate, *enabled, *capture)),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum SettingsField { Input, Output, InputGain, OutputGain, Processing, Duplex, Ptt, PttKey, PersonGain(SteamId), PersonMute(SteamId) }

impl SettingsField {
    fn of(change: &VoiceSettingsChange) -> Self {
        use VoiceSettingsChange::*;
        match change {
            Input(_) => Self::Input,
            Output(_) => Self::Output,
            InputGain(_) => Self::InputGain,
            OutputGain(_) => Self::OutputGain,
            NoiseGate { .. } | AutoGain { .. } => Self::Processing,
            NoiseSuppression { .. } | EchoCancellation { .. } => Self::Duplex,
            PushToTalk(_) => Self::Ptt,
            PushToTalkKey(_) => Self::PttKey,
            PersonGain { who, .. } => Self::PersonGain(*who),
            PersonMute { who, .. } => Self::PersonMute(*who),
        }
    }
}

#[derive(Default)]
struct SettingsEdits {
    seen: u64,
    fields: BTreeMap<SettingsField, u64>,
    devices: BTreeMap<SettingsField, (VoiceSettingsTicket, VoiceSettingsChange)>,
    inventory_query: u64,
    inventory: Option<DeviceLists>,
    // One bounded graph read. Route changes and explicit refresh merge into
    // the latest scoped request without allowing its old response to publish.
    inventory_flight:Option<(VoiceSessionScope,u64,bool)>,
    inventory_wanted:Option<(VoiceSessionScope,u64,bool)>,
}

impl SettingsEdits {
    /// Only input route and key/mode edits retire the input setting
    /// generation. Independent speaker/gain/inventory changes remain valid.
    fn capture_settings_revision(&self) -> u64 {
        [SettingsField::Input, SettingsField::Ptt, SettingsField::PttKey].into_iter()
            .filter_map(|field| self.fields.get(&field).copied()).max().unwrap_or(0)
    }

    fn accepts(&mut self, ticket: VoiceSettingsTicket, field: SettingsField, revision: u64) -> bool {
        if ticket.request == 0 || ticket.request <= self.seen { return false; }
        self.seen = ticket.request;
        // Interleaved independent changes may share the same based-on snapshot.
        ticket.revision <= revision && revision < u64::MAX
            && self.fields.get(&field).is_none_or(|changed| *changed <= ticket.revision)
            && !self.devices.contains_key(&field)
    }

    fn claim_device(&mut self, field: SettingsField, session: VoiceSessionScope,
        call: Option<VoiceCallScope>, revision: u64, request: u64, selection: &Option<String>,
    ) -> Option<(VoiceSettingsTicket, VoiceSettingsChange)> {
        let (ticket, change) = self.devices.get(&field)?;
        let matched_direction_and_selection = match (field, change) {
            (SettingsField::Input, VoiceSettingsChange::Input(id))
            | (SettingsField::Output, VoiceSettingsChange::Output(id)) => id == selection,
            _ => false,
        };
        if ticket.request != request || ticket.session != session || ticket.call != call
            || ticket.revision > revision
            || self.fields.get(&field).is_some_and(|latest| *latest > ticket.revision)
            || !matched_direction_and_selection {
            return None;
        }
        self.devices.remove(&field)
    }
}

/// Leave is addressed only by group/room, not by the original voice-chat ID.
/// Consequently an unresolved operation owns its room until a real terminal
/// reply (or connection teardown), independent of the lifetime of the media.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct RoomKey {
    account: SteamId,
    epoch: u64,
    group: u64,
    room: u64,
}

impl RoomKey {
    fn new(session: VoiceSessionScope, group: u64, room: u64) -> Self {
        Self { account: session.account, epoch: session.epoch, group, room }
    }

    fn of(call: VoiceCallScope) -> Option<Self> {
        let CallTarget::Room { group, room } = call.target else { return None };
        Some(Self::new(call.session, group, room))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoomJoinResult {
    NotSent,
    Rejected,
    Joined(std::num::NonZeroU64),
    Unknown,
}

fn classify_room_join(result: net::Result<CChatRoomJoinVoiceChatResponse>) -> RoomJoinResult {
    match result {
        Ok(reply) => std::num::NonZeroU64::new(reply.voice_chatid())
            .map_or(RoomJoinResult::Unknown, RoomJoinResult::Joined),
        // ACCESS_DENIED is a returned permission rejection. Generic service
        // errors, timeouts and transport/decoder errors aren't non-admission.
        Err(net::Error::EResult(code, _)) if code == net::eresult::ACCESS_DENIED => RoomJoinResult::Rejected,
        Err(_) => RoomJoinResult::Unknown,
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RoomPhase {
    Moving, // one pinned ShouldRejoin, no new Join submitted yet
    Joining { retired: bool },
    Joined,
    Leaving,
    Unknown,
}

#[derive(Clone, Copy)]
struct RoomAttempt {
    call: VoiceCallScope,
    carried: Option<VoiceCallScope>, // acknowledged membership before ShouldRejoin
    phase: RoomPhase,
}

#[derive(Default)]
struct RoomWire(BTreeMap<RoomKey, RoomAttempt>);

impl RoomWire {
    fn blocks(&self, session: VoiceSessionScope, group: u64, room: u64) -> bool {
        self.0.contains_key(&RoomKey::new(session, group, room))
    }

    fn can_move(&self, call: VoiceCallScope) -> bool {
        RoomKey::of(call).and_then(|key| self.0.get(&key)).is_some_and(|entry|
            entry.call == call && entry.phase == RoomPhase::Joined)
    }

    fn move_to(&mut self, old: VoiceCallScope, next: VoiceCallScope) {
        if let Some(key) = RoomKey::of(old)
            && RoomKey::of(next) == Some(key)
            && next.generation > old.generation
            && self.can_move(old)
        {
            self.0.insert(key, RoomAttempt {
                call: next, carried: Some(old), phase: RoomPhase::Moving,
            });
        }
    }

    fn begin(&mut self, call: VoiceCallScope) -> bool {
        let Some(key) = RoomKey::of(call) else { return false };
        let carried = match self.0.get(&key) {
            None => None,
            Some(entry) if entry.call == call && entry.phase == RoomPhase::Moving => entry.carried,
            Some(_) => return false,
        };
        self.0.insert(key, RoomAttempt {
            call, carried, phase: RoomPhase::Joining { retired: false },
        });
        true
    }

    fn leave(&mut self, key: RoomKey, call: VoiceCallScope) -> VoiceCallScope {
        self.0.insert(key, RoomAttempt { call, carried: None, phase: RoomPhase::Leaving });
        call
    }

    fn retire(&mut self, call: VoiceCallScope) -> Option<VoiceCallScope> {
        let key = RoomKey::of(call)?;
        let entry = *self.0.get(&key).filter(|entry| entry.call == call)?;
        match entry.phase {
            RoomPhase::Moving => {
                // No replacement Join was sent; only the original confirmed
                // membership can be cleaned up, using the original generation.
                entry.carried.map(|prior| self.leave(key, prior))
            }
            RoomPhase::Joining { retired: false } => {
                self.0.insert(key, RoomAttempt { phase: RoomPhase::Joining { retired: true }, ..entry });
                None
            }
            RoomPhase::Joined => Some(self.leave(key, call)),
            _ => None,
        }
    }

    /// Some means this result was consumed for the exact original Join. A
    /// retired successful Join may schedule one (and only one) awaited Leave.
    fn joined(&mut self, call: VoiceCallScope, result: RoomJoinResult) -> Option<Option<VoiceCallScope>> {
        let key = RoomKey::of(call)?;
        let entry = *self.0.get(&key).filter(|entry| entry.call == call)?;
        let RoomPhase::Joining { retired } = entry.phase else { return None };
        let leave = match result {
            RoomJoinResult::NotSent | RoomJoinResult::Rejected => {
                match entry.carried {
                    Some(prior) if retired => Some(self.leave(key, prior)),
                    Some(_) => {
                        // Delivery of the failure will retire the new local
                        // move; preserve the known old membership until then.
                        self.0.insert(key, RoomAttempt { phase: RoomPhase::Moving, ..entry });
                        None
                    }
                    None => {
                        self.0.remove(&key);
                        None
                    }
                }
            }
            RoomJoinResult::Joined(_) if retired => Some(self.leave(key, call)),
            RoomJoinResult::Joined(_) => {
                self.0.insert(key, RoomAttempt { call, carried: None, phase: RoomPhase::Joined });
                None
            }
            RoomJoinResult::Unknown => {
                self.0.insert(key, RoomAttempt { call, carried: None, phase: RoomPhase::Unknown });
                None
            }
        };
        Some(leave)
    }

    fn remote_end(&mut self, call: VoiceCallScope) {
        let Some(key) = RoomKey::of(call) else { return };
        // A call-lifetime notification with no room RPC identity doesn't
        // prove membership absent or authorize a room-addressed Leave.
        if self.0.get(&key).is_some_and(|entry| entry.call == call && entry.phase != RoomPhase::Leaving) {
            self.0.insert(key, RoomAttempt { call, carried: None, phase: RoomPhase::Unknown });
        }
    }

    fn left(&mut self, call: VoiceCallScope, confirmed: bool) {
        let Some(key) = RoomKey::of(call) else { return };
        if self.0.get(&key).is_some_and(|entry| entry.call == call && entry.phase == RoomPhase::Leaving) {
            if confirmed {
                self.0.remove(&key);
            } else {
                self.0.insert(key, RoomAttempt { call, carried: None, phase: RoomPhase::Unknown });
            }
        }
    }
}

// EndOneOnOneChat addresses only a peer. Reserve its authenticated transport
// before spawning Request/Answer. A local hangup, generation bump or timer is
// not proof of completion. An exact Ended notice can confirm a chat is gone,
// but must never overtake a peer-wide End that has already been sent.
type FriendKey = (SteamId, u64, SteamId);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FriendOpen { Request, Answer(u64) }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FriendResult { Opened(u64), NotSent, Rejected, Unknown }

impl FriendResult {
    fn classify(reply: net::Result<u64>) -> Self {
        match reply {
            Ok(id) if id != 0 => Self::Opened(id),
            Err(net::Error::EResult(code, _)) if code == net::eresult::ACCESS_DENIED => Self::Rejected,
            _ => Self::Unknown, // includes a malformed success, timeout or lost response
        }
    }

    fn value(self) -> Result<u64, String> {
        match self {
            Self::Opened(id) => Ok(id),
            Self::NotSent => Err("The voice request was not sent.".into()),
            Self::Rejected => Err("Steam denied the voice request.".into()),
            Self::Unknown => Err("Steam did not confirm the voice request. Reconnect before calling this friend again.".into()),
        }
    }
}

// Both deadlines are transport-facing: an expired future means unknown,
// never that the server rejected, applied or rolled back the operation.
async fn bounded_friend_open(
    deadline: Duration, service: impl std::future::Future<Output = net::Result<u64>>,
) -> FriendResult {
    tokio::time::timeout(deadline, service).await
        .map_or(FriendResult::Unknown, FriendResult::classify)
}

async fn bounded_friend_end<T>(
    deadline: Duration, service: impl std::future::Future<Output = net::Result<T>>,
) -> bool {
    matches!(tokio::time::timeout(deadline, service).await, Ok(Ok(_)))
}

impl FriendOpen {
    fn reply(self, value: Result<u64, String>) -> Reply {
        match self {
            Self::Request => Reply::Requested(value),
            Self::Answer(_) => Reply::Answered(value.map(|_| ())),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum FriendRetirement { Live, Local, Remote }

#[derive(Clone, Copy, PartialEq, Eq)]
enum FriendPhase {
    Opening { expected_chat: Option<u64>, retirement: FriendRetirement },
    Open,
    Ending,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FriendOpenDisposition { Forward, SendEnd, RemoteEnded }

#[derive(Default)]
struct FriendWire {
    calls: BTreeMap<FriendKey, (VoiceCallScope, FriendPhase)>,
    // Only normal remote end notices, not IDs retired by local teardown.
    // Scoped to this runner's current Steam session; detach clears this state.
    remote_ended: VecDeque<u64>,
}

impl FriendWire {
    fn key(call: VoiceCallScope) -> Option<FriendKey> {
        let CallTarget::Friend(peer) = call.target else { return None };
        Some((call.session.account, call.session.epoch, peer))
    }

    fn blocks(&self, session: VoiceSessionScope, peer: SteamId) -> bool {
        self.calls.contains_key(&(session.account, session.epoch, peer))
    }

    fn begin(&mut self, call: VoiceCallScope, op: FriendOpen) -> bool {
        let Some(key) = Self::key(call) else { return false };
        let std::collections::btree_map::Entry::Vacant(slot) = self.calls.entry(key) else { return false };
        let expected_chat = match op {
            FriendOpen::Request => None,
            FriendOpen::Answer(id) => Some(id),
        };
        slot.insert((call, FriendPhase::Opening { expected_chat, retirement: FriendRetirement::Live }));
        true
    }

    fn phase_mut(&mut self, call: VoiceCallScope) -> Option<&mut FriendPhase> {
        let (owner, phase) = self.calls.get_mut(&Self::key(call)?)?;
        (*owner == call).then_some(phase)
    }

    // A true return is the sole permission to issue one actual peer-only End.
    fn retire(&mut self, call: VoiceCallScope) -> bool {
        match self.phase_mut(call) {
            Some(FriendPhase::Opening { retirement, .. }) => {
                if *retirement == FriendRetirement::Live { *retirement = FriendRetirement::Local; }
                false
            }
            Some(phase @ FriendPhase::Open) => { *phase = FriendPhase::Ending; true }
            _ => false,
        }
    }

    // The returned witness is for the exact current Answer, never an
    // outgoing Request with an unknown ID or another call generation.
    fn observe_remote_end(&mut self, voice_chat: u64, current: Option<VoiceCallScope>) -> bool {
        if voice_chat == 0 { return false; }
        let mut current_answer = false;
        // An Answer already knows its exact invitation ID. Preserve matched
        // departure proof until that RPC settles, including after local teardown
        // or enough unrelated terminal notices to evict the unbound cache.
        for (owner, phase) in self.calls.values_mut() {
            if let FriendPhase::Opening { expected_chat: Some(id), retirement } = phase
                && *id == voice_chat
            {
                *retirement = FriendRetirement::Remote;
                current_answer |= Some(*owner) == current;
            }
        }
        if !self.remote_ended.contains(&voice_chat) {
            if self.remote_ended.len() == MAX_SUPERSEDED {
                self.remote_ended.pop_front();
            }
            self.remote_ended.push_back(voice_chat);
        }
        current_answer
    }

    // None: duplicate/stale receipt. Never replay a dial; the machine may
    // already have stopped local media while this exact operation settled.
    fn opened(&mut self, call: VoiceCallScope, result: FriendResult) -> Option<FriendOpenDisposition> {
        let key = Self::key(call)?;
        let ended = matches!(result, FriendResult::Opened(id) if self.remote_ended.contains(&id));
        let phase = self.phase_mut(call)?;
        let FriendPhase::Opening { retirement, .. } = *phase else { return None };
        let disposition = match result {
            FriendResult::Opened(_) if ended || retirement == FriendRetirement::Remote => {
                // The successful reply identifies a chat Steam already ended.
                // Do not replay an early Accept or dispatch a peer-wide End.
                self.calls.remove(&key);
                FriendOpenDisposition::RemoteEnded
            }
            FriendResult::Opened(_) if retirement == FriendRetirement::Local => {
                *phase = FriendPhase::Ending;
                FriendOpenDisposition::SendEnd
            }
            FriendResult::Opened(_) => {
                *phase = FriendPhase::Open;
                FriendOpenDisposition::Forward
            }
            FriendResult::NotSent | FriendResult::Rejected => {
                self.calls.remove(&key);
                FriendOpenDisposition::Forward
            }
            FriendResult::Unknown => {
                *phase = FriendPhase::Unknown;
                FriendOpenDisposition::Forward
            }
        };
        Some(disposition)
    }

    fn ended(&mut self, call: VoiceCallScope, confirmed: bool) -> bool {
        let Some(key) = Self::key(call) else { return false };
        let Some(phase @ FriendPhase::Ending) = self.phase_mut(call) else { return false };
        if confirmed { self.calls.remove(&key); } else { *phase = FriendPhase::Unknown; }
        true
    }

    fn remote_end(&mut self, call: VoiceCallScope) {
        let Some(key) = Self::key(call) else { return };
        // Machine matched the exact chat ID. A notice still cannot overtake an
        // in-flight Request/Answer/End or release its unconfirmed service job.
        match self.phase_mut(call) {
            Some(FriendPhase::Open) => { self.calls.remove(&key); }
            Some(FriendPhase::Opening { retirement, .. }) => { *retirement = FriendRetirement::Remote; }
            _ => {}
        }
    }
}

/// Known retired IDs belong to this authenticated CM session and must never
/// age out while it is live. Unbound terminal notices may race a pending RPC;
/// keep those separately bounded rather than allowing unrelated notices to
/// evict proven retired IDs (or allocate unbounded memory).
#[derive(Default)]
struct RetiredChats {
    known: BTreeSet<u64>,
    unbound: VecDeque<u64>,
}

impl RetiredChats {
    fn contains(&self, id: &u64) -> bool {
        self.known.contains(id) || self.unbound.contains(id)
    }

    fn remember(&mut self, id: u64) {
        if id != 0 {
            self.known.insert(id);
            self.unbound.retain(|old| *old != id);
        }
    }

    fn observe_unbound_end(&mut self, id: u64) {
        if id == 0 || self.contains(&id) { return; }
        if self.unbound.len() == MAX_SUPERSEDED { self.unbound.pop_front(); }
        self.unbound.push_back(id);
    }

    /// A fresh service receipt is necessary, but a chat ID already retired
    /// in this epoch is not sufficient to distinguish old account notices.
    /// Do not attach that identity to a replacement call.
    fn admits_receipt(&self, id: u64) -> bool {
        id != 0 && !self.contains(&id)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StatusScope {
    call: VoiceCallScope,
    setup: u64,
    chat: u64,
    room_lease: Option<(u64,u64,u64)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StatusValue { muted: bool, deaf: bool, no_mic: bool }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct StatusStamp {
    scope: StatusScope,
    capture_revision: u64,
    microphone_authorized: bool,
    value: StatusValue,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StatusSend { Queued, NotQueued, Retired }

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum StatusDrive { Idle, Waiting, Queued, Exhausted, Retired }

fn current_status_value(machine: &Machine, call: VoiceCallScope) -> Option<StatusValue> {
    if machine.call_scope() != Some(call) { return None; }
    let state = machine.state().call?;
    if state.target != call.target || !matches!(state.phase, CallPhase::InCall | CallPhase::Reconnecting) {
        return None;
    }
    Some(StatusValue {
        muted: machine.muted(), deaf: machine.deaf(),
        no_mic: state.mic_problem.is_some() || !machine.microphone_authorized(),
    })
}

fn status_notification(stamp: StatusStamp) -> CVoiceChatUserVoiceStatusNotification {
    CVoiceChatUserVoiceStatusNotification {
        voice_chatid: Some(stamp.scope.chat),
        user_steamid: Some(stamp.scope.call.session.account),
        user_muted_mic_locally: Some(stamp.value.muted),
        user_muted_output_locally: Some(stamp.value.deaf),
        user_has_no_mic_for_session: Some(stamp.value.no_mic),
        user_webaudio_sample_rate: Some(voice::codec::SAMPLE_RATE as i32),
        user_sends_video: Some(false),
    }
}

struct PendingStatus {
    latest: StatusStamp,
    attempts: u8,
    due: tokio::time::Instant,
    expires: tokio::time::Instant,
}

#[derive(Default)]
struct StatusOutbox { pending: Option<PendingStatus> }

impl StatusOutbox {
    fn note(&mut self, latest: StatusStamp, now: tokio::time::Instant) {
        if let Some(old) = self.pending.as_mut().filter(|p| p.latest.scope == latest.scope) {
            // A freshly reduced explicit state replaces every older value,
            // without lending the new value another retry budget or timer.
            old.latest = latest;
        } else {
            self.pending = Some(PendingStatus {
                latest, attempts: 0, due: now, expires: now + STATUS_RETRY_WINDOW,
            });
        }
    }

    fn due(&self) -> Option<tokio::time::Instant> { self.pending.as_ref().map(|p| p.due) }

    fn retire_unless(&mut self, mut current: impl FnMut(StatusStamp) -> bool) {
        if self.pending.as_ref().is_some_and(|p| !current(p.latest)) { self.pending = None; }
    }

    fn drive(&mut self, now: tokio::time::Instant, send: impl FnOnce(StatusStamp) -> StatusSend) -> StatusDrive {
        let Some(mut p) = self.pending.take() else { return StatusDrive::Idle; };
        if now < p.due {
            self.pending = Some(p);
            return StatusDrive::Waiting;
        }
        if now >= p.expires || p.attempts >= STATUS_RETRY_MAX { return StatusDrive::Exhausted; }
        match send(p.latest) {
            // This is only local queue admission, not a delivery or remote receipt.
            StatusSend::Queued => StatusDrive::Queued,
            StatusSend::Retired => StatusDrive::Retired,
            StatusSend::NotQueued => {
                p.attempts += 1;
                if p.attempts >= STATUS_RETRY_MAX { return StatusDrive::Exhausted; }
                let delay = STATUS_RETRY_BASE * (1u32 << (p.attempts - 1));
                p.due = (now + delay).min(p.expires);
                self.pending = Some(p);
                StatusDrive::Waiting
            }
        }
    }
}

// A validated wire envelope owns one exact local invitation deadline.
#[derive(Clone, Copy)]
struct PendingInvite {
    ticket: VoiceInviteTicket,
    expires: tokio::time::Instant,
}

impl PendingInvite {
    fn new(ticket: VoiceInviteTicket, received: tokio::time::Instant) -> Self {
        Self { ticket, expires: received + RING_TIMEOUT }
    }
}

// Only the existing media-start actions are deferred. Their original
// authority and identity still belong to the reducer; no new call/accept
// or microphone grant is synthesized by a timer.
struct PendingMonitorRing {
    session: VoiceSessionScope,
    outgoing: Option<VoiceCallScope>,
    incoming: Vec<VoiceInviteTicket>,
    expires: tokio::time::Instant,
}
impl PendingMonitorRing {
    fn current(&self, machine: &Machine, now: tokio::time::Instant) -> bool {
        now < self.expires && self.owns(machine)
    }
    fn owns(&self,machine:&Machine)->bool {
        machine.session_scope() == Some(self.session) &&
            (self.outgoing.is_some_and(|call| machine.call_scope() == Some(call) &&
                machine.state().call.is_some_and(|state| state.phase == CallPhase::Ringing))
            || (machine.state().call.is_none_or(|state| state.phase != CallPhase::InCall)
                && self.incoming.iter().any(|ticket| machine.matches_invite(*ticket))))
    }

    // A deferred cue never captures the old output. Some(None) is a real
    // current Follow Default choice, distinct from waiting/retired.
    fn output_if_released(&self,machine:&Machine,now:tokio::time::Instant,released:bool)
        -> Option<Option<String>> {
        (released && self.current(machine,now)).then(||machine.settings.output.clone())
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MonitorEngineStep { Retired, Waiting, Expired, Start }

struct PendingMonitorEngine {
    call: VoiceCallScope,
    answer: String,
    expires: tokio::time::Instant,
}
impl PendingMonitorEngine {
    fn owns(&self, machine: &Machine) -> bool {
        machine.session_scope() == Some(self.call.session)
            && machine.call_scope() == Some(self.call)
            && machine.state().call.is_some_and(|s|s.phase==CallPhase::Connecting)
    }

    fn step(&self,machine:&Machine,now:tokio::time::Instant,transport_current:bool,released:bool)
        -> MonitorEngineStep {
        if !transport_current || !self.owns(machine) {MonitorEngineStep::Retired}
        else if now>=self.expires {MonitorEngineStep::Expired}
        else if !released {MonitorEngineStep::Waiting}
        else {MonitorEngineStep::Start}
    }
}

/// The receiver always uses the *current* reducer settings after retirement,
/// not settings captured alongside a pending SDP answer.
fn monitor_engine_config(machine:&Machine)->EngineConfig {
    EngineConfig {
        input: machine.settings.input.clone(),
        output: machine.settings.output.clone(),
        input_gain: machine.settings.input_volume,
        output_gain: machine.settings.output_volume,
        muted: true,
        deaf: machine.deaf(),
        push_to_talk: configured_ptt(&machine.settings),
    }
}

// Login replaces the whole Runner before its predecessor has necessarily shut down.
// Count physical engines, not call tickets. Dropping the final Arc destroys the
// engine (including its worker joins) *before* its lease wakes current actors.
static CALL_AUDIO_OWNERS: std::sync::LazyLock<tokio::sync::watch::Sender<usize>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(0).0);

struct AudioLease(tokio::sync::watch::Sender<usize>);
impl Drop for AudioLease {
    fn drop(&mut self) { self.0.send_modify(|n| *n -= 1); }
}
struct TrackedAudio<T> {
    // Field drop order is intentional. A lingering strong reference also
    // keeps admission closed; no epoch or UI action is ever replayed.
    media: T,
    _lease: AudioLease,
}
impl<T> TrackedAudio<T> {
    fn open(owners: &tokio::sync::watch::Sender<usize>, make: impl FnOnce() -> T) -> Self {
        owners.send_modify(|n| *n += 1);
        let lease = AudioLease(owners.clone());
        Self { media: make(), _lease: lease }
    }
}
impl<T> std::ops::Deref for TrackedAudio<T> {
    type Target = T;
    fn deref(&self) -> &T { &self.media }
}

struct Runner {
    conn: Option<Connection>,
    status: StatusOutbox,
    epoch: Arc<AtomicU64>,
    generation: Arc<AtomicU64>,
    capture: Arc<CaptureControl>,
    capture_ticket: Option<(VoiceCallScope, u64)>,
    capture_proof: Option<InputCaptureProof>,
    duplex: duplex::Tracker,
    engine_setup: u64,
    output_label_route:Option<(VoiceCallScope,u64,voice::audio::DeviceRoute)>,
    output_label_scope:Option<(VoiceCallScope,u64)>,
    processing_seq: u64,
    processing_request: Option<ProcessingRequest>,
    processing_proof: Option<(ProcessingStamp, voice::engine::InputProcessingReadback)>,
    member_request: Option<MemberEditRequest>,
    member_proof: Option<(VoiceSettingsTicket, u64, ReceiveMember, MemberMixReadback)>,
    tx: mpsc::UnboundedSender<Msg>,
    sink: Sink,
    groups: Option<ActiveGroups>,
    room_lease: Option<(u64, u64, u64)>,
    room_wire: RoomWire,
    // Only while transport setup precedes the service Join. Once sent, the
    // original RPC owns its private sender even if a new local call starts.
    preparing_join: Option<(VoiceCallScope, RoomJoinDelivery)>,
    friend_wire: FriendWire,
    visits: RoomVisits,
    watcher: Option<tokio::task::JoinHandle<()>>,
    link: Option<Link>,
    engine: Option<(VoiceCallScope, Arc<TrackedAudio<Engine>>)>,
    retiring_engines: tokio::task::JoinSet<()>,
    audio_owners: tokio::sync::watch::Sender<usize>,
    transport: Option<Transport>,
    ring: Option<Ringer>,
    monitor_ring: Option<PendingMonitorRing>,
    // Retain the exact live cue witness so a route edit can retire the old
    // output before an eligible replacement, without a renewed deadline.
    ring_witness: Option<(PendingMonitorRing,Option<String>)>,
    monitor_engine: Option<PendingMonitorEngine>,
    pending: BTreeMap<SteamId, PendingInvite>,
    retired: RetiredChats,
    voice_chat: Option<u64>,
    settings_saves: SettingsSaves,
    edits: SettingsEdits,
    shown: VoiceState,
    shown_scope: Option<VoiceCallScope>,
}

impl Runner {
    fn new(tx: mpsc::UnboundedSender<Msg>, sink: Sink, epoch: Arc<AtomicU64>,
        capture: Arc<CaptureControl>) -> Self {
        Self {
            conn: None,
            status: StatusOutbox::default(),
            epoch,
            generation: Arc::new(AtomicU64::new(0)),
            tx,
            sink,
            capture,
            capture_ticket: None,
            capture_proof: None,
            duplex: Default::default(),
            engine_setup: 0,
            output_label_route:None,
            output_label_scope:None,
            processing_seq: 0, processing_request: None, processing_proof: None,
            member_request: None, member_proof: None,
            groups: None,
            room_lease: None,
            room_wire: RoomWire::default(),
            preparing_join: None,
            friend_wire: FriendWire::default(),
            visits: RoomVisits::default(),
            watcher: None,
            link: None,
            engine: None,
            retiring_engines: tokio::task::JoinSet::new(),
            audio_owners: CALL_AUDIO_OWNERS.clone(),
            transport: None,
            ring: None,
            monitor_ring: None,
            ring_witness:None,
            monitor_engine: None,
            pending: BTreeMap::new(),
            retired: RetiredChats::default(),
            voice_chat: None,
            settings_saves: SettingsSaves::default(),
            edits: SettingsEdits::default(),
            shown: VoiceState::default(),
            shown_scope: None,
        }
    }

    fn is_current(&self, machine: &Machine, session: VoiceSessionScope) -> bool {
        machine.session_scope() == Some(session)
            && self.epoch.load(Ordering::Acquire) == session.epoch
    }

    fn status_stamp(&self, machine: &Machine, chat: u64, value: StatusValue) -> Option<StatusStamp> {
        let call = machine.call_scope()?;
        let conn = self.conn.as_ref()?;
        let capture_revision = self.capture.ticket();
        let authorized = machine.microphone_authorized();
        if chat == 0 || self.voice_chat != Some(chat) || self.retired.contains(&chat)
            || call.session.account == 0 || machine.me() != call.session.account
            || !self.is_current(machine, call.session) || !voice_transport_live(conn, call.session)
            || !self.owns_engine_event(machine, call, self.engine_setup)
            || self.transport.as_ref().is_none_or(|t| t.scope != call)
            || (authorized && self.capture_ticket != Some((call, capture_revision)))
            || current_status_value(machine, call) != Some(value)
        {
            return None;
        }
        let room_lease = match call.target {
            CallTarget::Friend(_) => None,
            CallTarget::Room { group, room } => {
                if !self.allows_room(group, room) { return None; }
                Some(self.room_lease?)
            }
        };
        Some(StatusStamp {
            scope: StatusScope { call, setup: self.engine_setup, chat, room_lease },
            capture_revision, microphone_authorized: authorized, value,
        })
    }

    fn status_current(&self, machine: &Machine, stamp: StatusStamp) -> bool {
        self.status_stamp(machine, stamp.scope.chat, stamp.value) == Some(stamp)
    }

    fn send_status_notice(&self, machine: &Machine, stamp: StatusStamp) -> StatusSend {
        if !self.status_current(machine, stamp) { return StatusSend::Retired; }
        let Some(conn) = self.conn.as_ref() else { return StatusSend::Retired; };
        let scope = stamp.scope;
        let send = || {
            // Same synchronization cut as local capture revocation. No
            // call, endpoint, membership or grant is acquired here.
            let Ok(slot) = self.capture.current.lock() else { return StatusSend::Retired; };
            let owns = self.engine.as_ref().is_some_and(|(call, engine)| {
                *call == scope.call && slot.as_ref().is_some_and(|(registered, weak)|
                    *registered == *call && std::ptr::eq(weak.as_ptr(), Arc::as_ptr(engine)))
            });
            if !owns || self.capture.ticket() != stamp.capture_revision
                || !self.is_current(machine, scope.call.session)
                || !voice_transport_live(conn, scope.call.session)
            {
                return StatusSend::Retired;
            }
            let req = status_notification(stamp);
            match conn.notify_service("VoiceChat.NotifyUserVoiceStatus#1", &req) {
                Ok(()) => StatusSend::Queued,
                Err(_) if voice_transport_live(conn, scope.call.session) => StatusSend::NotQueued,
                Err(_) => StatusSend::Retired,
            }
        };
        // The existing lease fence orders room revocation and queued
        // status. The roster lock precedes capture, as in transmit().
        if let Some((group, room, lease)) = scope.room_lease {
            let mut result = StatusSend::Retired;
            if self.groups.as_ref().is_some_and(|registry|
                registry.with_voice_lease(group, room, lease, || { result = send(); }))
            { result } else { StatusSend::Retired }
        } else { send() }
    }

    fn prune_status(&mut self, machine: &Machine) {
        let mut status = std::mem::take(&mut self.status);
        status.retire_unless(|stamp| self.status_current(machine, stamp));
        self.status = status;
    }

    fn flush_status(&mut self, machine: &Machine) {
        // Recheck before every wake, including a deadline expiry. A stale
        // record is simply retired; never report its failure to a new caller.
        self.prune_status(machine);
        let mut status = std::mem::take(&mut self.status);
        let origin = status.pending.as_ref().map(|p| p.latest);
        let result = status.drive(tokio::time::Instant::now(), |stamp| self.send_status_notice(machine, stamp));
        self.status = status;
        if result == StatusDrive::Exhausted && origin.is_some_and(|stamp| self.status_current(machine, stamp)) {
            // Status metadata failure does not undo the local mute/deaf
            // state or grant/reopen audio. No remote receipt is promised.
            (self.sink)(Event::VoiceRejected("Voice status update could not be queued; local mute settings remain in effect.".into()));
        }
    }

    fn ask<Req, Resp>(
        &self,
        scope: VoiceCallScope,
        method: &'static str,
        req: Req,
        done: impl FnOnce(Result<Resp, String>) -> Reply + Send + 'static,
    ) where
        Req: prost::Message + Send + 'static,
        Resp: prost::Message + Default + Send + 'static,
    {
        let tx = self.tx.clone();
        let Some(conn) = self.conn.clone() else {
            let _ = tx.send(Msg::ForCall(scope, Input::Reply(done(Err(VOICE_TRANSPORT_LOST.into())))));
            return;
        };
        let epoch = self.epoch.clone();
        let generation = self.generation.clone();
        let room_lease = self.room_lease;
        let groups = self.groups.clone();
        tokio::spawn(async move {
            if epoch.load(Ordering::Acquire) != scope.session.epoch
                || generation.load(Ordering::Acquire) != scope.generation
            {
                return;
            }
            // An unsent request of the still-current call needs a terminal
            // reply too. Report follows transport setup, so its missing reply
            // can't be repaired by the setup timer once the engine is up.
            let result = if !voice_transport_live(&conn, scope.session) {
                Err(VOICE_TRANSPORT_LOST.into())
            } else if matches!(scope.target, CallTarget::Room { group, room }
                if !room_lease.is_some_and(|(g, r, lease)| g == group && r == room
                    && groups.as_ref().and_then(|registry| registry.voice_room_lease(g, r)) == Some(lease)))
            {
                Err("The voice room authorization changed before the request".into())
            } else {
                conn.call::<_, Resp>(method, &req).await.map_err(|e| e.to_string())
            };
            let _ = tx.send(Msg::ForCall(scope, Input::Reply(done(result))));
        });
    }

    // The returned CM job result is independent of ForCall: the old local
    // generation may be gone while the remote peer is still ringing.
    fn start_friend_open(&mut self, call: VoiceCallScope, op: FriendOpen) {
        let Some((account, origin, peer)) = FriendWire::key(call) else { return };
        let tx = self.tx.clone();
        if !self.friend_wire.begin(call, op) {
            let _ = tx.send(Msg::ForCall(call, Input::Reply(op.reply(Err(
                "The previous voice operation for this friend is not confirmed.".into(),
            )))));
            return;
        }
        let Some(conn) = self.conn.clone() else {
            let _ = tx.send(Msg::FriendOpened(call, op, FriendResult::NotSent));
            return;
        };
        let epoch = self.epoch.clone();
        let generation = self.generation.clone();
        tokio::spawn(async move {
            let result = if epoch.load(Ordering::Acquire) != origin
                || generation.load(Ordering::Acquire) != call.generation
                || !conn.is_logged_on() || conn.steam_id() != account
            {
                // Definitively not submitted, so no peer-addressed cleanup.
                FriendResult::NotSent
            } else {
                let service = async {
                    match op {
                        FriendOpen::Request => conn.call::<_, CVoiceChatRequestOneOnOneChatResponse>(
                            "VoiceChat.RequestOneOnOneChat#1",
                            &CVoiceChatRequestOneOnOneChatRequest { steamid_partner: Some(peer) },
                        ).await.map(|reply| reply.voice_chatid()),
                        FriendOpen::Answer(id) => conn.call::<_, CVoiceChatAnswerOneOnOneChatResponse>(
                            "VoiceChat.AnswerOneOnOneChat#1", &CVoiceChatAnswerOneOnOneChatRequest {
                                voice_chatid: Some(id), steamid_partner: Some(peer), accepted_request: Some(true),
                            },
                        ).await.map(|_| id),
                    }
                };
                 bounded_friend_open(SETUP_TIMEOUT, service).await
            };
            let _ = tx.send(Msg::FriendOpened(call, op, result));
        });
    }

    fn start_friend_end(&self, original: VoiceCallScope) {
        let Some((account, origin, peer)) = FriendWire::key(original) else { return };
        let tx = self.tx.clone();
        let Some(conn) = self.conn.clone() else {
            let _ = tx.send(Msg::FriendEnded(original, false));
            return;
        };
        let epoch = self.epoch.clone();
        tokio::spawn(async move {
            // Cleanup may run after another peer starts; pin the originating
            // transport, never compare against the currently displayed call.
            let confirmed = epoch.load(Ordering::Acquire) == origin
                && conn.is_logged_on() && conn.steam_id() == account
                && bounded_friend_end(SETUP_TIMEOUT,
                    conn.call::<_, CVoiceChatEndOneOnOneChatResponse>(
                        "VoiceChat.EndOneOnOneChat#1",
                        &CVoiceChatEndOneOnOneChatRequest { steamid_partner: Some(peer) },
                    ),
                ).await;
            let _ = tx.send(Msg::FriendEnded(original, confirmed));
        });
    }

    fn friend_opened(&mut self, machine: &mut Machine, call: VoiceCallScope, op: FriendOpen, result: FriendResult) {
        if !self.is_current(machine, call.session) { return; }
        match self.friend_wire.opened(call, result) {
            None => return,
            Some(FriendOpenDisposition::RemoteEnded) => {
                // This receipt promoted a previously unbound terminal to a
                // proven chat identity. It must outlive the bounded notice cache.
                if let FriendResult::Opened(id) = result {
                    self.remember_retired(id);
                }
                if machine.call_scope() == Some(call) {
                    // The reducer has no chat ID yet. Use its normal Finished
                    // teardown without feeding the success that would replay
                    // a held Accept. The settled wire entry is already gone,
                    // so this local close cannot send an End for the peer.
                    let actions = machine.handle_session(call.session, Input::Op(VoiceOp::Leave));
                    self.actions(actions, machine);
                }
                return;
            }
            Some(FriendOpenDisposition::SendEnd) => self.start_friend_end(call),
            Some(FriendOpenDisposition::Forward) => {}
        }
        if machine.call_scope() == Some(call) {
            self.deliver(machine, call, Input::Reply(op.reply(result.value())));
        } else if let FriendResult::Opened(id) = result {
            self.remember_retired(id);
        }
        // A retired failure only affects the original peer's wire fence.
        // Unscoped VoiceRejected could settle a different admission before
        // its first call frame. A fresh operation gets its own conflict reason.
    }

    fn friend_conflict(&self, session: VoiceSessionScope, peer: SteamId) -> bool {
        if !self.friend_wire.blocks(session, peer) { return false; }
        (self.sink)(Event::VoiceRejected(
            "The previous voice operation for this friend is not confirmed. Try again after it settles, or reconnect.".into(),
        ));
        true
    }

    fn start_room_join(&mut self, call: VoiceCallScope) {
        let Some(key) = RoomKey::of(call) else { return };
        let preparing = self.preparing_join.take_if(|(owner, _)| *owner == call).map(|(_, d)| d);
        if !self.room_wire.begin(call) {
            if let Some(d) = preparing { d.retire_before_wire(call, true); }
            let _ = self.tx.send(Msg::ForCall(call, Input::Reply(Reply::Joined(Err(
                "The previous voice room operation is not confirmed".into(),
            )))));
            return;
        }
        let delivery = preparing.and_then(|d| d.submit(call));
        let tx = self.tx.clone();
        let Some(conn) = self.conn.clone() else {
            let _ = tx.send(Msg::RoomJoinSettled(call, RoomJoinResult::NotSent, delivery));
            return;
        };
        let epoch = self.epoch.clone();
        let generation = self.generation.clone();
        let groups = self.groups.clone();
        let lease = self.room_lease;
        tokio::spawn(async move {
            let result = if epoch.load(Ordering::Acquire) != key.epoch
                || generation.load(Ordering::Acquire) != call.generation
                || !conn.is_logged_on()
                || conn.steam_id() != key.account
                || !lease.is_some_and(|(group, room, grant)| group == key.group
                    && room == key.room && groups.as_ref().and_then(|registry|
                        registry.voice_room_lease(group, room)) == Some(grant))
            {
                RoomJoinResult::NotSent
            } else {
                let req = CChatRoomJoinVoiceChatRequest {
                    chat_group_id: Some(key.group),
                    chat_id: Some(key.room),
                };
                classify_room_join(conn.call::<_, CChatRoomJoinVoiceChatResponse>(
                    "ChatRoom.JoinVoiceChat#1", &req,
                ).await)
            };
            // Never discard this terminal merely because its local audio call
            // left. The actor processes it under the original room fencing.
            let _ = tx.send(Msg::RoomJoinSettled(call, result, delivery));
        });
    }

    fn start_room_leave(&mut self, call: VoiceCallScope) {
        let Some(key) = RoomKey::of(call) else { return };
        let Some(conn) = self.conn.clone() else {
            self.room_wire.left(call, false);
            return;
        };
        let epoch = self.epoch.clone();
        let tx = self.tx.clone();
        tokio::spawn(async move {
            // No lease needed to clean up this original acknowledged Join:
            // membership revocation must stop audio immediately and may be
            // the reason we got here. This never authorizes a new Join.
            let confirmed = epoch.load(Ordering::Acquire) == key.epoch
                && conn.is_logged_on() && conn.steam_id() == key.account
                && conn.call::<_, CChatRoomLeaveVoiceChatResponse>(
                    "ChatRoom.LeaveVoiceChat#1",
                    &CChatRoomLeaveVoiceChatRequest {
                        chat_group_id: Some(key.group),
                        chat_id: Some(key.room),
                    },
                ).await.is_ok();
            let _ = tx.send(Msg::RoomLeaveSettled(call, confirmed));
        });
    }

    fn room_join_settled(&mut self, machine: &mut Machine, call: VoiceCallScope, result: RoomJoinResult,
        delivery: Option<RoomJoinDelivery>) {
        // The membership registry can change before its notification arrives.
        self.end_unauthorized_room(machine);
        let Some(leave) = self.room_wire.joined(call, result) else { return };
        let current = self.is_current(machine, call.session) && machine.call_scope() == Some(call);
        let awaiting = machine.expects_chat_receipt(call, true);
        if let Some(original) = leave {
            self.start_room_leave(original);
        }
        if current {
            let reply = match result {
                RoomJoinResult::Joined(id) => Ok(id.get()),
                RoomJoinResult::NotSent => Err("The voice room authorization changed before joining".into()),
                RoomJoinResult::Rejected => Err("Steam rejected access to the voice room".into()),
                RoomJoinResult::Unknown => Err("Steam did not confirm the voice room join".into()),
            };
            self.deliver(machine, call, Input::Reply(Reply::Joined(reply)));
        } else if let RoomJoinResult::Joined(id) = result {
            // A late successful Join still established a real remote chat ID.
            // Keep it retired even though the scoped local call is gone.
            self.remember_retired(id.get());
        }
        if let Some(d) = delivery {
            // Wire membership and this user's admission are different. The
            // reducer may have rejected a reused chat ID, wrong phase or lost
            // lease. Publish success only after its exact local binding.
            let adopted_chat = self.voice_chat.filter(|_| awaiting && machine.call_scope() == Some(call)
                && self.is_current(machine, call.session));
            d.settle(call, result, current, adopted_chat);
        }
    }

    fn room_conflict(&self, session: VoiceSessionScope, group: u64, room: u64) -> bool {
        if !self.room_wire.blocks(session, group, room) {
            return false;
        }
        (self.sink)(Event::VoiceRejected(
            "The previous voice room operation is not confirmed. Confirm again after it settles, or reconnect.".into(),
        ));
        true
    }

    fn tell<Req, Resp>(&self, scope: VoiceSessionScope, method: &'static str, req: Req)
    where
        Req: prost::Message + Send + 'static,
        Resp: prost::Message + Default + Send + 'static,
    {
        let Some(conn) = self.conn.clone() else {
            return;
        };
        let epoch = self.epoch.clone();
        tokio::spawn(async move {
            if epoch.load(Ordering::Acquire) == scope.epoch
                && conn.is_logged_on()
                && conn.call::<_, Resp>(method, &req).await.is_err()
            {
                tracing::debug!("voice: {method} did not complete");
            }
        });
    }

    fn allows_room(&self, group: u64, room: u64) -> bool {
        self.room_lease.is_some_and(|(g, r, lease)| {
            group == g
                && room == r
                && self
                    .groups
                    .as_ref()
                    .and_then(|groups| groups.voice_room_lease(g, r))
                    == Some(lease)
        })
    }

    fn attach_groups(&mut self, scope: VoiceSessionScope, groups: ActiveGroups) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        let mut watch = groups.watch_voice_rooms();
        let tx = self.tx.clone();
        self.watcher = Some(tokio::spawn(async move {
            while watch.changed().await.is_ok() {
                if tx.send(Msg::MembershipChanged(scope)).is_err() {
                    break;
                }
            }
        }));
        self.room_lease = None; // Never migrate an existing room admission to another registry.
        self.groups = Some(groups);
    }

    fn clear_groups(&mut self) {
        if let Some(watcher) = self.watcher.take() {
            watcher.abort();
        }
        self.groups = None;
        self.room_lease = None;
        self.visits = RoomVisits::default();
    }

    fn engine(&self, f: impl FnOnce(&Engine)) {
        if let Some((_, engine)) = &self.engine {
            f(engine);
        }
    }

    fn pad_call(scope: VoiceCallScope) -> ptt::PadCall {
        ptt::PadCall { owner: scope.session.account, epoch: scope.session.epoch,
            generation: scope.generation, target: match scope.target {
                CallTarget::Friend(id) => ptt::PadTarget::Friend(id),
                CallTarget::Room { group, room } => ptt::PadTarget::Room { group, room },
            } }
    }

    fn capture_context_matches(context: InputCaptureContext, call: VoiceCallScope,
        setup: u64, settings_revision: u64, capture_revision: u64) -> bool {
        context.call == Self::pad_call(call) && context.setup == setup
            && context.settings_revision == settings_revision && context.capture_revision == capture_revision
    }

    fn transmit(&self, on: bool, machine: &Machine) {
        if let Some((scope, engine)) = self.engine.as_ref() {
            let apply = || {
                let _sync = self.capture.current.lock().unwrap();
                let allowed = on
                    && machine.call_scope() == Some(*scope)
                    && self.is_current(machine, scope.session)
                    && machine.microphone_authorized()
                    && ptt_config_valid(&machine.settings)
                    && self.capture_ticket == Some((*scope, self.capture.ticket()))
                    && machine
                        .state()
                        .call
                        .is_some_and(|call| call.phase == CallPhase::InCall);
                if allowed {
                    let context=InputCaptureContext {
                        call: Self::pad_call(*scope),
                        setup: self.engine_setup,
                        settings_revision: self.edits.capture_settings_revision(),
                        capture_revision: self.capture.ticket(),
                    };
                    if !self.edits.devices.contains_key(&SettingsField::Input)
                        && engine.grant_microphone_with_preference(context,machine.settings.input.as_deref()) {
                        engine.set_muted(false);
                        engine.set_transmit(true);
                    } else {
                        stop_capture(engine);
                        // Real pre-open admission denied; the existing scoped
                        // fault reducer clears precisely this grant, not a
                        // newer selection/consent. No capture was authorized.
                        let _=self.tx.send(Msg::EngineEvent(*scope,self.engine_setup,
                            voice::EngineEvent::InputCaptureFault { context,
                                reason:"The selected microphone is not current; select and authorize it again".into() }));
                    }
                } else {
                    stop_capture(engine);
                }
            };
            if on && let CallTarget::Room { group, room } = scope.target {
                // No capture lock is held while taking the roster lock.
                if self.room_lease.is_some_and(|(g, r, lease)| g == group && r == room
                    && self.groups.as_ref().is_some_and(|registry| registry.with_voice_lease(g, r, lease, apply))) { return; }
                stop_capture(engine);
            } else {
                apply();
            }
        }
    }

    fn start_engine(
        &mut self,
        raw: &str,
        call: VoiceCallScope,
        machine: &Machine,
    ) -> Result<(), String> {
        let mut link = self.link.take().ok_or("Voice transport no longer exists")?;
        let t = self
            .transport
            .as_mut()
            .filter(|t| t.scope == call)
            .ok_or("Stale voice answer")?;
        let answer = Description::from_json(raw).map_err(|_| "Invalid Steam voice answer")?;
        if answer.kind != "answer" {
            return Err("Unexpected Steam voice description".into());
        }
        let remote = RemoteKey::from_description(&answer).ok_or("Unidentified Steam voice endpoint")?;
        link.apply_answer(&answer)?;
        let config=monitor_engine_config(machine);
        let tx = self.tx.clone();
        let callback = tx.clone();
        let setup = self.engine_setup.checked_add(1).ok_or("Voice setup identity exhausted")?;
        self.engine_setup = setup;
        self.capture_proof = None;
        let route_wake = tx.clone();
        let engine = Arc::new(TrackedAudio::open(&self.audio_owners, || Engine::start_scoped_with_output(
            link,
            config,
            Self::pad_call(call),
            Box::new(move |event| {
                let _ = callback.send(Msg::EngineEvent(call, setup, event));
            }),
            Box::new(move || { let _ = route_wake.send(Msg::OutputRouteChanged(call, setup)); }),
        )));
        // Install account preferences before exposing the receiver for grants.
        // The asynchronous proof still has to match this exact setup.
        self.processing_seq = self.processing_seq.checked_add(1).ok_or("Voice processing identity exhausted")?;
        let stamp = ProcessingStamp { call, setup, capture: self.capture.ticket(), serial: self.processing_seq };
        let cfg = processing_config(machine.settings.noise_gate, machine.settings.auto_gain_control);
        let sent = Self::queue_processing(&tx, &engine, stamp, cfg);
        self.processing_request = sent.then_some(ProcessingRequest { stamp, expected: cfg, edit: None });
        self.processing_proof = None;
        *self.capture.current.lock().unwrap() = Some((call, Arc::downgrade(&engine)));
        self.engine = Some((call, engine));
        if let CallTarget::Room { group, room } = call.target {
            let capture = Arc::downgrade(&self.capture);
            let armed = self.room_lease.is_some_and(|(g, r, lease)| g == group && r == room
                && self.groups.as_ref().is_some_and(|registry| registry.arm_voice_capture_stop(g, r, lease, move || {
                    if let Some(capture) = capture.upgrade() { capture.retire(|live| live == call); }
                })));
            if !armed {
                self.capture.retire(|live| live == call);
                return Err("Voice room membership changed".into());
            }
        }
        // Only a successful setup pins the answer. Do not mark confirmed
        // before the reducer receives SessionConnected: another queued wire
        // offer could otherwise be reduced without a session to acknowledge.
        t.bind_answer(remote);
        if let Some(early) = t.early.take()
            && t.remote.as_ref().is_some_and(|remote| remote.contains_server(early))
        {
            let _ = tx.send(Msg::ForCall(
                call,
                Input::Notice(Notice::SessionConnected(early)),
            ));
        }
        Ok(())
    }

    // Registration can be revoked before its queued notice. Use the existing
    // room -> registered worker -> output -> receive lock order. No device I/O,
    // network operation, wait for acknowledgement or persistence under a guard.
    fn with_member_engine<R>(&self, call: VoiceCallScope, setup: u64, accept: impl FnOnce(&Engine) -> R) -> Option<R> {
        let (owner, engine) = self.engine.as_ref()?;
        if *owner != call || self.engine_setup != setup { return None; }
        let apply = || {
            let slot = self.capture.current.lock().unwrap();
            if self.epoch.load(Ordering::Acquire) != call.session.epoch ||
                !slot.as_ref().is_some_and(|(registered, weak)|
                    *registered == call && weak.ptr_eq(&Arc::downgrade(engine))) { return None; }
            Some(accept(engine))
        };
        if let CallTarget::Room { group, room } = call.target {
            let mut result = None;
            if self.room_lease.is_some_and(|(g, r, lease)| g == group && r == room
                && self.groups.as_ref().is_some_and(|registry|
                    registry.with_voice_lease(g, r, lease, || { result = apply(); }))) { result }
            else { None }
        } else { apply() }
    }

    fn member_origin(&self, machine: &Machine, ticket: VoiceSettingsTicket, setup: u64, member: ReceiveMember) -> bool {
        ticket.call.is_some_and(|call| self.owns_engine_event(machine, call, setup)
            && machine.settings.readback.session == Some(ticket.session)
            && machine.participant_stream(call, member.who, member.revision) == Some(member.ssrc)
            && !machine.deaf() && machine.settings.output_volume > 0.0
            && !self.edits.devices.contains_key(&SettingsField::Output)
            && self.conn.as_ref().is_some_and(|conn| voice_transport_live(conn, ticket.session)))
    }

    fn begin_member(&mut self, machine: &mut Machine, ticket: VoiceSettingsTicket, change: VoiceSettingsChange) {
        use VoiceSettingsChange::*;
        use VoiceSettingsOutcome::*;
        let (who, revision) = match &change {
            PersonGain { who, stream_revision, .. } | PersonMute { who, stream_revision, .. } =>
                (*who, *stream_revision),
            _ => return,
        };
        let Some(call) = ticket.call else { self.settings_receipt(machine, ticket, change, Stale); return; };
        let Some(before) = machine.receive_members().into_iter().find(|m| m.who == who && m.revision == revision)
            else { self.settings_receipt(machine, ticket, change, Stale); return; };
        let setup = self.engine_setup;
        if self.member_request.is_some() || !self.member_origin(machine, ticket, setup, before) {
            self.settings_receipt(machine, ticket, change, Unavailable);
            return;
        }
        let mut after = before;
        match &change {
            PersonGain { gain, .. } if gain.is_finite() && (0.0..=4.0).contains(gain) => {
                // Use the original model's near-unity canonicalization for the
                // worker and the preference. Do not publish or save this draft.
                let mut draft = VoiceSettings::default();
                draft.set_volume(who, *gain);
                after.gain = draft.volume_of(who);
            }
            PersonMute { muted, .. } => after.muted = *muted,
            _ => { self.settings_receipt(machine, ticket, change, Invalid); return; }
        }
        let tx = self.tx.clone();
        let proof = self.with_member_engine(call, setup, |engine|
            engine.change_member_tracked(Self::pad_call(call), before, after, move |verified| {
                let _ = tx.send(Msg::MemberReadback(ticket, setup, verified));
            })).flatten();
        let Some(proof) = proof else { self.settings_receipt(machine, ticket, change, Unavailable); return; };
        self.member_request = Some(MemberEditRequest { ticket, setup, before, change, proof });
        let timer = self.tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = timer.send(Msg::MemberReadback(ticket, setup, false));
        });
    }

    fn settle_member(&mut self, machine: &mut Machine, ticket: VoiceSettingsTicket, setup: u64, verified: bool) {
        if !self.member_request.as_ref().is_some_and(|r| r.ticket == ticket && r.setup == setup) { return; }
        let r = self.member_request.take().unwrap();
        let current = self.member_origin(machine, ticket, setup, r.before);
        let accepted = verified && current && machine.settings.readback.revision < u64::MAX
            && ticket.call.is_some_and(|call|
            self.with_member_engine(call, setup, |e| r.proof.with_current(e, || {
                match &r.change {
                    VoiceSettingsChange::PersonGain { who, gain, .. } => machine.settings.set_volume(*who, *gain),
                    VoiceSettingsChange::PersonMute { who, muted, .. } =>
                        if *muted { machine.settings.people_muted.insert(*who); }
                        else { machine.settings.people_muted.remove(who); },
                    _ => unreachable!(),
                }
            })).flatten().is_some());
        if !accepted {
            r.proof.withdraw();
            self.settings_receipt(machine, ticket, r.change, if current { VoiceSettingsOutcome::Unavailable }
                else { VoiceSettingsOutcome::Stale });
            return;
        }
        self.member_proof = Some((ticket, setup, r.before, r.proof));
        self.accept_settings_field(machine, ticket, r.change, VoiceSettingsOutcome::Applied, Vec::new());
    }

    fn refresh_member_receipt(&mut self, machine: &mut Machine) -> bool {
        if let Some(r) = &self.member_request {
            let (ticket, setup) = (r.ticket, r.setup);
            if !self.member_origin(machine, ticket, setup, r.before) ||
                !ticket.call.is_some_and(|call| self.with_member_engine(call, setup,
                    |e| r.proof.with_current(e, || ())).flatten().is_some()) {
                self.settle_member(machine, ticket, setup, false);
            }
        }
        let Some((ticket, setup, member, proof)) = &self.member_proof else { return false; };
        if machine.settings.readback.receipt.as_ref().is_none_or(|r|
            r.ticket != *ticket || r.outcome != VoiceSettingsOutcome::Applied) {
            self.member_proof = None;
            return false;
        }
        if self.member_origin(machine, *ticket, *setup, *member) && ticket.call.is_some_and(|call|
            self.with_member_engine(call, *setup, |e| proof.with_current(e, || ())).flatten().is_some()) {
            return false;
        }
        self.member_proof = None;
        if let Some(r) = machine.settings.readback.receipt.as_mut() { r.outcome = VoiceSettingsOutcome::Stale; }
        true
    }

    fn queue_processing(tx: &mpsc::UnboundedSender<Msg>, engine: &Engine, stamp: ProcessingStamp,
        cfg: voice::InputProcessingConfig) -> bool {
        let wake = tx.clone();
        if !engine.set_input_processing_tracked(cfg, move |proof| {
            let _ = wake.send(Msg::ProcessingReadback(stamp, Some(proof)));
        }) { return false; }
        // A terminated/stalled worker must never strand a request or claim success.
        let timer = tx.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = timer.send(Msg::ProcessingReadback(stamp, None));
        });
        true
    }

    fn processing_origin(&self, machine: &Machine, stamp: ProcessingStamp) -> bool {
        self.owns_engine_event(machine, stamp.call, stamp.setup) && self.capture.ticket() == stamp.capture
            && match stamp.call.target {
                CallTarget::Room { group, room } => self.allows_room(group, room),
                CallTarget::Friend(_) => true,
            }
            && machine.settings.readback.session == Some(stamp.call.session)
            && self.conn.as_ref().is_some_and(|conn| voice_transport_live(conn, stamp.call.session))
    }

    fn processing_observed(&self, machine: &Machine)
        -> Option<(VoiceCallScope, u64, model::voice::VoiceGateLevel, bool)> {
        let (stamp, proof) = self.processing_proof.as_ref()?;
        let (_, engine) = self.engine.as_ref()?;
        let s = &machine.settings;
        (self.processing_origin(machine, *stamp)
            && proof.current_for(engine) == Some(processing_config(s.noise_gate, s.auto_gain_control)))
            .then_some((stamp.call, stamp.capture, s.noise_gate, s.auto_gain_control))
    }

    // The voice actor (not the UI or PCM thread) owns private preference
    // writes. Do not turn a deferred write, disk failure or retired epoch's
    // silent skip into a persisted-selection receipt.
    fn save_processing(&mut self, machine: &mut Machine, ticket: VoiceSettingsTicket, change: VoiceSettingsChange,
        requested_outcome: VoiceSettingsOutcome) -> bool {
        let Some((gate, agc, _)) = processing_edit(&machine.settings, &change) else { return false; };
        let Some(revision) = self.settings_saves.revision.checked_add(1) else { return false; };
        let Some(ui_revision) = machine.settings.readback.revision.checked_add(1) else { return false; };
        let scope = ticket.session;
        let mut candidate = machine.settings.clone();
        candidate.noise_gate = gate;
        candidate.auto_gain_control = agc;
        let saved = {
            let mut writes = SETTINGS_WRITES.lock().unwrap();
            self.is_current(machine, scope) && machine.call_scope() == ticket.call
                && self.conn.as_ref().is_some_and(|conn| voice_transport_live(conn, scope))
                && writes.0.get(&scope.account).is_some_and(|(epoch, rev)| *epoch == scope.epoch && *rev < revision)
                && matches!(writes.replace(SettingsSave { session: scope, revision }, &candidate,
                    crate::store::config_dir_for_read, crate::store::write_private), Ok(SettingsWriteOutcome::Written))
                && writes.0.get(&scope.account) == Some(&(scope.epoch, revision))
        };
        if !saved {
            self.settings_receipt(machine, ticket, change, VoiceSettingsOutcome::Unavailable);
            return false;
        }
        self.settings_saves.revision = revision;
        self.settings_saves.take_dirty(scope); // candidate included all earlier accepted fields.
        machine.settings.noise_gate = gate;
        machine.settings.auto_gain_control = agc;
        machine.settings.readback.revision = ui_revision;
        // The successful existing processing transaction wrote the entire
        // candidate, including the earlier accepted ordinary fields.
        machine.settings.readback.persistence.settle(scope, revision, ui_revision, true);
        let applied = self.processing_observed(machine);
        machine.settings.readback.processing_applied = applied;
        self.edits.fields.insert(SettingsField::Processing, ui_revision);
        let outcome = if requested_outcome == VoiceSettingsOutcome::Applied && applied.is_none() {
            VoiceSettingsOutcome::Stale
        } else { requested_outcome };
        self.settings_receipt(machine, ticket, change, outcome);
        true
    }

    fn settle_processing(&mut self, machine: &mut Machine, stamp: ProcessingStamp,
        proof: Option<voice::engine::InputProcessingReadback>) {
        if !self.processing_request.as_ref().is_some_and(|req| req.stamp == stamp) { return; }
        let req = self.processing_request.take().unwrap();
        machine.settings.readback.processing_pending = None;
        let actual = self.engine.as_ref().and_then(|(_, e)| proof.as_ref()?.current_for(e));
        let live = self.processing_origin(machine, stamp);
        let valid = live && actual == Some(req.expected);
        self.processing_proof = None;
        if !valid {
            // A late success, disconnected worker, or revoked input is not an edit.
            // Roll back only on the original still-installed worker; never touch a replacement.
            if self.owns_engine_event(machine, stamp.call, stamp.setup) && req.edit.is_some()
                && let Some((_, e)) = &self.engine {
                e.set_input_processing(processing_config(machine.settings.noise_gate, machine.settings.auto_gain_control));
            }
            if let Some((ticket, change)) = req.edit {
                self.settings_receipt(machine, ticket, change, if live { VoiceSettingsOutcome::Unavailable }
                    else { VoiceSettingsOutcome::Stale });
            }
            return;
        }
        self.processing_proof = proof.map(|p| (stamp, p));
        if let Some((ticket, change)) = req.edit {
            if !self.save_processing(machine, ticket, change, VoiceSettingsOutcome::Applied) {
                self.processing_proof = None;
                if self.owns_engine_event(machine, stamp.call, stamp.setup) && let Some((_, engine)) = &self.engine {
                    engine.set_input_processing(processing_config(machine.settings.noise_gate, machine.settings.auto_gain_control));
                }
            }
        }
    }

    fn remember_retired(&mut self, voice_chat: u64) {
        self.retired.remember(voice_chat);
    }

    fn terminal_chat_notice(&mut self, voice_chat: u64, current: Option<VoiceCallScope>) -> Option<Notice> {
        // Ended and an authenticated self-departure both retire this exact
        // chat locally. Neither permits a new peer-only End for that old chat.
        let current_answer = self.friend_wire.observe_remote_end(voice_chat, current);
        if voice_chat == 0 || self.retired.contains(&voice_chat) { return None; }
        let invited = self.pending.values().any(|p| p.ticket.voice_chat == voice_chat);
        if current_answer || self.voice_chat == Some(voice_chat) || invited {
            self.pending.retain(|_, p| p.ticket.voice_chat != voice_chat);
            self.remember_retired(voice_chat);
            Some(Notice::Ended { voice_chat })
        } else {
            // End may be received before its Join/Request reply. No active
            // call or invite has yet established this ID, so do not apply it
            // to the currently visible generation.
            self.retired.observe_unbound_end(voice_chat);
            None
        }
    }

    fn stop_ring(&mut self) {
        self.monitor_ring = None;
        self.ring = None;
        self.ring_witness = None;
    }

    fn stop_engine(&mut self) {
        self.stop_engine_with(|runner| {
            let (scope, engine) = runner.engine.take()?;
            let mut slot = runner.capture.current.lock().unwrap();
            if registered_audio_matches(slot.as_ref(), scope, &engine) {
                *slot = None;
            }
            engine.retire_call();
            drop(slot);
            Some(engine)
        });
    }

    // The actor retires the current generation synchronously; only its
    // physical destruction is deferred. Offline tests supply a blocking
    // resource at that boundary and exercise the same stop and shutdown.
    fn stop_engine_with<T: Send + 'static>(&mut self, retire: impl FnOnce(&mut Self) -> Option<T>) {
        self.monitor_engine=None;
        self.status = StatusOutbox::default();
        if let Some(mut link) = self.link.take() {
            link.close();
        }
        self.transport = None;
        if let Some(voice_chat) = self.voice_chat.take() {
            self.remember_retired(voice_chat);
        }
        self.capture_ticket = None;
        self.capture_proof = None;
        self.duplex.retire();
        if let Some(engine) = retire(self) {
            self.retiring_engines.spawn_blocking(move || drop(engine));
        }
    }

    fn report(&self, call: VoiceCallScope, voice_chat: u64, s: Session) {
        let req = CVoiceChatUpdateVoiceChatWebRtcDataRequest {
            voice_chatid: Some(voice_chat),
            ip_webrtc_server: Some(s.server_ip),
            port_webrtc_server: Some(s.server_port),
            ip_webrtc_client: Some(s.client_ip),
            port_webrtc_client: Some(s.client_port),
            ssrc_my_sending_stream: Some(s.ssrc),
            user_agent: Some(concat!("Aurora/", env!("CARGO_PKG_VERSION")).to_owned()),
            has_audio_worklets_support: Some(false),
            has_webrtc_data_channel: Some(false),
            accepts_webrtc_video: Some(false),
            sends_webrtc_video: Some(false),
        };
        self.ask(
            call,
            "VoiceChat.UpdateVoiceChatWebRTCData#1",
            req,
            |r: Result<CVoiceChatUpdateVoiceChatWebRtcDataResponse, String>| {
                Reply::Reported(r.map(|_| ()))
            },
        );
    }

    fn actions(&mut self, actions: Vec<Action>, machine: &Machine) {
        let call = machine.call_scope();
        let session = machine.session_scope();
        // Revoke local-only PCM before any call engine or transport action.
        if let Some(call) = call { local_monitor::block(call.session); }
        if let Some((old, d)) = self.preparing_join.take_if(|(scope, _)| Some(*scope) != call) {
            let failed = actions.iter().any(|a| matches!(a, Action::Ended(CallEnd::Failed(_) | CallEnd::NoAnswer)));
            d.retire_before_wire(old, failed);
        }
        self.generation
            .store(machine.generation(), Ordering::Release);
        if !call.is_some_and(|c| matches!(c.target, CallTarget::Room { .. })) {
            self.room_lease = None;
        }
        for action in actions {
            match action {
                Action::Connect => {
                    let Some(call) = call.filter(|c| self.is_current(machine, c.session)) else {
                        continue;
                    };
                    let mut link = Link::new();
                    let offer = link.offer();
                    self.transport = Some(Transport {
                        scope: call,
                        ssrc: link.ssrc(),
                        remote: None,
                        early: None,
                        pending_remote: VecDeque::new(),
                        early_remote_retired: false,
                        confirmed: None,
                        engine_connected: false,
                    });
                    self.link = Some(link);
                    let req = CWebRtcClientInitiateWebRtcConnectionRequest {
                        sdp: Some(offer),
                        browser_name: Some("Aurora".to_owned()),
                        browser_version: Some(env!("CARGO_PKG_VERSION").to_owned()),
                    };
                    self.ask(
                        call,
                        "WebRTCClient.InitiateWebRTCConnection#1",
                        req,
                        |r: Result<CWebRtcClientInitiateWebRtcConnectionResponse, String>| {
                            Reply::Offer(r.map(|answer| answer.remote_description().to_owned()))
                        },
                    );
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(SETUP_TIMEOUT).await;
                        let _ = tx.send(Msg::SetupTimeout(call));
                    });
                }
                Action::StartEngine { answer } => {
                    if let Some(call) = call.filter(|c| self.is_current(machine, c.session)) {
                        // Keep the original reducer answer while waiting;
                        // repeated replies must not replace or extend it.
                        if self.monitor_engine.as_ref().is_some_and(|p| p.call == call) { continue; }
                        self.monitor_engine=None;
                        self.advance_monitor_engine(PendingMonitorEngine {
                            call, answer, expires:tokio::time::Instant::now()+SETUP_TIMEOUT,
                        },machine);
                    }
                }
                Action::StopEngine => {
                    self.monitor_engine = None;
                    self.stop_engine();
                }
                Action::JoinRoom { group, room } => {
                    if let Some(call) = call.filter(|c| c.target == (CallTarget::Room { group, room })
                        && self.is_current(machine, c.session))
                    {
                        self.start_room_join(call);
                    }
                }
                Action::RetireRoom(original) => {
                    if self.is_current(machine, original.session)
                        && let Some(leave) = self.room_wire.retire(original)
                    {
                        self.start_room_leave(leave);
                    }
                }
                Action::RoomEndedWithoutReceipt(original) => {
                    self.room_wire.remote_end(original);
                }
                Action::RequestCall(friend) => {
                    if let Some(call) = call.filter(|c| c.target == CallTarget::Friend(friend)
                        && self.is_current(machine, c.session)) {
                        self.start_friend_open(call, FriendOpen::Request);
                    }
                }
                Action::AnswerCall { friend, voice_chat, accept } => {
                    if accept {
                        if let Some(call) = call.filter(|c| c.target == CallTarget::Friend(friend)
                            && self.is_current(machine, c.session)) {
                            self.start_friend_open(call, FriendOpen::Answer(voice_chat));
                        }
                    } else if let Some(session) = session {
                        // Decline addresses a single invitation ID, not a peer-wide End.
                        self.tell::<_, CVoiceChatAnswerOneOnOneChatResponse>(
                            session, "VoiceChat.AnswerOneOnOneChat#1",
                            CVoiceChatAnswerOneOnOneChatRequest {
                                voice_chatid: Some(voice_chat), steamid_partner: Some(friend),
                                accepted_request: Some(false),
                            },
                        );
                    }
                }
                Action::EndCall(original) => {
                    if self.is_current(machine, original.session) && self.friend_wire.retire(original) {
                        self.start_friend_end(original);
                    }
                }
                Action::FriendEndedRemotely(original) => self.friend_wire.remote_end(original),
                Action::Report {
                    voice_chat,
                    session,
                } => {
                    if let Some(call) = call {
                        self.report(call, voice_chat, session);
                    }
                }
                Action::SendStatus { voice_chat, muted, deaf, no_mic } => {
                    // Only the existing joined-call reducer may create a
                    // notification. The retry path never synthesizes one.
                    if let Some(stamp) = self.status_stamp(machine, voice_chat, StatusValue { muted, deaf, no_mic }) {
                        self.status.note(stamp, tokio::time::Instant::now());
                    } else {
                        self.prune_status(machine);
                    }
                }
                Action::Acknowledge {
                    version,
                    session: s,
                } => {
                    if let Some(session) = session {
                        let req = CWebRtcClientAcknowledgeUpdatedRemoteDescriptionRequest {
                            ip_webrtc_server: Some(s.server_ip),
                            port_webrtc_server: Some(s.server_port),
                            ip_webrtc_session_client: Some(s.client_ip),
                            port_webrtc_session_client: Some(s.client_port),
                            remote_description_version: Some(version),
                        };
                        self.tell::<_, CWebRtcClientAcknowledgeUpdatedRemoteDescriptionResponse>(
                            session,
                            "WebRTCClient.AcknowledgeUpdatedRemoteDescription#1",
                            req,
                        );
                    }
                }
                Action::Transmit(false) if self.engine.as_ref().is_some_and(|(old, _)| Some(*old) != call) => {
                    self.engine(Engine::retire_call);
                }
                Action::Transmit(on) => self.transmit(on, machine),
                Action::Mute(true) => self.transmit(false, machine),
                Action::Mute(false) => {} // Only the scoped transmit gate may open input.
                Action::Deaf(on) => self.engine(|engine| engine.set_deaf(on)),
                Action::RefreshReceive => {
                    if let Some((live, engine)) = &self.engine
                        && call == Some(*live) && self.is_current(machine, live.session) {
                        let members = machine.receive_members();
                        // Ingress-side membership withdrawal is fenced in
                        // Engine as well: an already queued action cannot reopen it.
                        engine.set_receive_members(Self::pad_call(*live), members);
                    }
                }
                Action::InputGain(gain) => self.engine(|engine| engine.set_input_gain(gain)),
                Action::OutputGain(gain) => self.engine(|engine| engine.set_output_gain(gain)),
                Action::PushToTalk(_) => {
                    self.engine(|engine| {
                        engine.set_push_to_talk(configured_ptt(&machine.settings))
                    });
                }
                Action::InputDevice(id) => self.engine(|engine| engine.set_input_device(id)),
                Action::OutputDevice(id) => self.engine(|engine| engine.set_output_device(id)),
                Action::Ring(on) => {
                    self.stop_ring();
                    if let Some(session) = session.filter(|s| on && self.is_current(machine, *s)) {
                        self.advance_monitor_ring(PendingMonitorRing {
                            session, outgoing: call.filter(|_| machine.state().call
                                .is_some_and(|state| state.phase == CallPhase::Ringing)),
                            incoming:machine.state().incoming_tickets,
                            expires:call.filter(|_| machine.state().call
                                .is_some_and(|state| state.phase == CallPhase::Ringing))
                                .map(|_|tokio::time::Instant::now()+RING_TIMEOUT)
                                .or_else(||self.pending.values().filter(|p| p.ticket.identifies(session)
                                    && machine.matches_invite(p.ticket)).map(|p|p.expires).max())
                                .unwrap_or_else(tokio::time::Instant::now),
                        },machine);
                    }
                }
                Action::RingTimer => {
                    let Some(call) = call else { continue };
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(RING_TIMEOUT).await;
                        let _ = tx.send(Msg::ForCall(call, Input::RingTimeout));
                    });
                }
                Action::SaveSettings => {
                    // The existing receipt describes the live preference, not
                    // a successful disk write. Persistence is coalesced below.
                    voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
                    if let Some(session) = session
                        && machine.settings.readback.session == Some(session)
                        && let Some(wake) = self.settings_saves.note(session)
                    {
                        let tx = self.tx.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(SAVE_DELAY).await;
                            let _ = tx.send(Msg::SaveSettings(wake));
                        });
                    }
                }
                Action::Ended(why) => voice_event(&self.sink, VoiceEvent::Ended(why)),
            }
        }
        // The actor's publish boundary completes local safety and room
        // authority rechecks before the latest notification is enqueued.
    }

    /// An engine event is asynchronous and may already have lost its key,
    /// grant, selected endpoint, membership or actual engine. A stored route
    /// is not authorization; only the live exact proof may publish it.
    fn input_capture_origin_current(&self, machine: &Machine, call: VoiceCallScope, proof: &InputCaptureProof) -> bool {
        let context = proof.context;
        Self::capture_context_matches(context, call, self.engine_setup,
            self.edits.capture_settings_revision(), self.capture.ticket())
            && self.is_current(machine, call.session)
            && machine.call_scope() == Some(call)
            && self.capture_ticket == Some((call, context.capture_revision))
            && machine.settings.readback.capture == Some((call, context.capture_revision))
            && !self.edits.devices.contains_key(&SettingsField::Input)
            && machine.microphone_authorized() && !machine.muted()
            && machine.state().call.is_some_and(|c| c.phase == CallPhase::InCall)
            && ptt_config_valid(&machine.settings)
            && !proof.route.id.is_empty()
            && machine.settings.input.as_deref().is_none_or(|id| id == proof.route.id.as_str())
    }

    // Same lock ordering as transmit: room lease -> synchronous capture
    // revocation lock -> Engine gate -> key epoch. Only a pure local model
    // update is allowed under these locks; publish and CM notifications follow.
    fn with_live_input_capture<R>(&self, call: VoiceCallScope, proof: &InputCaptureProof, accept: impl FnOnce() -> R) -> Option<R> {
        let apply = || {
            let slot = self.capture.current.lock().unwrap();
            let (live, engine) = self.engine.as_ref()?;
            if *live != call || self.engine_setup != proof.context.setup
                || self.epoch.load(Ordering::Acquire) != call.session.epoch
                || self.capture.ticket() != proof.context.capture_revision
                || !slot.as_ref().is_some_and(|(registered, weak)|
                    *registered == call && weak.ptr_eq(&Arc::downgrade(engine)))
            { return None; }
            engine.with_current_input_capture(proof, accept)
        };
        if let CallTarget::Room { group, room } = call.target {
            let mut result = None;
            if self.room_lease.is_some_and(|(g, r, lease)| g == group && r == room
                && self.groups.as_ref().is_some_and(|registry|
                    registry.with_voice_lease(g, r, lease, || { result = apply(); })))
            { result } else { None }
        } else { apply() }
    }

    fn current_input_capture(&self, machine: &Machine, call: VoiceCallScope, proof: &InputCaptureProof) -> bool {
        self.input_capture_origin_current(machine, call, proof)
            && self.with_live_input_capture(call, proof, || ()).is_some()
    }

    fn clear_input_capture(&mut self, machine: &mut Machine) -> bool {
        self.capture_proof = None;
        let duplex_changed = self.retire_duplex(machine);
        machine.settings.readback.input_device.verified_route.take().is_some() || duplex_changed
    }

    fn engine_origin_matches(current_call: Option<VoiceCallScope>, current_engine: Option<(VoiceCallScope, u64)>,
        call: VoiceCallScope, setup: u64) -> bool {
        setup != 0 && current_call == Some(call) && current_engine == Some((call, setup))
    }

    fn owns_engine_event(&self, machine: &Machine, call: VoiceCallScope, setup: u64) -> bool {
        self.is_current(machine, call.session) && Self::engine_origin_matches(machine.call_scope(),
            self.engine.as_ref().map(|(owner, _)| (*owner, self.engine_setup)), call, setup)
    }

    fn owns_registered_engine_event(&self, machine: &Machine, call: VoiceCallScope, setup: u64) -> bool {
        if !self.owns_engine_event(machine, call, setup) { return false; }
        // Leave, access withdrawal and room moves can cut the ingress
        // registration before their actor message is processed. A queued
        // success or fault must not revive or finish the locally sealed call.
        let slot = self.capture.current.lock().unwrap();
        self.is_current(machine, call.session) && self.engine.as_ref().is_some_and(|(_, engine)|
            registered_audio_matches(slot.as_ref(), call, engine))
    }

    // A room lease may disappear before its queued notice arrives. Read only
    // the currently registered engine under its existing lease; never query,
    // configure or open an audio device from the actor.
    fn with_live_output<R>(&self, call: VoiceCallScope, accept: impl FnOnce(Option<u64>, &voice::audio::DeviceRoute) -> R) -> Option<R> {
        let (owner, engine) = self.engine.as_ref()?;
        if *owner != call { return None; }
        let apply = || engine.with_active_output(|request, route| {
            (self.epoch.load(Ordering::Acquire) == call.session.epoch).then(|| accept(request, route))
        }).flatten();
        if let CallTarget::Room { group, room } = call.target {
            let mut result = None;
            if self.room_lease.is_some_and(|(g, r, lease)| g == group && r == room
                && self.groups.as_ref().is_some_and(|registry|
                    registry.with_voice_lease(g, r, lease, || { result = apply(); }))) {
                result
            } else { None }
        } else { apply() }
    }

    // A queued talking sample must still belong to the current engine AND
    // media gates. Use the established room -> capture registration -> engine
    // lock ordering, and mutate only the pure reducer under those guards.
    fn with_live_talking<R>(
        &self, call: VoiceCallScope, sampled: TalkingGeneration,
        accept: impl FnOnce(TalkingGeneration) -> R,
    ) -> Option<R> {
        let (owner, engine) = self.engine.as_ref()?;
        if *owner != call { return None; }
        let apply = || {
            let slot = self.capture.current.lock().unwrap();
            if !slot.as_ref().is_some_and(|(registered, weak)|
                *registered == call && weak.ptr_eq(&Arc::downgrade(engine))) { return None; }
            engine.with_current_talking(Self::pad_call(call), sampled, |current| {
                (self.epoch.load(Ordering::Acquire) == call.session.epoch).then(|| accept(current))
            }).flatten()
        };
        if let CallTarget::Room { group, room } = call.target {
            let mut result = None;
            if self.room_lease.is_some_and(|(g, r, lease)| g == group && r == room
                && self.groups.as_ref().is_some_and(|registry|
                    registry.with_voice_lease(g, r, lease, || { result = apply(); }))) {
                result
            } else { None }
        } else { apply() }
    }

    // Called only under the current engine's exact active route gate. Does not
    // touch the preference, pending request, receipt, revision, or save state.
    fn observe_active_output(machine: &mut Machine, call: VoiceCallScope, route: &voice::audio::DeviceRoute) -> Option<bool> {
        if route.id.is_empty() || route.serial == 0 || route.instance == 0
            || !machine.confirmed_device(call, false) { return None; }
        let saved = &mut machine.settings.readback.output_device.verified_route;
        if saved.as_ref().is_some_and(|(owner, id)| *owner == call && id == &route.id) { return Some(false); }
        *saved = Some((call, route.id.clone()));
        Some(true)
    }

    fn changed_output_label(&mut self,next:Option<(VoiceCallScope,u64,voice::audio::DeviceRoute)>)->bool{
        if self.output_label_route==next{return false;}
        self.output_label_route=next;
        true
    }

    fn start_inventory(&mut self){
        if self.edits.inventory_flight.is_some(){return;}
        let Some((session,query,notify))=self.edits.inventory_wanted.take()else{return;};
        self.edits.inventory_flight=Some((session,query,notify));
        // Route-wake unit fixtures deliver synthetic inventory completions.
        // No newly introduced automatic device enumeration in test builds.
        #[cfg(test)]
        if !notify{
            let _=self.tx.send(Msg::DeviceList(session,query,None));
            return;
        }
        let Some(runtime)=tokio::runtime::Handle::try_current().ok()else{
            self.edits.inventory_flight=None;
            return;
        };
        let epoch=self.epoch.clone();
        let tx=self.tx.clone();
        runtime.spawn_blocking(move||{
            if epoch.load(Ordering::Acquire)==session.epoch{
                let _=tx.send(Msg::DeviceList(session,query,read_devices()));
            }
        });
    }

    fn replace_inventory(&mut self,machine:&mut Machine,request:Option<(VoiceSessionScope,bool)>){
        // Invalidate the old title data before a new read or any device
        // choice. None is unknown, not an empty confirmed inventory.
        let query=machine.settings.readback.revision.checked_add(1);
        if let Some(query)=query{machine.settings.readback.revision=query;}
        self.edits.inventory_query=query.unwrap_or(0);
        self.edits.inventory=None;
        self.edits.inventory_wanted=request.zip(query).map(|((session,notify),query)|(session,query,notify));
        machine.settings.readback.inventory_revision=None;
        voice_event(&self.sink,VoiceEvent::Settings(machine.settings.clone()));
        voice_event(&self.sink,VoiceEvent::Devices {inputs:Vec::new(),outputs:Vec::new()});
        self.start_inventory();
    }

    fn finish_inventory(&mut self,machine:&mut Machine,session:VoiceSessionScope,query:u64,lists:Option<DeviceLists>){
        let Some((owner,waiting,notify))=self.edits.inventory_flight else{return;};
        if owner!=session||waiting!=query{return;}
        // A same-node-name recreation is a different service identity even
        // if the label wake is behind this worker reply in the mailbox.
        if self.is_current(machine,session){self.refresh_output_route(machine);}
        self.edits.inventory_flight=None;
        if self.is_current(machine,session)&&self.edits.inventory_query==query {
            let (inputs,outputs)=lists.clone().unwrap_or_default();
            voice_event(&self.sink,VoiceEvent::Devices{inputs,outputs});
            machine.settings.readback.inventory_revision=lists.as_ref().map(|_|query);
            self.edits.inventory=lists;
            voice_event(&self.sink,VoiceEvent::Settings(machine.settings.clone()));
            if notify&&self.edits.inventory.is_none(){
                (self.sink)(Event::VoiceRejected("Couldn't list voice audio devices".into()));
            }
        }
        self.start_inventory();
    }

    fn refresh_output_route(&mut self, machine: &mut Machine) -> bool {
        let scope = machine.call_scope().filter(|call| self.is_current(machine, call.session)
            && machine.settings.readback.session == Some(call.session));
        let setup=self.engine_setup;
        let observed = scope.and_then(|call| self.with_live_output(call,
            |_,route|Self::observe_active_output(machine,call,route)
                .map(|changed|(changed,(call,setup,route.clone()))))).flatten();
        let (changed,stamp)=match observed {
            Some((changed,stamp))=>(changed,Some(stamp)),
            None=>(machine.settings.readback.output_device.verified_route.take().is_some(),None),
        };
        let had_label=self.output_label_route.is_some();
        let next_scope=stamp.as_ref().map(|(call,setup,_)|(*call,*setup));
        // The first activation merely records its original route. Automatic
        // inventory reads are for actual loss/replacement within that scope,
        // not every initial join or a call that never had playback.
        let hotplug=had_label||next_scope.is_some()&&self.output_label_scope==next_scope;
        let labels_changed=self.changed_output_label(stamp);
        if let Some(next)=next_scope{self.output_label_scope=Some(next);}
        else if scope.map(|call|(call,setup))!=self.output_label_scope{self.output_label_scope=None;}
        let output_changed = changed || hotplug && labels_changed;
        // replace_inventory publishes Settings immediately, before publish()
        // receives output_changed. Fence that earlier publication too.
        if output_changed { self.refresh_duplex(machine, true); }
        if hotplug&&labels_changed&&machine.settings.readback.session.is_some(){
            let request=scope.filter(|_|machine.state().call.is_some_and(|call|call.phase==CallPhase::InCall))
                .map(|call|(call.session,false));
            // Route labels only follow a current call. Leave never launches
            // an autonomous inventory probe; existing explicit refresh stays.
            self.replace_inventory(machine,request);
        }
        output_changed
    }

    fn start_engine_after_monitor(&mut self, answer: &str, call: VoiceCallScope, machine: &Machine) {
        if let Err(reason) = self.start_engine(answer, call, machine) {
            let _ = self.tx.send(Msg::ForCall(
                call, Input::Engine(voice::EngineEvent::Failed(reason)),
            ));
        }
    }

    fn monitor_handoff_due(&self) -> Option<tokio::time::Instant> {
        (self.monitor_ring.is_some() || self.monitor_engine.is_some())
            .then(|| tokio::time::Instant::now() + Duration::from_millis(40))
    }

    fn advance_monitor_ring(&mut self,pending:PendingMonitorRing,machine:&Machine) {
        let now=tokio::time::Instant::now();
        if !self.is_current(machine,pending.session)||!pending.current(machine,now){return;}
        let released=local_monitor::handoff_ready(pending.session);
        let now=tokio::time::Instant::now();
        if !pending.current(machine,now){return;}
        if let Some(output)=pending.output_if_released(machine,now,released) {
            self.ring=Some(Ringer::start(output.clone()));
            self.ring_witness=Some((pending,output));
        } else {self.monitor_ring=Some(pending);}
    }

    fn advance_monitor_engine(&mut self,pending:PendingMonitorEngine,machine:&Machine) {
        let now=tokio::time::Instant::now();
        let transport_current=self.is_current(machine,pending.call.session)
            && self.engine.is_none() && self.link.is_some()
            && self.transport.as_ref().is_some_and(|t|t.scope==pending.call);
        // Do not even query/retire the local monitor for a stale answer.
        let first=pending.step(machine,now,transport_current,false);
        let next=if first==MonitorEngineStep::Waiting {
            let released=local_monitor::handoff_ready(pending.call.session);
            pending.step(machine,tokio::time::Instant::now(),transport_current,released)
        }else{first};
        match next {
            MonitorEngineStep::Retired=>{},
            MonitorEngineStep::Expired=>{
                let _=self.tx.send(Msg::ForCall(pending.call,
                    Input::Engine(voice::EngineEvent::Failed("Local microphone test did not release in time".into()))));
            }
            MonitorEngineStep::Waiting=>self.monitor_engine=Some(pending),
            MonitorEngineStep::Start=>self.start_engine_after_monitor(&pending.answer,pending.call,machine),
        }
    }

    fn drive_monitor_handoff(&mut self,machine:&Machine) {
        // Existing active cue: immediately seal the old route on an output
        // edit, and only re-admit the original still-current unexpired cue.
        // No new user operation, no new deadline, no fallback endpoint.
        if self.ring_witness.as_ref().is_some_and(|(pending,_)|
            !self.is_current(machine,pending.session)||!pending.owns(machine)) {
            self.ring=None;
            self.ring_witness=None;
        } else if self.ring_witness.as_ref().is_some_and(|(_,output)|output!=&machine.settings.output) {
            self.ring=None;
            self.monitor_ring=self.ring_witness.take().map(|(pending,_)|pending);
        }
        if let Some(pending)=self.monitor_ring.take(){self.advance_monitor_ring(pending,machine);}
        if let Some(pending)=self.monitor_engine.take(){self.advance_monitor_engine(pending,machine);}
    }

    fn publish(&mut self, machine: &mut Machine) {
        self.expire_invites(machine, tokio::time::Instant::now());
        self.drive_monitor_handoff(machine);
        self.prune_status(machine);
        let scope = machine.call_scope();
        // Activation may precede Joined/Reported. Recheck on that transition,
        // on MediaBack and on route wakes using only live in-memory ownership.
        let output_changed = self.refresh_output_route(machine);
        let member_changed = self.refresh_member_receipt(machine);
        if let Some(stamp) = self.processing_request.as_ref().map(|req| req.stamp)
            && !self.processing_origin(machine, stamp) {
            self.settle_processing(machine, stamp, None);
        }
        let processing = self.processing_observed(machine);
        let processing_changed = machine.settings.readback.processing_applied != processing;
        machine.settings.readback.processing_applied = processing;
        if processing_changed && processing.is_none()
            && let Some(receipt) = machine.settings.readback.receipt.as_mut()
            && matches!(receipt.change, VoiceSettingsChange::NoiseGate { .. } | VoiceSettingsChange::AutoGain { .. })
            && receipt.outcome == VoiceSettingsOutcome::Applied {
            receipt.outcome = VoiceSettingsOutcome::Stale;
        }
        let state = machine.state();
        let scope_changed = scope != self.shown_scope;
        // A same-room rejoin can change generation without changing target.
        // State consumers only clear their old call scope on a changed target
        // or no call. Revoke the old scope before publishing any replacement
        // state; install the new scope only after its matching target exists.
        if scope_changed && self.shown_scope.is_some() {
            (self.sink)(Event::VoiceScope(None));
        }
        if state != self.shown || scope_changed {
            self.shown = state.clone();
            voice_event(&self.sink, VoiceEvent::State(state));
        }
        if scope_changed {
            self.shown_scope = scope;
            self.edits.devices.retain(|_, (ticket, _)| ticket.call == scope);
            self.edits.fields.retain(|field, _| !matches!(field, SettingsField::PersonGain(_) | SettingsField::PersonMute(_)));
            if scope.is_some() {
                (self.sink)(Event::VoiceScope(scope));
            }
        }
        let capture = scope.filter(|s| self.engine.as_ref().is_some_and(|(c, _)| c == s))
            .map(|s| (s, self.capture.ticket()));
        let proof_current = self.capture_proof.as_ref().is_some_and(|proof|
            scope.is_some_and(|call| self.current_input_capture(machine, call, proof)));
        let mut route_changed = !proof_current && self.clear_input_capture(machine);
        for input in [true, false] {
            let device = machine.settings.readback.device_mut(input);
            if device.pending.as_ref().is_some_and(|(ticket, _)| ticket.call != scope) {
                device.pending = None;
                route_changed = true;
            }
            if device.verified_route.as_ref().is_some_and(|(call, _)| Some(*call) != scope) {
                device.verified_route = None;
                route_changed = true;
            }
        }
        let duplex_changed = self.refresh_duplex(machine, output_changed);
        if machine.settings.readback.capture != capture || route_changed || output_changed || processing_changed || member_changed || duplex_changed {
            machine.settings.readback.capture = capture;
            if machine.settings.readback.session.is_some() {
                voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
            }
        }
        if let Some(session) = machine.session_scope() {
            let live = self.conn.as_ref().is_some_and(|conn| voice_transport_live(conn, session));
            self.publish_monitor(machine, session, live);
        }
        // Also check due work after each mailbox turn, so a continuous
        // stream of route/roster events cannot starve the bounded timer.
        self.flush_status(machine);
    }

    // The transport witness is freshly sampled by publish(); it is never stored.
    fn publish_monitor(&self, machine: &Machine, session: VoiceSessionScope, live: bool) {
        let owners = self.audio_owners.borrow();
        let idle = live && self.is_current(machine, session)
            && *owners == 0 && self.retiring_engines.is_empty()
            && local_monitor::voice_idle(&machine.state(), machine.call_scope())
            && self.engine.is_none() && self.transport.is_none()
            && self.ring.is_none() && self.monitor_ring.is_none()
            && self.monitor_engine.is_none() && self.pending.is_empty()
            && self.edits.devices.is_empty();
        local_monitor::publish_actor(session, &machine.settings,
            self.edits.inventory.as_ref(), idle, self.edits.inventory_query);
    }

    fn flush_settings(&mut self, machine: &mut Machine, scope: VoiceSessionScope, live_only: bool) {
        if machine.session_scope() != Some(scope)
            || machine.settings.readback.session != Some(scope)
            || self.settings_saves.dirty.is_none_or(|save| save.session != scope)
        {
            return;
        }
        let result = {
            let mut writes = SETTINGS_WRITES.lock().unwrap();
            // If ingress already retired this epoch, leave its dirty revision
            // for that exact actor's terminal flush, never a stale timer.
            if live_only && !self.is_current(machine, scope) {
                return;
            }
            let Some(save) = self.settings_saves.take_dirty(scope) else {
                return;
            };
            let settings_revision = machine.settings.readback.revision;
            let outcome = writes.replace(
                save,
                &machine.settings,
                crate::store::config_dir_for_read,
                crate::store::write_private,
            );
            (save, settings_revision, outcome)
        };
        let (save, settings_revision, outcome) = result;
        let saved = match outcome {
            Ok(SettingsWriteOutcome::Skipped) => return,
            Ok(SettingsWriteOutcome::Written) => true,
            Err(_) => {
                tracing::warn!("voice: couldn't save audio preferences");
                // Preserve the pending revision for a later edit or detach,
                // but do not start a retry loop on a full disk.
                if live_only { self.settings_saves.dirty = Some(save); }
                false
            }
        };
        // Publish after releasing the storage lock, on the same real actor
        // only. The detached actor's original terminal flush stays private.
        if live_only && self.is_current(machine, scope)
            && machine.settings.readback.session == Some(scope)
            && machine.settings.readback.persistence.settle(scope, save.revision, settings_revision, saved)
        {
            voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
        }
    }
}

impl Runner {
    fn current_invite(&self, machine: &Machine, session: VoiceSessionScope, ticket: VoiceInviteTicket) -> bool {
        self.current_invite_at(machine, session, ticket, tokio::time::Instant::now())
    }

    fn current_invite_at(&self, machine: &Machine, session: VoiceSessionScope, ticket: VoiceInviteTicket,
        now: tokio::time::Instant) -> bool {
        self.is_current(machine, session)
            && self.pending.get(&ticket.peer).is_some_and(|p| now < p.expires)
            && invite_matches(machine, &self.pending, session, ticket)
    }

    fn invite_due(&self) -> Option<tokio::time::Instant> {
        let epoch = self.epoch.load(Ordering::Acquire);
        self.pending.values().filter(|p| p.ticket.session.epoch == epoch).map(|p| p.expires).min()
    }

    fn expire_invites(&mut self, machine: &mut Machine, now: tokio::time::Instant) -> bool {
        let Some(session) = machine.session_scope().filter(|s| self.is_current(machine, *s)) else { return false; };
        let expired: Vec<_> = self.pending.values()
            .filter(|p| p.ticket.identifies(session) && now >= p.expires)
            .map(|p| p.ticket).collect();
        let changed = !expired.is_empty();
        for ticket in expired {
            self.retire_invite(machine, session, ticket);
        }
        changed
    }

    // Exact identity check, independent of deadline: expiry is itself a
    // local terminal transition, not a remote decline or a renewed admission.
    fn retire_invite(&mut self, machine: &mut Machine, session: VoiceSessionScope, ticket: VoiceInviteTicket) {
        if !self.is_current(machine, session) || !ticket.identifies(session)
            || !self.pending.get(&ticket.peer).is_some_and(|p| p.ticket == ticket) {
            return;
        }
        let matches = machine.matches_invite(ticket);
        self.pending.remove(&ticket.peer);
        if matches {
            self.remember_retired(ticket.voice_chat);
            let actions = machine.retire_invite(session, ticket);
            // Removing an invite only changes ringing. The generic actions()
            // path clears room_lease whenever no call exists, including the
            // still-pinned lease of a real JoinRoom click about to be reduced.
            // Do not run call effects for a local invitation retirement.
            debug_assert!(actions.iter().all(|a| matches!(a, Action::Ring(false))));
            if actions.contains(&Action::Ring(false)) { self.stop_ring(); }
        } else if self.voice_chat != Some(ticket.voice_chat) {
            // A stale actor-side row may be retired without projecting a
            // terminal event onto a newer call or invitation.
            self.remember_retired(ticket.voice_chat);
        }
    }

    fn drop_invite(&mut self, machine: &mut Machine, session: VoiceSessionScope, from: SteamId) {
        if let Some(ticket) = self.pending.get(&from).map(|p| p.ticket) {
            self.retire_invite(machine, session, ticket);
        }
    }

    fn drop_other_invites(
        &mut self,
        machine: &mut Machine,
        session: VoiceSessionScope,
        except: Option<SteamId>,
    ) {
        let others: Vec<_> = self
            .pending
            .keys()
            .copied()
            .filter(|id| Some(*id) != except)
            .collect();
        for friend in others {
            self.drop_invite(machine, session, friend);
        }
    }

    fn remember_settings_receipt(machine: &mut Machine, receipt: VoiceSettingsReceipt) {
        let readback = &mut machine.settings.readback;
        let input = match &receipt.change {
            VoiceSettingsChange::Input(_) => Some(true),
            VoiceSettingsChange::Output(_) => Some(false),
            _ => None,
        };
        if let Some(input) = input {
            let device = readback.device_mut(input);
            if device.pending.as_ref().is_some_and(|(ticket, _)| *ticket == receipt.ticket) {
                device.pending = None;
            }
            if device.receipt.as_ref().is_none_or(|old| old.ticket.session != receipt.ticket.session
                || old.ticket.request <= receipt.ticket.request) {
                device.receipt = Some(receipt.clone());
            }
        }
        // A worker reply may arrive after a later settings operation. First
        // settle its own endpoint readback, but *every* field (including
        // device and processing edits) must preserve the newer public receipt
        // within this authenticated session. Request IDs are session-scoped.
        if readback.receipt.as_ref().is_some_and(|newer|
            newer.ticket.session == receipt.ticket.session && newer.ticket.request > receipt.ticket.request) {
            return;
        }
        readback.receipt = Some(receipt);
    }

    fn settings_receipt(&self, machine: &mut Machine, ticket: VoiceSettingsTicket, change: VoiceSettingsChange,
        outcome: VoiceSettingsOutcome) {
        if self.is_current(machine, ticket.session) && ticket.call == machine.call_scope() {
            Self::remember_settings_receipt(machine, VoiceSettingsReceipt { ticket, change, outcome });
            voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
        }
    }

    fn accept_settings_field(&mut self, machine: &mut Machine, ticket: VoiceSettingsTicket,
        mut change: VoiceSettingsChange, outcome: VoiceSettingsOutcome, mut actions: Vec<Action>) {
        if let VoiceSettingsChange::PersonGain { who, gain, .. } = &mut change {
            *gain = machine.settings.volume_of(*who);
        }
        machine.settings.readback.revision += 1;
        self.edits.fields.insert(SettingsField::of(&change), machine.settings.readback.revision);
        // SaveSettings below is the existing sole next write generation;
        // note() increments it even when coalesced into the current timer.
        // A new accepted value clears only its own previous failure.
        if let Some(write_revision) = self.settings_saves.revision.checked_add(1) {
            if let Some(field) = VoicePersistField::from_change(&change) {
                let readback = &mut machine.settings.readback;
                readback.persistence.stage(ticket.session, field, readback.revision, write_revision);
            } else if outcome == VoiceSettingsOutcome::Applied
                && let (Some(call), VoiceSettingsChange::PersonGain { who, stream_revision, .. }) = (ticket.call, &change)
            {
                // settle_member has already checked the actual mixer's proof.
                let members = machine.receive_members();
                machine.settings.readback.stage_member_gain(call, *who, *stream_revision, write_revision,
                    |id, rev| members.iter().any(|m| m.who == id && m.revision == rev));
            }
        }
        Self::remember_settings_receipt(machine, VoiceSettingsReceipt { ticket, change, outcome });
        actions.push(Action::SaveSettings);
        self.actions(actions, machine);
    }

    fn edit_settings(&mut self, machine: &mut Machine, session: VoiceSessionScope, ticket: VoiceSettingsTicket,
        change: VoiceSettingsChange) {
        use VoiceSettingsChange::*;
        use VoiceSettingsOutcome::*;
        if ticket.session != session || !self.is_current(machine, session)
            || ticket.call != machine.call_scope() || machine.settings.readback.session != Some(session) {
            return;
        }
        let field = SettingsField::of(&change);
        if !self.edits.accepts(ticket, field, machine.settings.readback.revision) {
            self.settings_receipt(machine, ticket, change, Stale);
            return;
        }
        let mut actions = Vec::new();
        match &change {
            Input(selected) | Output(selected) => {
                if selected.as_deref().is_some_and(|id| id.is_empty() || id.len() > 1024) {
                    self.settings_receipt(machine, ticket, change, Invalid);
                    return;
                }
                let is_input = field == SettingsField::Input;
                let current_generation = machine.settings.readback.inventory_revision;
                if current_generation.is_none_or(|revision| ticket.revision < revision) {
                    self.settings_receipt(machine, ticket, change, Stale);
                    return;
                }
                if !self.edits.inventory.as_ref().is_some_and(|(inputs, outputs)|
                    endpoint_is_listed(if is_input { inputs } else { outputs }, selected)) {
                    self.settings_receipt(machine, ticket, change, Unavailable);
                    return;
                }
                let selected = selected.clone();
                if let Some(call) = ticket.call {
                    if machine.state().call.is_none_or(|c| c.phase != CallPhase::InCall)
                        || self.engine.as_ref().is_none_or(|(live, _)| *live != call) {
                        self.settings_receipt(machine, ticket, change, Unavailable);
                        return;
                    }
                    if is_input {
                        self.capture.revoke(|scope| scope == call);
                        self.capture_ticket = None;
                        self.clear_input_capture(machine);
                        let mute = machine.handle_session(session, machine::Input::Op(VoiceOp::SetMuted(true)));
                        self.actions(mute, machine);
                    }
                }
                local_monitor::block(session);
                self.edits.devices.insert(field, (ticket, change));
                machine.settings.readback.device_mut(is_input).pending = Some((ticket, selected.clone()));
                voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
                if ticket.call.is_some() {
                    self.engine(|engine| if is_input {
                        engine.set_input_device_scoped(ticket.request, selected)
                    } else {
                        engine.set_output_device_scoped(ticket.request, selected)
                    });
                } else {
                    let tx = self.tx.clone();
                    tokio::task::spawn_blocking(move || {
                        // Preference-only; this checks enumeration, never opens capture or playback.
                        let available = read_devices().is_some_and(|(inputs, outputs)|
                            endpoint_is_listed(if is_input { &inputs } else { &outputs }, &selected));
                        let _ = tx.send(Msg::OfflineDeviceChecked(session, ticket.request, is_input, selected, available));
                    });
                }
                return;
            }
            NoiseSuppression { .. } | EchoCancellation { .. } => {
                self.edit_duplex(machine, ticket, change);
                return;
            }
            NoiseGate { .. } | AutoGain { .. } => {
                let Some((gate, agc, capture)) = processing_edit(&machine.settings, &change) else {
                    self.settings_receipt(machine, ticket, change, Stale); return;
                };
                if !self.conn.as_ref().is_some_and(|conn| voice_transport_live(conn, session)) {
                    self.settings_receipt(machine, ticket, change, Unavailable); return;
                }
                if let Some(call) = ticket.call {
                    let seq = self.processing_seq.checked_add(1);
                    if self.processing_request.is_some() || seq.is_none()
                        || capture != Some(self.capture.ticket())
                        || machine.settings.readback.capture != capture.map(|rev| (call, rev))
                        || machine.state().call.is_none_or(|c| c.phase != CallPhase::InCall)
                        || !self.owns_engine_event(machine, call, self.engine_setup) {
                        self.settings_receipt(machine, ticket, change, Stale); return;
                    }
                    let stamp = ProcessingStamp { call, setup: self.engine_setup, capture: capture.unwrap(), serial: seq.unwrap() };
                    self.processing_seq = stamp.serial;
                    let expected = processing_config(gate, agc);
                    let sent = self.engine.as_ref().is_some_and(|(_, engine)|
                        Self::queue_processing(&self.tx, engine, stamp, expected));
                    if !sent { self.settings_receipt(machine, ticket, change, Unavailable); return; }
                    self.processing_proof = None;
                    machine.settings.readback.processing_applied = None;
                    if machine.settings.readback.receipt.as_ref().is_some_and(|r|
                        matches!(r.change, NoiseGate { .. } | AutoGain { .. })) {
                        machine.settings.readback.receipt = None;
                    }
                    machine.settings.readback.processing_pending = Some(ticket);
                    self.processing_request = Some(ProcessingRequest { stamp, expected, edit: Some((ticket, change)) });
                    voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
                    return;
                }
                if capture.is_some() { self.settings_receipt(machine, ticket, change, Stale); return; }
                self.save_processing(machine, ticket, change, Preference);
                return;
            }
            InputGain(gain) | OutputGain(gain) => {
                if !gain.is_finite() || !(0.0..=4.0).contains(gain) {
                    self.settings_receipt(machine, ticket, change, Invalid);
                    return;
                }
                if field == SettingsField::InputGain {
                    machine.settings.input_volume = *gain;
                    actions.push(Action::InputGain(*gain));
                } else {
                    machine.settings.output_volume = *gain;
                    actions.push(Action::OutputGain(*gain));
                }
            }
            PushToTalk(_) | PushToTalkKey(_) => {
                let (enabled, key) = match &change {
                    PushToTalk(enabled) => (*enabled, machine.settings.push_to_talk_key.clone()),
                    PushToTalkKey(key) => (machine.settings.push_to_talk, key.clone()),
                    _ => unreachable!(),
                };
                if !ptt_edit_valid(&machine.settings, &change) {
                    self.settings_receipt(machine, ticket, change, Invalid);
                    return;
                }
                if let Some(call) = ticket.call {
                    self.capture.revoke(|scope| scope == call);
                    self.capture_ticket = None;
                    self.clear_input_capture(machine);
                    let mute = machine.handle_session(session, machine::Input::Op(VoiceOp::SetMuted(true)));
                    self.actions(mute, machine);
                }
                machine.settings.push_to_talk = enabled;
                machine.settings.push_to_talk_key = key.clone();
                actions.push(Action::PushToTalk(enabled.then_some(key)));
            }
            PersonGain { .. } | PersonMute { .. } => {
                self.begin_member(machine, ticket, change);
                return;
            }
        }
        let outcome = if ticket.call.is_none() { Preference } else { Applied };
        self.accept_settings_field(machine, ticket, change, outcome, actions);
    }

    fn apply_input_preference(machine: &mut Machine, call: Option<VoiceCallScope>,
        selection: &Option<String>, available: bool, live_route: Option<&str>) -> VoiceSettingsOutcome {
        machine.settings.readback.input_device.verified_route = None;
        let available = match (call, live_route) {
            (Some(_), Some(id)) => available && !id.is_empty()
                && selection.as_deref().is_none_or(|wanted| wanted == id),
            (None, None) => available,
            _ => false,
        };
        if available {
            machine.settings.input = selection.clone();
            VoiceSettingsOutcome::Preference
        } else { VoiceSettingsOutcome::Unavailable }
    }

    fn finish_device(&mut self, machine: &mut Machine, call: Option<VoiceCallScope>, request: u64,
        input: bool, selection: &Option<String>, available: bool, live_route: Option<&voice::audio::DeviceRoute>) {
        let Some(session) = machine.session_scope().filter(|scope| self.is_current(machine, *scope))
            else { return };
        if machine.call_scope() != call { return; }
        let field = if input { SettingsField::Input } else { SettingsField::Output };
        let Some((ticket, change)) = self.edits.claim_device(field, session, call,
            machine.settings.readback.revision, request, selection) else { return };

        // Input selection pins a service endpoint but opens no microphone.
        // Preserve previous preference on failure; only a separate live
        // capture proof can clear no_mic or set verified_route.
        if input {
            self.capture_proof = None;
            self.retire_duplex(machine);
            let outcome = Self::apply_input_preference(machine, call, selection, available, live_route.map(|route| route.id.as_str()));
            if outcome == VoiceSettingsOutcome::Unavailable {
                self.settings_receipt(machine, ticket, change, outcome);
                return;
            }
            self.accept_settings_field(machine, ticket, change, outcome, Vec::new());
            return;
        }

        // Output is an actual playback route receipt. On failure the old
        // stream may remain running; never discard that verified readback.
        let verified = match (call, live_route) {
            (Some(call), Some(route)) if available
                && selection.as_deref().is_none_or(|wanted| wanted == route.id.as_str()) => {
                self.with_live_output(call, |owner, live| {
                    owner == Some(request) && live == route
                        && Self::observe_active_output(machine, call, live).is_some()
                }) == Some(true)
            }
            (None, None) => available,
            _ => false,
        };
        if !verified {
            // The failure settles this selection, not the actual stream. Read
            // back the real current owner before publishing this receipt.
            self.refresh_output_route(machine);
            if call.is_some() { self.refresh_duplex(machine, true); }
            self.settings_receipt(machine, ticket, change, VoiceSettingsOutcome::Unavailable);
            return;
        }
        match &change {
            VoiceSettingsChange::Output(value) => machine.settings.output = value.clone(),
            _ => unreachable!(),
        }
        // The verified route and duplex scope must describe the same output
        // before acceptance publishes a Settings receipt, even inside POLL.
        if call.is_some() { self.refresh_duplex(machine, true); }
        let result = if call.is_some() { VoiceSettingsOutcome::Applied } else { VoiceSettingsOutcome::Preference };
        self.accept_settings_field(machine, ticket, change, result, Vec::new());
    }

    fn op(&mut self, machine: &mut Machine, session: VoiceSessionScope, op: VoiceOp) {
        self.expire_invites(machine, tokio::time::Instant::now());
        let busy = machine.call_scope().is_some();
        let mut picked_up = None;
        let op = match op {
            VoiceOp::CallFriend(friend) => {
                // Machine's upstream mutual-ring shortcut must not answer
                // a request on behalf of the user. Only Accept picks it up.
                if busy
                    || friend == 0
                    || friend == session.account
                    || self.friend_conflict(session, friend)
                    || self.pending.contains_key(&friend)
                {
                    return;
                }
                self.drop_other_invites(machine, session, None);
                VoiceOp::CallFriend(friend)
            }
            VoiceOp::JoinRoom { group, room } => {
                if busy || self.room_conflict(session, group, room) {
                    return;
                }
                if !self.allows_room(group, room) {
                    self.room_lease = None;
                    (self.sink)(Event::VoiceRejected(
                        "You must be a member of this voice room".into(),
                    ));
                    return;
                };
                self.drop_other_invites(machine, session, None);
                // Local ring teardown must not replace or clear the original
                // room lease. Recheck that exact witness after the teardown.
                if !self.allows_room(group, room) {
                    self.room_lease = None;
                    (self.sink)(Event::VoiceRejected("Voice room membership changed; confirm again.".into()));
                    return;
                }
                if let Ok(mut history) = ROOM_MOVE_HISTORY.lock() {
                    self.visits.begin(&mut history, session.account, group, room);
                } else {
                    self.visits = RoomVisits::default();
                }
                VoiceOp::JoinRoom { group, room }
            }
            VoiceOp::Accept(ticket) => {
                if busy || !self.current_invite(machine, session, ticket)
                    || self.friend_conflict(session, ticket.peer) {
                    return;
                }
                // Only the original live invitation can authorize removal of
                // any other pending invite or the ensuing AnswerCall.
                // One actor turn: commit admission before any collateral invite
                // retirement. A rejected stale click must not drop a fresh caller.
                if !self.current_invite(machine, session, ticket) { return; }
                self.drop_other_invites(machine, session, Some(ticket.peer));
                picked_up = Some(ticket.voice_chat);
                self.pending.remove(&ticket.peer);
                VoiceOp::Accept(ticket)
            }
            VoiceOp::Decline(ticket) => {
                if !self.current_invite(machine, session, ticket) {
                    return;
                }
                self.pending.remove(&ticket.peer);
                self.remember_retired(ticket.voice_chat);
                VoiceOp::Decline(ticket)
            }
            VoiceOp::SetMuted(false) | VoiceOp::GrantMicrophone { .. } | VoiceOp::SetSettings(_) => return,
            VoiceOp::ChangeSettings { ticket, change } => {
                self.edit_settings(machine, session, ticket, change);
                return;
            }
            // A bare SteamID cannot authorize a playback edit after a member
            // leaves/rejoins. The native UI supplies a freshly projected stream ticket.
            VoiceOp::SetPersonVolume(_, _) => return,
            VoiceOp::ListDevices => {
                if machine.settings.readback.revision==u64::MAX{return;}
                local_monitor::block(session);
                self.replace_inventory(machine,Some((session,true)));
                return;
            }
            other => other,
        };
        let actions = machine.handle_session(session, Input::Op(op));
        self.actions(actions, machine);
        if picked_up.is_some() && machine.call_scope().is_some() {
            self.voice_chat = picked_up;
        }
    }

    // Both ordinary wire updates and delayed updates use this exact original
    // transport check and reducer/ACK path. Never manufacture a scoped notice
    // from a pending key alone; recheck the selected server on every replay.
    fn apply_remote_update(&mut self, machine: &mut Machine, call: VoiceCallScope, update: RemoteUpdate) {
        if !self.is_current(machine, call.session) || machine.call_scope() != Some(call) {
            return;
        }
        let Some(notice) = self.transport.as_ref()
            .and_then(|transport| transport.verified_remote_notice(call, update)) else { return };
        let actions = machine.handle_call(call, Input::Notice(notice));
        self.actions(actions, machine);
    }

    fn accept_session_connected(&mut self, machine: &mut Machine, call: VoiceCallScope, candidate: Session) {
        if !self.is_current(machine, call.session) || machine.call_scope() != Some(call) {
            return;
        }
        let Some(confirmed) = self.transport.as_mut().filter(|transport| transport.scope == call)
            .and_then(|transport| transport.session_notice(candidate)) else { return };
        // Preserve the existing join/report dispatch: reducer establishes the
        // actual connected session first, then pending offers may ACK through
        // the same handler as an on-time notification.
        let actions = machine.handle_call(call, Input::Notice(Notice::SessionConnected(confirmed)));
        self.actions(actions, machine);
        if !self.is_current(machine, call.session) || machine.call_scope() != Some(call) {
            return;
        }
        let updates = self.transport.as_mut()
            .map(|transport| transport.take_confirmed_remote(call)).unwrap_or_default();
        for update in updates {
            // The actor normally rechecks the room lease before each wire
            // notice. Give each delayed delivery that same fence as well.
            self.end_unauthorized_room(machine);
            self.apply_remote_update(machine, call, update);
        }
    }

    #[cfg(test)]
    fn notice(&mut self, machine: &mut Machine, session: VoiceSessionScope, notice: Wire) {
        let now = tokio::time::Instant::now();
        self.notice_at(machine, session, notice, now, now);
    }

    fn notice_at(&mut self, machine: &mut Machine, session: VoiceSessionScope, notice: Wire,
        received: tokio::time::Instant, now: tokio::time::Instant) {
        if !self.is_current(machine, session) { return; }
        self.expire_invites(machine, now);
        let call = machine.call_scope();
        let notice = match notice {
            Wire::Remote {
                description,
                version,
                streams,
            } => {
                let Some(t) = self.transport.as_mut().filter(|t|
                    Some(t.scope) == call && t.scope.session == session) else { return };
                let unconfirmed = t.confirmed.is_none();
                if unconfirmed && (description.len() > MAX_EARLY_REMOTE_DESCRIPTION_BYTES
                    || streams.len() > MAX_EARLY_REMOTE_STREAMS) {
                    t.retire_early_remote();
                    return;
                }
                let Some(update) = RemoteUpdate::parse(&description, version, streams, unconfirmed) else { return };
                if unconfirmed {
                    t.queue_remote(update);
                } else {
                    let scope = t.scope;
                    self.apply_remote_update(machine, scope, update);
                }
                return;
            }
            Wire::Call(Notice::SessionConnected(candidate)) => {
                if let Some(call) = call.filter(|call| call.session == session) {
                    self.accept_session_connected(machine, call, candidate);
                }
                return;
            }
            Wire::Call(Notice::CallRequested { from, voice_chat }) => {
                if !eligible_invite(
                    session.account,
                    call.is_some(),
                    &self.pending,
                    &self.retired,
                    from,
                    voice_chat,
                ) {
                    return;
                }
                // A delayed mailbox delivery must never mint a new five-minute invite.
                if now >= received + RING_TIMEOUT {
                    self.remember_retired(voice_chat);
                    return;
                }
                let actions = machine.handle_session(session, Input::Notice(Notice::CallRequested { from, voice_chat }));
                let Some(ticket) = machine.invitation(from).filter(|ticket| ticket.voice_chat == voice_chat) else {
                    return;
                };
                self.pending.insert(from, PendingInvite::new(ticket, received));
                self.actions(actions, machine);
                return;
            }
            Wire::Call(Notice::Ended { voice_chat }) => {
                let Some(ended) = self.terminal_chat_notice(voice_chat, call) else { return };
                ended
            }
            // Even after local teardown, authenticated self-departure settles
            // the old Answer's cleanup decision. A retired ID is not replayed
            // to the reducer, and another member leaving is not this evidence.
            Wire::Call(Notice::UserLeft { voice_chat, user }) if user == session.account => {
                let Some(ended) = self.terminal_chat_notice(voice_chat, call) else { return };
                ended
            }
            Wire::Call(Notice::CallResponse { voice_chat, .. } | Notice::UserJoined { voice_chat, .. }
                | Notice::UserLeft { voice_chat, .. } | Notice::Status { voice_chat, .. })
                if voice_chat == 0 || self.retired.contains(&voice_chat) => return,
            Wire::Call(Notice::Rejoin { .. }) => return, // Only the pinned RejoinRoom message may request a move.
            Wire::Call(Notice::UserLeft { voice_chat, user }) => {
                // A reducer leave fence for the exact current chat must not
                // be cleared by a description seen *before* that leave.
                // Don't rewrite a roster (which might hide an SSRC conflict);
                // retire only its unconfirmed replay window.
                if user != 0 && self.voice_chat == Some(voice_chat)
                    && let Some(t) = self.transport.as_mut().filter(|t| Some(t.scope) == call
                        && t.scope.session == session) {
                    t.retire_early_remote();
                }
                Notice::UserLeft { voice_chat, user }
            }
            Wire::Call(notice) => notice,
        };
        let actions = machine.handle_session(session, Input::Notice(notice));
        self.actions(actions, machine);
    }

    fn room_authority(&self, call: VoiceCallScope) -> Option<(RoomKey, ActiveGroups, u64)> {
        let key = RoomKey::of(call)?;
        let (group, room, lease) = self.room_lease?;
        if (key.group, key.room) != (group, room) { return None; }
        Some((key, self.groups.clone()?, lease))
    }

    fn prepare_room_rejoin(
        &mut self, machine: &mut Machine, call: VoiceCallScope, group: u64, room: u64,
    ) -> Option<Vec<Action>> {
        if !self.is_current(machine, call.session)
            || call.target != (CallTarget::Room { group, room })
            || !machine.can_rejoin_room(call)
            || !self.room_wire.can_move(call)
        {
            return None;
        }
        let (key, groups, lease) = self.room_authority(call)?;
        let mut prepared = None;
        // Keep the original admission through the transition, never remint
        // it from a rebuilt same-ID room. The lock order is roster -> capture.
        groups.with_voice_lease(key.group, key.room, lease, || {
            if !self.is_current(machine, call.session) || !self.visits.move_allowed { return; }
            // Ingress may already have retired this engine for Leave while the
            // older ShouldRejoin sat in the mailbox. Claim the still-registered
            // call under the same capture lock as Leave before creating a successor.
            if !self.capture.retire(|live| live == call) { return; }
            self.visits.take_move();
            let actions = machine.handle_session(call.session, Input::Notice(Notice::Rejoin { group, room }));
            if let Some(next) = machine.call_scope().filter(|next| *next != call) {
                self.room_wire.move_to(call, next);
                prepared = Some(actions);
            }
        });
        // Apply effects outside the roster lock. Any resulting RPC still
        // checks the original scope and lease again at actual dispatch.
        prepared
    }

    fn end_unauthorized_room(&mut self, machine: &mut Machine) {
        if let Some(call) = machine.call_scope()
            && let CallTarget::Room { group, room } = call.target
            && !self.allows_room(group, room)
        {
            let actions = machine.handle_call(
                call,
                Input::Engine(voice::EngineEvent::Failed(
                    "You no longer have access to this voice room".into(),
                )),
            );
            self.actions(actions, machine);
        }
    }

    fn deliver(&mut self, machine: &mut Machine, call: VoiceCallScope, mut input: Input) {
        if !self.is_current(machine, call.session) || machine.call_scope() != Some(call) {
            return;
        }
        // The early SessionConnected queued by start_engine is still only a
        // candidate. Validate and reduce it here in the same confirmed path
        // as the direct wire notice; stale or duplicate candidates do nothing.
        if let Input::Notice(Notice::SessionConnected(candidate)) = &input {
            self.accept_session_connected(machine, call, *candidate);
            return;
        }
        // A successful setup/report reply queued just before the connection
        // closed is not evidence of a live call when the actor consumes it.
        if matches!(&input, Input::Reply(Reply::Offer(Ok(_)) | Reply::Reported(Ok(()))))
            && !self.conn.as_ref().is_some_and(|conn| voice_transport_live(conn, call.session))
        {
            input = Input::Reply(match input {
                Input::Reply(Reply::Offer(_)) => Reply::Offer(Err(VOICE_TRANSPORT_LOST.into())),
                Input::Reply(Reply::Reported(_)) => Reply::Reported(Err(VOICE_TRANSPORT_LOST.into())),
                _ => unreachable!(),
            });
        }
        match &input {
            Input::Engine(voice::EngineEvent::TalkingScoped { generation, .. }) => {
                let sampled = *generation;
                let Input::Engine(event) = input else { unreachable!() };
                let _ = self.with_live_talking(call, sampled, |current| {
                    machine.apply_current_talking(call, event, current)
                });
                return;
            }
            Input::Engine(voice::EngineEvent::Connected) => {
                if let Some(t) = self.transport.as_mut().filter(|t| t.scope == call) {
                    t.engine_connected = true;
                }
            }
            Input::Engine(voice::EngineEvent::MediaLost) => {
                if let Some(t) = self.transport.as_mut().filter(|t| t.scope == call) {
                    t.retire_early_remote();
                }
                self.capture.revoke(|scope| scope == call);
                self.capture_ticket = None;
                self.clear_input_capture(machine);
                machine.settings.readback.output_device.verified_route = None;
                voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
                for field in [SettingsField::Input, SettingsField::Output] {
                    if let Some((ticket, change)) = self.edits.devices.remove(&field) {
                        self.settings_receipt(machine, ticket, change, VoiceSettingsOutcome::Unavailable);
                    }
                }
            }
            Input::Engine(voice::EngineEvent::InputDeviceApplied { request, selection, result }) => {
                let route = result.as_ref().ok().and_then(Option::as_ref);
                self.finish_device(machine, Some(call), *request, true, selection, route.is_some(), route);
            }
            Input::Engine(voice::EngineEvent::OutputDeviceApplied { request, selection, result }) => {
                let route = result.as_ref().ok().and_then(Option::as_ref);
                self.finish_device(machine, Some(call), *request, false, selection, route.is_some(), route);
            }
            Input::Engine(voice::EngineEvent::InputCaptureOpened(proof)) => {
                if self.input_capture_origin_current(machine, call, proof)
                    && let Some(Some(actions)) = self.with_live_input_capture(call, proof, || {
                        let actions = machine.confirmed_input_capture(call)?;
                        machine.settings.readback.input_device.verified_route = Some((call, proof.route.id.clone()));
                        Some(actions)
                    })
                {
                    // The opened route is current even across a previous fault.
                    // A selection/preference receipt never takes this path.
                    self.capture_proof = Some(proof.clone());
                    voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
                    self.actions(actions, machine);
                }
                return;
            }
            Input::Engine(voice::EngineEvent::InputCaptureFault { context, reason }) => {
                if Self::capture_context_matches(*context, call, self.engine_setup,
                        self.edits.capture_settings_revision(), self.capture.ticket())
                    && self.capture_ticket == Some((call, context.capture_revision))
                    && self.is_current(machine, call.session)
                {
                    self.clear_input_capture(machine);
                    self.capture.revoke(|live| live == call);
                    self.capture_ticket = None;
                    let mute = machine.handle_session(call.session, Input::Op(VoiceOp::SetMuted(true)));
                    self.actions(mute, machine);
                    let actions = machine.handle_call(call, Input::Engine(voice::EngineEvent::NoMic(reason.clone())));
                    self.actions(actions, machine);
                    voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
                }
                return;
            }
            Input::Engine(voice::EngineEvent::InputCaptureClosed(proof)) => {
                // A delayed close from an old PTT epoch cannot erase a new
                // accepted stream for the very same device/name/call.
                if self.capture_proof.as_ref() == Some(proof) && self.clear_input_capture(machine) {
                    voice_event(&self.sink, VoiceEvent::Settings(machine.settings.clone()));
                }
                return;
            }
            // A delayed graph fault cannot clear a replacement, even if the
            // replacement has the same node name. Otherwise publish samples loss.
            Input::Engine(voice::EngineEvent::NoSpeakers(_))
                if self.with_live_output(call, |_, _| ()).is_some() => return,
            // A live scoped capture failure carries InputCaptureContext and
            // was handled above. Bare NoMic also follows a failed input
            // preference probe or MediaLost, and has no capture revision.
            // Preserve the tagged device receipt and MediaLost revocation
            // instead of turning this notice into a current microphone fault.
            Input::Engine(voice::EngineEvent::NoMic(_)) => return,
            _ => {}
        }
        if matches!(call.target, CallTarget::Room { .. })
            && matches!(&input, Input::Reply(Reply::Joined(Ok(_)) | Reply::Reported(Ok(())))
                | Input::Engine(voice::EngineEvent::MediaBack))
        {
            let joined_id = match &input {
                Input::Reply(Reply::Joined(Ok(id))) => Some(*id),
                _ => None,
            };
            let mut accepted = None;
            if let Some((key, groups, lease)) = self.room_authority(call) {
                // An earlier mailbox check alone isn't enough: the room can
                // be removed/recreated while CM results are already queued.
                // Reduce under the original lease; do not dispatch effects here.
                groups.with_voice_lease(key.group, key.room, lease, || {
                    if self.is_current(machine, call.session) {
                        accepted = Some(self.reduce_call_input(machine, call, input));
                    }
                });
            }
            if let Some(actions) = accepted {
                self.actions(actions, machine);
            } else {
                if let Some(id) = joined_id {
                    self.remember_retired(id);
                }
                self.end_unauthorized_room(machine);
            }
            return;
        }
        let actions = self.reduce_call_input(machine, call, input);
        self.actions(actions, machine);
    }

    fn reduce_call_input(&mut self, machine: &mut Machine, call: VoiceCallScope, mut input: Input) -> Vec<Action> {
        // Match the reducer's actual outstanding receipt, not merely its call
        // generation, before mutating the actor's account-notice identity.
        let chat_receipt = match &input {
            Input::Reply(Reply::Joined(Ok(id))) => Some((true, *id)),
            Input::Reply(Reply::Requested(Ok(id))) => Some((false, *id)),
            _ => None,
        };
        if let Some((joined, id)) = chat_receipt {
            if !machine.expects_chat_receipt(call, joined) { return Vec::new(); }
            if !self.retired.admits_receipt(id) {
                self.remember_retired(id);
                // The existing FriendWire/RoomWire already owns the exact
                // operation, so ordinary scoped failure/cleanup still runs.
                let reason = "Steam returned a retired or unconfirmed voice chat identity. Reconnect or confirm a new call.".into();
                input = Input::Reply(if joined { Reply::Joined(Err(reason)) } else { Reply::Requested(Err(reason)) });
            } else {
                // Must precede dispatch: an early decline may synchronously
                // retire this accepted ID and stop the old engine.
                self.voice_chat = Some(id);
            }
        }
        machine.handle_call(call, input)
    }

    fn detach(&mut self, machine: &mut Machine, scope: VoiceSessionScope) {
        local_monitor::disconnect(scope);
        self.flush_settings(machine, scope, false);
        self.conn = None;
        let actions = machine.revoke_session(scope);
        self.actions(actions, machine);
        self.stop_engine();
        self.ring = None;
        self.monitor_ring = None;
        self.ring_witness=None;
        self.monitor_engine = None;
        self.pending.clear();
        self.retired = RetiredChats::default();
        self.room_wire = RoomWire::default();
        self.friend_wire = FriendWire::default();
        self.clear_groups();
        machine.settings = VoiceSettings::default();
        self.edits = SettingsEdits::default();
        self.output_label_route=None;
        self.output_label_scope=None;
        self.publish(machine);
        (self.sink)(Event::VoiceSessionScope(None));
    }
}

fn invite_matches(machine: &Machine, pending: &BTreeMap<SteamId, PendingInvite>,
    session: VoiceSessionScope, ticket: VoiceInviteTicket) -> bool {
    ticket.identifies(session) && pending.get(&ticket.peer).is_some_and(|p| p.ticket == ticket)
        && machine.matches_invite(ticket)
}

fn eligible_invite(
    me: SteamId,
    busy: bool,
    pending: &BTreeMap<SteamId, PendingInvite>,
    retired: &RetiredChats,
    from: SteamId,
    voice_chat: u64,
) -> bool {
    !busy
        && from != 0
        && from != me
        && voice_chat != 0
        && pending.len() < MAX_INVITES
        && !pending.contains_key(&from)
        && !pending.values().any(|p| p.ticket.voice_chat == voice_chat)
        && !retired.contains(&voice_chat)
}

async fn run(
    rx: mpsc::UnboundedReceiver<Msg>,
    tx: mpsc::UnboundedSender<Msg>,
    sink: Sink,
    epoch: Arc<AtomicU64>,
    capture: Arc<CaptureControl>,
) {
    run_actor(rx, Machine::new(0, VoiceSettings::default()), Runner::new(tx, sink, epoch, capture)).await;
}

async fn run_actor(mut rx: mpsc::UnboundedReceiver<Msg>, mut machine: Machine, mut runner: Runner) {
    let mut audio_wake = runner.audio_owners.subscribe();
    loop {
        let due = runner.status.due().into_iter().chain(runner.duplex.due())
            .chain(runner.monitor_handoff_due()).chain(runner.invite_due()).min();
        // Actor-owned deadlines for status, duplex, handoff and admitted invites.
        // Queued revocations retain priority; expiry is also checked before
        // every consumed message, rather than queued behind that message.
        let msg = tokio::select! {
            biased;
            // A join releases only this actor's retired work. The watch also
            // wakes a replacement actor after an older login's last physical
            // engine has gone. Neither wake carries consent or a session.
            Some(_) = runner.retiring_engines.join_next(), if !runner.retiring_engines.is_empty() => {
                runner.end_unauthorized_room(&mut machine);
                runner.publish(&mut machine);
                continue;
            }
            _ = audio_wake.changed() => {
                runner.end_unauthorized_room(&mut machine);
                runner.publish(&mut machine);
                continue;
            }
            msg = rx.recv() => msg,
            _ = async {
                if let Some(due) = due { tokio::time::sleep_until(due).await; }
                else { std::future::pending::<()>().await; }
            } => {
                runner.end_unauthorized_room(&mut machine);
                runner.publish(&mut machine);
                continue;
            }
        };
        let Some(msg) = msg else { break; };
        // Even a continuously ready mailbox must not starve the deadline.
        // Retire before consuming any queued UI gesture or wire retry.
        if runner.expire_invites(&mut machine, tokio::time::Instant::now()) {
            // A stale Op branch may continue early; publish retirement first.
            runner.publish(&mut machine);
        }
        match msg {
            Msg::Connection(conn, scope) => {
                if runner.epoch.load(Ordering::Acquire) != scope.epoch
                    || !conn.is_logged_on()
                    || conn.steam_id() != scope.account
                {
                    continue;
                }
                if let Some(old) = machine.session_scope() {
                    runner.detach(&mut machine, old);
                }
                let actions = machine.bind_session(scope);
                runner.actions(actions, &machine);
                runner.conn = Some(conn);
                (runner.sink)(Event::VoiceSessionScope(Some(scope)));
                machine.settings = load_settings(scope);
                machine.settings.readback.session = Some(scope);
                voice_event(&runner.sink, VoiceEvent::Settings(machine.settings.clone()));
            }
            Msg::Disconnected(scope) if machine.session_scope() == Some(scope) => {
                runner.detach(&mut machine, scope);
            }
            Msg::Groups(scope, groups) if runner.is_current(&machine, scope) => {
                runner.attach_groups(scope, groups);
                runner.end_unauthorized_room(&mut machine);
            }
            Msg::MembershipChanged(scope) if runner.is_current(&machine, scope) => {
                runner.end_unauthorized_room(&mut machine);
            }
            Msg::JoinRoom(ticket, delivery) if runner.is_current(&machine, ticket.session) => {
                runner.end_unauthorized_room(&mut machine);
                if machine.call_scope().is_none()
                    && !runner.room_conflict(ticket.session, ticket.group, ticket.room)
                {
                    if runner.groups.as_ref().is_some_and(|groups|
                        groups.matches_voice_ticket(ticket.session, ticket))
                    {
                        runner.room_lease = Some((ticket.group, ticket.room, ticket.lease));
                        // Internal machine operation is unchanged and has its
                        // own lease checks before protocol dispatch/egress.
                        runner.op(&mut machine, ticket.session, VoiceOp::JoinRoom {
                            group: ticket.group, room: ticket.room,
                        });
                        if let Some(call) = machine.call_scope()
                            && let Some(d) = delivery.and_then(|d| d.bind(call))
                        {
                            runner.preparing_join = Some((call, d));
                        }
                    } else {
                        runner.room_lease = None;
                        (runner.sink)(Event::VoiceRejected(
                            "Voice room membership changed; confirm again.".into(),
                        ));
                    }
                }
            }
            Msg::RejoinRoom(call, group, room) if runner.is_current(&machine, call.session) => {
                runner.end_unauthorized_room(&mut machine);
                if let Some(actions) = runner.prepare_room_rejoin(&mut machine, call, group, room) {
                    runner.actions(actions, &machine);
                }
            }
            Msg::Op(scope, op) if runner.is_current(&machine, scope) => {
                // A stale invitation cannot even trigger unrelated room teardown.
                if matches!(&op, VoiceOp::Accept(ticket) | VoiceOp::Decline(ticket)
                    if !runner.current_invite(&machine, scope, *ticket)) {
                    continue;
                }
                runner.end_unauthorized_room(&mut machine);
                runner.op(&mut machine, scope, op);
            }
            Msg::CallOp(call, op, ticket, leave) if runner.is_current(&machine, call.session) => {
                runner.end_unauthorized_room(&mut machine);
                if machine.call_scope() != Some(call) {
                    continue;
                }
                if let VoiceOp::GrantMicrophone { capture_revision } = op {
                    if !ptt_config_valid(&machine.settings) {
                        (runner.sink)(Event::VoiceRejected(
                            "Choose a supported push-to-talk key before unmuting".into(),
                        ));
                        continue;
                    }
                    if ticket == capture_revision && capture_revision == runner.capture.ticket()
                        && machine.settings.readback.capture == Some((call, capture_revision))
                        && !runner.edits.devices.contains_key(&SettingsField::Input)
                        && machine
                            .state()
                            .call
                            .is_some_and(|c| c.phase == CallPhase::InCall)
                    {
                        runner.capture_ticket = Some((call, ticket));
                        let actions = machine.grant_microphone(call);
                        runner.actions(actions, &machine);
                    }
                } else if let Some(request) = leave {
                    request.process(&mut machine, |m| runner.op(m, call.session, op));
                } else {
                    runner.op(&mut machine, call.session, op);
                }
            }
            Msg::Notice(scope, notice, received) if runner.is_current(&machine, scope) => {
                runner.end_unauthorized_room(&mut machine);
                runner.notice_at(&mut machine, scope, notice, received, tokio::time::Instant::now());
            }
            Msg::MemberReadback(ticket, setup, verified) => {
                runner.end_unauthorized_room(&mut machine);
                runner.settle_member(&mut machine, ticket, setup, verified);
            }
            Msg::ProcessingReadback(stamp, proof) => {
                runner.end_unauthorized_room(&mut machine);
                runner.settle_processing(&mut machine, stamp, proof);
            }
            Msg::OutputRouteChanged(call, setup) if runner.owns_registered_engine_event(&machine, call, setup) => {
                // No request/revision or endpoint is accepted from the wake:
                // publish below samples the actual current owner for this call.
                runner.end_unauthorized_room(&mut machine);
            }
            Msg::EngineEvent(call, setup, event) if runner.owns_registered_engine_event(&machine, call, setup) =>
            {
                runner.end_unauthorized_room(&mut machine);
                runner.deliver(&mut machine, call, Input::Engine(event));
            }
            Msg::ForCall(call, input) if runner.is_current(&machine, call.session) => {
                runner.end_unauthorized_room(&mut machine);
                runner.deliver(&mut machine, call, input);
            }
            Msg::FriendOpened(call, op, result) if runner.is_current(&machine, call.session) => {
                runner.friend_opened(&mut machine, call, op, result);
            }
            Msg::FriendEnded(call, confirmed) if runner.is_current(&machine, call.session) => {
                // Finalize the original peer fence without feeding a retired
                // failure into the current unscoped admission feedback.
                runner.friend_wire.ended(call, confirmed);
            }
            Msg::RoomJoinSettled(call, result, delivery) if runner.is_current(&machine, call.session) => {
                runner.room_join_settled(&mut machine, call, result, delivery);
            }
            Msg::RoomLeaveSettled(call, confirmed) if runner.is_current(&machine, call.session) => {
                runner.room_wire.left(call, confirmed);
            }
            Msg::RevokeFriend(scope, friend) if runner.is_current(&machine, scope) => {
                runner.drop_invite(&mut machine, scope, friend);
                if machine
                    .call_scope()
                    .is_some_and(|call| call.target == CallTarget::Friend(friend))
                {
                    runner.op(&mut machine, scope, VoiceOp::Leave);
                }
            }
            Msg::RevokeRoom(scope, group, room) if runner.is_current(&machine, scope) => {
                if machine.call_scope().is_some_and(|call| {
                    matches!(call.target, CallTarget::Room { group: current, room: id }
                        if current == group && room.is_none_or(|which| which == id))
                }) {
                    runner.op(&mut machine, scope, VoiceOp::Leave);
                }
            }
            Msg::SetupTimeout(call) if runner.is_current(&machine, call.session) => {
                if runner.transport.as_ref().is_some_and(|t| {
                    t.scope == call && (t.confirmed.is_none() || !t.engine_connected)
                }) {
                    runner.deliver(
                        &mut machine,
                        call,
                        Input::Engine(voice::EngineEvent::Failed(
                            "Steam did not confirm the voice transport".into(),
                        )),
                    );
                }
            }
            Msg::DeviceList(session, query, lists) => {
                runner.finish_inventory(&mut machine,session,query,lists);
            }
            Msg::OfflineDeviceChecked(session, request, input, selection, available)
                if runner.is_current(&machine, session) => {
                runner.finish_device(&mut machine, None, request, input, &selection, available, None);
            }
            Msg::SaveSettings(wake) if runner.settings_saves.take_wake(wake) => {
                runner.flush_settings(&mut machine, wake.session, true);
            }
            Msg::Shutdown => break,
            _ => {}
        }
        // A roster update can precede its mailbox wake, including while an
        // otherwise current reply was being reduced. Recheck before publishing.
        runner.end_unauthorized_room(&mut machine);
        runner.publish(&mut machine);
    }
    if let Some(scope) = machine.session_scope() {
        runner.detach(&mut machine, scope);
        runner.publish(&mut machine);
    }
    // Shutdown alone waits; ordinary stop/detach/signalling never blocks on
    // a thread or a PipeWire subprocess. Drain every outstanding teardown.
    while runner.retiring_engines.join_next().await.is_some() {}
}

#[cfg(test)]
mod tests {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum RoomRpc {
        Join(VoiceCallScope),
        Leave(VoiceCallScope),
    }

    /// No CM, engine or audio: receipt latches are released explicitly, so
    /// the server can hold a Join or Leave as long as a test needs.
    #[derive(Default)]
    struct RoomServiceMock {
        wire: RoomWire,
        sent: Vec<RoomRpc>,
    }

    impl RoomServiceMock {
        fn explicit_join(&mut self, call: VoiceCallScope, valid_lease: bool) -> bool {
            let key = RoomKey::of(call).unwrap();
            if !valid_lease || self.wire.blocks(call.session, key.group, key.room) {
                return false;
            }
            assert!(self.wire.begin(call));
            self.sent.push(RoomRpc::Join(call));
            true
        }

        fn local_stop(&mut self, call: VoiceCallScope) {
            if let Some(leave) = self.wire.retire(call) {
                self.sent.push(RoomRpc::Leave(leave));
            }
        }

        fn release_join(&mut self, call: VoiceCallScope, result: RoomJoinResult) {
            if let Some(Some(leave)) = self.wire.joined(call, result) {
                self.sent.push(RoomRpc::Leave(leave));
            }
        }

        fn release_leave(&mut self, call: VoiceCallScope, confirmed: bool) {
            self.wire.left(call, confirmed);
        }
    }

    fn friend_call(epoch: u64, peer: SteamId, generation: u64) -> VoiceCallScope {
        VoiceCallScope { session: VoiceSessionScope { account: 1, epoch }, generation,
            target: CallTarget::Friend(peer) }
    }

    // Synthetic service: opening and hangup receipts are released manually.
    // Only the production fence's dispatch permissions can append an RPC.
    #[derive(Default)]
    struct HeldFriendService {
        wire: FriendWire,
        sent: Vec<(&'static str, VoiceCallScope)>,
    }

    impl HeldFriendService {
        fn dial(&mut self, call: VoiceCallScope) -> bool {
            let CallTarget::Friend(peer) = call.target else { return false };
            if self.wire.blocks(call.session, peer) || !self.wire.begin(call, FriendOpen::Request) { return false; }
            self.sent.push(("Request", call));
            true
        }

        fn hangup(&mut self, call: VoiceCallScope) {
            if self.wire.retire(call) { self.sent.push(("End", call)); }
        }

        fn release_open(&mut self, call: VoiceCallScope, result: FriendResult) {
            if self.wire.opened(call, result) == Some(FriendOpenDisposition::SendEnd) {
                self.sent.push(("End", call));
            }
        }
    }

    #[test]
    fn w26_friend_service_held_request_then_end_then_explicit_redial() {
        let mut svc = HeldFriendService::default();
        let (old, new, other) = (friend_call(1, 10, 1), friend_call(1, 10, 3), friend_call(1, 20, 4));
        assert!(svc.dial(old));
        svc.hangup(old);
        svc.hangup(old);
        assert!(!svc.dial(new));
        assert!(svc.dial(other), "unrelated peer is not behind the old peer");
        assert!(!svc.wire.ended(old, true), "a premature End receipt is not an ordering proof");
        assert_eq!(svc.sent, [("Request", old), ("Request", other)]);
        svc.release_open(old, FriendResult::Opened(45));
        svc.release_open(old, FriendResult::Opened(45));
        assert_eq!(svc.sent, [("Request", old), ("Request", other), ("End", old)]);
        svc.wire.remote_end(old); // notification cannot release an in-flight peer-only End
        assert!(!svc.dial(new));
        assert!(svc.wire.ended(old, true));
        assert_eq!(svc.sent.len(), 3, "neither confirmed receipt nor button spam queues a redial");
        assert!(svc.dial(new));
        assert!(!svc.wire.ended(old, true));
        assert!(svc.wire.opened(old, FriendResult::Rejected).is_none());
        svc.hangup(old);
        svc.wire.remote_end(old);
        assert!(svc.wire.blocks(new.session, 10));
        assert_eq!(svc.sent.last(), Some(&("Request", new)));
    }

    #[test]
    fn w26_friend_explicit_denial_or_provably_not_sent_needs_no_end_or_replay() {
        assert_eq!(FriendResult::classify(Err(net::Error::EResult(
            net::eresult::ACCESS_DENIED, String::new()))), FriendResult::Rejected);
        for result in [FriendResult::Rejected, FriendResult::NotSent] {
            let mut svc = HeldFriendService::default();
            let (a, b) = (friend_call(3, 21, 1), friend_call(3, 21, 2));
            assert!(svc.dial(a));
            svc.hangup(a);
            svc.release_open(a, result);
            assert!(result.value().is_err());
            assert_eq!(svc.sent, [("Request", a)]);
            assert!(svc.dial(b));
        }
    }

    #[tokio::test]
    async fn w26_friend_unknown_or_elapsed_rpc_quarantines_only_original_session_peer() {
        use std::future::{pending, ready};
        let old = friend_call(4, 12, 1);
        let next = friend_call(5, 12, 1); // deliberately reuse the generation after reconnect
        let tiny = Duration::from_millis(1);
        let unknown = bounded_friend_open(tiny, pending()).await;
        assert_eq!(unknown, FriendResult::Unknown);
        assert_eq!(FriendResult::classify(Ok(0)), unknown);
        let mut svc = HeldFriendService::default();
        assert!(svc.dial(old));
        svc.hangup(old);
        svc.release_open(old, unknown);
        assert!(!svc.dial(friend_call(4, 12, 3)));
        assert!(svc.dial(next));
        assert!(svc.wire.opened(old, FriendResult::Opened(15)).is_none());
        assert_eq!(bounded_friend_open(tiny, ready(Ok(77))).await, FriendResult::Opened(77));
        svc.release_open(next, FriendResult::Opened(77));
        svc.hangup(next);
        let confirmed = bounded_friend_end(tiny, pending::<net::Result<()>>()).await;
        assert!(!confirmed);
        assert!(svc.wire.ended(next, confirmed));
        assert!(!svc.wire.ended(next, true), "duplicate cannot clear an uncertain End");
        assert!(!svc.dial(friend_call(5, 12, 4)));
        let unrelated = friend_call(5, 30, 5);
        assert!(svc.dial(unrelated));
        assert_eq!(svc.sent, [("Request", old), ("Request", next), ("End", next), ("Request", unrelated)]);
    }

    #[test]
    fn w26_friend_remote_end_after_confirmed_open_or_explicit_incoming_answer() {
        let mut wire = FriendWire::default();
        let call = friend_call(1, 12, 1);
        assert!(wire.begin(call, FriendOpen::Request));
        assert_eq!(wire.opened(call, FriendResult::Opened(25)), Some(FriendOpenDisposition::Forward));
        wire.remote_end(call);
        assert!(!wire.blocks(call.session, 12));
        let incoming = friend_call(1, 12, 2);
        assert!(wire.begin(incoming, FriendOpen::Answer(26)));
        assert!(!wire.retire(incoming)); // don't send peer-wide End before Answer arrives
        assert_eq!(FriendOpen::Answer(26).reply(Ok(26)), Reply::Answered(Ok(())));
        assert_eq!(wire.opened(incoming, FriendResult::Opened(26)), Some(FriendOpenDisposition::SendEnd));
        assert!(wire.ended(incoming, true));
    }

    fn offline_friend_runner(epoch: u64) -> (Runner, mpsc::UnboundedReceiver<Msg>, Arc<std::sync::Mutex<Vec<Event>>>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let events = seen.clone();
        let sink: Sink = Arc::new(move |event| events.lock().unwrap().push(event));
        let runner = Runner::new(tx, sink, Arc::new(AtomicU64::new(epoch)),
            Arc::new(CaptureControl::default()));
        (runner, rx, seen)
    }

    #[test]
    fn m53s_retired_friend_open_failure_does_not_become_the_replacement_rooms_problem() {
        let peer = 19;
        let old = friend_call(2, peer, 1);
        let (mut runner, mut rx, seen) = offline_friend_runner(old.session.epoch);
        let (mut machine, fresh) = w52_synthetic_voice_room(old.session);
        assert_ne!(old, fresh);
        assert!(runner.friend_wire.begin(old, FriendOpen::Request));
        assert!(!runner.friend_wire.retire(old), "do not send End before open settles");

        runner.friend_opened(&mut machine, old, FriendOpen::Request, FriendResult::Unknown);
        runner.friend_opened(&mut machine, old, FriendOpen::Request, FriendResult::Opened(99));
        assert_eq!(machine.call_scope(), Some(fresh));
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::InCall);
        assert!(runner.friend_wire.blocks(old.session, peer));
        assert!(!runner.friend_wire.blocks(old.session, peer + 1));
        assert!(rx.try_recv().is_err(), "no late End or duplicate side effects");
        assert!(!seen.lock().unwrap().iter().any(|event| matches!(event, Event::VoiceRejected(_))),
            "the old Unknown must not publish an unscoped failure");

        // A fresh attempt for the same peer still gets the existing reason.
        assert!(runner.friend_conflict(old.session, peer));
        assert!(seen.lock().unwrap().iter().any(|event| matches!(event, Event::VoiceRejected(_))));
    }

    #[tokio::test]
    async fn m53s_retired_friend_end_failure_is_not_an_unscoped_admission_refusal() {
        for switched_account in [false, true] {
            let old = friend_call(2, 19, 1);
            let session = if switched_account {
                VoiceSessionScope { account: 2, epoch: 3 }
            } else {
                old.session
            };
            let (mut runner, rx, seen) = offline_friend_runner(session.epoch);
            let mut machine = Machine::new(session.account, VoiceSettings::default());
            machine.bind_session(session);
            assert!(runner.friend_wire.begin(old, FriendOpen::Request));
            assert_eq!(runner.friend_wire.opened(old, FriendResult::Opened(77)),
                Some(FriendOpenDisposition::Forward));
            assert!(runner.friend_wire.retire(old));
            assert!(!runner.friend_wire.retire(old), "End dispatch is exact and once-only");
            // In the idle slot the UI may already be waiting for another
            // request, which has no call scope until actor admission.
            let tx = runner.tx.clone();
            assert!(tx.send(Msg::FriendEnded(old, false)).is_ok());
            assert!(tx.send(Msg::FriendEnded(old, true)).is_ok());
            assert!(tx.send(Msg::Shutdown).is_ok());
            run_actor(rx, machine, runner).await;
            assert!(!seen.lock().unwrap().iter().any(|event| matches!(event, Event::VoiceRejected(_))),
                "an old failed End must not reject a different pending admission");
        }
    }
    #[test]
    fn w52_duplex_edit_requires_live_capture_and_never_grants_or_saves_from_a_stale_ticket() {
        use model::voice::{VoiceDuplexReadback, VoiceDuplexScope};
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, _seen) = offline_friend_runner(session.epoch);
        let (mut machine, call) = w52_synthetic_voice_room(session);
        machine.settings.readback.session = Some(session);
        let scope = VoiceDuplexScope { call, capture: runner.capture.ticket(), stream: 1 };
        let fake = VoiceDuplexReadback {
            scope, noise_selected: false, echo_selected: false,
            noise_applied: false, echo_applied: false,
            sampled_at: std::time::Instant::now(), sampled_wall: std::time::SystemTime::now(),
        };
        let ticket = VoiceSettingsTicket { session, call: Some(call), revision: machine.settings.readback.revision, request: 1 };
        machine.settings.readback.capture = Some((call, scope.capture));
        machine.settings.readback.duplex_stream = scope.stream;
        machine.settings.readback.duplex = Some(fake);
        let config_before = (machine.settings.noise_gate, machine.settings.auto_gain_control, machine.settings.push_to_talk);
        // Merely having a painted/stale readback cannot admit an Engine call.
        // This runner has neither a live CM transport nor any Engine/capture.
        runner.edit_settings(&mut machine, session, ticket, VoiceSettingsChange::NoiseSuppression { enabled: true, scope });
        assert_eq!(machine.settings.readback.receipt.as_ref().unwrap().outcome, VoiceSettingsOutcome::Stale);
        assert!(machine.settings.readback.duplex.is_none());
        assert!(!machine.microphone_authorized() && machine.muted());
        assert_eq!((machine.settings.noise_gate, machine.settings.auto_gain_control, machine.settings.push_to_talk), config_before);
        assert_eq!(machine.settings.readback.revision, ticket.revision);
        assert!(rx.try_recv().is_err()); // never queued a worker or save
        let foreign = VoiceSettingsTicket { session: VoiceSessionScope { epoch: 3, ..session }, request: 2, ..ticket };
        runner.edit_settings(&mut machine, foreign.session, foreign,
            VoiceSettingsChange::EchoCancellation { enabled: true, scope });
        assert_eq!(machine.settings.readback.receipt.as_ref().unwrap().ticket, ticket);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w52_delayed_member_receipt_does_not_replace_a_later_setting() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut machine, call) = w52_synthetic_voice_room(session);
        let newer = VoiceSettingsTicket { session, call: Some(call), request: 12, revision: 3 };
        let newest = VoiceSettingsReceipt { ticket: newer, change: VoiceSettingsChange::PushToTalk(true),
            outcome: VoiceSettingsOutcome::Applied };
        Runner::remember_settings_receipt(&mut machine, newest.clone());
        let old = VoiceSettingsTicket { request: 11, ..newer };
        for change in [
            VoiceSettingsChange::PersonMute { who: 12, stream_revision: 2, muted: true },
            VoiceSettingsChange::PersonGain { who: 12, stream_revision: 2, gain: 0.5 },
            VoiceSettingsChange::Input(Some("fixture-mic".into())),
            VoiceSettingsChange::Output(Some("fixture-speaker".into())),
            VoiceSettingsChange::NoiseGate { level: model::voice::VoiceGateLevel::Medium, capture: Some(6) },
            VoiceSettingsChange::AutoGain { enabled: false, capture: Some(6) },
        ] {
            for outcome in [VoiceSettingsOutcome::Applied, VoiceSettingsOutcome::Unavailable, VoiceSettingsOutcome::Stale] {
                Runner::remember_settings_receipt(&mut machine, VoiceSettingsReceipt {
                    ticket: old, change: change.clone(), outcome,
                });
                assert_eq!(machine.settings.readback.receipt.as_ref(), Some(&newest));
            }
        }
        // A later operation still publishes normally; this is not a gate on
        // accepting/workers completing their own independent settings fields.
        let later = VoiceSettingsReceipt { ticket: VoiceSettingsTicket { request: 13, ..newer },
            change: VoiceSettingsChange::OutputGain(0.0), outcome: VoiceSettingsOutcome::Applied };
        Runner::remember_settings_receipt(&mut machine, later.clone());
        assert_eq!(machine.settings.readback.receipt.as_ref(), Some(&later));
    }

    #[test]
    fn w52_member_roster_without_worker_never_publishes_or_saves_a_live_preference() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, _rx, _seen) = offline_friend_runner(session.epoch);
        let (mut machine, call) = w52_synthetic_voice_room(session);
        machine.settings.readback.session = Some(session);
        machine.handle_call(call, Input::Notice(Notice::Remote {
            kind: "answer".into(), version: 1, streams: vec![(500, 2), (501, 3)],
        }));
        let members = machine.receive_members();
        let m = *members.iter().find(|m| m.ssrc == 500).unwrap();
        let other = members.iter().find(|m| m.ssrc == 501).unwrap().who;
        let baseline = machine.settings.readback.revision;
        for (request, change) in [
            (1, VoiceSettingsChange::PersonGain { who: m.who, stream_revision: m.revision, gain: 0.25 }),
            (2, VoiceSettingsChange::PersonMute { who: m.who, stream_revision: m.revision, muted: true }),
        ] {
            let ticket = VoiceSettingsTicket { session, call: Some(call), request, revision: baseline };
            runner.edit_settings(&mut machine, session, ticket, change);
            let receipt = machine.settings.readback.receipt.as_ref().unwrap();
            assert_eq!((receipt.ticket, &receipt.outcome), (ticket, &VoiceSettingsOutcome::Unavailable));
            runner.settle_member(&mut machine, ticket, 999, true);
            assert_eq!(machine.settings.readback.revision, baseline);
            assert_eq!(machine.settings.volume_of(m.who), m.gain);
            assert_eq!(machine.settings.muted_for_me(m.who), m.muted);
            assert_eq!(machine.settings.volume_of(other), 1.0);
            assert!(!machine.settings.muted_for_me(other));
            assert!(runner.member_request.is_none() && runner.member_proof.is_none());
            assert!(runner.settings_saves.dirty.is_none());
        }
    }

    #[test]
    fn w52_failed_input_preference_does_not_fault_the_current_microphone() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, _rx, _seen) = offline_friend_runner(session.epoch);
        let (mut machine, call) = w52_synthetic_voice_room(session);
        let old_selection = Some("saved-input".to_owned());
        let selection = Some("unavailable-input".to_owned());
        machine.settings.input = old_selection.clone();
        machine.settings.readback.session = Some(session);
        let ticket = VoiceSettingsTicket {
            session, call: Some(call), request: 7, revision: machine.settings.readback.revision,
        };
        let change = VoiceSettingsChange::Input(selection.clone());
        runner.edits.devices.insert(SettingsField::Input, (ticket, change));
        machine.settings.readback.input_device.pending = Some((ticket, selection.clone()));

        // The worker emits this unversioned warning before its tagged probe receipt.
        let reason = "Synthetic selected route no longer exists".to_owned();
        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::NoMic(reason.clone())));
        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::InputDeviceApplied {
            request: ticket.request, selection, result: Err(reason),
        }));

        assert_eq!(machine.settings.input, old_selection);
        assert!(machine.state().call.unwrap().mic_problem.is_none());
        assert!(machine.settings.readback.input_device.pending.is_none());
        let receipt = machine.settings.readback.input_device.receipt.as_ref().unwrap();
        assert_eq!(receipt.ticket, ticket);
        assert_eq!(receipt.outcome, VoiceSettingsOutcome::Unavailable);
    }

    #[test]
    fn w52_recovered_voice_only_accepts_the_fresh_scoped_capture_fault() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, _rx, _seen) = offline_friend_runner(session.epoch);
        let (mut machine, call) = w52_synthetic_voice_room(session);
        w52_room_permission(&mut runner);
        *runner.capture.current.lock().unwrap() = Some((call, Weak::new()));
        runner.engine_setup = 1;
        let old_revision = runner.capture.ticket();
        runner.capture_ticket = Some((call, old_revision));
        machine.grant_microphone(call);

        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::MediaLost));
        assert!(machine.muted() && !machine.microphone_authorized());
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::Reconnecting);
        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::MediaBack));
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::InCall);
        assert!(machine.muted() && !machine.microphone_authorized());

        let revision = runner.capture.ticket();
        assert_ne!(old_revision, revision);
        runner.capture_ticket = Some((call, revision));
        machine.grant_microphone(call);
        let context = InputCaptureContext {
            call: Runner::pad_call(call), setup: runner.engine_setup,
            settings_revision: runner.edits.capture_settings_revision(), capture_revision: revision,
        };
        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::InputCaptureFault {
            context: InputCaptureContext { capture_revision: old_revision, ..context },
            reason: "Old grant".into(),
        }));
        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::NoMic("Unstamped probe".into())));
        assert!(machine.microphone_authorized() && !machine.muted());
        assert_eq!(runner.capture_ticket, Some((call, revision)));
        assert!(machine.state().call.unwrap().mic_problem.is_none());

        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::InputCaptureFault {
            context, reason: "Current grant".into(),
        }));
        assert!(machine.muted() && !machine.microphone_authorized());
        assert_eq!(runner.capture_ticket, None);
        assert_eq!(machine.state().call.unwrap().mic_problem.as_deref(), Some("Current grant"));
    }

    #[test]
    fn w52_media_lost_settles_pending_device_tickets_before_back_and_late_receipts() {
        let session=VoiceSessionScope{account:1,epoch:2};
        let (mut runner,_rx,_seen)=offline_friend_runner(session.epoch);
        let (mut machine,call)=w52_synthetic_voice_room(session);
        w52_room_permission(&mut runner);
        machine.settings.readback.session=Some(session);
        machine.settings.input=Some("fixture-mic-A".into());
        machine.settings.output=Some("fixture-speaker-A".into());
        let revision=machine.settings.readback.revision;
        let input=VoiceSettingsTicket{session,call:Some(call),request:701,revision};
        let output=VoiceSettingsTicket{request:702,..input};
        let b_in=Some("fixture-mic-B".to_owned());
        let b_out=Some("fixture-speaker-B".to_owned());
        runner.edits.devices.insert(SettingsField::Input,(input,VoiceSettingsChange::Input(b_in.clone())));
        runner.edits.devices.insert(SettingsField::Output,(output,VoiceSettingsChange::Output(b_out.clone())));
        machine.settings.readback.input_device.pending=Some((input,b_in.clone()));
        machine.settings.readback.output_device.pending=Some((output,b_out.clone()));
        runner.deliver(&mut machine,call,Input::Engine(voice::EngineEvent::MediaLost));
        runner.deliver(&mut machine,call,Input::Engine(voice::EngineEvent::MediaBack));
        assert!(runner.edits.devices.is_empty());
        assert!(machine.settings.readback.input_device.pending.is_none());
        assert!(machine.settings.readback.output_device.pending.is_none());
        assert_eq!(machine.state().call.unwrap().phase,CallPhase::InCall);
        assert!(!machine.microphone_authorized());
        let in_receipt=machine.settings.readback.input_device.receipt.clone().unwrap();
        let out_receipt=machine.settings.readback.output_device.receipt.clone().unwrap();
        assert_eq!(in_receipt.ticket,input);
        assert_eq!(out_receipt.ticket,output);
        assert_eq!(in_receipt.outcome,VoiceSettingsOutcome::Unavailable);
        assert_eq!(out_receipt.outcome,VoiceSettingsOutcome::Unavailable);
        // New exact ticket after Back: an old B success can't settle it or
        // change the currently committed preference, even when the name equals.
        let fresh=VoiceSettingsTicket{request:703,..input};
        runner.edits.devices.insert(SettingsField::Input,(fresh,VoiceSettingsChange::Input(b_in.clone())));
        machine.settings.readback.input_device.pending=Some((fresh,b_in.clone()));
        runner.deliver(&mut machine,call,Input::Engine(voice::EngineEvent::InputDeviceApplied{
            request:701,selection:b_in.clone(),result:Ok(Some(voice::audio::DeviceRoute{
                id:b_in.clone().unwrap(),serial:55,instance:7})),
        }));
        runner.deliver(&mut machine,call,Input::Engine(voice::EngineEvent::OutputDeviceApplied{
            request:702,selection:b_out.clone(),result:Ok(Some(voice::audio::DeviceRoute{
                id:b_out.unwrap(),serial:56,instance:7})),
        }));
        assert_eq!(machine.settings.input.as_deref(),Some("fixture-mic-A"));
        assert_eq!(machine.settings.output.as_deref(),Some("fixture-speaker-A"));
        assert_eq!(machine.settings.readback.input_device.pending,Some((fresh,b_in)));
        assert_eq!(machine.settings.readback.input_device.receipt,Some(in_receipt));
        assert_eq!(machine.settings.readback.output_device.receipt,Some(out_receipt));
        assert_eq!(machine.settings.readback.revision,revision);
        assert!(runner.settings_saves.dirty.is_none());
        assert!(!machine.microphone_authorized());
    }

    // Pure reducer fixture: none of its actions start real network or audio.
    fn w52_synthetic_voice_room(session: VoiceSessionScope) -> (Machine, VoiceCallScope) {
        let mut machine = Machine::new(session.account, VoiceSettings::default());
        machine.bind_session(session);
        machine.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 3, room: 4 }));
        let call = machine.call_scope().unwrap();
        machine.handle_call(call, Input::Reply(Reply::Offer(Ok("synthetic".into()))));
        machine.handle_call(call, Input::Engine(voice::EngineEvent::Connected));
        machine.handle_call(call, Input::Notice(Notice::SessionConnected(Session {
            ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4,
        })));
        machine.handle_call(call, Input::Reply(Reply::Joined(Ok(77))));
        machine.handle_call(call, Input::Reply(Reply::Reported(Ok(()))));
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::InCall);
        (machine, call)
    }

    // Drive the real reducer up to the Report stage; discard setup actions
    // so the fixture cannot contact Steam or open an audio device.
    fn voice_awaiting_report(machine: &mut Machine, target: CallTarget, chat: u64) -> (VoiceCallScope, Session) {
        let owner = machine.session_scope().unwrap();
        let op = match target {
            CallTarget::Room { group, room } => VoiceOp::JoinRoom { group, room },
            CallTarget::Friend(peer) => VoiceOp::CallFriend(peer),
        };
        machine.handle_session(owner, Input::Op(op));
        let call = machine.call_scope().unwrap();
        let transport = Session { ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4 };
        machine.handle_call(call, Input::Reply(Reply::Offer(Ok("synthetic".into()))));
        machine.handle_call(call, Input::Engine(voice::EngineEvent::Connected));
        machine.handle_call(call, Input::Notice(Notice::SessionConnected(transport)));
        let actions = match target {
            CallTarget::Room { .. } => machine.handle_call(call, Input::Reply(Reply::Joined(Ok(chat)))),
            CallTarget::Friend(peer) => {
                machine.handle_call(call, Input::Reply(Reply::Requested(Ok(chat))));
                machine.handle_session(owner, Input::Notice(Notice::CallResponse {
                    voice_chat: chat, from: peer, accepted: true,
                }))
            }
        };
        assert!(actions.contains(&Action::Report { voice_chat: chat, session: transport }));
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::Connecting);
        (call, transport)
    }

    #[test]
    fn w52_unsent_voice_report_finishes_connecting_for_room_and_friend() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        for target in [CallTarget::Room { group: 3, room: 4 }, CallTarget::Friend(9)] {
            let (mut runner, mut rx, seen) = offline_friend_runner(session.epoch);
            let mut machine = Machine::new(session.account, VoiceSettings::default());
            machine.bind_session(session);
            let (call, transport) = voice_awaiting_report(&mut machine, target, 77);

            runner.report(call, 77, transport);
            let Msg::ForCall(origin, input @ Input::Reply(Reply::Reported(Err(_)))) =
                rx.try_recv().expect("the unsent production Report must settle locally")
            else { panic!("expected exactly one scoped Report failure"); };
            assert_eq!(origin, call);
            runner.deliver(&mut machine, origin, input);
            assert!(machine.state().call.is_none());
            assert!(machine.muted() && !machine.microphone_authorized());
            assert!(matches!(seen.lock().unwrap().as_slice(), [
                Event::Voice(VoiceEvent::Ended(CallEnd::Failed(reason)))
            ] if reason == VOICE_TRANSPORT_LOST));
            assert!(rx.try_recv().is_err(), "no retry or probe was enqueued");
        }
    }

    #[test]
    fn w52_delayed_voice_report_cannot_finish_a_rejoined_room_or_replacement_account() {
        let owner = VoiceSessionScope { account: 1, epoch: 2 };
        let replacement = VoiceSessionScope { account: 8, epoch: 3 };
        let target = CallTarget::Room { group: 3, room: 4 };
        let (mut runner, mut rx, seen) = offline_friend_runner(owner.epoch);
        let mut machine = Machine::new(owner.account, VoiceSettings::default());
        machine.bind_session(owner);
        let (first, transport) = voice_awaiting_report(&mut machine, target, 77);
        runner.report(first, 77, transport);
        let Msg::ForCall(origin, delayed_failure) = rx.try_recv().unwrap() else { panic!("expected Report failure"); };

        machine.handle_session(owner, Input::Op(VoiceOp::Leave));
        let (rejoined, _) = voice_awaiting_report(&mut machine, target, 78);
        assert_ne!(first, rejoined);
        runner.deliver(&mut machine, origin, delayed_failure);
        runner.deliver(&mut machine, first, Input::Reply(Reply::Reported(Ok(()))));
        assert_eq!(machine.call_scope(), Some(rejoined));
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::Connecting);

        runner.epoch.store(replacement.epoch, Ordering::Release);
        machine.bind_session(replacement);
        let (current, _) = voice_awaiting_report(&mut machine, target, 79);
        runner.deliver(&mut machine, rejoined, Input::Reply(Reply::Reported(Ok(()))));
        assert_eq!(machine.call_scope(), Some(current));
        assert!(seen.lock().unwrap().is_empty(), "old reports cannot publish a result");
        // An exact success that was queued before the transport disappeared
        // must still not publish InCall after disconnection.
        runner.deliver(&mut machine, current, Input::Reply(Reply::Reported(Ok(()))));
        assert!(machine.state().call.is_none());
        assert!(machine.muted() && !machine.microphone_authorized());
        assert!(matches!(seen.lock().unwrap().as_slice(), [
            Event::Voice(VoiceEvent::Ended(CallEnd::Failed(reason)))
        ] if reason == VOICE_TRANSPORT_LOST));
        assert!(rx.try_recv().is_err(), "stale success cannot enqueue a new call");
    }

    #[test]
    fn w52_leave_delivery_tracks_exact_click_and_local_machine_only() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let mut machine = Machine::new(session.account, VoiceSettings::default());
        machine.bind_session(session);
        machine.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 3, room: 4 }));
        let call = machine.call_scope().unwrap();
        let (old, first) = LeaveDelivery::new(call);
        let (request, current) = LeaveDelivery::new(call);
        assert!(first != current && current == current.clone());
        drop(old);
        assert_eq!(first.status_for(call), Some(LeaveStatus::Rejected));
        assert_eq!(current.status_for(call), Some(LeaveStatus::Queued));
        for foreign in [
            VoiceCallScope { generation: call.generation + 1, ..call },
            VoiceCallScope { session: VoiceSessionScope { epoch: 3, ..session }, ..call },
            VoiceCallScope { target: CallTarget::Room { group: 3, room: 5 }, ..call },
        ] {
            assert_eq!(current.status_for(foreign), None);
            let (stale, receipt) = LeaveDelivery::new(foreign);
            stale.process(&mut machine, |_| panic!("stale leave executed"));
            assert_eq!(receipt.status_for(foreign), Some(LeaveStatus::Rejected));
        }
        let (interrupted, unknown) = LeaveDelivery::new(call);
        interrupted.result.send_replace(LeaveStatus::Processing);
        drop(interrupted);
        assert_eq!(unknown.status_for(call), Some(LeaveStatus::Unconfirmed));
        let (noop, rejected) = LeaveDelivery::new(call);
        noop.process(&mut machine, |_| {});
        assert_eq!(rejected.status_for(call), Some(LeaveStatus::Rejected));
        request.process(&mut machine, |m| {
            assert_eq!(current.status_for(call), Some(LeaveStatus::Processing));
            // Discard every effect. No service, media, or remote receipt.
            m.handle_session(session, Input::Op(VoiceOp::Leave));
        });
        assert!(machine.call_scope().is_none());
        assert_eq!(current.status_for(call), Some(LeaveStatus::ProcessedLocally));
        assert_eq!(first.status_for(call), Some(LeaveStatus::Rejected));
    }

    #[test]
    fn w52_leave_ingress_cuts_only_matching_capture_and_actor_drop_rejects() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let call = VoiceCallScope { session, generation: 5, target: CallTarget::Friend(9) };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let actor = Voice { tx, ingress: Mutex::new(Ingress { session: Some(session), groups: None }),
            epoch: Arc::new(AtomicU64::new(session.epoch)), capture: Arc::default() };
        *actor.capture.current.lock().unwrap() = Some((call, Weak::new()));
        let (wrong, receipt) = LeaveDelivery::new(VoiceCallScope { generation: 6, ..call });
        actor.op_scoped_with_leave(call, VoiceOp::Leave, Some(wrong));
        assert_eq!(receipt.status_for(receipt.call), Some(LeaveStatus::Rejected));
        assert_eq!(actor.capture.ticket(), 0);
        let (request, receipt) = LeaveDelivery::new(call);
        actor.op_scoped_with_leave(call, VoiceOp::Leave, Some(request));
        assert_eq!(actor.capture.ticket(), 1);
        let msg = rx.try_recv().unwrap();
        assert!(matches!(&msg, Msg::CallOp(scope, VoiceOp::Leave, 1, Some(_)) if *scope == call));
        assert_eq!(receipt.status_for(call), Some(LeaveStatus::Queued));
        drop(msg);
        assert_eq!(receipt.status_for(call), Some(LeaveStatus::Rejected));
    }

    // Offline fixtures use the real registry and reducer but never start CM,
    // the audio engine, the setup timer, or any device.
    fn w52_room_permission(runner: &mut Runner) -> ActiveGroups {
        let groups = ActiveGroups::default();
        groups.test_replace_voice_room(3, 4);
        runner.room_lease = Some((3, 4, groups.voice_room_lease(3, 4).unwrap()));
        runner.groups = Some(groups.clone());
        groups
    }

    fn w52_room_await_join(machine: &mut Machine, call: VoiceCallScope) {
        machine.handle_call(call, Input::Reply(Reply::Offer(Ok("synthetic".into()))));
        machine.handle_call(call, Input::Engine(voice::EngineEvent::Connected));
        assert_eq!(machine.handle_call(call, Input::Notice(Notice::SessionConnected(Session {
            ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4,
        }))), [Action::JoinRoom { group: 3, room: 4 }]);
    }

    // The production queue accepts only a current, explicitly reduced
    // status stamp. Exercise that queue with a controllable notification
    // admission closure: no engine, microphone, network or service RPC.
    fn status_fixture() -> StatusStamp {
        StatusStamp {
            scope: StatusScope { call: room_call(1), setup: 8, chat: 77, room_lease: Some((3,4,6)) },
            capture_revision: 4, microphone_authorized: false,
            value: StatusValue { muted: true, deaf: false, no_mic: true },
        }
    }

    #[test]
    fn w52_voice_status_coalesces_only_latest_on_transient_enqueue_failure() {
        let mut out = StatusOutbox::default();
        let now = tokio::time::Instant::now();
        let first = status_fixture();
        let mut sent = Vec::new();
        out.note(first, now);
        assert_eq!(out.drive(now, |stamp| {
            sent.push(stamp);
            StatusSend::NotQueued
        }), StatusDrive::Waiting);
        let due = out.due().unwrap();
        let intermediate = StatusStamp { value: StatusValue { deaf: true, ..first.value }, ..first };
        out.note(intermediate, now + Duration::from_millis(40));
        let latest = StatusStamp {
            capture_revision: 5, microphone_authorized: true,
            value: StatusValue { muted: false, deaf: false, no_mic: false },
            ..first
        };
        out.note(latest, now + Duration::from_millis(80));
        assert_eq!(out.due(),Some(due),"new states cannot multiply/reset the pending timer");
        assert_eq!(out.drive(now+Duration::from_millis(100), |_| panic!("early enqueue")), StatusDrive::Waiting);
        assert_eq!(out.drive(due, |stamp| {sent.push(stamp); StatusSend::Queued}), StatusDrive::Queued);
        assert_eq!(sent,[first,latest]);
        assert_eq!(out.drive(due+Duration::from_secs(10), |_| panic!("accepted status repeated")), StatusDrive::Idle);
        let wire = status_notification(latest);
        assert_eq!(wire.voice_chatid, Some(first.scope.chat));
        assert_eq!(wire.user_steamid, Some(first.scope.call.session.account));
        assert_eq!(wire.user_muted_mic_locally, Some(false));
        assert_eq!(wire.user_muted_output_locally, Some(false));
        assert_eq!(wire.user_has_no_mic_for_session, Some(false));
        assert_eq!(wire.user_sends_video, Some(false));
    }

    #[test]
    fn w52_voice_status_retry_bounded_even_while_latest_changes() {
        let mut out=StatusOutbox::default();
        let start=tokio::time::Instant::now();
        let base=status_fixture();
        out.note(base,start);
        let mut attempts=0;
        while let Some(due)=out.due() {
            // Arbitrarily many explicit toggles share this one deadline.
            for flip in 0..750 {
                out.note(StatusStamp { value: StatusValue { deaf: flip%2!=0, ..base.value }, ..base },due);
            }
            let effect=out.drive(due,|_|{attempts+=1;StatusSend::NotQueued});
            assert!(attempts<=STATUS_RETRY_MAX as usize);
            assert_eq!(effect,if attempts==STATUS_RETRY_MAX as usize {StatusDrive::Exhausted}else{StatusDrive::Waiting});
        }
        assert_eq!(attempts,STATUS_RETRY_MAX as usize);
        assert_eq!(out.drive(start+Duration::from_secs(3), |_|panic!("exhausted status replay")),StatusDrive::Idle);
        out.note(base,start);
        assert_eq!(out.drive(start+STATUS_RETRY_WINDOW, |_|panic!("expired status dispatched")),StatusDrive::Exhausted);
    }

    #[test]
    fn w52_voice_status_retired_on_each_origin_or_permission_change() {
        let old=status_fixture();
        let now=tokio::time::Instant::now();
        let c=old.scope.call;
        for current in [
            None, // left/disconnected
            Some(StatusStamp { scope: StatusScope { chat:78,..old.scope },..old }),
            Some(StatusStamp { scope: StatusScope { setup:9,..old.scope },..old }),
            Some(StatusStamp { scope: StatusScope { room_lease:Some((3,4,7)),..old.scope },..old }),
            Some(StatusStamp { scope: StatusScope { call:VoiceCallScope { generation:2,..c },..old.scope },..old }),
            Some(StatusStamp { scope: StatusScope { call:VoiceCallScope {
                session:VoiceSessionScope { epoch:c.session.epoch+1,..c.session },..c },..old.scope },..old }),
            Some(StatusStamp { scope: StatusScope { call:VoiceCallScope { target: CallTarget::Room{group:3,room:5},..c },..old.scope },..old }),
            Some(StatusStamp { capture_revision:5,..old }),
            Some(StatusStamp { microphone_authorized:true,..old }),
            Some(StatusStamp { value:StatusValue {deaf:true,..old.value},..old }),
        ] {
            let mut out=StatusOutbox::default();
            out.note(old,now);
            assert_eq!(out.drive(now, |_|StatusSend::NotQueued),StatusDrive::Waiting);
            out.retire_unless(|candidate|Some(candidate)==current);
            assert!(out.due().is_none());
            assert_eq!(out.drive(now+Duration::from_secs(1), |_|panic!("retired notify")),StatusDrive::Idle);
        }
        let mut out=StatusOutbox::default();
        out.note(old,now);
        assert_eq!(out.drive(now, |_|StatusSend::Retired),StatusDrive::Retired);
        assert!(out.due().is_none());
    }

    #[test]
    fn w52_voice_status_reducer_local_safety_never_waits_for_enqueue() {
        let session=VoiceSessionScope { account:1,epoch:2 };
        let mut machine=Machine::new(session.account,VoiceSettings::default());
        machine.bind_session(session);
        machine.handle_session(session,Input::Op(VoiceOp::JoinRoom{group:3,room:4}));
        let call=machine.call_scope().unwrap();
        assert!(current_status_value(&machine,call).is_none());
        w52_room_await_join(&mut machine,call);
        machine.handle_call(call,Input::Reply(Reply::Joined(Ok(77))));
        let joined=machine.handle_call(call,Input::Reply(Reply::Reported(Ok(()))));
        let initial=StatusValue{muted:true,deaf:false,no_mic:true};
        assert_eq!(current_status_value(&machine,call),Some(initial));
        assert!(joined.contains(&Action::SendStatus{voice_chat:77,muted:true,deaf:false,no_mic:true}));
        machine.grant_microphone(call);
        assert!(machine.microphone_authorized());
        let mut out=StatusOutbox::default();
        let now=tokio::time::Instant::now();
        let template=StatusStamp{scope:StatusScope{call,..status_fixture().scope},..status_fixture()};
        let open=StatusStamp{microphone_authorized:true,value:current_status_value(&machine,call).unwrap(),..template};
        out.note(open,now);
        assert_eq!(out.drive(now, |_|StatusSend::NotQueued),StatusDrive::Waiting);
        let effects=machine.handle_session(session,Input::Op(VoiceOp::SetMuted(true)));
        assert!(effects.contains(&Action::Transmit(false)));
        assert!(machine.muted() && !machine.microphone_authorized());
        let safe=StatusStamp{capture_revision:template.capture_revision+1,value:current_status_value(&machine,call).unwrap(),..template};
        out.note(safe,now+Duration::from_millis(1));
        let due=out.due().unwrap();
        assert_eq!(out.drive(due, |s| {assert_eq!(s,safe);assert!(s.value.muted && s.value.no_mic);StatusSend::Queued}),StatusDrive::Queued);
        machine.handle_session(session,Input::Op(VoiceOp::Leave));
        assert!(current_status_value(&machine,call).is_none());
    }

    #[test]
    fn m25n_room_progress_requires_the_adopted_chat_after_same_room_rejoin() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        for returned in [77_u64, 78] {
            let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
            let groups = w52_room_permission(&mut runner);
            let ticket = VoiceRoomTicket { session, group: 3, room: 4, lease: groups.voice_room_lease(3, 4).unwrap() };
            let (mut machine, old) = w52_synthetic_voice_room(session);
            runner.voice_chat = Some(77);
            assert!(runner.room_wire.begin(old));
            assert_eq!(runner.room_wire.joined(old, joined_room()), Some(None));

            // Acknowledge just this original Leave on the fake wire. All
            // other local effects go through the real actor without an engine.
            let effects = machine.handle_session(session, Input::Op(VoiceOp::Leave));
            assert!(effects.contains(&Action::Transmit(false)));
            for effect in effects {
                match effect {
                    Action::RetireRoom(owner) => {
                        assert_eq!(runner.room_wire.retire(owner), Some(old));
                        runner.room_wire.left(old, true);
                    }
                    other => runner.actions(vec![other], &machine),
                }
            }
            assert!(runner.retired.contains(&77));
            assert!(!runner.room_wire.blocks(session, 3, 4));

            machine.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 3, room: 4 }));
            let next = machine.call_scope().unwrap();
            assert!(next.generation > old.generation);
            runner.room_lease = Some((3, 4, ticket.lease));
            w52_room_await_join(&mut machine, next);
            assert!(runner.room_wire.begin(next));
            let (d, progress) = RoomJoinDelivery::new(ticket);
            let d = d.bind(next).unwrap().submit(next).unwrap();
            assert_eq!(progress.status_for(ticket), Some(RoomJoinStatus::Submitted(next)));
            runner.room_join_settled(&mut machine, next,
                RoomJoinResult::Joined(std::num::NonZeroU64::new(returned).unwrap()), Some(d));
            runner.deliver(&mut machine, old, Input::Engine(voice::EngineEvent::MediaBack));
            runner.deliver(&mut machine, old, Input::Reply(Reply::Reported(Ok(()))));
            assert!(machine.muted() && !machine.microphone_authorized() && runner.capture_ticket.is_none());
            if returned == 77 {
                assert!(machine.call_scope().is_none() && runner.voice_chat.is_none());
                assert_eq!(progress.status_for(ticket), Some(RoomJoinStatus::Rejected(Some(next))));
                assert!(rx.try_recv().is_err(), "rejected retired chat scheduled no Report");
            } else {
                assert_eq!(machine.call_scope(), Some(next));
                assert_eq!(runner.voice_chat, Some(returned));
                assert_eq!(progress.status_for(ticket), Some(RoomJoinStatus::Admitted(next)));
                assert!(matches!(rx.try_recv(), Ok(Msg::ForCall(owner, Input::Reply(Reply::Reported(Err(_))))) if owner == next));
                assert_eq!(machine.state().call.unwrap().phase, CallPhase::Connecting);
            }
        }
    }

    #[test]
    fn m25n_bulk_member_status_cannot_redirect_a_retired_envelope_to_the_current_call() {
        use prost::Message;
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
        let (mut machine, call) = w52_synthetic_voice_room(session);
        w52_room_permission(&mut runner);
        runner.voice_chat = Some(77);
        runner.remember_retired(66);
        let row = |chat, user| CVoiceChatUserVoiceStatusNotification {
            voice_chatid: chat, user_steamid: Some(user), user_muted_mic_locally: Some(false),
            user_muted_output_locally: Some(true), ..Default::default()
        };
        let mut send = |outer, rows| {
            let message = CVoiceChatAllMembersStatusNotification { voice_chatid: outer, users: rows };
            let packet = Packet { emsg: 0, header: Default::default(), body: message.encode_to_vec() };
            for wire in parse("VoiceChatClient.NotifyAllUsersVoiceStatus", &packet).unwrap().unwrap() {
                runner.notice(&mut machine, session, wire);
            }
        };
        send(Some(66), vec![row(Some(77), 20), row(None, 21)]);
        send(Some(77), vec![row(Some(66), 22), row(None, 23), row(Some(77), 24), row(Some(0), 25)]);
        send(None, vec![row(Some(77), 26), row(Some(66), 27)]);
        send(None, vec![row(Some(77), 28), row(None, 29)]);
        send(Some(0), vec![row(Some(77), 30)]);
        drop(send);
        assert_eq!(machine.call_scope(), Some(call));
        let people = machine.state().call.unwrap().people;
        assert_eq!(people.iter().map(|p| p.steam_id).collect::<Vec<_>>(), [1, 24, 28]);
        assert!(people.iter().skip(1).all(|p| p.deaf && p.stream_revision == 0));
        assert!(machine.muted() && !machine.microphone_authorized());
        assert!(machine.receive_members().is_empty() && runner.capture_ticket.is_none());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w53_party_partial_status_preserves_mute_across_reconnect_and_leave() {
        use prost::Message;
        use voice::EngineEvent;

        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
        let (mut machine, call) = w52_synthetic_voice_room(session);
        w52_room_permission(&mut runner);
        runner.voice_chat = Some(77);
        let peer = model::account_to_steam_id(2);
        let unknown = model::account_to_steam_id(3);
        let members = |version| Input::Notice(Notice::Remote {
            kind: "answer".into(), version, streams: vec![(500, 2)],
        });
        let row = |user, muted, deaf, no_mic| CVoiceChatUserVoiceStatusNotification {
            voice_chatid: Some(77), user_steamid: Some(user),
            user_muted_mic_locally: muted, user_muted_output_locally: deaf,
            user_has_no_mic_for_session: no_mic, ..Default::default()
        };
        let deliver = |runner: &mut Runner, machine: &mut Machine,
                       row: CVoiceChatUserVoiceStatusNotification, bulk: bool| {
            let (method, body) = if bulk {
                ("VoiceChatClient.NotifyAllUsersVoiceStatus",
                 CVoiceChatAllMembersStatusNotification { voice_chatid: Some(77), users: vec![row] }.encode_to_vec())
            } else {
                ("VoiceChatClient.NotifyUserVoiceStatus", row.encode_to_vec())
            };
            let packet = Packet { emsg: 0, header: Default::default(), body };
            for wire in parse(method, &packet).unwrap().unwrap() {
                runner.notice(machine, session, wire);
            }
        };
        let flags = |machine: &Machine, who| machine.state().call.unwrap().people.into_iter()
            .find(|p| p.steam_id == who).map(|p| (p.muted, p.deaf, p.no_mic, p.talking));
        machine.handle_call(call, members(1));
        let revision = machine.receive_members()[0].revision;

        // Supply one real reducer input, not an engine or a microphone.
        let generation = TalkingGeneration { capture_generation: 1, key_epoch: 0,
            receive_revision: 1, capture_live: false };
        let talk = EngineEvent::TalkingScoped { generation, roster: vec![(peer, revision, 500)],
            active: vec![(peer, revision, 500)], me: false };
        assert!(machine.apply_current_talking(call, talk, generation));
        assert_eq!(flags(&machine, peer), Some((false, false, false, true)));
        deliver(&mut runner, &mut machine, row(peer, Some(true), Some(true), Some(true)), false);
        assert_eq!(flags(&machine, peer), Some((true, true, true, false)));

        // All effect lists are inert in this fixture. Recovery is listen-only.
        machine.grant_microphone(call);
        assert!(machine.microphone_authorized());
        let lost = machine.handle_call(call, Input::Engine(EngineEvent::MediaLost));
        assert!(lost.contains(&Action::Transmit(false)) && !machine.microphone_authorized());
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::Reconnecting);
        deliver(&mut runner, &mut machine, row(peer, None, Some(false), None), true);
        for bulk in [false, true] {
            deliver(&mut runner, &mut machine, row(unknown, None, None, None), bulk);
        }
        assert_eq!(flags(&machine, unknown), None);
        assert_eq!(flags(&machine, peer), Some((true, false, true, false)));
        let back = machine.handle_call(call, Input::Engine(EngineEvent::MediaBack));
        assert!(!back.contains(&Action::Transmit(true)) && !machine.microphone_authorized());
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::InCall);

        // An explicit false is valid, but cannot make a preceding talk sample
        // visible as new speech. Other independent fields stay unchanged.
        let post = TalkingGeneration { receive_revision: 2, ..generation };
        let talk = EngineEvent::TalkingScoped { generation: post, roster: vec![(peer, revision, 500)],
            active: vec![(peer, revision, 500)], me: false };
        assert!(machine.apply_current_talking(call, talk, post));
        deliver(&mut runner, &mut machine, row(peer, Some(false), None, None), false);
        assert_eq!(flags(&machine, peer), Some((false, false, true, false)));
        deliver(&mut runner, &mut machine, row(peer, None, None, Some(false)), true);
        assert_eq!(flags(&machine, peer), Some((false, false, false, false)));

        runner.notice(&mut machine, session, Wire::Call(Notice::UserLeft { voice_chat: 77, user: peer }));
        runner.notice(&mut machine, session, Wire::Call(Notice::UserJoined { voice_chat: 77, user: peer }));
        for bulk in [true, false] {
            deliver(&mut runner, &mut machine, row(peer, Some(false), None, None), bulk);
        }
        machine.handle_call(call, members(1)); // old roster cannot clear the departure
        assert_eq!(flags(&machine, peer), None);
        assert!(machine.receive_members().is_empty() && !machine.microphone_authorized());
        machine.handle_call(call, members(2)); // newer unique binding is a new incarnation
        assert_ne!(machine.receive_members()[0].revision, revision);
        assert_eq!(flags(&machine, peer), Some((false, false, false, false)));
        assert!(machine.muted() && runner.capture_ticket.is_none() && rx.try_recv().is_err());
    }

    #[test]
    fn w52_room_admission_failure_before_wire_and_late_same_room_reply_are_isolated() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, _seen) = offline_friend_runner(session.epoch);
        let groups = w52_room_permission(&mut runner);
        let ticket = VoiceRoomTicket { session, group: 3, room: 4, lease: groups.voice_room_lease(3, 4).unwrap() };
        let mut machine = Machine::new(session.account, VoiceSettings::default());
        machine.bind_session(session);
        let open = |m: &mut Machine| {
            m.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 3, room: 4 }));
            m.call_scope().unwrap()
        };
        let first = open(&mut machine);
        let (d, not_sent) = RoomJoinDelivery::new(ticket);
        runner.preparing_join = Some((first, d.bind(first).unwrap()));
        let effects = machine.handle_call(first, Input::Reply(Reply::Offer(Err("synthetic setup failure".into()))));
        runner.actions(effects, &machine);
        assert_eq!(not_sent.status_for(ticket), Some(RoomJoinStatus::Rejected(Some(first))));
        assert!(machine.call_scope().is_none());

        let old = open(&mut machine);
        let (d, a) = RoomJoinDelivery::new(ticket);
        let old_reply = d.bind(old).unwrap().submit(old).unwrap();
        assert!(runner.room_wire.begin(old));
        // A left/retired old attempt is allowed to settle only its own wire fence.
        let effects = machine.handle_session(session, Input::Op(VoiceOp::Leave));
        runner.actions(effects, &machine);
        assert_eq!(runner.room_wire.joined(old, RoomJoinResult::Rejected), Some(None));
        let fresh = open(&mut machine);
        runner.room_lease = Some((ticket.group, ticket.room, ticket.lease));
        assert!(fresh.generation > old.generation);
        let (d, b) = RoomJoinDelivery::new(ticket);
        runner.preparing_join = Some((fresh, d.bind(fresh).unwrap()));
        // No CM in this runner: exercise the real NotSent mailbox, never network/media.
        w52_room_await_join(&mut machine, fresh);
        runner.start_room_join(fresh);
        assert_eq!(b.status_for(ticket), Some(RoomJoinStatus::Submitted(fresh)));
        let Msg::RoomJoinSettled(owner, result, delivery) = rx.try_recv().unwrap() else { panic!("expected room settlement"); };
        assert_eq!(owner, fresh);
        assert_eq!(result, RoomJoinResult::NotSent);
        runner.room_join_settled(&mut machine, owner, result, delivery);
        assert_eq!(b.status_for(ticket), Some(RoomJoinStatus::Rejected(Some(fresh))));
        // Deliberately deliver the older callback last. The new channel and new generation cannot change.
        old_reply.settle(old, RoomJoinResult::Rejected, false, None);
        assert_eq!(a.status_for(ticket), Some(RoomJoinStatus::Retired(old)));
        assert_eq!(b.status_for(ticket), Some(RoomJoinStatus::Rejected(Some(fresh))));
        assert!(rx.try_recv().is_err());
        assert_eq!(b.status_for(VoiceRoomTicket { room: 5, ..ticket }), None);
    }

    #[test]
    fn w52_room_admission_cancel_lost_transport_and_access_denied_remain_distinct() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let call = VoiceCallScope { session, generation: 8, target: CallTarget::Room { group: 3, room: 4 } };
        let ticket = VoiceRoomTicket { session, group: 3, room: 4, lease: 7 };
        let (d, cancelled) = RoomJoinDelivery::new(ticket);
        d.bind(call).unwrap().retire_before_wire(call, false);
        assert_eq!(cancelled.status_for(ticket), Some(RoomJoinStatus::Retired(call)));
        let (d, lost) = RoomJoinDelivery::new(ticket);
        drop(d.bind(call).unwrap().submit(call).unwrap());
        assert_eq!(lost.status_for(ticket), Some(RoomJoinStatus::Unconfirmed(call)));
        let (d, refused) = RoomJoinDelivery::new(ticket);
        let exact = d.bind(call).unwrap().submit(call).unwrap();
        let denied = classify_room_join(Err(net::Error::EResult(net::eresult::ACCESS_DENIED, "fixture".into())));
        exact.settle(call, denied, true, None);
        assert_eq!(refused.status_for(ticket), Some(RoomJoinStatus::Rejected(Some(call))));
        assert_eq!(lost.status_for(ticket), Some(RoomJoinStatus::Unconfirmed(call)));
        let (d, stale) = RoomJoinDelivery::new(ticket);
        d.bind(call).unwrap().submit(call).unwrap().settle(VoiceCallScope { generation: 9, ..call }, denied, true, None);
        assert_eq!(stale.status_for(ticket), Some(RoomJoinStatus::Unconfirmed(call)));
        assert_eq!(stale.status_for(VoiceRoomTicket { lease: 9, ..ticket }), None);
    }

    #[test]
    fn m47f_queued_room_move_cannot_overtake_an_ingress_leave() {
        let session = VoiceSessionScope { account: 1,
            epoch: NEXT_SESSION_EPOCH.fetch_add(1, Ordering::AcqRel) + 1 };
        for leave in [true, false] {
            let (mut runner, _, _) = offline_friend_runner(session.epoch);
            let (mut machine, call) = w52_synthetic_voice_room(session);
            w52_room_permission(&mut runner);
            runner.visits.begin(&mut RoomMoveHistory::default(), session.account, 3, 4);
            assert!(runner.room_wire.begin(call));
            assert_eq!(runner.room_wire.joined(call, joined_room()), Some(None));
            // The real ingress pins ShouldRejoin to this registered call before
            // our click arrives. The empty weak endpoint never opens audio.
            *runner.capture.current.lock().unwrap() = Some((call, Weak::new()));
            let (tx, mut rx) = mpsc::unbounded_channel();
            let actor = Voice { tx, ingress: Mutex::new(Ingress { session: Some(session), groups: None }),
                epoch: runner.epoch.clone(), capture: runner.capture.clone() };
            let (delivery, receipt) = LeaveDelivery::new(call);
            if leave {
                assert!(machine.grant_microphone(call).contains(&Action::Transmit(true)));
                actor.op_scoped_with_leave(call, VoiceOp::Leave, Some(delivery));
            } else {
                drop(delivery);
                actor.op_scoped(call, VoiceOp::SetMuted(true));
            }
            assert_eq!(runner.capture.ticket(), 1, "the ingress cut is already in effect");
            // Consume the already-pinned move before the *queued* click, just
            // as the FIFO actor can. A mute is not a leave and permits the move.
            let moved = runner.prepare_room_rejoin(&mut machine, call, 3, 4);
            if leave {
                assert!(moved.is_none(), "a retired room must not create a replacement call");
                assert_eq!(machine.call_scope(), Some(call));
                let Msg::CallOp(origin, VoiceOp::Leave, _, Some(request)) = rx.try_recv().unwrap()
                    else { panic!("missing original leave"); };
                assert_eq!(origin, call);
                request.process(&mut machine, |m| { m.handle_session(session, Input::Op(VoiceOp::Leave)); });
                assert_eq!(receipt.status_for(call), Some(LeaveStatus::ProcessedLocally));
                assert!(machine.call_scope().is_none() && !machine.microphone_authorized());
                assert!(machine.handle_call(call, Input::Engine(voice::EngineEvent::MediaBack)).is_empty());
                assert!(machine.grant_microphone(call).is_empty());
            } else {
                let next = machine.call_scope().unwrap();
                assert!(moved.unwrap().contains(&Action::Connect));
                assert_ne!(next, call);
                assert_eq!(next.target, call.target);
                assert!(machine.muted() && !machine.microphone_authorized());
            }
        }
    }

    #[test]
    fn w52_party_rejoin_current_room_can_move_during_media_loss() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, seen) = offline_friend_runner(session.epoch);
        let (mut machine, old) = w52_synthetic_voice_room(session);
        w52_room_permission(&mut runner);
        *runner.capture.current.lock().unwrap() = Some((old, Weak::new()));
        runner.visits.begin(&mut RoomMoveHistory::default(), session.account, 3, 4);
        assert!(runner.room_wire.begin(old));
        assert_eq!(runner.room_wire.joined(old, joined_room()), Some(None));
        runner.voice_chat = Some(77);
        machine.grant_microphone(old);
        machine.handle_session(session, Input::Notice(Notice::UserJoined { voice_chat: 77, user: 9 }));
        runner.publish(&mut machine);
        seen.lock().unwrap().clear();
        runner.deliver(&mut machine, old, Input::Engine(voice::EngineEvent::MediaLost));
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::Reconnecting);
        assert!(machine.muted() && !machine.microphone_authorized());
        seen.lock().unwrap().clear();

        let effects = runner.prepare_room_rejoin(&mut machine, old, 3, 4).unwrap();
        assert_eq!(effects, [Action::Transmit(false), Action::StopEngine, Action::Connect]);
        let next = machine.call_scope().unwrap();
        assert_ne!(next, old);
        assert_eq!(next.target, old.target);
        runner.actions(effects.into_iter().filter(|a| !matches!(a, Action::Connect)).collect(), &machine);
        runner.publish(&mut machine);
        assert!(matches!(seen.lock().unwrap().as_slice(), [
            Event::VoiceScope(None), Event::Voice(VoiceEvent::State(state)), Event::VoiceScope(Some(scope)),
        ] if *scope == next && state.call.as_ref().is_some_and(|c|
            c.phase == CallPhase::Connecting && c.muted && c.people.is_empty())));
        assert!(!machine.microphone_authorized());
        assert!(runner.retired.known.contains(&77));

        w52_room_await_join(&mut machine, next);
        assert!(runner.room_wire.begin(next));
        runner.room_join_settled(&mut machine, old, joined_room(), None);
        runner.deliver(&mut machine, old, Input::Reply(Reply::Reported(Ok(()))));
        runner.deliver(&mut machine, old, Input::Engine(voice::EngineEvent::MediaBack));
        runner.notice(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: 77 }));
        assert!(runner.prepare_room_rejoin(&mut machine, old, 3, 4).is_none());
        assert!(machine.handle_call(old, Input::Op(VoiceOp::SetMuted(false))).is_empty());
        assert!(machine.expects_chat_receipt(next, true));
        assert_eq!(runner.voice_chat, None);
        assert!(rx.try_recv().is_err(), "old receipt cannot schedule Report");

        runner.room_join_settled(&mut machine, next, RoomJoinResult::Joined(std::num::NonZeroU64::new(78).unwrap()), None);
        assert_eq!(runner.voice_chat, Some(78));
        assert_eq!(machine.state().call.unwrap().phase, CallPhase::Connecting);
        assert!(matches!(rx.try_recv(), Ok(Msg::ForCall(call, Input::Reply(Reply::Reported(Err(_))))) if call == next));
        // Synthetic confirmed current Report, no runner effects are executed.
        machine.handle_call(next, Input::Reply(Reply::Reported(Ok(()))));
        assert!(machine.state().call.is_some_and(|c| c.phase == CallPhase::InCall && c.muted));
        assert!(!machine.microphone_authorized());
        assert!(runner.prepare_room_rejoin(&mut machine, next, 3, 4).is_none(), "the one pinned move was already used");
    }

    #[test]
    fn w52_party_rejoin_old_lease_cannot_adopt_join_success_after_room_rebuild() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, seen) = offline_friend_runner(session.epoch);
        let groups = w52_room_permission(&mut runner);
        let old_lease = runner.room_lease.unwrap().2;
        let mut machine = Machine::new(session.account, VoiceSettings::default());
        machine.bind_session(session);
        let join = || Input::Op(VoiceOp::JoinRoom { group: 3, room: 4 });
        machine.handle_session(session, join());
        let old = machine.call_scope().unwrap();
        w52_room_await_join(&mut machine, old);
        assert!(runner.room_wire.begin(old));
        groups.test_replace_voice_room(3, 5);
        groups.test_replace_voice_room(3, 4);
        let new_lease = groups.voice_room_lease(3, 4).unwrap();
        assert_ne!(new_lease, old_lease);

        // The ingress watcher has not delivered its wake yet. The real
        // receipt reducer must not allow the same-ID replacement membership.
        runner.deliver(&mut machine, old, Input::Reply(Reply::Joined(Ok(77))));
        assert!(machine.call_scope().is_none());
        assert!(machine.muted() && !machine.microphone_authorized());
        assert_eq!(runner.voice_chat, None);
        assert!(runner.retired.known.contains(&77));
        assert!(rx.try_recv().is_err());
        assert!(matches!(seen.lock().unwrap().as_slice(), [
            Event::Voice(VoiceEvent::Ended(CallEnd::Failed(_))),
        ]));
        assert!(runner.room_wire.blocks(session, 3, 4));
        assert_eq!(runner.room_wire.joined(old, joined_room()), Some(Some(old)));
        // The actual confirmed old Leave releases only that exact wire entry.
        runner.room_wire.left(old, true);
        assert!(!runner.room_wire.blocks(session, 3, 4));

        machine.handle_session(session, join());
        let next = machine.call_scope().unwrap();
        runner.room_lease = Some((3, 4, new_lease));
        w52_room_await_join(&mut machine, next);
        assert!(runner.room_wire.begin(next));
        runner.room_join_settled(&mut machine, old, joined_room(), None);
        runner.room_wire.left(old, true);
        assert!(machine.expects_chat_receipt(next, true));
        assert!(runner.room_wire.blocks(session, 3, 4));
        assert!(rx.try_recv().is_err());
        assert!(machine.state().call.is_some_and(|c| c.phase == CallPhase::Connecting && c.muted));
    }

    #[test]
    fn w52_party_rejoin_revoked_membership_rejects_old_move_and_media_back() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, _seen) = offline_friend_runner(session.epoch);
        let (mut machine, call) = w52_synthetic_voice_room(session);
        let groups = w52_room_permission(&mut runner);
        runner.visits.begin(&mut RoomMoveHistory::default(), session.account, 3, 4);
        assert!(runner.room_wire.begin(call));
        assert_eq!(runner.room_wire.joined(call, joined_room()), Some(None));
        runner.voice_chat = Some(77);
        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::MediaLost));
        groups.test_replace_voice_room(3, 5);
        groups.test_replace_voice_room(3, 4);
        assert!(runner.prepare_room_rejoin(&mut machine, call, 3, 4).is_none());
        assert_eq!(machine.call_scope(), Some(call), "the synthetic watcher wake is still held");
        runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::MediaBack));
        assert!(machine.call_scope().is_none());
        assert!(machine.muted() && !machine.microphone_authorized());
        assert!(rx.try_recv().is_err());
        assert!(runner.room_wire.blocks(session, 3, 4), "unconfirmed wire teardown still holds");
    }

    #[test]
    fn w52_party_rejoin_peer_withdrawal_promotes_the_resolved_chat_to_retired() {
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, _seen) = offline_friend_runner(session.epoch);
        let mut machine = Machine::new(session.account, VoiceSettings::default());
        machine.bind_session(session);
        machine.handle_session(session, Input::Op(VoiceOp::CallFriend(9)));
        let call = machine.call_scope().unwrap();
        machine.handle_call(call, Input::Reply(Reply::Offer(Ok("synthetic".into()))));
        machine.handle_call(call, Input::Engine(voice::EngineEvent::Connected));
        machine.handle_call(call, Input::Notice(Notice::SessionConnected(Session {
            ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4,
        })));
        assert!(runner.friend_wire.begin(call, FriendOpen::Request));
        runner.notice(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: 77 }));
        assert!(!runner.retired.known.contains(&77), "notice is still unbound");
        runner.friend_opened(&mut machine, call, FriendOpen::Request, FriendResult::Opened(77));
        assert!(machine.call_scope().is_none());
        assert!(machine.muted() && !machine.microphone_authorized());
        assert!(rx.try_recv().is_err(), "remote withdrawal must not send a peer-wide End");
        assert!(!runner.friend_wire.blocks(session, 9));
        for id in 1000..1000 + MAX_SUPERSEDED as u64 + 1 {
            assert!(runner.terminal_chat_notice(id, machine.call_scope()).is_none());
        }
        assert!(runner.retired.known.contains(&77));
        assert!(!eligible_invite(session.account, false, &runner.pending, &runner.retired, 9, 77));
        assert!(eligible_invite(session.account, false, &runner.pending, &runner.retired, 9, 78));
    }

    #[test]
    fn w51_same_room_rejoin_retires_old_ui_scope_before_new_state() {
        // Pure reducer and passive sink: discard actions, never start a link,
        // engine, capture, ringtone, or real service operation.
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let (mut runner, mut rx, seen) = offline_friend_runner(session.epoch);
        let mut machine = Machine::new(session.account, VoiceSettings::default());
        machine.bind_session(session);
        machine.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 3, room: 4 }));
        let first = machine.call_scope().unwrap();
        machine.handle_call(first, Input::Reply(Reply::Offer(Ok("synthetic".into()))));
        machine.handle_call(first, Input::Engine(voice::EngineEvent::Connected));
        machine.handle_call(first, Input::Notice(Notice::SessionConnected(Session {
            ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4,
        })));
        machine.handle_call(first, Input::Reply(Reply::Joined(Ok(77))));
        machine.handle_call(first, Input::Reply(Reply::Reported(Ok(()))));
        runner.publish(&mut machine);
        {
            let mut events = seen.lock().unwrap();
            assert!(matches!(events.as_slice(), [
                Event::Voice(VoiceEvent::State(state)), Event::VoiceScope(Some(scope))
            ] if state.call.as_ref().is_some_and(|c| c.phase == CallPhase::InCall) && *scope == first));
            events.clear();
        }

        machine.handle_session(session, Input::Notice(Notice::Rejoin { group: 3, room: 4 }));
        let next = machine.call_scope().unwrap();
        assert_ne!(first, next);
        assert_eq!(first.target, next.target);
        assert!(machine.muted() && !machine.microphone_authorized());
        runner.publish(&mut machine);
        {
            let mut events = seen.lock().unwrap();
            assert!(matches!(events.as_slice(), [
                Event::VoiceScope(None), Event::Voice(VoiceEvent::State(state)),
                Event::VoiceScope(Some(scope))
            ] if state.call.as_ref().is_some_and(|c| c.target == next.target
                && c.phase == CallPhase::Connecting && c.muted) && *scope == next));
            events.clear();
        }
        runner.publish(&mut machine);
        assert!(seen.lock().unwrap().is_empty(), "steady state has no extra revocation");
        assert!(machine.handle_call(first, Input::Reply(Reply::Reported(Ok(())))).is_empty());

        machine.handle_session(session, Input::Op(VoiceOp::Leave));
        runner.publish(&mut machine);
        assert!(matches!(seen.lock().unwrap().as_slice(), [
            Event::VoiceScope(None), Event::Voice(VoiceEvent::State(state))
        ] if state.call.is_none()));
        assert!(rx.try_recv().is_err(), "publication has no outbound work");
    }

    #[test]
    fn w37_remote_end_before_friend_open_does_not_replay_accept_or_block_redial() {
        for accept_first in [true, false] {
            let (peer, chat) = (10, 45);
            let mut machine = Machine::new(1, VoiceSettings::default());
            let session = friend_call(1, peer, 0).session;
            machine.bind_session(session);
            let (mut runner, mut rx, events) = offline_friend_runner(session.epoch);
            assert_eq!(machine.handle_session(session, Input::Op(VoiceOp::CallFriend(peer))), [Action::Connect]);
            let old = machine.call_scope().unwrap();
            assert_eq!(machine.handle_call(old, Input::Reply(Reply::Offer(Ok("synthetic".into())))),
                [Action::StartEngine { answer: "synthetic".into() }]);
            assert!(machine.handle_call(old, Input::Engine(voice::EngineEvent::Connected)).is_empty());
            let ready = Session { ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4 };
            assert!(machine.handle_call(old, Input::Notice(Notice::SessionConnected(ready)))
                .contains(&Action::RequestCall(peer)));
            assert!(runner.friend_wire.begin(old, FriendOpen::Request));
            let accepted = || Wire::Call(Notice::CallResponse { voice_chat: chat, from: peer, accepted: true });
            if accept_first { runner.notice(&mut machine, session, accepted()); }
            runner.notice(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: chat }));
            if !accept_first { runner.notice(&mut machine, session, accepted()); }
            assert_eq!(machine.call_scope(), Some(old), "the request has not identified its chat yet");
            assert!(runner.friend_wire.blocks(session, peer), "wait for the exact Request receipt");
            runner.friend_opened(&mut machine, old, FriendOpen::Request, FriendResult::Opened(chat));
            assert!(machine.call_scope().is_none());
            assert!(runner.voice_chat.is_none());
            assert!(!runner.friend_wire.blocks(session, peer));
            assert!(rx.try_recv().is_err(), "no report or peer-wide End for the retired chat");
            assert_eq!(events.lock().unwrap().iter().filter(|event|
                matches!(event, Event::Voice(VoiceEvent::Ended(CallEnd::Finished)))).count(), 1);

            assert_eq!(machine.handle_session(session, Input::Op(VoiceOp::CallFriend(peer))), [Action::Connect]);
            let redial = machine.call_scope().unwrap();
            assert_ne!(redial, old);
            assert!(runner.friend_wire.begin(redial, FriendOpen::Request));
            runner.friend_opened(&mut machine, old, FriendOpen::Request, FriendResult::Opened(chat));
            runner.deliver(&mut machine, old, Input::Engine(voice::EngineEvent::MediaBack));
            runner.notice(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: chat }));
            assert_eq!(machine.call_scope(), Some(redial));
            assert!(runner.friend_wire.blocks(session, peer), "old callbacks cannot release the new dial");
            assert_eq!(runner.friend_wire.opened(redial, FriendResult::Opened(chat + 1)),
                Some(FriendOpenDisposition::Forward), "unrelated chat is not mistaken for the ended chat");
            assert!(rx.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn m30zb_post_call_stop_engine_blocks_idle_until_audio_drop_finishes() {
        use super::*;
        use tokio::sync::{oneshot, watch};

        // No transport, files, microphone or PipeWire. Only the live-CM boolean at the
        // publication boundary is supplied; all ownership, inventory and UI gates are real.
        fn fixture(session: VoiceSessionScope, owners: &watch::Sender<usize>)
            -> (Runner, Machine, mpsc::UnboundedReceiver<Msg>, crate::State)
        {
            let (mut runner, rx, _) = offline_friend_runner(session.epoch);
            runner.audio_owners = owners.clone();
            let mut machine = Machine::new(session.account, VoiceSettings::default());
            machine.bind_session(session);
            let id = "synthetic-input".to_string();
            machine.settings.input = Some(id.clone());
            machine.settings.readback.session = Some(session);
            machine.settings.readback.inventory_revision = Some(7);
            runner.edits.inventory = Some((vec![AudioDevice { id, name: "fixture".into() }], vec![]));
            runner.edits.inventory_query = 7;
            let mut view = crate::State::default();
            view.phase = crate::state::Phase::LoggedIn;
            view.link = crate::Link::Online;
            view.account = "synthetic".into();
            view.steam_id = session.account;
            view.launch_epoch = session.epoch;
            view.voice_session_scope = Some(session);
            view.voice_settings = machine.settings.clone();
            view.voice_devices = runner.edits.inventory.clone();
            local_monitor::bind(session);
            (runner, machine, rx, view)
        }
        fn visible(view: &crate::State) -> bool {
            local_monitor::visible_scope(view, 1, local_monitor::AccessView::Friends(None)).is_some()
        }
        struct Gate {
            entered: Option<oneshot::Sender<()>>,
            release: std::sync::mpsc::Receiver<()>,
        }
        impl Drop for Gate {
            fn drop(&mut self) {
                let _ = self.entered.take().unwrap().send(());
                let _ = self.release.recv(); // dropping the test sender also unlocks on panic
            }
        }
        async fn retire(runner: &mut Runner) -> std::sync::mpsc::Sender<()> {
            let (started, entered) = oneshot::channel();
            let (release, gate) = std::sync::mpsc::channel();
            let media = TrackedAudio::open(&runner.audio_owners, || Gate {
                entered: Some(started), release: gate,
            });
            // Move the only owner to the blocking destructor. No shared access to the receiver is needed.
            runner.stop_engine_with(|_| Some(media));
            tokio::time::timeout(Duration::from_secs(3), entered).await.unwrap().unwrap();
            release
        }
        let fresh = || VoiceSessionScope {
            account: 42, epoch: NEXT_SESSION_EPOCH.fetch_add(1, Ordering::AcqRel) + 1,
        };
        let owners = watch::channel(0).0;
        let a = fresh();
        let (mut runner, mut machine, rx, view) = fixture(a, &owners);
        runner.publish_monitor(&machine, a, true);
        assert!(visible(&view), "known live inventory initially admits a fresh gesture");
        let release = retire(&mut runner).await;
        runner.stop_engine(); // repeated stop must not clear in-flight ownership
        runner.publish_monitor(&machine, a, true);
        assert!(!visible(&view), "no idle while the detached audio destructor is blocked");
        let mut physical = owners.subscribe();
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), physical.changed()).await.unwrap().unwrap();
        assert_eq!(*physical.borrow(), 0);
        runner.publish_monitor(&machine, a, true);
        assert!(!visible(&view), "owning actor has not collected its join wake yet");
        tokio::time::timeout(Duration::from_secs(3), runner.retiring_engines.join_next())
            .await.unwrap().unwrap().unwrap();
        runner.publish_monitor(&machine, a, true);
        assert!(visible(&view), "join wake admits only the current idle session");
        runner.publish(&mut machine); // actual offline transport cannot pretend to be live
        assert!(!visible(&view));

        // Hold two old workers. Detach + a replacement Runner cannot inherit a
        // positive witness; Shutdown must wait even after one handle is reaped.
        let first = retire(&mut runner).await;
        let last = retire(&mut runner).await;
        let (detached_tx, detached_rx) = oneshot::channel();
        let detached = Mutex::new(Some(detached_tx));
        runner.sink = Arc::new(move |e| {
            if matches!(e, Event::VoiceSessionScope(None))
                && let Some(tx) = detached.lock().unwrap().take() { let _ = tx.send(()); }
        });
        let shutdown = runner.tx.clone();
        let actor = tokio::spawn(run_actor(rx, machine, runner));
        assert!(shutdown.send(Msg::Shutdown).is_ok());
        tokio::time::timeout(Duration::from_secs(3), detached_rx).await.unwrap().unwrap();
        assert!(!actor.is_finished(), "actual Shutdown is held after detaching");
        let b = VoiceSessionScope { account: 43, ..fresh() };
        let (next, machine, _rx, next_view) = fixture(b, &owners);
        let mut wake = owners.subscribe();
        next.publish_monitor(&machine, b, true);
        assert!(!visible(&view) && !visible(&next_view));
        first.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), wake.changed()).await.unwrap().unwrap();
        assert_eq!(*wake.borrow_and_update(), 1);
        next.publish_monitor(&machine, b, true);
        assert!(!actor.is_finished() && !visible(&next_view));
        last.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(3), wake.changed()).await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(3), actor).await.unwrap().unwrap();
        assert_eq!(*wake.borrow_and_update(), 0);
        next.publish_monitor(&machine, b, true);
        assert!(visible(&next_view) && !visible(&view), "only the current epoch can be presented");
        local_monitor::disconnect(b);
    }

    #[test]
    fn w52_local_monitor_deferred_ring_expires_and_never_replays_retired_invite() {
        use super::*;
        let session = VoiceSessionScope { account: 1, epoch: 2 };
        let mut machine = Machine::new(1, VoiceSettings::default());
        machine.bind_session(session);
        let now = tokio::time::Instant::now();
        machine.handle_session(session, Input::Notice(Notice::CallRequested { voice_chat: 46, from: 10 }));
        let original = machine.invitation(10).unwrap();
        let pending = PendingMonitorRing { session, outgoing: None,
            incoming: vec![original], expires: now + RING_TIMEOUT };
        assert!(pending.current(&machine, now));
        assert!(!pending.current(&machine, now + RING_TIMEOUT));
        // Ringtone expiry is not invitation retirement. Even with no ring
        // or call engine, the real reducer must keep local monitoring blocked.
        assert!(!local_monitor::voice_idle(&machine.state(), machine.call_scope()));
        machine.handle_session(session, Input::Op(VoiceOp::Decline(original)));
        assert!(local_monitor::voice_idle(&machine.state(), machine.call_scope()));
        assert!(!machine.microphone_authorized());
        // Same peer on a new invitation never inherits the deferred ringtone.
        machine.handle_session(session, Input::Notice(Notice::Ended { voice_chat: 46 }));
        machine.handle_session(session, Input::Notice(Notice::CallRequested { voice_chat: 47, from: 10 }));
        assert!(machine.invitation(10).is_some());
        assert!(!pending.current(&machine, now));
        assert!(!local_monitor::voice_idle(&machine.state(), machine.call_scope()));
        assert!(!machine.microphone_authorized());
        let fresh = machine.invitation(10).unwrap();
        machine.handle_session(session, Input::Op(VoiceOp::Accept(fresh)));
        let call = machine.call_scope().unwrap();
        let engine = PendingMonitorEngine {call,answer:"synthetic only".into(),expires:now+SETUP_TIMEOUT};
        assert!(engine.owns(&machine));
        machine.handle_session(session, Input::Op(VoiceOp::Leave));
        assert!(!engine.owns(&machine));
        assert!(!machine.microphone_authorized());
        machine.bind_session(VoiceSessionScope { account: 1, epoch: 3 });
        assert!(!pending.current(&machine, now));
    }

    #[test]
    fn w52_monitor_handoff_ring_engine_require_release_and_use_current_output_without_retargeting() {
        use super::*;
        let session=VoiceSessionScope{account:1,epoch:2};
        let mut machine=Machine::new(1,VoiceSettings::default());
        machine.bind_session(session);
        let now=tokio::time::Instant::now();
        machine.handle_session(session,Input::Notice(Notice::CallRequested{voice_chat:46,from:10}));
        let ticket=machine.invitation(10).unwrap();
        let ring=PendingMonitorRing{session,outgoing:None,incoming:vec![ticket],expires:now+RING_TIMEOUT};
        machine.settings.output=Some("fixture-old-output".into());
        assert_eq!(ring.output_if_released(&machine,now,false),None);
        machine.settings.output=Some("fixture-new-output".into());
        assert_eq!(ring.output_if_released(&machine,now,false),None);
        assert_eq!(ring.output_if_released(&machine,now,true),Some(Some("fixture-new-output".into())));
        machine.settings.output=None;
        assert_eq!(ring.output_if_released(&machine,now,true),Some(None));
        assert_eq!(ring.output_if_released(&machine,now+RING_TIMEOUT,true),None);
        machine.handle_session(session,Input::Op(VoiceOp::Accept(ticket)));
        let call=machine.call_scope().unwrap();
        let pending=PendingMonitorEngine{call,answer:"fixture-only".into(),expires:now+SETUP_TIMEOUT};
        assert_eq!(pending.step(&machine,now,true,false),MonitorEngineStep::Waiting);
        assert_eq!(pending.step(&machine,now,false,true),MonitorEngineStep::Retired);
        machine.settings.output=Some("fixture-current-engine-output".into());
        assert_eq!(pending.step(&machine,now,true,true),MonitorEngineStep::Start);
        let config=monitor_engine_config(&machine);
        assert_eq!(config.output.as_deref(),Some("fixture-current-engine-output"));
        assert!(config.muted);
        assert!(!machine.microphone_authorized());
        assert_eq!(pending.step(&machine,now+SETUP_TIMEOUT,true,true),MonitorEngineStep::Expired);
        machine.handle_session(session,Input::Op(VoiceOp::Leave));
        machine.handle_session(session,Input::Notice(Notice::CallRequested{voice_chat:47,from:10}));
        assert_eq!(ring.output_if_released(&machine,now,true),None);
        assert_eq!(pending.step(&machine,now,true,true),MonitorEngineStep::Retired);
        let fresh=machine.invitation(10).unwrap();
        machine.handle_session(session,Input::Op(VoiceOp::Accept(fresh)));
        let new_call=machine.call_scope().unwrap();
        assert_ne!(new_call,call);
        assert!(!Runner::engine_origin_matches(Some(new_call),Some((new_call,2)),call,1));
        assert!(!Runner::engine_origin_matches(Some(new_call),Some((new_call,2)),new_call,1));
        assert!(Runner::engine_origin_matches(Some(new_call),Some((new_call,2)),new_call,2));
        assert_eq!(pending.step(&machine,now,true,true),MonitorEngineStep::Retired);
        assert!(!machine.microphone_authorized());
    }
    #[test]
    fn w37_remote_end_during_incoming_answer_does_not_send_peer_wide_end() {
        let (peer, chat) = (10, 46);
        let session = friend_call(1, peer, 0).session;
        let mut machine = Machine::new(1, VoiceSettings::default());
        machine.bind_session(session);
        machine.handle_session(session, Input::Notice(Notice::CallRequested { voice_chat: chat, from: peer }));
        let ticket = machine.invitation(peer).unwrap();
        machine.handle_session(session, Input::Op(VoiceOp::Accept(ticket)));
        let old = machine.call_scope().unwrap();
        let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
        assert!(runner.friend_wire.begin(old, FriendOpen::Answer(chat)));
        runner.notice(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: chat }));
        assert!(machine.call_scope().is_none());
        assert!(runner.friend_wire.blocks(session, peer), "the id-specific Answer is still pending");
        runner.friend_opened(&mut machine, old, FriendOpen::Answer(chat), FriendResult::Opened(chat));
        assert!(machine.call_scope().is_none());
        assert!(!runner.friend_wire.blocks(session, peer));
        assert!(rx.try_recv().is_err(), "a matching normal Ended makes a follow-up End unnecessary");
    }

    #[test]
    fn w44_self_departure_of_old_answer_cannot_hang_up_the_replacement_invite() {
        for leave_locally_first in [false, true] {
            let (peer, chat) = (10, 46);
            let session = friend_call(1, peer, 0).session;
            let mut machine = Machine::new(1, VoiceSettings::default());
            machine.bind_session(session);
            let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
            machine.handle_session(session, Input::Notice(Notice::CallRequested { voice_chat: chat, from: peer }));
            let old_ticket = machine.invitation(peer).unwrap();
            machine.handle_session(session, Input::Op(VoiceOp::Accept(old_ticket)));
            let old = machine.call_scope().unwrap();
            runner.voice_chat = Some(chat);
            assert!(runner.friend_wire.begin(old, FriendOpen::Answer(chat)));

            // Another participant leaving is not local departure evidence.
            runner.notice(&mut machine, session, Wire::Call(Notice::UserLeft { voice_chat: chat, user: peer }));
            assert_eq!(machine.call_scope(), Some(old));
            if leave_locally_first {
                runner.op(&mut machine, session, VoiceOp::Leave);
            }
            runner.notice(&mut machine, session, Wire::Call(Notice::UserLeft { voice_chat: chat, user: session.account }));
            assert!(machine.call_scope().is_none());
            assert!(runner.friend_wire.blocks(session, peer), "hold the original answer fence until its receipt");
            for id in 100..100 + MAX_SUPERSEDED as u64 + 1 {
                runner.notice(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: id }));
            }

            // Seed the already-authenticated replacement invite without an
            // actual ringtone or transport; subsequent actor transitions are real.
            machine.handle_session(session, Input::Notice(Notice::CallRequested { voice_chat: chat + 1, from: peer }));
            let new_ticket = machine.invitation(peer).unwrap();
            runner.pending.insert(peer, PendingInvite::new(new_ticket, tokio::time::Instant::now()));
            runner.friend_opened(&mut machine, old, FriendOpen::Answer(chat), FriendResult::Opened(chat));
            runner.deliver(&mut machine, old, Input::RingTimeout);
            runner.notice(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: chat }));
            assert!(!runner.current_invite(&machine, session, old_ticket));
            assert!(runner.current_invite(&machine, session, new_ticket));
            assert!(!runner.friend_wire.blocks(session, peer));
            assert!(rx.try_recv().is_err(), "never dispatch a peer-wide End for this old Answer");

            runner.op(&mut machine, session, VoiceOp::Accept(new_ticket));
            let fresh = machine.call_scope().unwrap();
            assert_ne!(fresh, old);
            assert!(machine.muted() && !machine.microphone_authorized());
            assert!(matches!(rx.try_recv(), Ok(Msg::FriendOpened(scope, FriendOpen::Answer(id), FriendResult::NotSent))
                if scope == fresh && id == chat + 1));
        }
    }

    #[test]
    fn w53_unrelated_departure_keeps_the_original_answer_cleanup_fence() {
        let (peer, chat) = (10, 46);
        let session = friend_call(1, peer, 0).session;
        let stale = VoiceSessionScope { epoch: session.epoch + 1, ..session };
        let mut machine = Machine::new(session.account, VoiceSettings::default());
        machine.bind_session(session);
        let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
        machine.handle_session(session, Input::Notice(Notice::CallRequested { voice_chat: chat, from: peer }));
        let ticket = machine.invitation(peer).unwrap();
        runner.pending.insert(peer, PendingInvite::new(ticket, tokio::time::Instant::now()));
        // Use the actual pickup path. Hold the offline receipt while the
        // authenticated actor receives other notices; no service is contacted.
        runner.op(&mut machine, session, VoiceOp::Accept(ticket));
        let call = machine.call_scope().unwrap();
        assert!(matches!(rx.try_recv(), Ok(Msg::FriendOpened(origin, FriendOpen::Answer(id), FriendResult::NotSent))
            if origin == call && id == chat));
        runner.notice(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: chat + 1 }));
        assert_eq!(machine.call_scope(), Some(call));
        runner.op(&mut machine, session, VoiceOp::Leave);
        for (origin, id, who) in [(session, chat, peer), (session, chat + 1, session.account),
            (stale, chat, session.account), (session, 0, session.account)] {
            runner.notice(&mut machine, origin, Wire::Call(Notice::UserLeft { voice_chat: id, user: who }));
        }
        assert!(runner.friend_wire.blocks(session, peer));
        runner.friend_opened(&mut machine, call, FriendOpen::Answer(chat), FriendResult::Opened(chat));
        assert!(matches!(rx.try_recv(), Ok(Msg::FriendEnded(origin, false)) if origin == call),
            "without matching remote departure the original cleanup is still required");
        runner.friend_opened(&mut machine, call, FriendOpen::Answer(chat), FriendResult::Opened(chat));
        assert!(rx.try_recv().is_err(), "a duplicate receipt cannot send cleanup twice");
        assert!(runner.friend_wire.blocks(session, peer), "wait for the original End receipt");
        assert!(machine.call_scope().is_none() && !machine.microphone_authorized());
    }

    #[test]
    fn w44_self_departure_before_outgoing_request_receipt_never_replays_early_accept() {
        let (peer, chat) = (10, 47);
        let session = friend_call(1, peer, 0).session;
        let mut machine = Machine::new(1, VoiceSettings::default());
        machine.bind_session(session);
        let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
        machine.handle_session(session, Input::Op(VoiceOp::CallFriend(peer)));
        let old = machine.call_scope().unwrap();
        machine.handle_call(old, Input::Reply(Reply::Offer(Ok("synthetic".into()))));
        machine.handle_call(old, Input::Engine(voice::EngineEvent::Connected));
        let ready = Session { ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4 };
        assert!(machine.handle_call(old, Input::Notice(Notice::SessionConnected(ready)))
            .contains(&Action::RequestCall(peer)));
        assert!(runner.friend_wire.begin(old, FriendOpen::Request));
        runner.notice(&mut machine, session, Wire::Call(Notice::CallResponse { voice_chat: chat, from: peer, accepted: true }));
        runner.notice(&mut machine, session, Wire::Call(Notice::UserLeft { voice_chat: chat, user: session.account }));
        assert_eq!(machine.call_scope(), Some(old), "the Request has not identified this chat yet");
        runner.friend_opened(&mut machine, old, FriendOpen::Request, FriendResult::Opened(chat));
        assert!(machine.call_scope().is_none());
        assert!(machine.muted() && !machine.microphone_authorized());
        assert!(!runner.friend_wire.blocks(session, peer));
        assert!(rx.try_recv().is_err(), "no report and no peer-wide End");
    }

    fn room_call(generation: u64) -> VoiceCallScope {
        VoiceCallScope {
            session: VoiceSessionScope { account: 1, epoch: 2 },
            generation,
            target: CallTarget::Room { group: 3, room: 4 },
        }
    }

    fn joined_room() -> RoomJoinResult {
        RoomJoinResult::Joined(std::num::NonZeroU64::new(77).unwrap())
    }

    #[test]
    fn w21_room_wire_held_join_and_held_leave_block_same_room_without_queueing() {
        let mut mock = RoomServiceMock::default();
        let (a, b) = (room_call(1), room_call(3));
        assert!(mock.explicit_join(a, true));
        mock.local_stop(a);
        mock.local_stop(a);
        assert!(!mock.explicit_join(b, true), "Join1 has not settled");
        assert_eq!(mock.sent, [RoomRpc::Join(a)]);
        mock.release_join(a, joined_room());
        mock.release_join(a, joined_room());
        mock.local_stop(a);
        assert!(!mock.explicit_join(b, true), "Leave1 has not settled");
        assert_eq!(mock.sent, [RoomRpc::Join(a), RoomRpc::Leave(a)]);
        mock.release_leave(a, true);
        assert_eq!(mock.sent, [RoomRpc::Join(a), RoomRpc::Leave(a)], "no auto rejoin");
        assert!(!mock.explicit_join(b, false), "expired/revoked lease");
        assert!(mock.explicit_join(b, true));
        mock.release_leave(a, true);
        assert!(mock.wire.blocks(b.session, 3, 4), "duplicate old receipt cannot clear Join2");
        assert_eq!(mock.sent, [RoomRpc::Join(a), RoomRpc::Leave(a), RoomRpc::Join(b)]);
    }

    #[test]
    fn w21_room_wire_not_sent_or_permission_rejected_never_sends_leave() {
        let (a, b) = (room_call(1), room_call(3));
        let mut wire = RoomWire::default();
        assert!(wire.begin(a));
        assert_eq!(wire.retire(a), None);
        assert_eq!(wire.joined(a, RoomJoinResult::NotSent), Some(None));
        assert!(!wire.blocks(a.session, 3, 4));
        assert_eq!(wire.retire(a), None);
        let mut mock = RoomServiceMock::default();
        assert!(mock.explicit_join(a, true));
        mock.local_stop(a);
        let denied = classify_room_join(Err(net::Error::EResult(net::eresult::ACCESS_DENIED, String::new())));
        assert_eq!(denied, RoomJoinResult::Rejected);
        mock.release_join(a, denied);
        assert!(mock.explicit_join(b, true));
        assert_eq!(mock.sent, [RoomRpc::Join(a), RoomRpc::Join(b)]);
    }

    #[test]
    fn w21_room_wire_lost_join_receipt_is_not_absence_or_authority_to_leave() {
        let mut mock = RoomServiceMock::default();
        let (a, b) = (room_call(1), room_call(3));
        assert!(mock.explicit_join(a, true));
        mock.local_stop(a);
        let unconfirmed = classify_room_join(Err(net::Error::Timeout));
        assert_eq!(unconfirmed, RoomJoinResult::Unknown);
        assert_eq!(classify_room_join(Ok(CChatRoomJoinVoiceChatResponse::default())), RoomJoinResult::Unknown);
        mock.release_join(a, unconfirmed);
        mock.release_join(a, joined_room()); // no second terminal may change the result
        assert!(!mock.explicit_join(b, true));
        assert_eq!(mock.sent, [RoomRpc::Join(a)]);
    }

    #[test]
    fn w21_room_wire_unconfirmed_leave_and_old_epoch_cannot_impact_another_room() {
        let mut mock = RoomServiceMock::default();
        let (a, b) = (room_call(1), room_call(3));
        let other = VoiceCallScope { target: CallTarget::Room { group: 3, room: 5 }, ..b };
        let next_session = VoiceSessionScope { account: 9, epoch: 3 };
        let next = VoiceCallScope { session: next_session, ..b };
        assert!(mock.explicit_join(a, true));
        mock.release_join(a, joined_room());
        mock.local_stop(a); // membership revoked or explicit Leave: same exact retirement
        assert!(mock.explicit_join(other, true));
        mock.release_leave(a, false);
        mock.release_leave(a, true); // not a second authority after an unknown outcome
        assert!(!mock.explicit_join(b, true));
        assert!(mock.wire.blocks(other.session, 3, 5));
        mock.wire = RoomWire::default(); // same as runner detach, before new account admission
        assert!(mock.explicit_join(next, true));
        mock.release_join(a, joined_room());
        mock.release_leave(a, true);
        assert!(mock.wire.blocks(next.session, 3, 4));
        assert_eq!(mock.sent, [RoomRpc::Join(a), RoomRpc::Leave(a), RoomRpc::Join(other), RoomRpc::Join(next)]);
    }

    #[test]
    fn w21_room_wire_end_notice_does_not_prove_absence_or_authorize_cleanup() {
        let (a, b) = (room_call(1), room_call(2));
        let mut mock = RoomServiceMock::default();
        assert!(mock.explicit_join(a, true));
        mock.release_join(a, joined_room());
        mock.wire.remote_end(a);
        mock.local_stop(a);
        assert!(!mock.explicit_join(b, true));
        assert_eq!(mock.sent, [RoomRpc::Join(a)]);
    }

    #[test]
    fn w21_room_wire_pinned_move_preserves_original_membership_until_replacement_result() {
        let (a, b) = (room_call(1), room_call(2));
        let mut wire = RoomWire::default();
        assert!(wire.begin(a));
        assert!(!wire.can_move(a));
        assert_eq!(wire.joined(a, joined_room()), Some(None));
        assert!(wire.can_move(a));
        wire.move_to(a, b);
        assert!(!wire.can_move(b));
        assert_eq!(wire.retire(a), None, "old generation cannot retire successor");
        assert_eq!(wire.retire(b), Some(a), "no new Join was sent: leave known original only");
        assert_eq!(wire.retire(b), None);
        wire.left(a, true);
        assert!(!wire.blocks(a.session, 3, 4));

        assert!(wire.begin(a));
        assert_eq!(wire.joined(a, joined_room()), Some(None));
        wire.move_to(a, b);
        assert!(wire.begin(b));
        assert_eq!(wire.retire(b), None);
        assert_eq!(wire.joined(b, joined_room()), Some(Some(b)));
        wire.left(a, true);
        assert!(wire.blocks(b.session, 3, 4));
        wire.left(b, true);
        assert!(!wire.blocks(b.session, 3, 4));
    }

    #[test]
    fn w35_first_live_output_is_not_a_preference_or_ticket_and_cannot_regrant_input() {
        let scope = VoiceSessionScope { account: 7, epoch: 3 };
        let mut m = Machine::new(0, VoiceSettings::default());
        m.bind_session(scope);
        m.handle_session(scope, Input::Op(VoiceOp::JoinRoom { group: 10, room: 20 }));
        let call = m.call_scope().unwrap();
        let output = voice::audio::DeviceRoute { id: "synthetic-default".into(), serial: 8, instance: 4 };
        assert_eq!(Runner::observe_active_output(&mut m, call, &output), None, "not in a call yet");
        m.handle_call(call, Input::Reply(Reply::Offer(Ok("synthetic".into()))));
        m.handle_call(call, Input::Engine(voice::EngineEvent::Connected));
        m.handle_call(call, Input::Notice(Notice::SessionConnected(Session { ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4 })));
        m.handle_call(call, Input::Reply(Reply::Joined(Ok(77))));
        m.handle_call(call, Input::Reply(Reply::Reported(Ok(()))));
        assert_eq!(m.state().call.unwrap().phase, CallPhase::InCall);
        let ticket = VoiceSettingsTicket { session: scope, call: Some(call), request: 17,
            revision: m.settings.readback.revision };
        let pending = Some((ticket, Some("other-device".to_owned())));
        m.settings.readback.output_device.pending = pending.clone();
        m.handle_call(call, Input::Engine(voice::EngineEvent::NoSpeakers("earlier fault".into())));
        assert_eq!(Runner::observe_active_output(&mut m, call, &output), Some(true));
        assert_eq!(Runner::observe_active_output(&mut m, call, &output), Some(false));
        assert_eq!(m.settings.readback.output_device.verified_route, Some((call, output.id.clone())));
        assert!(m.settings.output.is_none());
        assert!(m.settings.readback.output_device.receipt.is_none());
        assert_eq!(m.settings.readback.output_device.pending, pending);
        assert_eq!(m.settings.readback.revision, ticket.revision);
        assert!(m.settings.readback.input_device.verified_route.is_none());
        assert!(m.state().call.unwrap().speaker_problem.is_none());
        assert!(!m.microphone_authorized());
        m.handle_call(call, Input::Engine(voice::EngineEvent::MediaLost));
        assert_eq!(Runner::observe_active_output(&mut m, call, &output), None);
        assert!(!m.microphone_authorized());
    }

    #[test]
    fn w52_output_hotswap_same_node_name_invalidates_label_identity_and_call_scope(){
        let session=VoiceSessionScope{account:7,epoch:3};
        let call=VoiceCallScope{session,generation:1,target:CallTarget::Friend(9)};
        let (mut runner,_,_)=offline_friend_runner(session.epoch);
        let old=voice::audio::DeviceRoute{id:"private".into(),serial:8,instance:4};
        assert!(runner.changed_output_label(Some((call,1,old.clone()))));
        assert!(!runner.changed_output_label(Some((call,1,old.clone()))));
        let recreated=voice::audio::DeviceRoute{serial:9,..old.clone()};
        assert!(runner.changed_output_label(Some((call,1,recreated.clone()))));
        assert!(runner.changed_output_label(Some((call,2,recreated.clone()))));
        assert!(runner.changed_output_label(None));
        assert!(!runner.changed_output_label(None));
        let new_call=VoiceCallScope{generation:2,..call};
        assert!(runner.changed_output_label(Some((new_call,2,recreated))));
    }

    #[test]
    fn w53_duplex_output_loss_retires_stale_echo_before_inventory_and_failure_receipt() {
        use model::voice::{VoiceDuplexReadback, VoiceDuplexScope};
        let session = VoiceSessionScope { account: 7, epoch: 3 };
        let (mut runner, _rx, seen) = offline_friend_runner(session.epoch);
        let (mut machine, call) = w52_synthetic_voice_room(session);
        let old_route = voice::audio::DeviceRoute { id: "fixture-old".into(), serial: 8, instance: 4 };
        let stale = VoiceDuplexReadback { scope: VoiceDuplexScope { call, capture: 9, stream: 10 },
            noise_selected: true, echo_selected: true, noise_applied: true, echo_applied: true,
            sampled_at: std::time::Instant::now(), sampled_wall: std::time::SystemTime::now() };
        machine.settings.readback.session = Some(session);
        machine.settings.output = Some(old_route.id.clone());
        machine.settings.readback.output_device.verified_route = Some((call, old_route.id.clone()));
        machine.settings.readback.duplex = Some(stale);
        machine.settings.readback.duplex_stream = stale.scope.stream;
        runner.output_label_route = Some((call, 1, old_route.clone()));
        runner.output_label_scope = Some((call, 1));
        // No real engine or live audio: disappearance of the former output
        // must retire the old sample before replace_inventory's first event.
        assert!(runner.refresh_output_route(&mut machine));
        let events = seen.lock().unwrap();
        let snapshots = events.iter().filter_map(|ev| match ev { Event::Voice(VoiceEvent::Settings(s)) => Some(s), _ => None })
            .collect::<Vec<_>>();
        assert!(!snapshots.is_empty());
        assert!(snapshots.iter().all(|s| s.readback.output_device.verified_route.is_none()
            && s.readback.duplex.is_none() && s.readback.duplex_stream != stale.scope.stream));
        drop(events);
        seen.lock().unwrap().clear();

        // Receipt failure is the real actor finish_device entry, not a
        // fabricated successful hardware read. Even with no route change it
        // cannot publish a stale echo sample from this offline engine.
        machine.settings.readback.duplex = Some(stale);
        machine.settings.readback.duplex_stream = stale.scope.stream;
        let wanted = Some("fixture-new".into());
        let ticket = VoiceSettingsTicket { session, call: Some(call), revision: machine.settings.readback.revision, request: 8 };
        runner.edits.devices.insert(SettingsField::Output, (ticket, VoiceSettingsChange::Output(wanted.clone())));
        machine.settings.readback.output_device.pending = Some((ticket, wanted.clone()));
        runner.finish_device(&mut machine, Some(call), ticket.request, false, &wanted, false, None);
        let events = seen.lock().unwrap();
        let snapshots = events.iter().filter_map(|ev| match ev { Event::Voice(VoiceEvent::Settings(s)) => Some(s), _ => None })
            .collect::<Vec<_>>();
        assert!(!snapshots.is_empty());
        assert!(snapshots.iter().all(|s| s.readback.duplex.is_none()));
        assert_eq!(snapshots.last().unwrap().readback.receipt.as_ref().unwrap().outcome, VoiceSettingsOutcome::Unavailable);
        assert_eq!(machine.settings.output.as_deref(), Some("fixture-old"));
        assert!(!machine.microphone_authorized());
    }

    #[test]
    fn w52_output_hotswap_inventory_coalesces_and_retires_old_label_receipts(){
        let session=VoiceSessionScope{account:7,epoch:3};
        let (mut runner,_,_)=offline_friend_runner(session.epoch);
        let mut machine=Machine::new(7,VoiceSettings::default());
        machine.bind_session(session);
        machine.settings.readback.session=Some(session);
        machine.settings.output=Some("private".into());
        let lists=|name:&str|(Vec::new(),vec![AudioDevice{id:"private".into(),name:name.into()}]);
        runner.edits.inventory=Some(lists("Old headset"));
        runner.replace_inventory(&mut machine,Some((session,false)));
        let first=runner.edits.inventory_query;
        assert!(machine.settings.readback.inventory_revision.is_none()&&runner.edits.inventory.is_none());
        assert_eq!(runner.edits.inventory_flight,Some((session,first,false)));
        // Device disappears, then same-name new route comes back while the
        // first synthetic read is delayed. Keep only the newest query.
        runner.replace_inventory(&mut machine,None);
        runner.replace_inventory(&mut machine,Some((session,false)));
        let latest=runner.edits.inventory_query;
        assert!(latest>first);
        assert_eq!(runner.edits.inventory_flight,Some((session,first,false)));
        assert_eq!(runner.edits.inventory_wanted,Some((session,latest,false)));
        runner.finish_inventory(&mut machine,session,first,Some(lists("Old headset")));
        assert!(runner.edits.inventory.is_none()&&machine.settings.readback.inventory_revision.is_none());
        assert_eq!(runner.edits.inventory_flight,Some((session,latest,false)));
        runner.finish_inventory(&mut machine,VoiceSessionScope{epoch:4,..session},latest,Some(lists("Wrong owner")));
        assert!(runner.edits.inventory.is_none());
        runner.finish_inventory(&mut machine,session,latest,Some(lists("New headset")));
        assert_eq!(machine.settings.readback.inventory_revision,Some(latest));
        assert_eq!(runner.edits.inventory.as_ref().unwrap().1[0].name,"New headset");
        runner.finish_inventory(&mut machine,session,first,Some(lists("Delayed old headset")));
        assert_eq!(runner.edits.inventory.as_ref().unwrap().1[0].name,"New headset");
        assert_eq!(machine.settings.output.as_deref(),Some("private"));
        assert!(!machine.microphone_authorized());
    }

    #[test]
    fn w35_output_wakes_cannot_retarget_reconnect_call_or_replaced_setup() {
        let a = friend_call(1,10,3);
        let reconnect = VoiceCallScope { session: VoiceSessionScope { epoch: a.session.epoch + 1, ..a.session }, ..a };
        let other_account = VoiceCallScope { session: VoiceSessionScope { account: a.session.account + 1, ..a.session }, ..a };
        let other_call = VoiceCallScope { generation: a.generation + 1, ..a };
        let other_target = VoiceCallScope { target: CallTarget::Friend(11), ..a };
        assert!(Runner::engine_origin_matches(Some(a), Some((a, 2)), a, 2));
        for other in [reconnect, other_account, other_call, other_target] {
            assert!(!Runner::engine_origin_matches(Some(other), Some((other, 2)), a, 2));
            assert!(!Runner::engine_origin_matches(Some(a), Some((other, 2)), a, 2));
        }
        assert!(!Runner::engine_origin_matches(Some(a), Some((a, 3)), a, 2));
        assert!(!Runner::engine_origin_matches(None, Some((a, 2)), a, 2));
        assert!(!Runner::engine_origin_matches(Some(a), None, a, 2));
    }

    #[test]
    fn m49w_audio_registration_cannot_rebind_queued_callbacks_to_a_replacement() {
        for call in [friend_call(1, 10, 3), room_call(3)] {
            let first = Arc::new(());
            let replacement = Arc::new(());
            let next = VoiceCallScope { generation: call.generation + 1, ..call };
            let exact = (call, Arc::downgrade(&first));
            assert!(registered_audio_matches(Some(&exact), call, &first));
            assert!(!registered_audio_matches(None, call, &first));

            // Even if the actor still sees the original call/setup, it must
            // not retarget a replaced pointer or consume the next registration.
            let same_identity_other_worker = (call, Arc::downgrade(&replacement));
            let fresh = (next, Arc::downgrade(&replacement));
            assert!(!registered_audio_matches(Some(&same_identity_other_worker), call, &first));
            assert!(!registered_audio_matches(Some(&fresh), call, &replacement));
            assert!(registered_audio_matches(Some(&fresh), next, &replacement));
            assert!(!registered_audio_matches(None, next, &replacement));
        }
    }

    #[test]
    fn ui_w17_endpoint_receipt_cannot_retarget_selection_direction_or_current_call() {
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let call = VoiceCallScope { session, generation: 9, target: CallTarget::Friend(10) };
        let ticket = |request| VoiceSettingsTicket { session, call: Some(call), revision: 3, request };
        let mut edits = SettingsEdits::default();
        let a = Some("a".to_owned());
        let b = Some("b".to_owned());
        edits.devices.insert(SettingsField::Output, (ticket(1), VoiceSettingsChange::Output(b.clone())));
        edits.devices.insert(SettingsField::Input, (ticket(2), VoiceSettingsChange::Input(a.clone())));
        assert!(edits.claim_device(SettingsField::Output, session, Some(call), 3, 1, &a).is_none());
        assert!(edits.claim_device(SettingsField::Input, session, Some(call), 3, 1, &b).is_none());
        assert!(edits.claim_device(SettingsField::Output, session, None, 3, 1, &b).is_none());
        let newer = VoiceSessionScope { epoch: 9, ..session };
        assert!(edits.claim_device(SettingsField::Output, newer, Some(call), 3, 1, &b).is_none());
        assert!(edits.claim_device(SettingsField::Output, session, Some(call), 2, 1, &b).is_none());
        assert!(edits.claim_device(SettingsField::Output, session, Some(call), 4, 1, &b).is_some());
        edits.devices.insert(SettingsField::Output, (ticket(3), VoiceSettingsChange::Output(a.clone())));
        assert!(edits.claim_device(SettingsField::Output, session, Some(call), 4, 1, &b).is_none());
        assert!(edits.claim_device(SettingsField::Output, session, Some(call), 4, 3, &a).is_some());
        assert!(edits.claim_device(SettingsField::Input, session, Some(call), 4, 2, &a).is_some());
    }

    #[test]
    fn ui_w17_endpoint_failure_does_not_discard_verified_old_output_or_other_direction() {
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let call = VoiceCallScope { session, generation: 9, target: CallTarget::Room { group: 10, room: 11 } };
        let ticket = |request| VoiceSettingsTicket { session, call: Some(call), revision: 3, request };
        let mut m = Machine::new(7, VoiceSettings::default());
        m.settings.output = Some("a".into());
        m.settings.readback.output_device.verified_route = Some((call, "a".into()));
        m.settings.readback.output_device.pending = Some((ticket(1), Some("b".into())));
        m.settings.readback.input_device.pending = Some((ticket(2), Some("c".into())));
        let newer = VoiceSettingsReceipt { ticket: ticket(12), change: VoiceSettingsChange::PushToTalk(true),
            outcome: VoiceSettingsOutcome::Applied };
        Runner::remember_settings_receipt(&mut m, newer.clone());
        Runner::remember_settings_receipt(&mut m, VoiceSettingsReceipt { ticket: ticket(1),
            change: VoiceSettingsChange::Output(Some("b".into())), outcome: VoiceSettingsOutcome::Unavailable });
        assert_eq!(m.settings.output.as_deref(), Some("a"));
        assert!(m.settings.readback.output_device.pending.is_none());
        assert_eq!(m.settings.readback.output_device.verified_route, Some((call, "a".into())));
        assert_eq!(m.settings.readback.input_device.pending.as_ref().map(|(ticket, _)| ticket.request), Some(2));
        assert_eq!(m.settings.readback.receipt.as_ref(), Some(&newer), "slow output cannot hide settled PTT");
        Runner::remember_settings_receipt(&mut m, VoiceSettingsReceipt { ticket: ticket(2),
            change: VoiceSettingsChange::Input(Some("c".into())), outcome: VoiceSettingsOutcome::Applied });
        assert_eq!(m.settings.readback.output_device.receipt.as_ref().map(|r| r.outcome),
            Some(VoiceSettingsOutcome::Unavailable));
        assert!(m.settings.readback.input_device.pending.is_none());
        assert_eq!(m.settings.readback.input_device.receipt.as_ref().map(|r| r.ticket), Some(ticket(2)));
        assert_eq!(m.settings.readback.receipt.as_ref(), Some(&newer));
        // Another slow response must not retire a replacement pending route
        // or overwrite the newer per-direction and public receipts.
        let next = VoiceSettingsReceipt { ticket: ticket(13), change: VoiceSettingsChange::Output(Some("d".into())),
            outcome: VoiceSettingsOutcome::Applied };
        Runner::remember_settings_receipt(&mut m, next.clone());
        m.settings.readback.output_device.pending = Some((ticket(14), Some("e".into())));
        Runner::remember_settings_receipt(&mut m, VoiceSettingsReceipt { ticket: ticket(1),
            change: VoiceSettingsChange::Output(Some("b".into())), outcome: VoiceSettingsOutcome::Unavailable });
        assert_eq!(m.settings.readback.output_device.pending.as_ref().map(|(t, _)| *t), Some(ticket(14)));
        assert_eq!(m.settings.readback.output_device.receipt.as_ref(), Some(&next));
        assert_eq!(m.settings.readback.receipt.as_ref(), Some(&next));
    }

    #[test]
    fn w27_input_selection_only_preference_retains_failure_and_output() {
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let call = VoiceCallScope { session, generation: 9, target: CallTarget::Friend(10) };
        let mut m = Machine::new(7, VoiceSettings::default());
        m.settings.input = Some("old".into());
        m.settings.readback.input_device.verified_route = Some((call, "old".into()));
        m.settings.readback.output_device.verified_route = Some((call, "speaker".into()));
        let selected = Some("same-name".to_owned());
        assert_eq!(Runner::apply_input_preference(&mut m, Some(call), &selected, true, Some("other")),
            VoiceSettingsOutcome::Unavailable);
        assert_eq!(m.settings.input.as_deref(), Some("old"));
        assert!(m.settings.readback.input_device.verified_route.is_none());
        assert_eq!(Runner::apply_input_preference(&mut m, Some(call), &selected, true, Some("same-name")),
            VoiceSettingsOutcome::Preference);
        assert_eq!(m.settings.input, selected);
        assert!(m.settings.readback.input_device.verified_route.is_none());
        assert_eq!(m.settings.readback.output_device.verified_route, Some((call, "speaker".into())));
        assert!(!m.microphone_authorized());
        assert_eq!(Runner::apply_input_preference(&mut m, Some(call), &None, false, None),
            VoiceSettingsOutcome::Unavailable);
        assert_eq!(m.settings.input, selected);
        assert_eq!(Runner::apply_input_preference(&mut m, None, &None, true, None),
            VoiceSettingsOutcome::Preference);
        assert!(m.settings.input.is_none());
    }

    #[test]
    fn w27_input_context_rejects_other_account_epoch_call_setup_or_revision() {
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let call = VoiceCallScope { session, generation: 9, target: CallTarget::Friend(10) };
        let ctx = InputCaptureContext { call: Runner::pad_call(call), setup: 3, settings_revision: 5, capture_revision: 7 };
        assert!(Runner::capture_context_matches(ctx, call, 3, 5, 7));
        for other in [
            VoiceCallScope { session: VoiceSessionScope { account: 9, ..session }, ..call },
            VoiceCallScope { session: VoiceSessionScope { epoch: 12, ..session }, ..call },
            VoiceCallScope { generation: 10, ..call },
            VoiceCallScope { target: CallTarget::Friend(11), ..call },
            VoiceCallScope { target: CallTarget::Room { group: 1, room: 2 }, ..call },
        ] {
            assert!(!Runner::capture_context_matches(ctx, other, 3, 5, 7));
        }
        assert!(!Runner::capture_context_matches(ctx, call, 4, 5, 7));
        assert!(!Runner::capture_context_matches(ctx, call, 3, 6, 7));
        assert!(!Runner::capture_context_matches(ctx, call, 3, 5, 8));
    }

    #[test]
    fn w27_input_settings_generation_isolated_from_output_and_gain() {
        let mut edits = SettingsEdits::default();
        assert_eq!(edits.capture_settings_revision(), 0);
        edits.fields.insert(SettingsField::Input, 3);
        edits.fields.insert(SettingsField::Output, 4);
        edits.fields.insert(SettingsField::InputGain, 5);
        edits.fields.insert(SettingsField::OutputGain, 6);
        assert_eq!(edits.capture_settings_revision(), 3);
        edits.fields.insert(SettingsField::Ptt, 7);
        assert_eq!(edits.capture_settings_revision(), 7);
        edits.fields.insert(SettingsField::PttKey, 11);
        assert_eq!(edits.capture_settings_revision(), 11);
    }

    #[test]
    fn ui_w15_voice_edit_clock_merges_independent_changes_but_rejects_replay() {
        use super::*;
        let mut edits = SettingsEdits::default();
        let ticket = |request, revision| VoiceSettingsTicket {
            session: VoiceSessionScope { account: 7, epoch: 3 }, call: None, request, revision,
        };
        assert!(edits.accepts(ticket(1, 0), SettingsField::InputGain, 0));
        edits.fields.insert(SettingsField::InputGain, 1);
        assert!(edits.accepts(ticket(2, 0), SettingsField::OutputGain, 1));
        edits.fields.insert(SettingsField::OutputGain, 2);
        assert!(!edits.accepts(ticket(2, 2), SettingsField::Ptt, 2));
        assert!(!edits.accepts(ticket(3, 0), SettingsField::InputGain, 2));
        assert!(edits.accepts(ticket(4, 2), SettingsField::InputGain, 2));
        edits.devices.insert(SettingsField::Input, (ticket(5, 2), VoiceSettingsChange::Input(None)));
        assert!(!edits.accepts(ticket(6, 2), SettingsField::Input, 2));
        assert!(edits.accepts(ticket(7, 2), SettingsField::OutputGain, 2));
    }

    use super::*;

    #[test]
    fn w52_processing_prefs_legacy_roundtrip_epoch_and_write_failure() {
        use model::voice::VoiceGateLevel::*;
        let old: VoiceSettings = serde_json::from_slice(br#"{"input_volume":0.25,"push_to_talk":true}"#).unwrap();
        assert_eq!(processing_config(old.noise_gate, old.auto_gain_control), Default::default());
        let a = VoiceSessionScope { account: 7, epoch: 11 };
        let b = VoiceSessionScope { account: 7, epoch: 12 };
        let mut writes = SettingsWrites::default();
        writes.opened(a);
        let mut settings = old.clone();
        settings.readback.session = Some(a);
        let mut bytes = vec![];
        for (index, level) in [Off, Low, Medium, High].into_iter().enumerate() {
            let agc = index % 2 == 1;
            settings.noise_gate = level;
            settings.auto_gain_control = agc;
            let save = SettingsSave { session: a, revision: index as u64 + 1 };
            let dir = || std::path::PathBuf::from("fixture-only");
            writes.replace(save, &settings, dir, |path, raw| {
                assert_eq!(path, settings_path(dir(), a.account)); bytes = raw.to_vec(); Ok(())
            }).unwrap();
            let reopened: VoiceSettings = serde_json::from_slice(&bytes).unwrap();
            assert_eq!((reopened.noise_gate, reopened.auto_gain_control), (level, agc));
            assert_eq!(reopened.input_volume, 0.25);
            assert!(reopened.push_to_talk);
            assert_eq!(reopened.readback, Default::default());
        }
        let last = bytes.clone();
        writes.opened(b);
        writes.replace(SettingsSave { session: a, revision: 15 }, &settings,
            || "fixture-only".into(), |_, _| panic!("retired session must not write")).unwrap();
        settings.readback.session = Some(b);
        assert!(writes.replace(SettingsSave { session: b, revision: 1 }, &settings,
            || "fixture-only".into(), |_, _| Err(std::io::ErrorKind::StorageFull.into())).is_err());
        assert_eq!(bytes, last);
    }

    #[test]
    fn w34_voice_prefs_write_failure_keeps_previous_complete_settings() {
        let scope = VoiceSessionScope { account: 7, epoch: 11 };
        let mut writes = SettingsWrites::default();
        writes.opened(scope);

        let mut previous = VoiceSettings::default();
        previous.push_to_talk = true;
        previous.push_to_talk_key = "F13".into();
        previous.input_volume = 0.5;
        previous.output_volume = 0.8;
        previous.people_muted.insert(9);
        previous.set_volume(9, 0.25);

        let mut disk = serde_json::to_vec_pretty(&previous).unwrap();
        let before = disk.clone();
        let mut next = previous.clone();
        next.readback.session = Some(scope);
        next.readback.revision = 12;
        next.output_volume = 1.5;
        next.people_muted.remove(&9);
        let ticket = SettingsSave { session: scope, revision: 1 };
        let dir = || std::path::PathBuf::from("synthetic-voice-preferences");

        // No filesystem or devices: only staging is written before ENOSPC.
        let mut staging = Vec::new();
        let result = writes.replace(ticket, &next, dir, |path, bytes| {
            assert_eq!(path, settings_path(dir(), 7).as_path());
            staging.extend_from_slice(&bytes[..bytes.len() / 2]);
            Err(std::io::Error::from(std::io::ErrorKind::StorageFull))
        });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::StorageFull);
        assert!(!staging.is_empty());
        assert_eq!(disk, before);
        assert_eq!(serde_json::from_slice::<VoiceSettings>(&disk).unwrap(), previous);

        // A failed attempt did not mark the revision persisted or change the
        // old bytes. A later eligible flush writes one whole settings object.
        writes.replace(ticket, &next, dir, |_, bytes| {
            disk = bytes.to_vec();
            Ok(())
        }).unwrap();
        let reopened = serde_json::from_slice::<VoiceSettings>(&disk).unwrap();
        assert_eq!(reopened.readback, Default::default());
        assert!(reopened.push_to_talk);
        assert_eq!(reopened.push_to_talk_key, "F13");
        assert_eq!(reopened.input_volume, 0.5);
        assert_eq!(reopened.output_volume, 1.5);
        assert_eq!(reopened.volume_of(9), 0.25);
        assert!(!reopened.muted_for_me(9));
    }


    #[test]
    fn w52_voice_persistence_fake_writer_failure_coalesced_success_and_retired_skip() {
        use model::voice::VoicePersistField::*;
        let scope = VoiceSessionScope { account: 7, epoch: 11 };
        let renewed = VoiceSessionScope { account: 7, epoch: 12 };
        let mut writes = SettingsWrites::default();
        writes.opened(scope);
        let mut saves = SettingsSaves::default();
        let mut settings = VoiceSettings::default();
        settings.readback.session = Some(scope);
        settings.input = Some("fixture-mic".into());
        settings.readback.revision = 1;
        let wake = saves.note(scope).unwrap();
        settings.readback.persistence.stage(scope, Input, 1, wake.revision);
        let receipt = VoiceSettingsReceipt {
            ticket: VoiceSettingsTicket { session: scope, call: None, revision: 0, request: 1 },
            change: VoiceSettingsChange::Input(settings.input.clone()), outcome: VoiceSettingsOutcome::Preference,
        };
        settings.readback.input_device.receipt = Some(receipt.clone());
        settings.output_volume = 0.6;
        settings.readback.revision = 2;
        assert!(saves.note(scope).is_none());
        settings.readback.persistence.stage(scope, OutputGain, 2, saves.revision);
        assert!(saves.take_wake(wake));
        let failed = saves.take_dirty(scope).unwrap();
        assert_eq!(failed.revision, 2);
        let mut disk = serde_json::to_vec(&VoiceSettings::default()).unwrap();
        let old_disk = disk.clone();
        let dir = || std::path::PathBuf::from("synthetic-preferences-only");
        let result = writes.replace(failed, &settings, dir, |_, _| Err(std::io::ErrorKind::StorageFull.into()));
        assert!(result.is_err());
        assert!(settings.readback.persistence.settle(scope, failed.revision, 2, false));
        assert!(settings.readback.persistence.failed(scope, 2, Input));
        assert!(settings.readback.persistence.failed(scope, 2, OutputGain));
        assert!(!settings.readback.persistence.failed(scope, 2, Output));
        assert_eq!(settings.readback.input_device.receipt, Some(receipt.clone()));
        assert!(settings.readback.input_device.verified_route.is_none());
        assert_eq!(disk, old_disk);
        saves.dirty = Some(failed);
        assert!(saves.wake.is_none()); // live failure never starts a retry timer

        settings.input = Some("fixture-replacement".into());
        settings.readback.revision = 3;
        let next = saves.note(scope).unwrap();
        settings.readback.persistence.stage(scope, Input, 3, next.revision);
        assert!(!settings.readback.persistence.failed(scope, 3, Input));
        assert!(settings.readback.persistence.failed(scope, 3, OutputGain));
        assert!(saves.take_wake(next));
        let latest = saves.take_dirty(scope).unwrap();
        assert_eq!(writes.replace(latest, &settings, dir, |_, bytes| { disk = bytes.to_vec(); Ok(()) }).unwrap(),
            SettingsWriteOutcome::Written);
        assert!(settings.readback.persistence.settle(scope, latest.revision, 3, true));
        assert!(!settings.readback.persistence.failed(scope, 3, OutputGain));
        assert!(!settings.readback.persistence.settle(scope, failed.revision, 2, false));
        assert!(!settings.readback.persistence.settle(scope, latest.revision, 3, false));
        let reopened: VoiceSettings = serde_json::from_slice(&disk).unwrap();
        assert_eq!(reopened.input.as_deref(), Some("fixture-replacement"));
        assert_eq!(reopened.output_volume, 0.6);
        assert_eq!(reopened.readback, Default::default());
        assert_eq!(settings.readback.input_device.receipt, Some(receipt));
        assert!(settings.readback.input_device.verified_route.is_none());
        writes.opened(renewed);
        assert_eq!(writes.replace(SettingsSave { session: scope, revision: 4 }, &settings, dir,
            |_, _| panic!("retired actor cannot write")).unwrap(), SettingsWriteOutcome::Skipped);
        assert!(!settings.readback.persistence.settle(renewed, 4, 3, false));
    }

    #[test]
    fn w34_voice_prefs_only_exact_wake_or_original_detach_claim_latest_revision() {
        let old = VoiceSessionScope { account: 7, epoch: 11 };
        let reconnect = VoiceSessionScope { account: 7, epoch: 12 };
        let other = VoiceSessionScope { account: 8, epoch: 13 };
        let mut saves = SettingsSaves::default();
        let first = saves.note(old).unwrap();
        assert!(saves.note(old).is_none()); // Same 500 ms window, newer edit.
        assert!(saves.take_dirty(other).is_none());
        let detach = saves.take_dirty(old).unwrap();
        assert_eq!(detach.session, old);
        assert!(detach.revision > first.revision);
        assert!(saves.take_dirty(old).is_none());

        let late = saves.note(reconnect).unwrap();
        assert!(!saves.take_wake(first));
        assert!(saves.take_wake(late));
        assert!(!saves.take_wake(late));
        assert_eq!(saves.take_dirty(reconnect), Some(late));

        let second = saves.note(reconnect).unwrap();
        assert!(!saves.take_wake(late)); // Same owner and epoch is insufficient.
        assert!(saves.take_wake(second));
        assert_eq!(saves.take_dirty(reconnect), Some(second));
    }

    #[test]
    fn w34_voice_prefs_same_owner_reopen_fences_old_actor_and_owner() {
        let old = VoiceSessionScope { account: 7, epoch: 11 };
        let reconnect = VoiceSessionScope { account: 7, epoch: 12 };
        let other = VoiceSessionScope { account: 8, epoch: 13 };
        let mut writes = SettingsWrites::default();
        let dir = || std::path::PathBuf::from("synthetic-voice-preferences");
        let mut old_settings = VoiceSettings::default();
        old_settings.readback.session = Some(old);
        let mut newer = old_settings.clone();
        newer.readback.session = Some(reconnect);
        let mut other_settings = old_settings.clone();
        other_settings.readback.session = Some(other);
        let save = |session, revision| SettingsSave { session, revision };
        let rejected = |_: &std::path::Path, _: &[u8]| -> std::io::Result<()> {
            panic!("stale or foreign scope must never reach the writer")
        };

        writes.opened(old);
        writes.opened(other);
        // An original, accepted disconnect can still flush its own file while
        // another account is open; it may not take the other account's bytes.
        writes.replace(save(old, 1), &old_settings, dir, |path, _| {
            assert_eq!(path, settings_path(dir(), 7).as_path());
            Ok(())
        }).unwrap();
        writes.replace(save(other, 1), &old_settings, dir, rejected).unwrap();

        writes.opened(reconnect);
        writes.opened(old); // A delayed old open cannot regress the fence.
        writes.replace(save(old, 2), &old_settings, dir, rejected).unwrap();
        writes.replace(save(reconnect, 3), &newer, dir, |path, _| {
            assert_eq!(path, settings_path(dir(), 7).as_path());
            Ok(())
        }).unwrap();
        writes.replace(save(reconnect, 2), &newer, dir, rejected).unwrap();
        writes.replace(save(reconnect, 3), &newer, dir, rejected).unwrap();
        writes.replace(save(other, 1), &other_settings, dir, |path, _| {
            assert_eq!(path, settings_path(dir(), 8).as_path());
            Ok(())
        }).unwrap();
    }

    #[test]
    fn ui_w13_voice_ingress_keeps_ticket_instead_of_reminting_at_enqueue() {
        // No actor runner, CM, media backend, or devices: a synthetic mailbox
        // exercises exactly the production ingress method and actor predicate.
        let scope = VoiceSessionScope { account: 7, epoch: 1 };
        let groups = ActiveGroups::default();
        groups.test_replace_voice_room(9, 8);
        let old = VoiceRoomTicket { session: scope, group: 9, room: 8,
            lease: groups.voice_room_lease(9, 8).unwrap() };
        let (tx, mut rx) = mpsc::unbounded_channel();
        let voice = Voice { tx, ingress: Mutex::new(Ingress { session: Some(scope), groups: Some(groups.clone()) }),
            epoch: Arc::new(AtomicU64::new(scope.epoch)), capture: Arc::new(CaptureControl::default()) };
        voice.op_session_scoped(scope, VoiceOp::JoinRoom { group: 9, room: 8 });
        assert!(rx.try_recv().is_err());
        assert!(voice.join_room_scoped(old));
        let queued = rx.try_recv().unwrap();
        groups.test_replace_voice_room(9, 10);
        groups.test_replace_voice_room(9, 8);
        let fresh = VoiceRoomTicket { lease: groups.voice_room_lease(9, 8).unwrap(), ..old };
        assert_ne!(old, fresh);
        assert!(matches!(queued, Msg::JoinRoom(ticket, None) if ticket == old &&
            !groups.matches_voice_ticket(scope, ticket)));
        assert!(!voice.join_room_scoped(old));
        assert!(rx.try_recv().is_err());
        assert!(voice.join_room_scoped(fresh));
        assert!(matches!(rx.try_recv(), Ok(Msg::JoinRoom(ticket, None)) if ticket == fresh));
        *voice.ingress.lock().unwrap() = Ingress { session: Some(VoiceSessionScope { epoch: 2, ..scope }),
            groups: Some(groups) };
        assert!(!voice.join_room_scoped(fresh));
    }

    #[test]
    fn ui_w13_voice_failed_room_retry_starts_muted_and_old_call_cannot_grant() {
        let scope = VoiceSessionScope { account: 7, epoch: 1 };
        let op = || Input::Op(VoiceOp::JoinRoom { group: 9, room: 8 });
        let mut machine = Machine::new(0, VoiceSettings::default());
        machine.bind_session(scope);
        machine.handle_session(scope, op());
        let old = machine.call_scope().unwrap();
        assert!(machine.muted());
        assert!(!machine.microphone_authorized());
        machine.handle_call(old, Input::Reply(Reply::Offer(Err("synthetic refused".into()))));
        assert!(machine.call_scope().is_none());
        machine.handle_session(scope, op());
        let fresh = machine.call_scope().unwrap();
        assert_ne!(old, fresh);
        assert!(machine.grant_microphone(old).is_empty());
        assert!(machine.muted());
        assert!(!machine.microphone_authorized());
    }

    #[test]
    fn ui_w12_untagged_room_move_cannot_restart_repeat_admission() {
        let mut history = RoomMoveHistory::default();
        let mut visits = RoomVisits::default();
        visits.begin(&mut history, 1, 7, 8);
        assert!(visits.take_move());
        assert!(!visits.take_move());
        visits.begin(&mut history, 1, 7, 9);
        assert!(visits.take_move());
        visits.begin(&mut history, 1, 7, 8);
        assert!(!visits.take_move());
        for n in 0..300 { visits.begin(&mut history, 1, 9, n); }
        assert_eq!(history.rooms[&1].len(), 256);
        assert!(!visits.take_move());
    }

    #[test]
    fn w44_recreated_voice_actor_cannot_attach_untagged_move_to_the_same_room() {
        let mut history = RoomMoveHistory::default();
        let mut previous_actor = RoomVisits::default();
        previous_actor.begin(&mut history, 1, 7, 8);
        assert!(previous_actor.take_move());

        let mut replacement_actor = RoomVisits::default();
        // Same authenticated account, same room, new actor and transport.
        replacement_actor.begin(&mut history, 1, 7, 8);
        assert!(!replacement_actor.take_move());
        // A first room for this account (or the same room for another account)
        // still allows one valid relocation. There is no cross-account hit.
        replacement_actor.begin(&mut history, 1, 7, 9);
        assert!(replacement_actor.take_move());
        replacement_actor.begin(&mut history, 2, 7, 8);
        assert!(replacement_actor.take_move());
        assert!(!replacement_actor.take_move());
    }

    fn room_generation() -> Transport {
        let scope = VoiceCallScope {
            session: VoiceSessionScope {
                account: 123,
                epoch: 9,
            },
            generation: 5,
            target: CallTarget::Room { group: 10, room: 3 },
        };
        Transport {
            scope,
            ssrc: 99,
            remote: None,
            early: None,
            pending_remote: VecDeque::new(),
            early_remote_retired: false,
            confirmed: None,
            engine_connected: false,
        }
    }

    // Synthetic SDP only; these fixtures never construct a Link or Engine,
    // execute a reducer action, contact Steam or open an audio device.
    fn early_remote_fixture(ufrag: &str, port: u16, kind: &str, version: u64, streams: Vec<(u32, u32)>)
        -> RemoteUpdate {
        let fingerprint = ["AB"; 32].join(":");
        let sdp = format!("v=0\r\nm=audio {port} UDP/TLS/RTP/SAVPF 111\r\na=ice-ufrag:{ufrag}\r\na=ice-pwd:fixture-only\r\na=fingerprint:sha-256 {fingerprint}\r\na=setup:passive\r\na=candidate:1 1 udp 2130706431 192.0.2.12 {port} typ host\r\na=rtpmap:111 opus/48000/2\r\n");
        let raw = serde_json::json!({"type": kind, "sdp": sdp}).to_string();
        RemoteUpdate::parse(&raw, version, streams, true).expect("synthetic remote description")
    }

    fn early_remote_session(t: &Transport) -> Session {
        let ip = u32::from(Ipv4Addr::new(192, 0, 2, 12));
        Session { ssrc: t.ssrc, client_ip: ip, client_port: 32000,
            server_ip: ip, server_port: 2000 }
    }

    #[test]
    fn w52_remote_description_order_before_answer_and_connection_keeps_roster_and_ack() {
        let owner = VoiceSessionScope { account: model::account_to_steam_id(1), epoch: 9 };
        let mut machine = Machine::new(owner.account, VoiceSettings::default());
        machine.bind_session(owner);
        machine.handle_session(owner, Input::Op(VoiceOp::JoinRoom { group: 10, room: 3 }));
        let call = machine.call_scope().unwrap();
        let mut t = room_generation();
        t.scope = call;
        let n = early_remote_session(&t);
        let streams = vec![(500, 2), (t.ssrc, 3), (0, 4), (600, 0)];
        t.queue_remote(early_remote_fixture("pinned", 2000, "offer", 7, streams.clone()));
        assert!(t.take_confirmed_remote(call).is_empty());
        assert!(machine.receive_members().is_empty());
        assert!(t.session_notice(n).is_none());
        assert_eq!(t.early, Some(n));

        // Actual answer arrives after both wire messages. No early marking of
        // confirmed: the candidate goes through the connected handler next.
        t.bind_answer(early_remote_fixture("pinned", 2000, "answer", 0, vec![]).key);
        machine.handle_call(call, Input::Reply(Reply::Offer(Ok("fixture".into()))));
        machine.handle_call(call, Input::Engine(voice::EngineEvent::Connected));
        assert!(t.confirmed.is_none());
        assert!(t.take_confirmed_remote(call).is_empty());
        let candidate = t.early.take().unwrap();
        let confirmed = t.session_notice(candidate).unwrap();
        assert_eq!(machine.handle_call(call, Input::Notice(Notice::SessionConnected(confirmed))),
            vec![Action::JoinRoom { group: 10, room: 3 }]);
        let queued = t.take_confirmed_remote(call);
        assert_eq!(queued.len(), 1);
        let mut actions = Vec::new();
        for update in queued {
            let notice = t.verified_remote_notice(call, update).unwrap();
            actions.extend(machine.handle_call(call, Input::Notice(notice)));
        }
        assert!(actions.contains(&Action::Acknowledge { version: 7, session: n }));
        assert!(actions.contains(&Action::RefreshReceive));
        // A roster alone is not admission, an engine grant or microphone consent.
        assert!(machine.receive_members().is_empty());
        machine.handle_call(call, Input::Reply(Reply::Joined(Ok(77))));
        assert!(machine.handle_call(call, Input::Reply(Reply::Reported(Ok(()))))
            .contains(&Action::RefreshReceive));
        let members = machine.receive_members();
        assert_eq!(members.len(), 1);
        assert_eq!((members[0].who, members[0].ssrc), (model::account_to_steam_id(2), 500));
        assert!(machine.muted() && !machine.microphone_authorized());
        assert!(t.take_confirmed_remote(call).is_empty());
        assert!(t.session_notice(n).is_none());
    }

    #[test]
    fn w52_remote_description_order_duplicate_and_older_version_follow_original_reducer() {
        let owner = VoiceSessionScope { account: model::account_to_steam_id(1), epoch: 9 };
        let (mut machine, call) = w52_synthetic_voice_room(owner);
        let mut t = room_generation();
        t.scope = call;
        // Use the same session as that fixture; key is synthetic and carries
        // its exact server address so the real ACK remains equal to the fixture.
        let n = Session { ssrc: 9, client_ip: 1, client_port: 2, server_ip: 3, server_port: 4 };
        t.ssrc = n.ssrc;
        let mk = |version, pairs| RemoteUpdate {
            key: RemoteKey { ufrag: "synthetic".into(), fingerprint: "fixture".into(),
                endpoints: [(n.server_ip, n.server_port as u16)].into() },
            kind: "offer".into(), version, streams: pairs,
        };
        t.bind_answer(mk(0, vec![]).key);
        t.queue_remote(mk(7, vec![(500, 2)]));
        t.queue_remote(mk(7, vec![(500, 2)])); // exact early retransmission
        t.queue_remote(mk(6, vec![(600, 3)])); // older version after new
        t.queue_remote(mk(7, vec![(700, 3)])); // same version, changed body
        assert_eq!(t.pending_remote.len(), 3);
        assert_eq!(t.session_notice(n), Some(n));
        let mut acks = Vec::new();
        for update in t.take_confirmed_remote(call) {
            let notice = t.verified_remote_notice(call, update).unwrap();
            acks.extend(machine.handle_call(call, Input::Notice(notice)).into_iter()
                .filter(|action| matches!(action, Action::Acknowledge { .. })));
        }
        assert_eq!(acks, vec![Action::Acknowledge { version: 7, session: n }; 2]);
        assert_eq!(machine.receive_members().iter().map(|r| r.ssrc).collect::<Vec<_>>(), vec![500]);
        // An established live retransmission still gets its original ACK,
        // never another roster mutation.
        let retry = t.verified_remote_notice(call, mk(7, vec![(777, 3)])).unwrap();
        assert_eq!(machine.handle_call(call, Input::Notice(retry)),
            vec![Action::Acknowledge { version: 7, session: n }]);
        assert_eq!(machine.receive_members().iter().map(|r| r.ssrc).collect::<Vec<_>>(), vec![500]);
    }

    #[test]
    fn w52_remote_description_order_rechecks_generation_endpoint_capacity_and_old_scope() {
        let mut t = room_generation();
        let call = t.scope;
        let n = early_remote_session(&t);
        t.queue_remote(early_remote_fixture("stale", 2000, "offer", 999, vec![(999, 2)]));
        t.queue_remote(early_remote_fixture("pinned", 2010, "offer", 998, vec![(998, 2)]));
        t.queue_remote(early_remote_fixture("pinned", 2000, "offer", 1, vec![(500, 2)]));
        t.bind_answer(early_remote_fixture("pinned", 2000, "answer", 0, vec![]).key);
        assert_eq!(t.pending_remote.len(), 2, "old ICE generation cannot occupy the pinned queue");
        assert!(t.session_notice(Session { ssrc: n.ssrc + 1, ..n }).is_none());
        assert!(t.session_notice(Session { server_port: 2010, ..n }).is_none());
        assert!(t.take_confirmed_remote(call).is_empty());
        assert_eq!(t.session_notice(n), Some(n));
        let old = VoiceCallScope { generation: call.generation - 1, ..call };
        let reauth = VoiceCallScope { session: VoiceSessionScope { epoch: call.session.epoch + 1, ..call.session }, ..call };
        assert!(t.take_confirmed_remote(old).is_empty() && t.take_confirmed_remote(reauth).is_empty());
        let accepted: Vec<_> = t.take_confirmed_remote(call).into_iter()
            .filter_map(|u| t.verified_remote_notice(call, u)).collect();
        assert!(matches!(accepted.as_slice(), [Notice::Remote { version: 1, .. }]));
        assert!(t.take_confirmed_remote(call).is_empty());
        assert!(t.verified_remote_notice(reauth, early_remote_fixture("pinned", 2000, "offer", 2, vec![])).is_none());

        let mut fresh = room_generation();
        fresh.scope = reauth;
        assert!(fresh.pending_remote.is_empty());
        for version in 0..MAX_EARLY_REMOTE_UPDATES as u64 {
            fresh.queue_remote(early_remote_fixture("pinned", 2000, "offer", version, vec![]));
        }
        assert_eq!(fresh.pending_remote.len(), MAX_EARLY_REMOTE_UPDATES);
        assert_eq!(fresh.pending_remote.front().unwrap().version, 0);
        fresh.queue_remote(early_remote_fixture("pinned", 2000, "offer", 0, vec![]));
        assert_eq!(fresh.pending_remote.len(), MAX_EARLY_REMOTE_UPDATES, "duplicate is not overflow");
        fresh.queue_remote(early_remote_fixture("pinned", 2000, "offer", MAX_EARLY_REMOTE_UPDATES as u64, vec![]));
        assert!(fresh.pending_remote.is_empty() && fresh.early_remote_retired, "do not replay an incomplete prefix");
        let oversized = "x".repeat(MAX_EARLY_REMOTE_DESCRIPTION_BYTES + 1);
        assert!(RemoteUpdate::parse(&oversized, 0, vec![], true).is_none());
        let mut too_many = early_remote_fixture("pinned", 2000, "offer", 0, vec![]);
        too_many.streams = vec![(500, 2); MAX_EARLY_REMOTE_STREAMS + 1];
        let mut empty = room_generation();
        empty.queue_remote(too_many);
        assert!(empty.pending_remote.is_empty() && empty.early_remote_retired);
    }

    #[test]
    fn w52_remote_description_order_intervening_member_leave_retires_only_unconfirmed_replay() {
        let owner = VoiceSessionScope { account: model::account_to_steam_id(1), epoch: 9 };
        let (mut machine, call) = w52_synthetic_voice_room(owner);
        let (mut runner, _rx, _) = offline_friend_runner(owner.epoch);
        runner.voice_chat = Some(77);
        let mut t = room_generation();
        t.scope = call;
        t.queue_remote(early_remote_fixture("pinned", 2000, "offer", 1, vec![(500, 2)]));
        runner.transport = Some(t);
        let peer = model::account_to_steam_id(2);
        runner.notice(&mut machine, owner, Wire::Call(Notice::UserLeft { voice_chat: 78, user: peer }));
        assert_eq!(runner.transport.as_ref().unwrap().pending_remote.len(), 1, "unrelated chat cannot clear");
        runner.notice(&mut machine, owner, Wire::Call(Notice::UserLeft { voice_chat: 77, user: peer }));
        let t = runner.transport.as_mut().unwrap();
        assert!(t.pending_remote.is_empty() && t.early_remote_retired);
        t.queue_remote(early_remote_fixture("pinned", 2000, "offer", 1, vec![(500, 2)]));
        assert!(t.pending_remote.is_empty(), "a pre-confirm retransmission must not cross the leave fence");
        t.bind_answer(early_remote_fixture("pinned", 2000, "answer", 0, vec![]).key);
        let n = early_remote_session(t);
        assert_eq!(t.session_notice(n), Some(n));
        assert!(t.take_confirmed_remote(call).is_empty());
        // Established notices use the unchanged current-transport validator.
        assert!(t.verified_remote_notice(call, early_remote_fixture("pinned", 2000, "offer", 2, vec![])).is_some());
    }

    #[test]
    fn voice_runner_ignores_unrelated_ssrc_and_bound_endpoint() {
        let mut t = room_generation();
        let ip = u32::from(Ipv4Addr::new(192, 0, 2, 12));
        let n = Session {
            ssrc: 99,
            client_ip: ip,
            client_port: 32000,
            server_ip: ip,
            server_port: 2000,
        };
        assert!(t.session_notice(Session { ssrc: 98, ..n }).is_none());
        assert!(t.early.is_none());
        assert!(t.session_notice(n).is_none());
        assert_eq!(t.early, Some(n));
        t.remote = Some(RemoteKey {
            ufrag: "current".into(),
            fingerprint: "test fingerprint".into(),
            endpoints: [(ip, 2000)].into(),
        });
        assert!(
            t.session_notice(Session {
                server_port: 2100,
                ..n
            })
            .is_none()
        );
        assert_eq!(t.session_notice(n), Some(n));
        assert!(t.session_notice(n).is_none());
    }

    #[test]
    fn voice_runner_remote_roster_is_checked_against_its_transport() {
        let ip = u32::from(Ipv4Addr::new(192, 0, 2, 12));
        let s = Session {
            server_ip: ip,
            server_port: 2000,
            ..Default::default()
        };
        let key = |ufrag: &str, port| RemoteKey {
            ufrag: ufrag.into(),
            fingerprint: "test fingerprint".into(),
            endpoints: [(ip, port)].into(),
        };
        let current = key("current", 2000);
        assert!(current.same_transport(&key("current", 2000), s));
        assert!(!current.same_transport(&key("old", 2000), s));
        assert!(!current.same_transport(&key("current", 2200), s));
    }

    #[test]
    fn voice_runner_does_not_replace_or_accept_different_pending_caller() {
        let mut pending = BTreeMap::new();
        let mut retired = RetiredChats::default();
        retired.remember(88);
        assert!(eligible_invite(1, false, &pending, &retired, 2, 44));
        pending.insert(2, PendingInvite::new(VoiceInviteTicket {
            session: VoiceSessionScope { account: 1, epoch: 1 }, peer: 2, voice_chat: 44, generation: 1,
        }, tokio::time::Instant::now()));
        assert!(!eligible_invite(1, false, &pending, &retired, 2, 45));
        assert!(!eligible_invite(1, false, &pending, &retired, 3, 44));
        assert!(!eligible_invite(1, true, &pending, &retired, 3, 55));
        assert!(!eligible_invite(1, false, &pending, &retired, 3, 88));
        assert!(eligible_invite(1, false, &pending, &retired, 3, 55));
        assert!(FriendResult::classify(Ok(0)).value().is_err());
    }

    #[test]
    fn w40_proven_retired_chat_ids_survive_unrelated_terminal_noise_and_reconnect_resets() {
        let mut retired = RetiredChats::default();
        retired.remember(55);
        for id in 100..100 + MAX_SUPERSEDED as u64 + 10 {
            retired.observe_unbound_end(id);
        }
        assert_eq!(retired.unbound.len(), MAX_SUPERSEDED);
        assert!(!retired.admits_receipt(55));
        assert!(!retired.admits_receipt(173));
        assert!(!retired.admits_receipt(0));
        assert!(retired.admits_receipt(56));
        retired.remember(173);
        assert!(retired.known.contains(&173));
        assert!(!retired.unbound.contains(&173));
        let fresh = RetiredChats::default();
        assert!(fresh.admits_receipt(55));
    }

    // Synthetic reducer/actor fixtures: no actual connection, ringtone, audio
    // worker or timer. Seed the already-admitted ticket and its exact deadline.
    fn m28k_seed_invite(runner: &mut Runner, machine: &mut Machine, session: VoiceSessionScope,
        peer: SteamId, chat: u64, expires: tokio::time::Instant) -> VoiceInviteTicket {
        let _ = machine.handle_session(session, Input::Notice(Notice::CallRequested { from: peer, voice_chat: chat }));
        let ticket = machine.invitation(peer).unwrap();
        runner.pending.insert(peer, PendingInvite { ticket, expires });
        ticket
    }

    #[test]
    fn m28k_invite_deadline_precedes_queued_accept_decline_and_wire_replay() {
        for decline in [false, true] {
            let session = VoiceSessionScope { account: 1, epoch: 7 };
            let mut machine = Machine::new(1, VoiceSettings::default());
            machine.bind_session(session);
            let (mut runner, mut rx, seen) = offline_friend_runner(session.epoch);
            let deadline = tokio::time::Instant::now();
            let expired = m28k_seed_invite(&mut runner, &mut machine, session, 2, 44, deadline);
            let other = m28k_seed_invite(&mut runner, &mut machine, session, 3, 45, deadline + RING_TIMEOUT);
            assert_eq!(runner.invite_due(), Some(deadline));
            assert!(runner.current_invite_at(&machine, session, expired, deadline - Duration::from_millis(1)));
            assert!(!runner.current_invite_at(&machine, session, expired, deadline));

            // No timer wake is needed for this exact actor op to reject a
            // stale click. No AnswerCall, new scope or collateral removal.
            runner.op(&mut machine, session, if decline { VoiceOp::Decline(expired) } else { VoiceOp::Accept(expired) });
            assert!(machine.call_scope().is_none() && !machine.microphone_authorized());
            assert!(machine.invitation(2).is_none());
            assert_eq!(machine.invitation(3), Some(other));
            assert!(runner.retired.contains(&44));
            assert!(rx.try_recv().is_err());
            runner.notice_at(&mut machine, session,
                Wire::Call(Notice::CallRequested { from: 2, voice_chat: 44 }), deadline, deadline);
            assert!(machine.invitation(2).is_none());
            let replacement = m28k_seed_invite(&mut runner, &mut machine, session, 2, 46, deadline + RING_TIMEOUT);
            runner.retire_invite(&mut machine, session, expired);
            runner.notice_at(&mut machine, session, Wire::Call(Notice::Ended { voice_chat: 44 }), deadline, deadline);
            assert_eq!(machine.invitation(2), Some(replacement));
            assert!(!runner.current_invite_at(&machine, session, expired, deadline));
            assert_eq!(runner.invite_due(), Some(deadline + RING_TIMEOUT));
            assert!(runner.expire_invites(&mut machine, deadline + RING_TIMEOUT));
            runner.publish(&mut machine); // no invitation or call remains
            assert!(machine.state().incoming_tickets.is_empty());
            assert!(runner.pending.is_empty() && runner.invite_due().is_none());
            assert!(runner.retired.contains(&45) && runner.retired.contains(&46));
            assert!(rx.try_recv().is_err());
            assert!(!seen.lock().unwrap().iter().any(|e| matches!(e, Event::VoiceScope(Some(_)))));
        }
    }

    #[test]
    fn m28k_retiring_invites_preserves_only_pinned_room_lease_and_failed_join_stays_muted() {
        for expired in [false, true] {
            let session = VoiceSessionScope { account: 1, epoch: 9 };
            let mut machine = Machine::new(session.account, VoiceSettings::default());
            machine.bind_session(session);
            let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
            let now = tokio::time::Instant::now();
            let incoming = m28k_seed_invite(&mut runner, &mut machine, session, 2, 52,
                if expired { now } else { now + RING_TIMEOUT });
            // The actual JoinRoom mailbox sets this exact registry lease
            // immediately before Runner::op. No CallScope exists yet.
            let groups = w52_room_permission(&mut runner);
            let lease = groups.voice_room_lease(3, 4).unwrap();
            let ticket = VoiceRoomTicket { session, group: 3, room: 4, lease };
            if expired { assert!(runner.expire_invites(&mut machine, now)); }
            else { runner.drop_other_invites(&mut machine, session, None); }
            assert!(runner.allows_room(3, 4));
            assert_eq!(runner.room_lease, Some((3, 4, lease)));
            assert!(machine.state().incoming_tickets.is_empty());
            assert!(runner.retired.contains(&incoming.voice_chat));
            // Pure reducer setup, real absent-CM Join settlement. No
            // Action::Connect is executed, so no device or network is opened.
            assert_eq!(machine.handle_session(session, Input::Op(VoiceOp::JoinRoom { group: 3, room: 4 })), [Action::Connect]);
            let call = machine.call_scope().unwrap();
            let (delivery, receipt) = RoomJoinDelivery::new(ticket);
            runner.preparing_join = Some((call, delivery.bind(call).unwrap()));
            w52_room_await_join(&mut machine, call);
            runner.start_room_join(call);
            let Ok(Msg::RoomJoinSettled(origin, result, delivery)) = rx.try_recv() else { panic!("synthetic Join receipt") };
            assert_eq!(origin, call);
            assert_eq!(result, RoomJoinResult::NotSent);
            runner.room_join_settled(&mut machine, origin, result, delivery);
            assert_eq!(receipt.status_for(ticket), Some(RoomJoinStatus::Rejected(Some(call))));
            assert!(machine.call_scope().is_none() && machine.muted() && !machine.microphone_authorized());
            assert!(runner.room_lease.is_none() && runner.capture_ticket.is_none());
            runner.deliver(&mut machine, call, Input::Engine(voice::EngineEvent::MediaBack));
            runner.deliver(&mut machine, call, Input::Reply(Reply::Reported(Ok(()))));
            assert!(machine.call_scope().is_none() && !machine.microphone_authorized());
            assert!(rx.try_recv().is_err());
        }
    }

    #[test]
    fn m28k_delayed_ingress_never_refreshes_deadline_and_failed_fresh_answer_stays_retired() {
        let session = VoiceSessionScope { account: 1, epoch: 8 };
        let mut machine = Machine::new(1, VoiceSettings::default());
        machine.bind_session(session);
        let (mut runner, mut rx, _) = offline_friend_runner(session.epoch);
        let at = tokio::time::Instant::now();
        let expired = || Wire::Call(Notice::CallRequested { from: 2, voice_chat: 50 });
        runner.notice_at(&mut machine, session, expired(), at, at + RING_TIMEOUT);
        runner.notice_at(&mut machine, session, expired(), at + RING_TIMEOUT, at + RING_TIMEOUT);
        assert!(runner.retired.contains(&50));
        assert!(machine.state().incoming_tickets.is_empty() && runner.pending.is_empty());
        assert!(rx.try_recv().is_err());

        let fresh = m28k_seed_invite(&mut runner, &mut machine, session, 2, 51, at + RING_TIMEOUT);
        runner.op(&mut machine, session, VoiceOp::Accept(fresh));
        let call = machine.call_scope().unwrap();
        assert!(machine.muted() && !machine.microphone_authorized());
        let Ok(Msg::FriendOpened(origin, FriendOpen::Answer(chat), result)) = rx.try_recv() else {
            panic!("expected the synthetic absent-transport answer result");
        };
        assert_eq!(origin, call);
        assert_eq!(chat, 51);
        assert!(matches!(result, FriendResult::NotSent));
        runner.friend_opened(&mut machine, origin, FriendOpen::Answer(chat), result);
        assert!(machine.call_scope().is_none() && !machine.microphone_authorized());
        assert!(runner.retired.contains(&51));
        runner.notice_at(&mut machine, session, Wire::Call(Notice::CallRequested {from: 2, voice_chat: 51}), at, at);
        assert!(machine.state().incoming_tickets.is_empty());
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn ui_w18_actor_pending_and_machine_must_match_before_invite_side_effects() {
        let session = VoiceSessionScope { account: 1, epoch: 1 };
        let mut machine = Machine::new(1, VoiceSettings::default());
        machine.bind_session(session);
        let incoming = |machine: &mut Machine, voice_chat| {
            machine.handle_session(session, Input::Notice(Notice::CallRequested { from: 2, voice_chat }));
            machine.invitation(2).unwrap()
        };
        let a = incoming(&mut machine, 44);
        machine.handle_session(session, Input::Notice(Notice::Ended { voice_chat: 44 }));
        let b = incoming(&mut machine, 45);
        let now = tokio::time::Instant::now();
        let pending = BTreeMap::from([(2, PendingInvite::new(b, now))]);
        assert!(!invite_matches(&machine, &pending, session, a));
        assert!(!invite_matches(&machine, &BTreeMap::from([(2, PendingInvite::new(a, now))]), session, b));
        assert!(!invite_matches(&machine, &pending, session, VoiceInviteTicket { generation: a.generation, ..b }));
        assert!(!invite_matches(&machine, &pending, VoiceSessionScope { epoch: 2, ..session }, b));
        assert!(invite_matches(&machine, &pending, session, b));
        machine.handle_session(session, Input::Op(VoiceOp::Decline(b)));
        assert!(!invite_matches(&machine, &pending, session, b));
    }

    #[test]
    fn voice_runner_unknown_ptt_is_not_an_open_mic_fallback() {
        let mut settings = VoiceSettings {
            push_to_talk: true,
            push_to_talk_key: "unsupported test key".into(),
            ..Default::default()
        };
        assert!(!ptt_config_valid(&settings));
        assert_eq!(
            configured_ptt(&settings).as_deref(),
            Some("unsupported test key")
        );
        settings.push_to_talk_key = "Space".into();
        assert!(ptt::known("Space")); // existing protocol/saved-key vocabulary
        assert_eq!(ptt_config_valid(&settings), !cfg!(target_os = "linux"));
        assert_eq!(configured_ptt(&settings).as_deref(), Some("Space"));

        settings.push_to_talk = false;
        assert!(ptt_config_valid(&settings));
        assert!(configured_ptt(&settings).is_none());
    }

    #[test]
    fn ui_w22_linux_input_assignability_differs_from_protocol_recognition() {
        for key in ["A", "Space", "Tab", "F1", "F2"] {
            assert!(ptt::known(key), "{key}");
            assert!(!linux_ptt_key_assignable(key, false), "{key}");
            assert!(!linux_ptt_key_assignable(key, true), "{key}");
        }
        for key in ["V", "Mouse4", "Mouse5"] {
            assert!(linux_ptt_key_assignable(key, false), "{key}");
            assert!(linux_ptt_key_assignable(key, true), "{key}");
        }
        for &key in ptt::PAD_KEYS {
            assert!(!ptt::root_assignable(key), "{key}");
            assert!(!linux_ptt_key_assignable(key, false), "{key}");
            assert!(linux_ptt_key_assignable(key, true), "{key}");
            assert_eq!(native_ptt_key_assignable(key),
                cfg!(all(target_os = "linux", target_arch = "aarch64")) || cfg!(not(target_os = "linux")));
        }
        assert!(!linux_ptt_key_assignable("v", true));
        assert!(!linux_ptt_key_assignable("unsupported test key", true));
    }

    #[test]
    fn ui_w22_ptt_mode_and_key_edits_share_the_consent_policy() {
        use VoiceSettingsChange::{PushToTalk, PushToTalkKey};
        let mut settings = VoiceSettings {
            push_to_talk: true,
            push_to_talk_key: "Space".into(),
            ..Default::default()
        };
        assert!(ptt_edit_valid(&settings, &PushToTalk(false)));
        assert_eq!(ptt_edit_valid(&settings, &PushToTalk(true)), ptt_config_valid(&settings));
        assert_eq!(ptt_edit_valid(&settings, &PushToTalkKey("Space".into())), ptt_config_valid(&settings));
        assert!(!ptt_edit_valid(&settings, &PushToTalkKey("unknown".into())));
        assert_eq!(settings.push_to_talk_key, "Space");
        for key in ["V", "Mouse4", "Mouse5"] {
            assert!(ptt_edit_valid(&settings, &PushToTalkKey(key.into())));
            settings.push_to_talk_key = key.into();
            assert!(ptt_edit_valid(&settings, &PushToTalk(true)));
            assert!(ptt_config_valid(&settings));
            assert_eq!(configured_ptt(&settings).as_deref(), Some(key));
        }
    }

    #[test]
    fn voice_runner_offline_emits_unavailable_not_fake_calls_or_audio() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let test_sink = events.clone();
        let sink: Sink = Arc::new(move |e| test_sink.lock().unwrap().push(e));
        offline(VoiceOp::ListDevices, &sink);
        offline(VoiceOp::Accept(VoiceInviteTicket { session: VoiceSessionScope { account: 1, epoch: 1 }, peer: 2, voice_chat: 44, generation: 1 }), &sink);
        offline(VoiceOp::SetMuted(false), &sink);
        let events = events.lock().unwrap();
        assert!(matches!(events.as_slice(), [
            Event::Voice(VoiceEvent::Devices { inputs, outputs }),
            Event::Voice(VoiceEvent::Ended(CallEnd::Failed(_))),
        ] if inputs.is_empty() && outputs.is_empty()));
    }
}
