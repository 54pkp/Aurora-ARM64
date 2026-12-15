//! Session-only drafts shared by the controller, pointer and keyboard input paths.
use super::{ChatTarget, SteamId};

const PARKED: usize = 16;

#[derive(Default)]
pub(super) struct Drafts {
    owner: SteamId,
    target: Option<ChatTarget>,
    pub(super) text: String,
    saved: Vec<(ChatTarget, String)>,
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

    /// Run before processing input and on every navigation, even Back.
    /// A confirmation can never survive a frame or a trip away and back.
    pub(super) fn select(&mut self, next: Option<ChatTarget>) {
        self.cancel_confirmation();
        if next == self.target {
            return;
        }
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
            !self.text.trim().is_empty()
        } else {
            self.saved.iter().any(|(key, _)| *key == target)
        }
    }

    pub(super) fn rendered(&mut self, target: ChatTarget) {
        self.rendered = Some(target);
    }

    pub(super) fn request(&mut self, target: ChatTarget) {
        if self.target == Some(target) && self.pending.is_none() && !self.text.trim().is_empty() {
            self.pending = Some((target, self.text.clone()));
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
    visible && distance_to_bottom <= 1.0 && last_visible_time.is_some_and(|time| time >= latest)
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
        assert!(!caught_up(false, 0.0, Some(20), 20));
        assert!(!caught_up(true, 0.0, None, 0));
        assert!(!caught_up(true, 0.0, Some(19), 20));
    }
}
