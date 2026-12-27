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
    let Some(group) = state.chat_groups.get(&group) else { return Vec::new(); };
    let mut seen = std::collections::HashSet::new();
    group.voice_channels().filter(|room| room.id != 0 && seen.insert(room.id)).map(|room| Room {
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
    fn ui_w08_voice_room_count_never_uses_ssrc_or_duplicate_members() {
        assert_eq!(super::member_count(&[0, 21, 21, 22, 0]), 2);
        assert_eq!(super::member_count(&[]), 0);
        assert!(super::rooms(&client::State::default(), 123).is_empty());
    }
}
