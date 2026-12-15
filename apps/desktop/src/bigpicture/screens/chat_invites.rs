//! Render structured game invites, including invitations without a text body.
//! Only navigate locally. The existing friend page owns explicit join actions.
use super::{AppId, BigPicture, ChatTarget, Frame, Id, Page, Ui, compact_row, icons, open_game};
use egui::{Rect, vec2};
use i18n::t;
use model::{GameInvite, PersonaState, Relationship, SteamId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Card {
    from: SteamId,
    app: AppId,
    time: u64,
    ordinal: u32,
    // Direct invites can target different lobbies in the same second.
    destination: u64,
    friend: bool,
}

fn caption(state: &client::State, app: AppId) -> String {
    let name = state.app_name(app).map(str::to_owned).unwrap_or_else(|| t!("App {id}", id = app));
    t!("Game invitation · {game}", game = name)
}

pub(super) fn body(state: &client::State, text: &str, invite: Option<&GameInvite>) -> String {
    let Some(invite) = invite.filter(|inv| inv.app_id != 0) else { return text.to_owned() };
    let label = caption(state, invite.app_id);
    if text.contains("steam://run/") {
        // Keep the surrounding message, but never display launch arguments.
        let mut body = String::new();
        let mut rest = text;
        let mut caption = Some(label.as_str());
        while let Some((before, link)) = rest.split_once("steam://run/") {
            body.push_str(before);
            body.push_str(caption.take().unwrap_or_default());
            rest = &link[link.find(char::is_whitespace).unwrap_or(link.len())..];
        }
        body.push_str(rest);
        body
    } else if text.trim().is_empty() {
        label
    } else {
        format!("{text}\n{label}")
    }
}

pub(super) fn visible(m: &model::GroupMessage) -> bool {
    !m.deleted && (!m.text.is_empty() || m.invite.as_ref().is_some_and(|inv| inv.app_id != 0))
}

fn latest(state: &client::State, target: ChatTarget) -> Option<Card> {
    if !state.online() || state.steam_id == 0 || state.phase != client::state::Phase::LoggedIn {
        return None;
    }
    // Only the current tail gets a shortcut. Older invitations remain readable.
    let (from, time, ordinal, invite) = match target {
        ChatTarget::Friend(id) => {
            let m = state.chats.get(&id)?.last()?;
            if m.friend != id || m.from != id { return None; }
            (m.from, m.time, 0, m.invite.as_ref()?)
        }
        ChatTarget::Group(group, room) => {
            let channel = state.chat_groups.get(&group)?.channel(room)?;
            let m = state.group_messages.get(&(group, room))?.last()?;
            // A newer channel summary means this cached invite is no longer the tail.
            if m.time < u64::from(channel.time_last_message) { return None; }
            if m.deleted || m.server_msg.is_some() || (m.group_id, m.chat_id) != (group, room) { return None; }
            (m.from, m.time, m.ordinal, m.invite.as_ref()?)
        }
    };
    if from == 0 || from == state.steam_id || invite.app_id == 0 { return None; }
    let friend = state.friends.get(&from) == Some(&Relationship::Friend)
        && state.personas.get(&from).is_some_and(|p| {
            p.steam_id == from && p.game_app_id == Some(invite.app_id)
                && !matches!(p.state, PersonaState::Offline | PersonaState::Invisible)
                && !invite.connect.is_empty() && p.join_args().as_deref() == Some(invite.connect.as_str())
        });
    let destination = crate::builtin::chat_render::invite_tag(&invite.connect);
    Some(Card { from, app: invite.app_id, time, ordinal, destination, friend })
}

// Between the input and history so a single Up reaches the row even in a long chat.
pub(super) fn shortcut(bp: &mut BigPicture, ui: &Ui, f: &Frame, target: ChatTarget, area: &mut Rect) -> bool {
    let s = f.s;
    if f.app.demo || bp.chat_keys || area.height() < 180.0 * s { return false; }
    let state = &f.app.state;
    let Some(card) = latest(state, target) else { return false };
    let rect = Rect::from_min_size(area.left_bottom() - vec2(0.0, 62.0 * s), vec2(area.width(), 62.0 * s));
    area.max.y = rect.top() - 12.0 * s;
    let key = Id::unique(("bp-invite", state.steam_id, target, card));
    let action = if card.friend { t!("View friend") } else { t!("Game details") };
    let hit = compact_row(bp, ui, f, key, rect, icons::CONTROLLER, &caption(state, card.app), action);
    if hit.activated && !bp.focus.moved && !bp.osk.composing()
        && ui.ctx().current_pass_index() == 0 && bp.chat_visible(target, ui.ctx())
    {
        bp.drafts.cancel_confirmation();
        if card.friend {
            bp.open(Page::Friend(card.from), f.now);
        } else {
            open_game(bp, f, card.app);
        }
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invite_keeps_multiline_context_without_launch_arguments() {
        let state = client::State::default();
        let invite = GameInvite { app_id: 42, connect: "+connect_lobby 5".into() };
        let text = format!("等我一下🙂\n{}\n第二行", invite.link());
        assert_eq!(body(&state, &text, Some(&invite)), format!("等我一下🙂\n{}\n第二行", caption(&state, 42)));
    }

    #[test]
    fn direct_invite_is_scoped_to_the_sender_and_current_game() {
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 1;
        state.link = client::Link::Online;
        state.friends.insert(2, Relationship::Friend);
        state.personas.insert(2, model::Persona {
            steam_id: 2, game_app_id: Some(42), lobby: Some(5),
            state: PersonaState::Online, ..Default::default()
        });
        let target = ChatTarget::Friend(2);
        state.chats.get_or_default(2).push(model::ChatMessage {
            friend: 2, from: 2, time: 9, text: String::new(),
            invite: Some(GameInvite { app_id: 42, connect: "+connect_lobby 5".into() }),
            group_invite: None, media: vec![],
        });
        let first = latest(&state, target).unwrap();
        assert!(first.friend);
        state.personas.get_mut(&2).unwrap().lobby = Some(6);
        assert!(!latest(&state, target).unwrap().friend);
        // A replacement with the same sender, app, second and action must not inherit focus.
        let mut next = state.chats.get(&2).unwrap()[0].clone();
        next.invite.as_mut().unwrap().connect = "+connect_lobby 6".into();
        state.chats.get_or_default(2).push(next);
        let second = latest(&state, target).unwrap();
        assert!(second.friend);
        let key = |card| Id::unique(("bp-invite", state.steam_id, target, card));
        assert_ne!(key(first), key(second));
        state.link = client::Link::Offline;
        assert!(latest(&state, target).is_none());
        state.link = client::Link::Online;
        state.chats.get_or_default(2).last_mut().unwrap().from = 1;
        assert!(latest(&state, target).is_none());
    }

    #[test]
    fn group_invites_without_text_are_readable_but_deleted_ones_are_hidden() {
        let mut m = model::GroupMessage {
            group_id: 3, chat_id: 4, from: 2, text: String::new(), time: 9, ordinal: 1,
            invite: Some(GameInvite { app_id: 42, connect: String::new() }),
            group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![],
        };
        assert!(visible(&m));
        let mut state = client::State::default();
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.steam_id = 1;
        state.chat_groups.insert(3, model::ChatGroup {
            id: 3, rooms: vec![model::ChatRoomChannel {
                id: 4, time_last_message: 9, ..Default::default()
            }], ..Default::default()
        });
        state.group_messages.get_or_default((3, 4)).push(m.clone());
        let target = ChatTarget::Group(3, 4);
        assert!(latest(&state, target).is_some());
        state.chat_groups.get_mut(&3).unwrap().rooms[0].time_last_message = 10;
        assert!(latest(&state, target).is_none());
        assert!(visible(&m));
        m.deleted = true;
        assert!(!visible(&m));
    }
}
