// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SteamInRust contributors
// Adapted from SteamInRust apps/desktop/src/builtin/friends_voice.rs,
// revision 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8 (MIT).
// Full MIT notice is packaged by the integrated voice crate (J0).

//! Voice-channel view of one actual group. It does not open the text chat
//! route, subscribe, dial or start capture on entry.
use super::{BigPicture, Frame, Ui, friends_voice::{self, View}};
use client::State;

pub(super) struct Room {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) members: usize,
}

fn member_count(ids: &[u32]) -> usize {
    // These are account IDs, not SteamIDs or media SSRCs.
    ids.iter().copied().filter(|id| *id != 0).collect::<std::collections::HashSet<_>>().len()
}

pub(super) fn rooms(state: &State, group: u64) -> Vec<Room> {
    // Cached group panels may survive disconnect or account replacement.
    // The voice route must not offer those rows as current admissions.
    if group == 0 || !state.online() || !state.voice_session_scope.is_some_and(|scope|
        scope.account != 0 && scope.account == state.steam_id && scope.epoch != 0) { return Vec::new(); }
    let Some(snapshot) = state.chat_groups.get(&group).filter(|g| g.id == group) else { return Vec::new(); };
    visible_rooms(snapshot)
}

pub(super) fn has_unique_room(state: &State, group: u64, room: u64) -> bool {
    room != 0 && state.chat_groups.get(&group).filter(|g| g.id == group)
        .is_some_and(|g| {
            let mut matches = g.rooms.iter().filter(|r| r.id == room);
            matches.next().is_some_and(|r| r.voice_allowed) && matches.next().is_none()
        })
}

fn visible_rooms(group: &model::ChatGroup) -> Vec<Room> {
    let mut seen = std::collections::HashSet::new();
    let mut ambiguous = std::collections::HashSet::new();
    for ch in &group.rooms { if !seen.insert(ch.id) { ambiguous.insert(ch.id); } }
    group.voice_channels().filter(|r| r.id != 0 && !ambiguous.contains(&r.id)).map(|room| Room {
        id: room.id, name: if room.name.is_empty() { i18n::t!("Voice channel").to_string() } else { room.name.clone() },
        members: member_count(&room.members_in_voice),
    }).collect()
}

pub(super) fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, group_id: u64) -> f32 {
    friends_voice::show_voice(bp, ui, f, top, View::Group(group_id))
}

#[cfg(test)]
mod tests {
    #[test]
    fn ui_w12_only_unique_voice_channels_are_actionable() {
        use model::{ChatGroup, ChatRoomChannel};
        let row = |id, voice_allowed| ChatRoomChannel { id, voice_allowed, name: "test".into(), ..Default::default() };
        let group = ChatGroup { id: 1, rooms: vec![row(0, true), row(7, true), row(8, true),
            row(7, false), row(9, false), row(10, true), row(10, true)], ..Default::default() };
        let rooms = super::visible_rooms(&group);
        assert_eq!(rooms.into_iter().map(|r| r.id).collect::<Vec<_>>(), vec![8]);
    }

    #[test]
    fn ui_w12_group_voice_rows_require_current_group_and_connection() {
        use model::{ChatGroup, ChatRoomChannel, voice::VoiceSessionScope};
        let mut state = client::State::default();
        state.link = client::Link::Offline;
        state.steam_id = 76561197960265829;
        state.chat_groups.insert(1, ChatGroup {
            id: 1,
            rooms: vec![ChatRoomChannel { id: 8, voice_allowed: true, ..Default::default() }],
            ..Default::default()
        });
        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id, epoch: 8 });
        assert!(super::rooms(&state, 1).is_empty(), "a cached offline group is not admissible");
        state.link = client::Link::Online;
        assert_eq!(super::rooms(&state, 1)[0].id, 8);
        assert!(super::rooms(&state, 0).is_empty());

        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id + 1, epoch: 8 });
        assert!(super::rooms(&state, 1).is_empty());
        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id, epoch: 0 });
        assert!(super::rooms(&state, 1).is_empty());
        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id, epoch: 9 });
        state.chat_groups.get_mut(&1).unwrap().id = 2;
        assert!(super::rooms(&state, 1).is_empty(), "the cached group id must match the view");
    }

    #[test]
    fn ui_w08_voice_room_count_never_uses_ssrc_or_duplicate_members() {
        assert_eq!(super::member_count(&[0, 21, 21, 22, 0]), 2);
        assert_eq!(super::member_count(&[]), 0);
        assert!(super::rooms(&client::State::default(), 123).is_empty());
    }
}
