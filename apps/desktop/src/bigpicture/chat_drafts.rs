//! Session-only drafts shared by the controller, pointer and keyboard input paths.
use super::{ChatTarget, SteamId};

const PARKED: usize = 16;

#[derive(Default)]
pub(super) struct Drafts {
    owner: SteamId,
    target: Option<ChatTarget>,
    pub(super) text: String,
    saved: Vec<(ChatTarget, String)>,
    // No editor is shown for a missing room. Keep its committed draft
    // separate from the physical input buffer until the room returns.
    suspended: Option<(String, usize)>,
    rendered: Option<ChatTarget>,
    pending: Option<(ChatTarget, String)>,
    system_preedit: bool,
}

impl Drafts {
    /// True when an existing identity lost the view. Never cache by account on disk.
    pub(super) fn bind(&mut self, owner: SteamId) -> bool {
        if self.owner == owner {
            return false;
        }
        let switched = self.owner != 0;
        *self = Self {
            owner,
            ..Self::default()
        };
        switched
    }

    pub(super) fn cancel_confirmation(&mut self) {
        self.pending = None;
        self.rendered = None;
    }

    pub(super) fn system_preedit(&mut self, active: bool) {
        self.system_preedit = active;
    }

    // Physical edits run before painting. The first unavailable frame must
    // not modify or copy the draft that belonged to the previous view.
    pub(super) fn accepts_editor_input(&self, state: &client::State) -> bool {
        self.owner == state.steam_id && self.suspended.is_none() && match self.target {
            Some(ChatTarget::Group(group, room)) => state.chat_groups.get(&group)
                .and_then(|g| g.channel(room)).is_some_and(|ch| !ch.voice_allowed),
            Some(ChatTarget::Friend(_)) => true,
            None => false,
        }
    }

    pub(super) fn suspend(&mut self, caret: usize) {
        self.cancel_confirmation();
        self.system_preedit = false;
        if self.target.is_some() && self.suspended.is_none() {
            self.suspended = Some((std::mem::take(&mut self.text), caret));
        } else {
            self.text.clear();
        }
    }

    pub(super) fn resume(&mut self) -> Option<usize> {
        let (draft, caret) = self.suspended.take()?;
        // Discard edits and Enter received while the only visible control was Back.
        self.cancel_confirmation();
        self.text = draft;
        Some(caret.min(self.text.chars().count()))
    }

    /// Run before processing input and on every navigation, even Back.
    /// A confirmation can never survive a frame or a trip away and back.
    pub(super) fn select(&mut self, next: Option<ChatTarget>) {
        self.cancel_confirmation();
        if next == self.target {
            return;
        }
        let _ = self.resume();
        self.system_preedit = false;
        let restored = next.and_then(|target| {
            let index = self.saved.iter().position(|(key, _)| *key == target)?;
            Some(self.saved.remove(index).1)
        });
        let old = std::mem::replace(&mut self.text, restored.unwrap_or_default());
        if let Some(key) = self.target
            && self.owner != 0
            && !old.trim().is_empty()
        {
            if self.saved.len() == PARKED {
                self.saved.remove(0);
            }
            self.saved.push((key, old));
        }
        self.target = next;
    }

    pub(super) fn has(&self, target: ChatTarget) -> bool {
        if self.target == Some(target) {
            let text = self.suspended.as_ref().map_or(&self.text, |(draft, _)| draft);
            !text.trim().is_empty()
        } else {
            self.saved.iter().any(|(key, _)| *key == target)
        }
    }

    pub(super) fn rendered(&mut self, target: ChatTarget) {
        self.rendered = Some(target);
    }

    /// Physical Enter arrives before painting, OSK submit can arrive after it.
    /// Neither may consume a draft while the session is disconnected.
    pub(super) fn render_connected(&mut self, target: ChatTarget, online: bool) {
        if online {
            self.rendered(target);
        } else {
            self.cancel_confirmation();
        }
    }

    pub(super) fn request(&mut self, target: ChatTarget) {
        if self.target == Some(target) && self.suspended.is_none() && self.pending.is_none() && !self.text.trim().is_empty() {
            self.pending = Some((target, self.text.clone()));
        }
    }

    pub(super) fn queue_send(
        &mut self, owner: SteamId, target: ChatTarget, unblocked: bool, composing: bool, client: &client::Client,
    ) -> bool {
        let Some((_, original)) = self.pending.as_ref() else { return false };
        let original = original.clone();
        let Some(command) = self.take_send(owner, target, unblocked, composing) else { return false };
        if client.queue_chat_text(owner, command) {
            true
        } else {
            self.text = original;
            false
        }
    }

    /// The only point where committed text can leave this UI state.
    pub(super) fn take_send(
        &mut self,
        owner: SteamId,
        target: ChatTarget,
        unblocked: bool,
        composing: bool,
    ) -> Option<client::Command> {
        let (confirmed_target, confirmed_text) = self.pending.take()?;
        if confirmed_target != target
            || confirmed_text != self.text
            || self.system_preedit
            || self.suspended.is_some()
            || owner == 0
            || owner != self.owner
            || self.target != Some(target)
            || self.rendered != Some(target)
            || !unblocked
            || composing
            || self.text.trim().is_empty()
        {
            return None;
        }
        let text = self.text.trim().to_owned();
        self.text.clear();
        Some(match target {
            ChatTarget::Friend(to) => client::Command::SendMessage { to, text },
            ChatTarget::Group(group_id, chat_id) => client::Command::SendGroupMessage {
                group_id,
                chat_id,
                text,
            },
        })
    }
}

/// Do not acknowledge unloaded history or a newer channel summary.
pub(super) fn caught_up(
    visible: bool,
    distance_to_bottom: f32,
    last_visible_time: Option<u64>,
    latest: u64,
) -> bool {
    visible && distance_to_bottom.abs() <= 1.0 && last_visible_time.is_some_and(|time| time >= latest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChatTarget::{Friend, Group};

    fn ready() -> Drafts {
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(Friend(2)));
        d.text = "  你好 A  ".into();
        d.rendered(Friend(2));
        d.request(Friend(2));
        d
    }

    #[test]
    fn enter_and_back_in_one_frame_do_not_retarget() {
        let mut d = ready();
        d.select(Some(Friend(3)));
        d.text = "B".into();
        d.request(Friend(3));
        d.select(Some(Friend(2)));
        d.rendered(Friend(2));
        assert_eq!(d.text, "  你好 A  ");
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert!(d.has(Friend(3)));
        d.select(Some(Friend(3)));
        assert_eq!(d.text, "B");
    }

    #[test]
    fn distinct_group_room_and_friend_drafts() {
        let mut d = ready();
        for (target, text) in [
            (Group(2, 2), "甲"),
            (Group(2, 3), "乙"),
            (Group(4, 2), "丙"),
        ] {
            d.select(Some(target));
            assert!(d.text.is_empty());
            d.text = text.into();
        }
        d.select(None);
        for (target, text) in [
            (Group(2, 2), "甲"),
            (Group(2, 3), "乙"),
            (Group(4, 2), "丙"),
        ] {
            assert!(d.has(target));
            d.select(Some(target));
            assert_eq!(d.text, text);
        }
        assert!(d.has(Friend(2)));
    }

    #[test]
    fn logout_and_direct_switch_remove_all_drafts() {
        for next in [0, 9] {
            let mut d = ready();
            d.select(Some(Group(4, 2)));
            d.text = "draft".into();
            d.request(Group(4, 2));
            assert!(d.bind(next));
            assert!(!d.has(Friend(2)) && !d.has(Group(4, 2)));
            assert!(d.text.is_empty());
            d.bind(1);
            d.select(Some(Group(4, 2)));
            d.rendered(Group(4, 2));
            assert!(d.take_send(1, Group(4, 2), true, false).is_none());
            assert!(d.text.is_empty());
        }
    }

    #[test]
    fn stale_or_obscured_confirmation_is_consumed_without_sending() {
        for (owner, target, visible, composing) in [
            (0, Friend(2), true, false),
            (9, Friend(2), true, false),
            (1, Friend(3), true, false),
            (1, Friend(2), false, false),
            (1, Friend(2), true, true),
        ] {
            let mut d = ready();
            assert!(d.take_send(owner, target, visible, composing).is_none());
            assert!(d.take_send(1, Friend(2), true, false).is_none());
            assert!(d.has(Friend(2)));
        }
    }

    #[test]
    fn invalidating_input_preserves_draft_but_revokes_confirmation() {
        let mut d = ready();
        d.cancel_confirmation();
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert!(d.has(Friend(2)));
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
    }

    #[test]
    fn same_frame_edit_after_confirmation_requires_new_confirmation() {
        let mut d = ready();
        d.text.push('!');
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert_eq!(d.text, "  你好 A  !");
    }

    #[test]
    fn system_preedit_survives_quiet_frames_but_not_navigation() {
        let mut d = ready();
        d.system_preedit(true);
        d.select(Some(Friend(2)));
        d.rendered(Friend(2));
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        d.select(Some(Friend(3)));
        d.select(Some(Friend(2)));
        d.rendered(Friend(2));
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_some());
    }

    #[test]
    fn disconnected_enter_button_and_osk_never_replay_after_reconnect() {
        for target in [Friend(2), Group(2, 4)] {
            let mut d = Drafts::default();
            d.bind(1);
            d.select(Some(target));
            d.text = " 重连后再发🌙 ".into();
            d.request(target);
            d.render_connected(target, false);
            d.request(target);
            assert!(d.take_send(1, target, true, false).is_none());
            assert_eq!(d.text, " 重连后再发🌙 ");
            d.select(Some(target));
            d.render_connected(target, true);
            assert!(d.take_send(1, target, true, false).is_none());
            d.request(target);
            d.request(target);
            assert!(d.take_send(1, target, true, false).is_some());
            assert!(d.take_send(1, target, true, false).is_none());
            assert!(d.text.is_empty());
        }
    }

    #[test]
    fn closed_queue_preserves_exact_multiline_drafts_without_replay() {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        let closed = client::Client::from_sender(tx);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let connected = client::Client::from_sender(tx);
        let mut drafts = Drafts::default();
        drafts.bind(1);
        let samples = [(Friend(2), "  私聊🌙\n第二行  "), (Group(2, 3), "群聊\n🙂 ")];
        for (target, text) in samples {
            drafts.select(Some(target));
            drafts.text = text.into();
            drafts.render_connected(target, true);
            drafts.request(target);
            assert!(!drafts.queue_send(1, target, true, false, &closed));
            assert_eq!(drafts.text, text);
            drafts.select(None);
        }
        for (target, text) in samples {
            drafts.select(Some(target));
            drafts.render_connected(target, false);
            drafts.render_connected(target, true);
            assert!(!drafts.queue_send(1, target, true, false, &connected));
            assert_eq!(drafts.text, text);
            drafts.select(None);
        }
        assert!(drafts.bind(9));
        for (target, _) in samples {
            drafts.select(Some(target));
            assert!(drafts.text.is_empty());
            assert!(!drafts.queue_send(9, target, true, false, &connected));
        }
        assert!(matches!(rx.try_recv(), Err(tokio::sync::mpsc::error::TryRecvError::Empty)));
    }

    #[test]
    fn valid_explicit_submit_only_once() {
        let mut d = ready();
        assert!(!d.bind(1));
        d.request(Friend(2));
        assert!(matches!(d.take_send(1, Friend(2), true, false),
            Some(client::Command::SendMessage { to: 2, text }) if text == "你好 A"));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        assert!(!d.has(Friend(2)));
        d.select(Some(Group(4, 2)));
        d.text = "test".into();
        d.request(Group(4, 2));
        assert!(d.take_send(1, Group(4, 2), true, false).is_none());
        d.rendered(Group(4, 2));
        d.request(Group(4, 2));
        assert!(matches!(d.take_send(1, Group(4, 2), true, false),
            Some(client::Command::SendGroupMessage { group_id: 4, chat_id: 2, text }) if text == "test"));
    }

    #[test]
    fn no_delayed_dispatch_or_whitespace_draft() {
        let mut d = ready();
        d.select(Some(Friend(2)));
        d.rendered(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        d.text = " \n ".into();
        d.request(Friend(2));
        assert!(d.take_send(1, Friend(2), true, false).is_none());
        d.select(None);
        assert!(!d.has(Friend(2)));
    }

    #[test]
    fn navigation_matrix_never_retargets_an_in_flight_command() {
        let targets = [Friend(2), Friend(3), Group(2, 2), Group(2, 3), Group(3, 2)];
        for from in targets {
            for to in targets {
                let mut d = Drafts::default();
                d.bind(7);
                d.select(Some(to));
                d.text = "A".into();
                d.select(Some(from));
                d.text = "B".into();
                d.rendered(from);
                d.request(from);
                d.select(Some(to));
                d.rendered(to);
                assert!(d.take_send(7, to, true, false).is_none());
                assert!(d.has(from));
                assert_eq!(d.text, if from == to { "B" } else { "A" });
            }
        }
    }

    #[test]
    fn chinese_candidates_survive_back_without_moving_preedit_or_confirmation() {
        use super::super::{osk, pinyin::Pinyin};
        let mut keyboard = osk::OskState::default();
        let mut ime = Pinyin::default();
        let mut d = Drafts::default();
        d.bind(1);
        let (a, b) = (Friend(2), Friend(3));
        d.select(Some(a));
        d.text = "甲🎮乙".into();
        keyboard.sync_target(egui::Id::unique(("bp-osk-chat", a)), &d.text);
        keyboard.caret = 1;
        for ch in "nihaoyouxi".chars() {
            assert!(ime.push(ch));
        }
        for ch in ime.commit(0).unwrap().chars() {
            let edit = osk::apply_overlay_action(&mut keyboard, &mut d.text, osk::OverlayAction::Char(ch), None, false);
            assert!(edit.changed && !edit.submitted);
        }
        assert_eq!((&*d.text, keyboard.caret, ime.preedit()), ("甲你好🎮乙", 3, "youxi"));
        d.rendered(a);
        d.request(a);
        assert!(d.take_send(1, a, true, !ime.is_empty()).is_none());
        ime.clear();
        d.select(None);
        d.select(Some(b));
        assert!(d.text.is_empty());
        keyboard.sync_target(egui::Id::unique(("bp-osk-chat", b)), &d.text);
        assert_eq!(keyboard.caret, 0);
        assert!(osk::insert_text_at_caret(&mut keyboard, &mut d.text, "好友乙", None, false));
        d.request(b);
        d.select(None);
        d.select(Some(a));
        keyboard.sync_target(egui::Id::unique(("bp-osk-chat", a)), &d.text);
        assert_eq!(keyboard.caret, 5);
        assert!(osk::insert_text_at_caret(&mut keyboard, &mut d.text, "游戏", None, false));
        assert_eq!(d.text, "甲你好🎮乙游戏");
        d.rendered(a);
        assert!(d.take_send(1, a, true, false).is_none());
        d.select(Some(b));
        assert_eq!(d.text, "好友乙");
        d.select(None);
        assert!(d.bind(0));
        d.bind(9);
        for target in [a, b] {
            d.select(Some(target));
            assert!(d.text.is_empty() && !d.has(target));
        }
    }

    #[test]
    fn physical_editor_requires_the_same_visible_text_room_and_owner() {
        let mut state = client::State::default();
        state.steam_id = 1;
        let mut d = ready();
        assert!(d.accepts_editor_input(&state));
        d.select(Some(Group(3, 4)));
        assert!(!d.accepts_editor_input(&state));
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel { id: 4, ..Default::default() }],
            ..Default::default()
        });
        assert!(d.accepts_editor_input(&state));
        state.chat_groups.get_mut(&3).unwrap().rooms[0].voice_allowed = true;
        assert!(!d.accepts_editor_input(&state));
        d.suspend(0);
        state.chat_groups.get_mut(&3).unwrap().rooms[0].voice_allowed = false;
        assert!(!d.accepts_editor_input(&state));
        assert_eq!(d.resume(), Some(0));
        assert!(d.accepts_editor_input(&state));
        state.steam_id = 2;
        assert!(!d.accepts_editor_input(&state));
    }

    #[test]
    fn unavailable_room_preserves_long_chinese_draft_and_discards_hidden_input() {
        let room = Group(8, 9);
        let draft = "  第一行🌙\n第二行  ".repeat(256);
        let mut d = Drafts::default();
        d.bind(1);
        d.select(Some(room));
        d.text = draft.clone();
        d.request(room);
        d.suspend(5);
        assert!(d.has(room) && d.text.is_empty());
        d.select(Some(room));
        d.text.push_str("误输入");
        d.suspend(0);
        d.text.push_str("仍未显示");
        d.request(room);
        d.render_connected(room, true);
        assert_eq!(d.resume(), Some(5));
        assert_eq!(d.text, draft);
        assert!(d.take_send(1, room, true, false).is_none());
        d.suspend(5);
        d.select(Some(Friend(3)));
        assert!(d.text.is_empty());
        d.select(Some(room));
        assert_eq!(d.text, draft);
        d.suspend(5);
        assert!(d.bind(2));
        assert_eq!(d.resume(), None);
        assert!(!d.has(room) && d.text.is_empty());
    }

    #[test]
    fn parked_drafts_are_bounded() {
        let mut d = ready();
        for id in 10..=10 + PARKED as u64 {
            d.select(Some(Friend(id)));
            d.text = "draft".into();
        }
        d.select(None);
        assert_eq!(d.saved.len(), PARKED);
        assert!(!d.has(Friend(2)));
        assert!(d.has(Friend(10 + PARKED as u64)));
    }

    #[test]
    fn read_requires_visible_tail_and_current_history() {
        assert!(caught_up(true, 0.5, Some(20), 20));
        assert!(!caught_up(true, 10.0, Some(20), 20));
        assert!(!caught_up(true, -10.0, Some(20), 20));
        assert!(!caught_up(false, 0.0, Some(20), 20));
        assert!(!caught_up(true, 0.0, None, 0));
        assert!(!caught_up(true, 0.0, Some(19), 20));
    }
}
