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

pub struct Receipt(Arc<AtomicU8>);

impl Receipt {
    pub fn status(&self) -> Status {
        match self.0.load(Ordering::Acquire) {
            0 => Status::Pending,
            1 => Status::Accepted,
            _ => Status::Unconfirmed,
        }
    }

    pub fn disconnect(&self) {
        let _ = self.0.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
    }
}

static ORDER: AtomicU64 = AtomicU64::new(1);
fn order() -> u64 {
    ORDER.fetch_add(1, Ordering::Relaxed)
}

pub(crate) fn may_invite(me: u64, owner: u64, friend: u64, relation: Option<model::Relationship>) -> bool {
    owner != 0 && owner == me && friend != 0 && friend != owner && relation == Some(model::Relationship::Friend)
}

/// Local admission only. Queued is not a transport or delivery acknowledgment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerReceipt { Queued, WrongSession, NotFriend, PeerUnavailable, Unsupported, QueueClosed }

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
        if !state.online() || crate::family::viewer(state) != Some(owner) {
            return PeerReceipt::WrongSession;
        }
        if !may_invite(state.steam_id, owner, peer, state.friends.get(&peer).copied()) {
            return PeerReceipt::NotFriend;
        }
        if !state.personas.get(&peer).is_some_and(|p| p.steam_id == peer &&
            !matches!(p.state, model::PersonaState::Offline | model::PersonaState::Invisible)) {
            return PeerReceipt::PeerUnavailable;
        }
        let queued = match &self.tx {
            ClientTx::Custom(tx) => tx.send(command).is_ok(),
            ClientTx::Engine(tx, inbox) => {
                let direct = matches!(&command, Command::SendMessage { .. });
                let mut queued = session::Queued::new(command, inbox);
                if direct {
                    // Bind an admitted text to its owner as well as its queue stamp.
                    queued.chat = Some(Attempt::new(owner, || {}).0);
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
    issued: u64,
    result: Arc<AtomicU8>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl Attempt {
    fn new(owner: u64, wake: impl Fn() + Send + Sync + 'static) -> (Self, Receipt) {
        let result = Arc::new(AtomicU8::new(0));
        (
            Self {
                owner,
                issued: order(),
                result: result.clone(),
                wake: Box::new(wake),
            },
            Receipt(result),
        )
    }
}

impl Drop for Attempt {
    fn drop(&mut self) {
        // Closed channel, discarded command, cancelled task or no usable RPC reply.
        let _ = self.result.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire);
        (self.wake)();
    }
}

impl Client {
    /// Keep the existing editable-after-submit behavior. A closed queue is
    /// not a send. Successful enqueue is not a server acknowledgment.
    pub fn queue_chat_text(&self, owner: u64, command: Command) -> bool {
        if owner == 0 || !matches!(&command, Command::SendMessage { .. } | Command::SendGroupMessage { .. }) {
            return false;
        }
        match &self.tx {
            ClientTx::Custom(tx) => tx.send(command).is_ok(),
            ClientTx::Engine(tx, inbox) => {
                let (attempt, _) = Attempt::new(owner, || {});
                let mut queued = session::Queued::new(command, inbox);
                queued.chat = Some(attempt);
                tx.send(queued).is_ok()
            }
        }
    }

    /// The only supported inputs are SendMessage and SendGroupMessage.
    /// Acceptance means the sending RPC returned OK, never delivery or read.
    pub fn send_chat_tracked(&self, owner: u64, command: Command, wake: impl Fn() + Send + Sync + 'static) -> Receipt {
        let (attempt, receipt) = Attempt::new(owner, wake);
        if owner != 0
            && matches!(&command, Command::SendMessage { .. } | Command::SendGroupMessage { .. })
            && let ClientTx::Engine(tx, inbox) = &self.tx
        {
            let mut queued = session::Queued::new(command, inbox);
            queued.chat = Some(attempt);
            let _ = tx.send(queued);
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
            let accepted =
                matches!(&event, Event::Message(m) if m.from == owner) || matches!(&event, Event::GroupMessage(m) if m.from == owner);
            let status = if accepted { 1 } else { 2 };
            if attempt
                .result
                .compare_exchange(0, status, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                output(if accepted { event } else { Event::ChatTextUnconfirmed });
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
        for (relation, presence, receipt) in [
            (Relationship::Blocked, PersonaState::Online, PeerReceipt::NotFriend),
            (Relationship::Friend, PersonaState::Invisible, PeerReceipt::PeerUnavailable),
            (Relationship::Friend, PersonaState::Offline, PeerReceipt::PeerUnavailable),
        ] {
            state.friends.insert(8, relation);
            state.personas.insert(8, Persona { steam_id: 8, state: presence, ..Default::default() });
            for command in [Command::SendMessage { to: 8, text: String::new() },
                Command::InviteToLobby { owner: 7, friend: 8, app_id: 1, lobby: 2 }] {
                assert_eq!(client.queue_peer_checked(&state, 7, command), receipt);
                assert!(rx.try_recv().is_err());
            }
        }
    }

    #[test]
    fn stale_queue_and_other_owner_cannot_reach_rpc() {
        let output: Sink = Arc::new(|_| panic!("unexpected dispatch"));
        let (old, receipt) = Attempt::new(4, || {});
        let window = Window::new();
        assert!(window.sink(Some(old), 4, true, &output).is_none());
        assert_eq!(receipt.status(), Status::Unconfirmed);
        for (owner, online) in [(5, true), (4, false)] {
            let (ticket, receipt) = Attempt::new(4, || {});
            assert!(window.sink(Some(ticket), owner, online, &output).is_none());
            assert_eq!(receipt.status(), Status::Unconfirmed);
        }
    }

    #[test]
    fn disconnect_reports_pending_once_and_separates_rpc_errors() {
        let (tx, rx) = std::sync::mpsc::channel();
        let output: Sink = Arc::new(move |e| tx.send(e).unwrap());
        let window = Window::new();
        let (a, first) = Attempt::new(5, || {});
        let (b, second) = Attempt::new(5, || {});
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
    fn retired_connection_cannot_publish_an_old_error() {
        let output: Sink = Arc::new(|_| panic!("old callback escaped"));
        let window = Window::new();
        let (ticket, receipt) = Attempt::new(4, || {});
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
