//! Local receipts for a single, explicit text send. No message data or retry queue.
use crate::{Client, ClientTx, Command, Event, Sink, session};
use std::sync::{
    Arc, RwLock,
    atomic::{AtomicU8, AtomicU64, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Pending,
    Accepted,
    Unconfirmed,
}

/// Stable recipient carried by a single explicit send, not its display name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Friend(u64),
    Group { group: u64, room: u64 },
}

impl Target {
    fn for_text(command: &Command) -> Option<Self> {
        match command {
            Command::SendMessage { to, .. } if *to != 0 => Some(Self::Friend(*to)),
            Command::SendGroupMessage { group_id, chat_id, .. } if *group_id != 0 && *chat_id != 0 => {
                Some(Self::Group { group: *group_id, room: *chat_id })
            }
            _ => None,
        }
    }

    fn acknowledges(self, owner: u64, event: &Event) -> bool {
        match (self, event) {
            (Self::Friend(friend), Event::Message(m)) => m.from == owner && m.friend == friend,
            (Self::Group { group, room }, Event::GroupMessage(m)) => {
                m.from == owner && m.group_id == group && m.chat_id == room
            }
            _ => false,
        }
    }
}

pub struct Receipt {
    owner: u64,
    target: Option<Target>,
    id: u64,
    admitted: bool,
    result: Arc<AtomicU8>,
}

impl Receipt {
    pub fn attempt_id(&self) -> u64 {
        self.id
    }

    pub fn matches(&self, owner: u64, target: Target) -> bool {
        self.owner == owner && self.target == Some(target)
    }

    /// Local engine admission only: never an acceptance or delivery result.
    pub fn admitted(&self) -> bool {
        self.admitted
    }

    pub fn status(&self) -> Status {
        match self.result.load(Ordering::Acquire) {
            0 => Status::Pending,
            1 => Status::Accepted,
            _ => Status::Unconfirmed,
        }
    }

    pub fn disconnect(&self) {
        let _ = self.result.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
    }
}

static ORDER: AtomicU64 = AtomicU64::new(1);
fn order() -> u64 {
    ORDER.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn may_invite(me: u64, owner: u64, friend: u64, relation: Option<model::Relationship>) -> bool {
    owner != 0 && owner == me && friend != 0 && friend != owner && relation == Some(model::Relationship::Friend)
}

/// Relationship restrictions for peer-facing UI, separate from content filtering.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerRestriction {
    WrongSession,
    Offline,
    UnknownRelationship,
    Blocked,
    Ignored,
}

impl PeerRestriction {
    /// A short, public-safe reason. Never include an ID or the roster.
    pub fn label(self) -> &'static str {
        match self {
            Self::WrongSession => i18n::t!("Current account unavailable"),
            Self::Offline => i18n::t!("Unavailable offline"),
            Self::UnknownRelationship => i18n::t!("Relationship not verified"),
            Self::Blocked => i18n::t!("Blocked by you"),
            Self::Ignored => i18n::t!("Ignored by you"),
        }
    }
}

/// Require the current authenticated Friends observation before consulting
/// its rows. Raw Friends can outlive a disconnect or precede typed readback.
/// A successful relationship lookup does not grant any action's permissions.
pub fn current_peer_relationship(
    state: &crate::State,
    owner: model::SteamId,
    peer: model::SteamId,
) -> Result<model::Relationship, PeerRestriction> {
    use model::Relationship;
    if crate::family::viewer(state) != Some(owner) || peer == 0 || peer == owner {
        return Err(PeerRestriction::WrongSession);
    }
    if !state.online() {
        return Err(PeerRestriction::Offline);
    }
    if !state.friend_request_roster_ready() {
        return Err(PeerRestriction::UnknownRelationship);
    }
    match state.friends.get(&peer).copied() {
        Some(Relationship::Blocked) => Err(PeerRestriction::Blocked),
        Some(Relationship::Ignored) => Err(PeerRestriction::Ignored),
        Some(Relationship::Other(_)) | None => Err(PeerRestriction::UnknownRelationship),
        Some(relation) => Ok(relation),
    }
}

/// Local admission only. Queued is not a transport or delivery acknowledgment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerReceipt {
    Queued, WrongSession, RelationshipRestricted(PeerRestriction), NotFriend,
    PeerUnavailable, Unsupported, QueueClosed,
}

impl Client {
    /// Submit a direct message or invite only against a verified UI snapshot.
    /// Returns synchronously and does not put refused commands on either queue.
    pub fn queue_peer_checked(&self, state: &crate::state::State, owner: u64, command: Command) -> PeerReceipt {
        let peer = match &command {
            Command::SendMessage { to, .. } => *to,
            Command::InviteToLobby { owner: sender, friend, app_id, lobby } if *sender == owner && *app_id != 0 && *lobby != 0 => *friend,
            Command::InviteToChatGroup { owner: sender, friend, group_id, .. } if *sender == owner && *group_id != 0 => *friend,
            _ => return PeerReceipt::Unsupported,
        };
        let relationship = match current_peer_relationship(state, owner, peer) {
            Ok(relationship) => relationship,
            Err(PeerRestriction::WrongSession | PeerRestriction::Offline) => return PeerReceipt::WrongSession,
            Err(reason) => return PeerReceipt::RelationshipRestricted(reason),
        };
        if !may_invite(state.steam_id, owner, peer, Some(relationship)) {
            return PeerReceipt::NotFriend;
        }
        if !state.personas.get(&peer).is_some_and(|p| p.steam_id == peer &&
            !matches!(p.state, model::PersonaState::Offline | model::PersonaState::Invisible)) {
            return PeerReceipt::PeerUnavailable;
        }
        let queued = match &self.tx {
            ClientTx::Custom(tx) => tx.send(command).is_ok(),
            ClientTx::Engine(tx, inbox) => {
                let target = Target::for_text(&command);
                let mut queued = session::Queued::new(command, inbox);
                if let Some(target) = target {
                    // Bind admitted text to the account and peer as well as its queue stamp.
                    queued.chat = Some(Attempt::new(owner, Some(target), || {}).0);
                }
                tx.send(queued).is_ok()
            }
        };
        if queued { PeerReceipt::Queued } else { PeerReceipt::QueueClosed }
    }
}

pub(crate) fn stamp(cmd: &Command) -> Option<u64> {
    matches!(cmd, Command::SendMessage { .. } | Command::SendGroupMessage { .. }
        | Command::SendChatAttachment { .. } | Command::InviteToChatGroup { .. }
        | Command::InviteToLobby { .. }
        // A profile write queued before disconnect must not run on a new transport.
        | Command::SaveProfileInfo(_) | Command::SaveProfilePrivacy(_) | Command::UploadAvatar { .. } | Command::EquipProfileItem { .. }
        | Command::SetBackgroundFullScreen { .. } | Command::SetProfileTheme(_) | Command::SetFavoriteBadge { .. }).then(order)
}

pub(crate) struct Attempt {
    owner: u64,
    target: Option<Target>,
    issued: u64,
    result: Arc<AtomicU8>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Attempt {
    fn new(owner: u64, target: Option<Target>, wake: impl Fn() + Send + Sync + 'static) -> (Self, Receipt) {
        let result = Arc::new(AtomicU8::new(0));
        let issued = order();
        (
            Self {
                owner,
                target,
                issued,
                result: result.clone(),
                wake: Box::new(wake),
            },
            Receipt { owner, target, id: issued, admitted: false, result },
        )
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        // Closed channel, discarded command, cancelled task or no usable RPC reply.
        if self.result.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire).is_ok() {
            (self.wake)();
        }
    }
}

impl Client {
    /// Keep the existing editable-after-submit behavior. A closed queue is
    /// not a send. Successful enqueue is not a server acknowledgment.
    pub fn queue_chat_text(&self, owner: u64, command: Command) -> bool {
        let Some(target) = Target::for_text(&command) else { return false };
        if owner == 0 || target == Target::Friend(owner) {
            return false;
        }
        match &self.tx {
            ClientTx::Custom(tx) => tx.send(command).is_ok(),
            ClientTx::Engine(tx, inbox) => {
                let (attempt, _) = Attempt::new(owner, Some(target), || {});
                let mut queued = session::Queued::new(command, inbox);
                if !queued.text_eligible(owner) { return false; }
                queued.chat = Some(attempt);
                tx.send(queued).is_ok()
            }
        }
    }

    /// The only supported inputs are SendMessage and SendGroupMessage.
    /// Acceptance means the sending RPC returned OK, never delivery or read.
    pub fn send_chat_tracked(&self, owner: u64, command: Command, wake: impl Fn() + Send + Sync + 'static) -> Receipt {
        let target = Target::for_text(&command);
        let (attempt, mut receipt) = Attempt::new(owner, target, wake);
        if owner != 0
            && target.is_some_and(|t| t != Target::Friend(owner))
            && let ClientTx::Engine(tx, inbox) = &self.tx
        {
            let mut queued = session::Queued::new(command, inbox);
            if !queued.text_eligible(owner) { return receipt; }
            queued.chat = Some(attempt);
            receipt.admitted = tx.send(queued).is_ok();
        }
        receipt
    }
}

/// Installed before publishing an online login/reconnect. Queued sends made
/// against a previous connection cannot migrate onto this one.
pub(crate) struct Window {
    floor: u64,
    live: Arc<RwLock<Option<Vec<std::sync::Weak<AtomicU8>>>>>,
}

impl Window {
    pub(crate) fn new() -> Self {
        Self {
            floor: order(),
            live: Arc::new(RwLock::new(Some(Vec::new()))),
        }
    }

    pub(crate) fn current(&self, issued: u64, online: bool) -> bool {
        online && issued > self.floor
    }

    // Resolve outstanding sends before the link transition. A late callback
    // cannot both acknowledge a message and trigger the disconnect warning.
    pub(crate) fn disconnect(&self, output: &Sink) {
        let pending = self.live.write().unwrap_or_else(|e| e.into_inner()).take();
        let mut warn = false;
        for result in pending.into_iter().flatten().filter_map(|weak| weak.upgrade()) {
            warn |= result.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire).is_ok();
        }
        if warn {
            output(Event::ChatTextUnconfirmed);
        }
    }

    pub(crate) fn sink(&self, attempt: Option<Attempt>, owner: u64, online: bool, output: &Sink) -> Option<Sink> {
        let Some(attempt) = attempt else { return Some(output.clone()) };
        if owner != attempt.owner || !self.current(attempt.issued, online) || attempt.result.load(Ordering::Acquire) != 0 {
            return None;
        }
        {
            let mut guard = self.live.write().ok()?;
            let pending = guard.as_mut()?;
            pending.retain(|weak| weak.upgrade().is_some_and(|r| r.load(Ordering::Acquire) == 0));
            pending.push(Arc::downgrade(&attempt.result));
        }
        let live = self.live.clone();
        let output = output.clone();
        // Only this RPC has this closure. Incoming echoes, unrelated errors
        // and other sends continue to use the regular login-scoped sink.
        Some(Arc::new(move |event| {
            let Ok(guard) = live.read() else { return };
            if guard.is_none() {
                return;
            }
            let accepted = attempt.target.is_some_and(|target| target.acknowledges(owner, &event));
            // This is the isolated RPC sink, never an incoming-message subscription.
            // An unrelated echo cannot accept (or consume) the pending attempt.
            if !accepted && !matches!(&event, Event::Error(_) | Event::ChatTextUnconfirmed) {
                return;
            }
            let status = if accepted { 1 } else { 2 };
            if attempt
                .result
                .compare_exchange(0, status, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                output(if accepted { event } else { Event::ChatTextUnconfirmed });
                drop(guard);
                (attempt.wake)();
            }
        }))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        self.live.write().unwrap_or_else(|e| e.into_inner()).take();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn n03_n04_chat_delivery_blocks_invites_to_blocked_or_offline_peers() {
        use model::{Persona, PersonaState, Relationship};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = Client::from_sender(tx);
        let mut state = crate::state::State::default();
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        state.apply(&Event::Link(crate::Link::Online));
        for (revision, (relation, presence, receipt)) in [
            (Relationship::Blocked, PersonaState::Online,
                PeerReceipt::RelationshipRestricted(PeerRestriction::Blocked)),
            (Relationship::Ignored, PersonaState::Online,
                PeerReceipt::RelationshipRestricted(PeerRestriction::Ignored)),
            (Relationship::Friend, PersonaState::Invisible, PeerReceipt::PeerUnavailable),
            (Relationship::Friend, PersonaState::Offline, PeerReceipt::PeerUnavailable),
        ].into_iter().enumerate() {
            state.apply(&Event::Friends(vec![(8, relation)]));
            let roster = session::fixture_library_friend_roster(7, 11, revision as u64 + 1, &state.friends);
            state.apply(&Event::FriendRequestRoster(roster));
            state.personas.insert(8, Persona { steam_id: 8, state: presence, ..Default::default() });
            for command in [Command::SendMessage { to: 8, text: String::new() },
                Command::InviteToLobby { owner: 7, friend: 8, app_id: 1, lobby: 2 }] {
                assert_eq!(client.queue_peer_checked(&state, 7, command), receipt);
                assert!(rx.try_recv().is_err());
            }
        }
    }

    #[test]
    fn m26l_peer_relationship_retires_on_offline_switch_and_raw_refresh() {
        use model::Relationship;
        use PeerRestriction::*;
        let mut state = crate::State::default();
        let publish = |state: &mut crate::State, owner, epoch, revision, relation| {
            state.apply(&Event::Friends(vec![(8, relation)]));
            assert_eq!(current_peer_relationship(state, owner, 8), Err(UnknownRelationship));
            let roster = session::fixture_library_friend_roster(owner, epoch, revision, &state.friends);
            state.apply(&Event::FriendRequestRoster(roster.clone()));
            roster
        };
        state.apply(&Event::LoggedIn { steam_id: 7, account: "fixture-one".into() });
        state.apply(&Event::LaunchEpoch { owner: 7, epoch: 11 });
        state.apply(&Event::Link(crate::Link::Online));
        assert_eq!(current_peer_relationship(&state, 7, 8), Err(UnknownRelationship));

        let blocked = publish(&mut state, 7, 11, 1, Relationship::Blocked);
        assert_eq!(current_peer_relationship(&state, 7, 8), Err(Blocked));
        publish(&mut state, 7, 11, 2, Relationship::Ignored);
        assert_eq!(current_peer_relationship(&state, 7, 8), Err(Ignored));
        publish(&mut state, 7, 11, 3, Relationship::Friend);
        assert_eq!(current_peer_relationship(&state, 7, 8), Ok(Relationship::Friend));
        assert_eq!(current_peer_relationship(&state, 7, 9), Err(UnknownRelationship));
        publish(&mut state, 7, 11, 4, Relationship::Other(99));
        assert_eq!(current_peer_relationship(&state, 7, 8), Err(UnknownRelationship));

        state.apply(&Event::Link(crate::Link::Offline));
        assert_eq!(current_peer_relationship(&state, 7, 8), Err(Offline));
        state.apply(&Event::LoggedIn { steam_id: 9, account: "fixture-two".into() });
        state.apply(&Event::LaunchEpoch { owner: 9, epoch: 12 });
        state.apply(&Event::Link(crate::Link::Online));
        state.apply(&Event::FriendRequestRoster(blocked));
        assert_eq!(current_peer_relationship(&state, 7, 8), Err(WrongSession));
        assert_eq!(current_peer_relationship(&state, 9, 8), Err(UnknownRelationship));
        publish(&mut state, 9, 12, 1, Relationship::Friend);
        assert_eq!(current_peer_relationship(&state, 9, 8), Ok(Relationship::Friend));
    }

    #[test]
    fn stale_queue_and_other_owner_cannot_reach_rpc() {
        let output: Sink = Arc::new(|_| panic!("unexpected dispatch"));
        let (old, receipt) = Attempt::new(4, None, || {});
        let window = Window::new();
        assert!(window.sink(Some(old), 4, true, &output).is_none());
        assert_eq!(receipt.status(), Status::Unconfirmed);
        for (owner, online) in [(5, true), (4, false)] {
            let (ticket, receipt) = Attempt::new(4, None, || {});
            assert!(window.sink(Some(ticket), owner, online, &output).is_none());
            assert_eq!(receipt.status(), Status::Unconfirmed);
        }
    }

    #[test]
    fn disconnect_reports_pending_once_and_separates_rpc_errors() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |e| tx.send(e).unwrap());
        let window = Window::new();
        let (a, first) = Attempt::new(5, None, || {});
        let (b, second) = Attempt::new(5, None, || {});
        let send = window.sink(Some(a), 5, true, &output).unwrap();
        let late = window.sink(Some(b), 5, true, &output).unwrap();
        send(Event::Error("mock".into()));
        assert!(matches!(rx.try_recv(), Ok(Event::ChatTextUnconfirmed)));
        window.disconnect(&output);
        window.disconnect(&output);
        late(Event::Error("late".into()));
        assert_eq!(first.status(), Status::Unconfirmed);
        assert_eq!(second.status(), Status::Unconfirmed);
        assert!(matches!(rx.try_recv(), Ok(Event::ChatTextUnconfirmed)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w11_tracked_rpc_readback_is_owner_recipient_and_attempt_scoped() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |e| tx.send(e).unwrap());
        let window = Window::new();
        let (t1, direct) = Attempt::new(5, Some(Target::Friend(8)), || {});
        let (t2, same_peer) = Attempt::new(5, Some(Target::Friend(8)), || {});
        let (t3, group) = Attempt::new(5, Some(Target::Group { group: 8, room: 9 }), || {});
        let (t4, other_group) = Attempt::new(5, Some(Target::Group { group: 8, room: 9 }), || {});
        assert_ne!(direct.attempt_id(), same_peer.attempt_id());
        assert!(direct.matches(5, Target::Friend(8)));
        assert!(!direct.matches(6, Target::Friend(8)));
        assert!(!direct.matches(5, Target::Group { group: 8, room: 9 }));
        let send = window.sink(Some(t1), 5, true, &output).unwrap();
        let other = window.sink(Some(t2), 5, true, &output).unwrap();
        let grouped = window.sink(Some(t3), 5, true, &output).unwrap();
        let grouped_late = window.sink(Some(t4), 5, true, &output).unwrap();
        let group_message = |group_id, chat_id| Event::GroupMessage(model::GroupMessage {
            group_id, chat_id, from: 5, text: "fixture".into(), time: 0, ordinal: 0,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: Vec::new(), mentioned_me: false, media: Vec::new(),
        });
        let message = |friend, from| Event::Message(model::ChatMessage {
            friend, from, time: 0, text: "fixture".into(),
            invite: None, group_invite: None, media: Vec::new(),
        });
        send(message(99, 5));
        send(message(8, 6));
        grouped(message(8, 5));
        grouped(group_message(8, 99));
        grouped(group_message(99, 9));
        assert_eq!(direct.status(), Status::Pending);
        assert_eq!(group.status(), Status::Pending);
        assert!(rx.try_recv().is_err());
        send(message(8, 5));
        assert_eq!(direct.status(), Status::Accepted);
        assert_eq!(same_peer.status(), Status::Pending);
        assert!(matches!(rx.try_recv(), Ok(Event::Message(_))));
        grouped(group_message(8, 9));
        assert_eq!(group.status(), Status::Accepted);
        assert_eq!(other_group.status(), Status::Pending);
        assert!(matches!(rx.try_recv(), Ok(Event::GroupMessage(_))));
        window.disconnect(&output);
        assert_eq!(same_peer.status(), Status::Unconfirmed);
        assert_eq!(group.status(), Status::Accepted);
        assert_eq!(other_group.status(), Status::Unconfirmed);
        grouped_late(group_message(8, 9));
        assert_eq!(other_group.status(), Status::Unconfirmed);
        other(message(8, 5));
        assert_eq!(same_peer.status(), Status::Unconfirmed);
        assert!(matches!(rx.try_recv(), Ok(Event::ChatTextUnconfirmed)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w52_local_group_refusal_is_reported_once_and_cannot_be_accepted_late() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |e| tx.send(e).unwrap());
        let window = Window::new();
        let wake = Arc::new(AtomicU8::new(0));
        let woke = wake.clone();
        let target = Some(Target::Group { group: 7, room: 8 });
        let (attempt, receipt) = Attempt::new(5, target, move || { woke.fetch_add(1, Ordering::AcqRel); });
        let output_for_send = window.sink(Some(attempt), 5, true, &output).unwrap();
        output_for_send(Event::ChatTextUnconfirmed);
        assert_eq!(receipt.status(), Status::Unconfirmed);
        assert!(matches!(rx.try_recv(), Ok(Event::ChatTextUnconfirmed)));

        output_for_send(Event::ChatTextUnconfirmed);
        output_for_send(Event::GroupMessage(model::GroupMessage {
            group_id: 7, chat_id: 8, from: 5, text: "synthetic".into(), time: 1, ordinal: 1,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: Vec::new(), mentioned_me: false, media: Vec::new(),
        }));
        window.disconnect(&output);
        drop(output_for_send);
        assert_eq!(receipt.status(), Status::Unconfirmed);
        assert_eq!(wake.load(Ordering::Acquire), 1);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn w53_m44d_same_text_attempts_and_explicit_retry_keep_their_own_receipts() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let owner = 5;
        let target = Target::Group { group: 7, room: 8 };
        let body = "same explicit text";
        let attempt = || {
            let command = Command::SendGroupMessage {
                group_id: 7, chat_id: 8, text: body.into(),
            };
            Attempt::new(owner, Target::for_text(&command), || {})
        };
        let ack = |ordinal| Event::GroupMessage(model::GroupMessage {
            group_id: 7, chat_id: 8, from: owner, text: body.into(), time: 100, ordinal,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: Vec::new(), mentioned_me: false, media: Vec::new(),
        });
        let expect_ack = |ordinal| match rx.try_recv() {
            Ok(Event::GroupMessage(message)) => {
                assert_eq!((message.time, message.ordinal), (100, ordinal));
                assert_eq!(message.text, body);
            }
            _ => panic!("expected exactly this RPC's visible acceptance"),
        };

        let original = Window::new();
        let (first, first_receipt) = attempt();
        let (second, second_receipt) = attempt();
        let first = original.sink(Some(first), owner, true, &output).unwrap();
        let second = original.sink(Some(second), owner, true, &output).unwrap();
        assert!(first_receipt.matches(owner, target));
        assert!(second_receipt.matches(owner, target));
        assert!(first_receipt.attempt_id() < second_receipt.attempt_id());
        second(ack(2));
        expect_ack(2);
        assert_eq!(first_receipt.status(), Status::Pending);
        assert_eq!(second_receipt.status(), Status::Accepted);
        first(ack(1));
        expect_ack(1);
        assert_eq!(first_receipt.status(), Status::Accepted);
        first(ack(1));
        second(ack(2));
        assert!(rx.try_recv().is_err());

        let (refused, refused_receipt) = attempt();
        let refused = original.sink(Some(refused), owner, true, &output).unwrap();
        refused(Event::ChatTextUnconfirmed);
        assert!(matches!(rx.try_recv(), Ok(Event::ChatTextUnconfirmed)));
        refused(ack(3));
        assert_eq!(refused_receipt.status(), Status::Unconfirmed);
        assert!(rx.try_recv().is_err());

        let (interrupted, interrupted_receipt) = attempt();
        let interrupted = original.sink(Some(interrupted), owner, true, &output).unwrap();
        let (stale_queue, stale_receipt) = attempt();
        original.disconnect(&output);
        assert!(matches!(rx.try_recv(), Ok(Event::ChatTextUnconfirmed)));
        assert_eq!(interrupted_receipt.status(), Status::Unconfirmed);
        let reconnected = Window::new();
        assert!(reconnected.sink(Some(stale_queue), owner, true, &output).is_none());
        assert_eq!(stale_receipt.status(), Status::Unconfirmed);
        assert!(rx.try_recv().is_err(), "reconnect must not send or retry");

        // A new user action issues a new receipt even for the very same text.
        let (retry, retry_receipt) = attempt();
        assert!(stale_receipt.attempt_id() < retry_receipt.attempt_id());
        let retry = reconnected.sink(Some(retry), owner, true, &output).unwrap();
        refused(ack(3));
        interrupted(ack(4));
        assert_eq!(refused_receipt.status(), Status::Unconfirmed);
        assert_eq!(interrupted_receipt.status(), Status::Unconfirmed);
        assert_eq!(retry_receipt.status(), Status::Pending);
        assert!(rx.try_recv().is_err());
        retry(ack(5));
        expect_ack(5);
        reconnected.disconnect(&output);
        assert_eq!(retry_receipt.status(), Status::Accepted);
        assert_eq!(first_receipt.status(), Status::Accepted);
        assert_eq!(second_receipt.status(), Status::Accepted);
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn reconnect_same_room_number_in_other_group_keeps_attempts_separate() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |event| tx.send(event).unwrap());
        let owner = 5;
        let room = 8;
        let body = "same synthetic draft";
        let target = |group| Target::Group { group, room };
        let attempt = |group| {
            let cmd = Command::SendGroupMessage { group_id: group, chat_id: room, text: body.into() };
            Attempt::new(owner, Target::for_text(&cmd), || {})
        };
        let reply = |group_id, from, ordinal| Event::GroupMessage(model::GroupMessage {
            group_id, chat_id: room, from, time: 42, ordinal, text: body.into(),
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: Vec::new(), mentioned_me: false, media: Vec::new(),
        });

        let retired_window = Window::new();
        let (old, old_receipt) = attempt(7);
        let retired = retired_window.sink(Some(old), owner, true, &output).unwrap();
        let (queued, queued_receipt) = attempt(7);
        retired_window.disconnect(&output);
        assert!(matches!(rx.try_recv(), Ok(Event::ChatTextUnconfirmed)));
        assert_eq!(old_receipt.status(), Status::Unconfirmed);
        let live_window = Window::new();
        assert!(live_window.sink(Some(queued), owner, true, &output).is_none());
        assert_eq!(queued_receipt.status(), Status::Unconfirmed);

        // The user switched to another group with the same room number and
        // independently sent the same text. Nothing from A can settle B.
        let (other, other_receipt) = attempt(9);
        let other = live_window.sink(Some(other), owner, true, &output).unwrap();
        assert!(old_receipt.matches(owner, target(7)));
        assert!(!old_receipt.matches(owner, target(9)));
        assert!(other_receipt.matches(owner, target(9)));
        retired(reply(7, owner, 1));
        retired(reply(7, owner, 1));
        other(reply(7, owner, 1));
        other(reply(9, owner + 1, 2));
        assert_eq!(other_receipt.status(), Status::Pending);
        assert_eq!(old_receipt.status(), Status::Unconfirmed);
        assert!(rx.try_recv().is_err());

        other(reply(9, owner, 3));
        other(reply(9, owner, 3));
        assert_eq!(other_receipt.status(), Status::Accepted);
        assert!(matches!(rx.try_recv(), Ok(Event::GroupMessage(m))
            if (m.group_id, m.chat_id, m.ordinal) == (9, room, 3)));

        // Returning to A needs a new explicit send, not a replay of the old one.
        let (retry, retry_receipt) = attempt(7);
        let retry = live_window.sink(Some(retry), owner, true, &output).unwrap();
        assert_ne!(retry_receipt.attempt_id(), old_receipt.attempt_id());
        retired(reply(7, owner, 1));
        other(reply(7, owner, 1));
        retry(reply(9, owner, 3));
        assert_eq!(retry_receipt.status(), Status::Pending);
        assert!(rx.try_recv().is_err());
        retry(reply(7, owner, 4));
        retry(reply(7, owner, 4));
        live_window.disconnect(&output);
        assert_eq!(retry_receipt.status(), Status::Accepted);
        assert!(matches!(rx.try_recv(), Ok(Event::GroupMessage(m))
            if (m.group_id, m.chat_id, m.ordinal) == (7, room, 4)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn retired_connection_cannot_publish_an_old_error() {
        let output: Sink = Arc::new(|_| panic!("old callback escaped"));
        let window = Window::new();
        let (ticket, receipt) = Attempt::new(4, None, || {});
        let send = window.sink(Some(ticket), 4, true, &output).unwrap();
        drop(window);
        send(Event::Error("synthetic".into()));
        drop(send);
        assert_eq!(receipt.status(), Status::Unconfirmed);
    }

    #[test]
    fn may_invite_and_friend_list_enforce_block_and_ignore_boundaries() {
        use model::Relationship;
        assert!(may_invite(10, 10, 20, Some(Relationship::Friend)));
        for rel in [
            None,
            Some(Relationship::Blocked),
            Some(Relationship::Ignored),
            Some(Relationship::RequestRecipient),
            Some(Relationship::RequestInitiator),
        ] {
            assert!(!may_invite(10, 10, 20, rel));
        }
        assert!(!may_invite(10, 10, 10, Some(Relationship::Friend)));
        assert!(!may_invite(10, 99, 20, Some(Relationship::Friend)));
        assert!(!may_invite(0, 0, 20, Some(Relationship::Friend)));

        let mut state = crate::State::default();
        state.steam_id = 10;
        state.friends.insert(20, Relationship::Friend);
        state.friends.insert(21, Relationship::Blocked);
        state.friends.insert(22, Relationship::Ignored);
        state.friends.insert(23, Relationship::RequestRecipient);
        let ids: Vec<u64> = state.friend_list().into_iter().map(|p| p.steam_id).collect();
        assert_eq!(ids, vec![20]);
    }

    #[test]
    fn direct_chat_ordering_unread_count_and_reconnect_dedup() {
        let mut state = crate::State::default();
        state.steam_id = 10;
        let msg = |from: u64, time: u64, text: &str| model::ChatMessage {
            friend: 20,
            from,
            time,
            text: text.into(),
            invite: None,
            group_invite: None,
            media: Vec::new(),
        };

        // Out-of-order incoming messages sort chronologically and count unread once each.
        state.apply(&Event::Message(msg(20, 200, "second")));
        state.apply(&Event::Message(msg(20, 100, "first")));
        // Own message does not increment unread.
        state.apply(&Event::Message(msg(10, 250, "reply")));
        // Exact duplicate replay on reconnect does not duplicate or inflate unread.
        state.apply(&Event::Message(msg(20, 200, "second")));
        assert_eq!(state.unread.get(&20).copied(), Some(2));
        let texts: Vec<&str> = state.chats.get(&20).unwrap().iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, vec!["first", "second", "reply"]);

        // Reconnect history replay overlaps with existing messages and preserves newer live tail.
        state.apply(&Event::Message(msg(20, 300, "live-after-history")));
        assert_eq!(state.unread.get(&20).copied(), Some(3));
        state.apply(&Event::History {
            friend: 20,
            messages: vec![msg(20, 100, "first"), msg(20, 200, "second"), msg(10, 250, "reply")],
        });
        let texts: Vec<&str> = state.chats.get(&20).unwrap().iter().map(|m| m.text.as_str()).collect();
        assert_eq!(texts, vec!["first", "second", "reply", "live-after-history"]);
        assert_eq!(state.unread.get(&20).copied(), Some(3));
    }

    #[test]
    fn group_chat_reconnect_dedup_and_mute_unread_boundary() {
        let mut state = crate::State::default();
        state.steam_id = 10;
        state.apply(&Event::ChatGroups(vec![model::ChatGroup {
            id: 50,
            rooms: vec![
                model::ChatRoomChannel { id: 1, time_last_ack: 90, unread_muted: false, ..Default::default() },
                model::ChatRoomChannel { id: 2, time_last_ack: 90, unread_muted: true, ..Default::default() },
            ],
            ..Default::default()
        }]));
        let gmsg = |chat_id: u64, from: u64, time: u64, ordinal: u32, text: &str| model::GroupMessage {
            group_id: 50,
            chat_id,
            from,
            text: text.into(),
            time,
            ordinal,
            invite: None,
            group_invite: None,
            deleted: false,
            server_msg: None,
            reactions: Vec::new(),
            mentioned_me: false,
            media: Vec::new(),
        };

        // Unmuted room counts distinct ordinals and suppresses reconnect duplicates.
        state.apply(&Event::GroupMessage(gmsg(1, 20, 100, 2, "b")));
        state.apply(&Event::GroupMessage(gmsg(1, 20, 100, 1, "a")));
        state.apply(&Event::GroupMessage(gmsg(1, 20, 100, 2, "b")));
        // Muted room suppresses unread count while still storing messages.
        state.apply(&Event::GroupMessage(gmsg(2, 20, 100, 1, "muted")));

        let ordered: Vec<&str> = state.group_messages.get(&(50, 1)).unwrap().iter().map(|m| m.text.as_str()).collect();
        assert_eq!(ordered, vec!["a", "b"]);
        assert_eq!(state.chat_groups.get(&50).unwrap().channel(1).unwrap().unread, 2);
        assert_eq!(state.chat_groups.get(&50).unwrap().channel(2).unwrap().unread, 0);
        assert_eq!(state.total_unread(), 2);

        // Reconnect history replay keeps unique messages in ordinal order.
        state.apply(&Event::GroupHistory {
            group_id: 50,
            chat_id: 1,
            prepend: false,
            more: false,
            messages: vec![gmsg(1, 20, 100, 1, "a"), gmsg(1, 20, 100, 2, "b")],
        });
        assert_eq!(state.group_messages.get(&(50, 1)).unwrap().len(), 2);

        // Marking channel read clears unread count and returns ack timestamp.
        assert_eq!(state.mark_group_read(50, 1), Some(100));
        assert_eq!(state.total_unread(), 0);
    }

    #[test]
    fn closed_queue_and_offline_tracked_send_report_failure_without_hanging() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let closed = Client::from_sender(tx);
        assert!(!closed.queue_chat_text(10, Command::SendMessage { to: 20, text: "hi".into() }));
        assert!(!closed.queue_chat_text(0, Command::SendMessage { to: 20, text: "hi".into() }));

        let woke = Arc::new(AtomicU8::new(0));
        let woke_flag = woke.clone();
        let receipt = closed.send_chat_tracked(10, Command::SendMessage { to: 20, text: "hi".into() }, move || {
            woke_flag.fetch_add(1, Ordering::AcqRel);
        });
        assert_eq!(receipt.status(), Status::Unconfirmed);
        assert_eq!(woke.load(Ordering::Acquire), 1);
    }
}

#[test]
fn profile_batch_stale_queue_is_not_replayed() {
    let previous = Window::new();
    let badge = stamp(&Command::SetFavoriteBadge { badge: 9 }).unwrap();
    let privacy = stamp(&Command::SaveProfilePrivacy(Default::default())).unwrap();
    let next = Window::new();
    for issued in [badge, privacy] {
        assert!(previous.current(issued, true));
        assert!(!previous.current(issued, false));
        assert!(!next.current(issued, true));
    }
}
