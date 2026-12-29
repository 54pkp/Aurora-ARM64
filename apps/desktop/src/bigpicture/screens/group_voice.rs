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

fn current_group(state: &State, group: u64) -> Option<&model::ChatGroup> {
    // Cached group panels may survive disconnect or account replacement.
    if group == 0 || !state.online() || !state.voice_session_scope.is_some_and(|scope|
        scope.account != 0 && scope.account == state.steam_id && scope.epoch != 0) { return None; }
    state.chat_groups.get(&group).filter(|g| g.id == group)
}

pub(super) fn current_group_display_name(state: &State, group: u64) -> Option<String> {
    let group = current_group(state, group)?;
    let name = super::chat_history::sanitize_display_text(&state.group_display_name(group));
    (!name.trim().is_empty()).then_some(name)
}

pub(super) fn rooms(state: &State, group: u64) -> Vec<Room> {
    current_group(state, group).map_or_else(Vec::new, visible_rooms)
}

// Naming a live room uses the very same membership/ambiguity check as
// granting an action. Display names (even identical ones) never select a room.
pub(super) fn unique_channel(group: &model::ChatGroup, room: u64) -> Option<&model::ChatRoomChannel> {
    if room == 0 { return None; }
    let mut matches = group.rooms.iter().filter(|r| r.id == room);
    let candidate = matches.next()?;
    matches.next().is_none().then_some(candidate)
}

pub(super) fn current_room(state: &State, group: u64, room: u64) -> Option<&model::ChatRoomChannel> {
    unique_channel(current_group(state, group)?, room).filter(|channel| channel.voice_allowed)
}

pub(super) fn has_unique_room(state: &State, group: u64, room: u64) -> bool {
    current_room(state, group, room).is_some()
}

// The list and its confirmation must render the same usable title. A
// blank/control-only server name previously produced an invisible target;
// the fallback is presentation only, never a lease or selection key.
pub(super) fn room_display_name(room: &model::ChatRoomChannel) -> String {
    let name = super::chat_history::sanitize_display_text(&room.name);
    if name.trim().is_empty() { i18n::t!("Voice channel").to_string() } else { name }
}

fn visible_rooms(group: &model::ChatGroup) -> Vec<Room> {
    let mut seen = std::collections::HashSet::new();
    let mut ambiguous = std::collections::HashSet::new();
    for ch in &group.rooms { if !seen.insert(ch.id) { ambiguous.insert(ch.id); } }
    group.voice_channels().filter(|r| r.id != 0 && !ambiguous.contains(&r.id)).map(|room| Room {
        id: room.id, name: room_display_name(room),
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
            name: "Long synthetic group name".into(),
            rooms: vec![ChatRoomChannel { id: 8, voice_allowed: true, ..Default::default() }],
            ..Default::default()
        });
        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id, epoch: 8 });
        assert!(super::rooms(&state, 1).is_empty(), "a cached offline group is not admissible");
        assert_eq!(super::current_group_display_name(&state, 1), None);
        state.link = client::Link::Online;
        assert_eq!(super::rooms(&state, 1)[0].id, 8);
        assert_eq!(super::current_group_display_name(&state, 1).as_deref(), Some("Long synthetic group name"));
        assert!(super::rooms(&state, 0).is_empty());

        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id + 1, epoch: 8 });
        assert!(super::rooms(&state, 1).is_empty());
        assert_eq!(super::current_group_display_name(&state, 1), None);
        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id, epoch: 0 });
        assert!(super::rooms(&state, 1).is_empty());
        state.voice_session_scope = Some(VoiceSessionScope { account: state.steam_id, epoch: 9 });
        state.chat_groups.get_mut(&1).unwrap().id = 2;
        assert!(super::rooms(&state, 1).is_empty(), "the cached group id must match the view");
    }

    #[test]
    fn ui_w36_voice_current_room_names_cannot_cross_groups_or_ambiguity() {
        use model::{ChatGroup, ChatRoomChannel, voice::VoiceSessionScope};

        let channel = |members_in_voice| ChatRoomChannel {
            id: 8, voice_allowed: true, name: "Same name".into(),
            members_in_voice, ..Default::default()
        };
        let mut state = client::State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(VoiceSessionScope { account: 7, epoch: 5 });
        state.chat_groups.insert(11, ChatGroup { id: 11, rooms: vec![channel(vec![1, 2])],
            ..Default::default() });
        state.chat_groups.insert(12, ChatGroup { id: 12, rooms: vec![channel(vec![3])],
            ..Default::default() });
        assert_eq!(super::current_room(&state, 11, 8).unwrap().members_in_voice, [1, 2]);
        assert_eq!(super::current_room(&state, 12, 8).unwrap().members_in_voice, [3]);
        let group = state.chat_groups.get_mut(&11).unwrap();
        group.rooms.push(ChatRoomChannel { id: 8, name: "Not voice".into(),
            ..Default::default() });
        assert!(super::current_room(&state, 11, 8).is_none());
        assert!(super::rooms(&state, 11).is_empty());
        assert!(super::has_unique_room(&state, 12, 8));
        state.voice_session_scope = Some(VoiceSessionScope { account: 8, epoch: 6 });
        assert!(super::current_room(&state, 12, 8).is_none());
    }

    #[test]
    fn w51_room_titles_preserve_exact_ids_and_server_order_even_when_names_match() {
        use model::{ChatGroup, ChatRoomChannel};
        let row = |id, sort_order, name: &str| ChatRoomChannel {
            id, sort_order, name: name.into(), voice_allowed: true, ..Default::default()
        };
        let mut group = ChatGroup { id: 22, rooms: vec![
            row(12, 4, "Same name"), row(8, 2, " \u{0001} \r\n"), row(9, 4, "Same name"),
            row(7, 1, "ambiguous"), row(7, 9, "replacement"),
        ], ..Default::default() };
        group.sort_rooms(); // The real client applies this ordering on room refresh.
        let visible = super::visible_rooms(&group);
        assert_eq!(visible.iter().map(|room| room.id).collect::<Vec<_>>(), vec![8, 9, 12]);
        assert_eq!(visible[0].name, i18n::t!("Voice channel"));
        assert_eq!(visible[1].name, visible[2].name);
        assert_eq!(super::unique_channel(&group, 9).unwrap().id, 9);
        assert_eq!(super::unique_channel(&group, 12).unwrap().id, 12);
        assert!(super::unique_channel(&group, 7).is_none());
        group.rooms.iter_mut().find(|room| room.id == 12).unwrap().sort_order = 0;
        group.sort_rooms();
        assert_eq!(super::visible_rooms(&group).iter().map(|room| room.id).collect::<Vec<_>>(),
            vec![12, 8, 9]);
    }

    #[test]
    fn ui_w08_voice_room_count_never_uses_ssrc_or_duplicate_members() {
        assert_eq!(super::member_count(&[0, 21, 21, 22, 0]), 2);
        assert_eq!(super::member_count(&[]), 0);
        assert!(super::rooms(&client::State::default(), 123).is_empty());
    }
}
