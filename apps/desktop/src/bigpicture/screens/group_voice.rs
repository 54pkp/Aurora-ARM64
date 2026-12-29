// SPDX-License-Identifier: MIT
// Copyright (c) 2026 SteamInRust contributors
// Adapted from SteamInRust apps/desktop/src/builtin/friends_voice.rs,
// revision 0d2061090d99a61d97d78e4ccf6a89ab32a0ffc8 (MIT).
// Full MIT notice is packaged by the integrated voice crate (J0).

//! Voice-channel view of one actual group. It does not open the text chat
//! route, subscribe, dial or start capture on entry.
use super::{BigPicture, Frame, Ui, friends_voice::{self, View}};
use client::State;

/// Local presentation only. Neither notice grants admission or confirms a
/// server response; the room ticket and wire latch still own those decisions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JoinNotice {
    Rejected,
    RoomChanged,
}

impl JoinNotice {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Rejected => i18n::t!("Voice request rejected. Check the current session and retry."),
            Self::RoomChanged => match i18n::language() {
                i18n::Lang::English => "The voice channel changed. Select a channel again.",
                i18n::Lang::French => "Le canal vocal a changé. Sélectionnez à nouveau un canal.",
                i18n::Lang::Spanish => "El canal de voz ha cambiado. Selecciona un canal de nuevo.",
                i18n::Lang::Russian => "Голосовой канал изменился. Выберите канал заново.",
                i18n::Lang::SimplifiedChinese => "语音频道已变化，请重新选择。",
            },
        }
    }
}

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

/// Voice names identify actions, not messages. Chat sanitization deliberately
/// preserves line breaks for message bodies, but a run of blank lines in a
/// name can consume a card or review's whole title budget before any identity
/// appears. Allow the existing measured layout to wrap visible words instead.
fn voice_identity(raw: &str) -> String {
    let name = super::chat_history::sanitize_display_text(raw);
    if name.trim() == name && !name.contains("  ")
        && !name.chars().any(|ch| ch != ' ' && ch.is_whitespace())
    {
        return name;
    }
    let mut parts = name.split_whitespace();
    let mut visible = String::with_capacity(name.len());
    if let Some(first) = parts.next() {
        visible.push_str(first);
        for part in parts {
            visible.push(' ');
            visible.push_str(part);
        }
    }
    visible
}

pub(super) fn current_group_display_name(state: &State, group: u64) -> Option<String> {
    let group = current_group(state, group)?;
    let name = voice_identity(&state.group_display_name(group));
    (!name.is_empty()).then_some(name)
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

/// The occupants reviewed at the original Join gesture. A live lease can
/// stay unchanged while one account replaces another at the same headcount.
/// This snapshot is local presentation evidence, not an admission credential.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct RoomMembership(Vec<u32>);

impl RoomMembership {
    pub(super) fn read(state: &State, ticket: model::voice::VoiceRoomTicket) -> Option<Self> {
        if !state.voice_session_scope.is_some_and(|scope| ticket.identifies(scope)) {
            return None;
        }
        let room = current_room(state, ticket.group, ticket.room)?;
        let mut members: Vec<_> = room.members_in_voice.iter().copied().filter(|id| *id != 0).collect();
        members.sort_unstable();
        members.dedup();
        Some(Self(members))
    }

    pub(super) fn current(&self, state: &State, ticket: model::voice::VoiceRoomTicket) -> bool {
        Self::read(state, ticket).as_ref() == Some(self)
    }
}

// The list and its confirmation must render the same usable title. A
// blank/control-only server name previously produced an invisible target;
// the fallback is presentation only, never a lease or selection key.
pub(super) fn room_display_name(room: &model::ChatRoomChannel) -> String {
    let name = voice_identity(&room.name);
    if name.is_empty() { i18n::t!("Voice channel").to_string() } else { name }
}

fn visible_rooms(group: &model::ChatGroup) -> Vec<Room> {
    crate::bigpicture::steam_ui::unique_group_voice_channels(group).map(|room| Room {
        id: room.id, name: room_display_name(room),
        members: member_count(&room.members_in_voice),
    }).collect()
}

/// Navigation presentation only. A current exact call is still reachable
/// for its safety controls if the group's current channel permission or
/// roster is retired. This is never a join ticket or a microphone grant.
pub(super) struct GroupEntry {
    pub(super) subtitle: Option<String>,
}

fn entry_with_rooms(
    state: &State, group: u64,
    mut live_room: impl FnMut(model::voice::VoiceSessionScope, u64, u64) -> bool,
) -> Option<GroupEntry> {
    use crate::bigpicture::steam_ui::{self, VoiceNoticeKey};
    use model::voice::CallTarget;
    if group == 0 { return None; }
    let roster = state.chat_groups.get(&group).filter(|g| g.id == group);
    if let Some(VoiceNoticeKey::Call(scope, phase, _)) = steam_ui::voice_projection(state).call
        && matches!(scope.target, CallTarget::Room { group: target, room } if target == group && room != 0)
    {
        let mut subtitle = friends_voice::call_phase_label(phase).to_owned();
        let output = friends_voice::call_playback_readout(state, scope);
        // Inactive or retired channels retain the phase/safety entry only.
        // Only this exact live room may report either local media direction.
        if let Some(output) = output && let Some(call) = state.voice.call.as_ref() {
            let microphone = if call.muted { Some(i18n::t!("Muted")) }
                else if call.mic_problem.is_some() { Some(i18n::t!("Microphone unavailable")) }
                else { None };
            let playback = output.compact_issue();
            for label in [microphone, playback.as_deref()].into_iter().flatten() {
                subtitle.push_str(" · ");
                subtitle.push_str(label);
            }
        }
        // Even a retired room can still have an exact active call waiting
        // for the existing Leave safety owner. No roster count is conveyed.
        return Some(GroupEntry { subtitle: Some(subtitle) });
    }

    // Preserve the old disabled row if this group advertises a voice
    // channel but its current admission is genuinely unavailable.
    let roster = roster.filter(|g| g.voice_channels().next().is_some())?;
    let Some(session) = steam_ui::voice_session(state) else {
        return Some(GroupEntry { subtitle: None });
    };
    let live: Vec<_> = steam_ui::unique_group_voice_channels(roster)
        .filter(|channel| live_room(session, group, channel.id)).collect();
    let subtitle = if live.is_empty() {
        Some(i18n::t!("Voice session unavailable").to_owned())
    } else {
        let members = live.into_iter().flat_map(|channel| channel.members_in_voice.iter().copied())
            .filter(|id| *id != 0).collect::<std::collections::HashSet<_>>().len();
        (members > 0).then(|| i18n::t!("{n} in voice channels", n = members).to_string())
    };
    Some(GroupEntry { subtitle })
}

pub(super) fn entry(state: &State, client: &client::Client, group: u64) -> Option<GroupEntry> {
    entry_with_rooms(state, group, |session, group, room|
        client.voice_room_ticket(session, group, room).is_some_and(|ticket|
            ticket.identifies(session) && ticket.group == group && ticket.room == room))
}

/// An exact existing group visit may present transport status after its
/// live admission retires. No permissions, call/room names or controls are
/// exposed here, and a replaced account/session must not inherit its stage.
pub(super) fn transport_stage(state: &State, expected: model::voice::VoiceSessionScope, group: u64) -> Option<&'static str> {
    if group == 0 || expected.account == 0 || expected.epoch == 0
        || state.steam_id != expected.account || state.account == "demo"
        || state.phase != client::state::Phase::LoggedIn || state.voice_session_scope != Some(expected)
    { return None; }
    match state.link {
        client::Link::Reconnecting { .. } => Some(i18n::t!("Reconnecting…")),
        client::Link::Offline => Some(i18n::t!("Offline")),
        client::Link::Online => None,
    }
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
    fn w52_voice_identity_preserves_visible_names_and_exact_room_through_refresh() {
        use model::{ChatGroup, ChatRoomChannel, voice::VoiceSessionScope};

        let padding = "\r\n\t\u{2028} \u{200b}".repeat(12);
        let group_label = "Multilingual household 音声 accès · Long synthetic name";
        let room_label = "Studio 南門 · Étage supérieur";
        let room = |id, sort_order, name, members_in_voice| ChatRoomChannel {
            id, sort_order, name, members_in_voice, voice_allowed: true,
            ..Default::default()
        };
        let mut state = client::State::default();
        state.link = client::Link::Online;
        state.steam_id = 7;
        state.voice_session_scope = Some(VoiceSessionScope { account: 7, epoch: 3 });
        state.chat_groups.insert(22, ChatGroup {
            id: 22,
            name: format!("{padding}Multilingual household\n音声\taccès · Long synthetic name"),
            rooms: vec![
                room(8, 0, format!("{padding}Studio\u{2029}南門 · Étage  supérieur"), vec![3, 3, 4]),
                room(9, 1, room_label.into(), vec![5]),
                room(10, 2, padding, Vec::new()),
            ],
            ..Default::default()
        });

        assert_eq!(super::current_group_display_name(&state, 22).as_deref(), Some(group_label));
        let before = super::rooms(&state, 22);
        assert_eq!(before[0].name, room_label);
        assert_eq!(before[1].name, room_label);
        assert_eq!(before[2].name, i18n::t!("Voice channel"));
        assert_eq!(before.iter().map(|row| (row.id, row.members)).collect::<Vec<_>>(),
            vec![(8, 2), (9, 1), (10, 0)]);
        let selected = super::current_room(&state, 22, 8).unwrap();
        assert_eq!(super::room_display_name(selected), before[0].name,
            "the card and review use the same visible identity");

        let group = state.chat_groups.get_mut(&22).unwrap();
        let original = group.rooms.iter_mut().find(|row| row.id == 8).unwrap();
        original.members_in_voice.retain(|&member| member != 4);
        original.sort_order = 5;
        group.sort_rooms();
        let after = super::rooms(&state, 22);
        assert_eq!(after.iter().map(|row| (row.id, row.members)).collect::<Vec<_>>(),
            vec![(9, 1), (10, 0), (8, 1)]);
        assert_eq!(super::current_room(&state, 22, 8).unwrap().id, 8);
        assert!(super::current_room(&state, 23, 8).is_none());
        state.link = client::Link::Offline;
        assert!(super::rooms(&state, 22).is_empty());
        assert!(super::current_group_display_name(&state, 22).is_none());
    }

    #[test]
    fn w52_group_entry_tracks_exact_call_stage_and_live_room_permission() {
        use model::{ChatGroup, ChatRoomChannel, voice::{VoiceSessionScope, VoiceCallScope, CallTarget, Call, CallPhase}};
        let mut state = client::State::default();
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        let session = VoiceSessionScope { account:7, epoch:8 };
        state.voice_session_scope = Some(session);
        let target = CallTarget::Room { group:22, room:8 };
        let scope = VoiceCallScope { session, generation:9, target };
        let room = |id, people| ChatRoomChannel { id, voice_allowed:true, members_in_voice:people, ..Default::default() };
        state.chat_groups.insert(22, ChatGroup { id:22,
            rooms: vec![room(8,vec![1,2,2]),room(9,vec![2,3])], ..Default::default() });
        let entry = |state:&client::State, group| super::entry_with_rooms(state, group,
            |s,g,r| s == session && g == 22 && r == 8);
        assert_eq!(entry(&state,22).unwrap().subtitle,
            Some(i18n::t!("{n} in voice channels",n=2).to_string()));
        assert_eq!(super::entry_with_rooms(&state,22,|_,_,_|false).unwrap().subtitle.as_deref(),
            Some(i18n::t!("Voice session unavailable")));
        state.voice_call_scope = Some(scope);
        state.voice.call = Some(Call { target, phase:CallPhase::Connecting, people:Vec::new(),
            muted:true,deaf:false,mic_problem:None,speaker_problem:None });
        for (phase,label) in [
            (CallPhase::Connecting, i18n::t!("Connecting…")),
            (CallPhase::Ringing, i18n::t!("Ringing…")),
            (CallPhase::Reconnecting, i18n::t!("Reconnecting audio…")),
            (CallPhase::InCall, i18n::t!("In voice chat")),
        ] {
            state.voice.call.as_mut().unwrap().phase=phase;
            let text=entry(&state,22).unwrap().subtitle.unwrap();
            assert!(text.starts_with(label));
            assert_eq!(text.contains(i18n::t!("Muted")),phase==CallPhase::InCall);
            assert!(entry(&state,23).is_none());
        }
        state.chat_groups.get_mut(&22).unwrap().rooms.clear();
        assert!(entry(&state,22).is_some(),"permission removal cannot hide exact current call safety navigation");
        state.chat_groups.remove(&22);
        assert!(entry(&state,22).is_some());
        // Split retirement, stale generation or reconnect/account replacement
        // cannot create a route from a raw cached call alone.
        state.voice_call_scope=None;
        assert!(entry(&state,22).is_none());
        state.voice_call_scope=Some(scope);
        state.voice_session_scope=Some(VoiceSessionScope { epoch:9,..session });
        assert!(entry(&state,22).is_none());
        state.voice_session_scope=Some(session);
        state.link=client::Link::Offline;
        assert!(entry(&state,22).is_none());
    }

    #[test]
    fn w52_voice_friend_readout_same_person_and_channel_id_do_not_share_groups() {
        use model::{ChatGroup, ChatRoomChannel, voice::{Call, CallPhase, CallTarget, VoiceCallScope, VoiceSessionScope}};
        let mut state = client::State::default();
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        state.voice_session_scope = Some(session);
        for group in [22, 23] {
            state.chat_groups.insert(group, ChatGroup { id: group, rooms: vec![ChatRoomChannel {
                id: 8, name: "Same long synthetic room".repeat(20),
                voice_allowed: true, members_in_voice: vec![9], ..Default::default()
            }], ..Default::default() });
        }
        let target = CallTarget::Room { group: 22, room: 8 };
        state.voice_call_scope = Some(VoiceCallScope { session, generation: 1, target });
        state.voice.call = Some(Call { target, phase: CallPhase::InCall, people: vec![],
            muted: true, deaf: true, mic_problem: None, speaker_problem: None });
        let subtitle = |s: &client::State, group| super::entry_with_rooms(s, group,
            |owner, current, room| owner == session && current == group && room == 8)
            .unwrap().subtitle.unwrap();
        let ours = subtitle(&state, 22);
        assert!(ours.contains(i18n::t!("Muted")) && ours.contains(i18n::t!("Sound off")));
        assert_eq!(subtitle(&state, 23), i18n::t!("{n} in voice channels", n = 1).to_string());
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert_eq!(subtitle(&state, 22), i18n::t!("Reconnecting audio…"));
        state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
        state.chat_groups.get_mut(&22).unwrap().rooms.clear();
        assert_eq!(subtitle(&state, 22), i18n::t!("In voice chat"));
        state.link = client::Link::Offline;
        assert!(super::entry_with_rooms(&state, 22, |_, _, _| false).is_none());
    }

    #[test]
    fn w52_group_transport_stage_is_passive_and_owned_by_same_visit_session() {
        use model::voice::VoiceSessionScope;
        let expected = VoiceSessionScope { account:7, epoch:8 };
        let mut state=client::State::default();
        state.steam_id=7;
        state.phase=client::state::Phase::LoggedIn;
        state.voice_session_scope=Some(expected);
        state.link=client::Link::Online;
        assert_eq!(super::transport_stage(&state,expected,22),None);
        state.link=client::Link::Reconnecting {attempt:1,retry_in:2};
        assert_eq!(super::transport_stage(&state,expected,22),Some(i18n::t!("Reconnecting…")));
        assert!(super::entry_with_rooms(&state,22,|_,_,_|panic!("offline cannot obtain a room ticket")).is_none());
        state.link=client::Link::Offline;
        assert_eq!(super::transport_stage(&state,expected,22),Some(i18n::t!("Offline")));
        assert_eq!(super::transport_stage(&state,expected,0),None);
        for stale in [None,Some(VoiceSessionScope {epoch:9,..expected}),Some(VoiceSessionScope {account:9,..expected})] {
            state.voice_session_scope=stale;
            assert_eq!(super::transport_stage(&state,expected,22),None);
        }
        state.voice_session_scope=Some(expected);
        state.phase=client::state::Phase::LoggedOut;
        assert_eq!(super::transport_stage(&state,expected,22),None);
    }

    #[test]
    fn ui_w08_voice_room_count_never_uses_ssrc_or_duplicate_members() {
        assert_eq!(super::member_count(&[0, 21, 21, 22, 0]), 2);
        assert_eq!(super::member_count(&[]), 0);
        assert!(super::rooms(&client::State::default(), 123).is_empty());
    }
}
