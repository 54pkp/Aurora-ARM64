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
    // Raw normalized State count for narrow existing geometry tests only.
    // Production captions must use the live corroborated count below.
    #[cfg(test)]
    pub(super) members: usize,
}

#[cfg(test)]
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
pub(super) fn voice_identity(raw: &str) -> String {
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
pub(super) struct RoomMembership {
    ticket: model::voice::VoiceRoomTicket,
    members: Vec<u32>,
}

impl RoomMembership {
    pub(super) fn read(state: &State, ticket: model::voice::VoiceRoomTicket) -> Option<Self> {
        if !state.voice_session_scope.is_some_and(|scope| ticket.identifies(scope)) {
            return None;
        }
        let room = current_room(state, ticket.group, ticket.room)?;
        let mut members: Vec<_> = room.members_in_voice.iter().copied().filter(|id| *id != 0).collect();
        members.sort_unstable();
        members.dedup();
        Some(Self { ticket, members })
    }

    pub(super) fn current(&self, state: &State, ticket: model::voice::VoiceRoomTicket) -> bool {
        // Identical occupants are not transferable consent for a different
        // channel, a renewed lease, or the same account after reauthentication.
        self.ticket == ticket && Self::read(state, ticket).as_ref() == Some(self)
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
        #[cfg(test)]
        members: member_count(&room.members_in_voice),
    }).collect()
}

/// Navigation presentation only. A current exact call is still reachable
/// for its safety controls if the group's current channel permission or
/// roster is retired. This is never a join ticket or a microphone grant.
pub(super) struct GroupEntry {
    pub(super) subtitle: Option<String>,
}

/// Passive projection shared with the Quick Access drawer. Keep safety controls
/// when the target retires, but not media facts from its last roster snapshot.
pub(in crate::bigpicture) struct CallMedia {
    scope: model::voice::VoiceCallScope,
    mic_problem: bool,
    input_pending: bool,
    capture_verified: bool,
    muted: bool,
    talking: bool,
    output: friends_voice::CallPlaybackReadout,
}

pub(in crate::bigpicture) struct PartyReadout {
    pub(in crate::bigpicture) name: String,
    pub(in crate::bigpicture) activity: &'static str,
    pub(in crate::bigpicture) sound_off: bool,
}

/// Exact unique people, in stable identity order. Presentation order does not
/// change with speech, route readback, or the order of a fresh actor snapshot.
pub(super) fn ordered_party_people(
    people: &[model::voice::Participant], local: u64,
) -> Vec<&model::voice::Participant> {
    let mut by_id = std::collections::BTreeMap::new();
    for person in people.iter().filter(|person| person.steam_id != 0) {
        by_id.entry((person.steam_id != local, person.steam_id))
            .and_modify(|entry| *entry = None)
            .or_insert(Some(person));
    }
    by_id.into_values().flatten().collect()
}

fn party_roster_scope_current(
    observed: model::voice::VoiceCallScope, requested: model::voice::VoiceCallScope,
    settings_session: Option<model::voice::VoiceSessionScope>,
) -> bool {
    observed == requested && settings_session == Some(requested.session)
}

impl CallMedia {
    /// Actor speech alone is not current PTT evidence. Both the call page and
    /// QAM consume the same call/route/capture/key-epoch projection.
    pub(in crate::bigpicture) fn local_talking(&self) -> bool { self.talking }

    /// QAM must corroborate the actual roster independently of the room
    /// lease. The witness is display-only, never a microphone or join grant.
    pub(in crate::bigpicture) fn party_roster_confirmed(
        &self, state: &State, scope: model::voice::VoiceCallScope,
        confirmed: Option<(model::voice::VoiceRoomTicket, u64)>,
    ) -> Vec<PartyReadout> {
        let observed = confirmed.and_then(|(ticket, version)| {
            if !ticket.identifies(scope.session) || ticket.target() != scope.target || version == 0 {
                return None;
            }
            current_room(state, ticket.group, ticket.room)
                .filter(|room| room.voice_roster_version == version)
        });
        self.party_roster_with_observation(state, scope, observed)
    }

    // Existing state-only projection fixtures exercise the same member and
    // activity reducer; production passes the actor-corroborated observation.
    #[cfg(test)]
    pub(in crate::bigpicture) fn party_roster(
        &self, state: &State, scope: model::voice::VoiceCallScope,
    ) -> Vec<PartyReadout> {
        let room = match scope.target {
            model::voice::CallTarget::Room { group, room } => current_room(state, group, room),
            _ => None,
        };
        self.party_roster_with_observation(state, scope, room)
    }

    fn party_roster_with_observation(
        &self, state: &State, scope: model::voice::VoiceCallScope,
        observed_room: Option<&model::ChatRoomChannel>,
    ) -> Vec<PartyReadout> {
        use model::voice::CallTarget;
        // The full group page already withholds participants when Settings
        // still belongs to a retired login. QAM otherwise accepts an
        // Unverified playback projection and paints the old roster's names
        // and sound-off flags alongside it. Keep safety controls and passive
        // route status available, but never pair those with unbound people.
        let CallTarget::Room { .. } = scope.target else { return Vec::new(); };
        if !party_roster_scope_current(self.scope, scope, state.voice_settings.readback.session)
            || friends_voice::call_playback_readout(state, scope).is_none()
        {
            return Vec::new();
        }
        let Some(call) = state.voice.call.as_ref() else { return Vec::new(); };
        let people = ordered_party_people(&call.people, scope.session.account);
        let mut names: Vec<_> = people.iter().map(|person| {
            let id = person.steam_id;
            let name = if id == scope.session.account { i18n::t!("You").to_owned() }
                else { voice_identity(&state.persona(id).display_name()) };
            (id, name)
        }).collect();
        member_labels(&mut names);
        // A room lease does not prove that every retained call participant
        // still belongs to its roster. Match the full page's activity gate;
        // an explicitly absent member cannot light Talking or Sound off.
        people.into_iter().zip(names).map(|(person, (_, name))| {
            let (activity, sound) = friends_voice::visible_participant_status(
                state, scope, call, person, observed_room);
            PartyReadout { name, activity, sound_off: sound.is_some() }
        }).collect()
    }

    pub(in crate::bigpicture) fn mic_label(&self) -> String {
        if self.input_pending {
            return [Some(i18n::t!("Pending")), self.muted.then_some(i18n::t!("Muted"))]
                .into_iter().flatten().collect::<Vec<_>>().join(" · ");
        }
        if !self.mic_problem && !self.muted && !self.talking {
            return if self.capture_verified { i18n::t!("Microphone allowed for this call") }
                else { i18n::t!("Selected, not yet verified") }.to_owned();
        }
        [self.mic_problem.then_some(i18n::t!("Microphone unavailable")),
         self.muted.then_some(i18n::t!("Muted")),
         self.talking.then_some(i18n::t!("Talking"))].into_iter().flatten()
            .collect::<Vec<_>>().join(" · ")
    }

    pub(in crate::bigpicture) fn playback_label(&self) -> String { self.output.label() }
}

pub(in crate::bigpicture) fn current_call_media(
    state: &State, scope: model::voice::VoiceCallScope,
    mut live_room: impl FnMut(model::voice::VoiceSessionScope, u64, u64) -> bool,
) -> Option<CallMedia> {
    let output = friends_voice::call_playback_readout(state, scope)?;
    if let model::voice::CallTarget::Room { group, room } = scope.target
        && !live_room(scope.session, group, room) { return None; }
    let call = state.voice.call.as_ref()?;
    let input_pending = friends_voice::call_device_change_pending(state, scope, true);
    Some(CallMedia { scope, mic_problem: !input_pending && call.mic_problem.is_some(), input_pending,
        capture_verified: !call.muted && friends_voice::activity_route_current(state, scope, true),
        muted: call.muted, talking: friends_voice::self_speaking(state, scope, call), output })
}

pub(in crate::bigpicture) fn live_voice_room(
    client: &client::Client, session: model::voice::VoiceSessionScope, group: u64, room: u64,
) -> bool {
    client.voice_room_ticket(session, group, room).is_some_and(|ticket|
        ticket.identifies(session) && ticket.group == group && ticket.room == room)
}

fn entry_with_rooms(
    state: &State, group: u64,
    mut live_room: impl FnMut(model::voice::VoiceSessionScope, u64, u64) -> bool,
    group_count: impl FnOnce(model::voice::VoiceSessionScope, &model::ChatGroup) -> Option<usize>,
) -> Option<GroupEntry> {
    use crate::bigpicture::steam_ui::{self, VoiceNoticeKey};
    use model::voice::CallTarget;
    if group == 0 { return None; }
    let roster = state.chat_groups.get(&group).filter(|g| g.id == group);
    if let Some(VoiceNoticeKey::Call(scope, phase, _)) = steam_ui::voice_projection(state).call
        && matches!(scope.target, CallTarget::Room { group: target, room } if target == group && room != 0)
    {
        let media = current_call_media(state, scope, &mut live_room);
        // Like the full call page, keep the safety link after admission
        // retires, but do not claim this room is still connected.
        let phase_label = if phase == model::voice::CallPhase::InCall && media.is_none() {
            i18n::t!("Not confirmed")
        } else {
            friends_voice::call_phase_label(phase)
        };
        let mut subtitle = phase_label.to_owned();
        // Only this exact live room may report either local media direction.
        if let Some(media) = media {
            // The entry elides at the end. Keep a local route fault at the
            // front, with the microphone taking priority if both fail.
            // Intentional Sound off and zero gain are not device faults.
            let mic_problem = media.mic_problem;
            let mut playback = media.output.compact_issue();
            if mic_problem {
                subtitle = i18n::t!("Microphone unavailable").to_owned();
            } else if media.output == friends_voice::CallPlaybackReadout::Unavailable
                && let Some(issue) = playback.take()
            {
                subtitle = format!("{issue} · {phase_label}");
            }
            let switching = media.input_pending.then(|| format!("{}: {}", i18n::t!("Microphone"), i18n::t!("Pending")));
            for label in [
                switching.as_deref(),
                media.muted.then_some(i18n::t!("Muted")),
                media.talking.then_some(i18n::t!("Talking")),
                playback.as_deref(),
                mic_problem.then_some(phase_label),
            ].into_iter().flatten() {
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
    let live = steam_ui::unique_group_voice_channels(roster)
        .any(|channel| live_room(session, group, channel.id));
    let subtitle = if !live {
        Some(i18n::t!("Voice session unavailable").to_owned())
    } else {
        // A current join lease does not prove current membership. Count all
        // presently admitted rooms only when the actor corroborates this
        // exact State roster, including explicit zero.
        group_count(session, roster).map(|members| i18n::t!("{n} in voice channels", n = members).to_string())
    };
    Some(GroupEntry { subtitle })
}

pub(super) fn entry(state: &State, client: &client::Client, group: u64) -> Option<GroupEntry> {
    entry_with_rooms(state, group, |session, group, room| live_voice_room(client, session, group, room),
        |session, roster| client.voice_group_member_count(session, roster))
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


/// Paint-only aliases for identical visible names. IDs decide the stable
/// order but are never printed, and the labels never decide an action target.
pub(super) fn member_labels(rows: &mut [(u64, String)]) {
    // Both the full page's gain/mute rows and the passive QAM readout
    // use these captions. Keep literal names (including "#1 · Sam") out
    // of the pool of aliases; a label must never identify two people.
    let mut names = std::collections::HashMap::<String, Vec<(u64, usize)>>::new();
    for (index, (id, label)) in rows.iter().enumerate() {
        names.entry(label.clone()).or_default().push((*id, index));
    }
    for members in names.values_mut().filter(|members| members.len() > 1) {
        members.sort_unstable();
    }
    for (name, members) in names.iter().filter(|(_, members)| members.len() > 1) {
        let mut ordinal = 0usize;
        for &(_, index) in members {
            loop {
                ordinal += 1;
                let alias = format!("#{ordinal} · {name}");
                if !names.contains_key(&alias) {
                    rows[index].1 = alias;
                    break;
                }
            }
        }
    }
}

/// The gain operation requires both the name and the focused button. Revealing
/// only the button can leave an apparently enabled but permanently inert row.
pub(super) fn member_reveal(previous: Option<(egui::Rect, egui::Rect)>,
    required: egui::Rect, clip: egui::Rect, navigation: bool) -> bool {
    required.is_finite() && required.is_positive() && clip.is_finite() && clip.is_positive()
        && required.height() <= clip.height()
        && required.left() >= clip.left() && required.right() <= clip.right()
        && !clip.contains_rect(required)
        && (navigation || previous.is_some_and(|(old, aperture)|
            aperture.contains_rect(old) && (old != required || aperture != clip)))
}
pub(super) fn show(bp: &mut BigPicture, ui: &mut Ui, f: &mut Frame, top: f32, group_id: u64) -> f32 {
    friends_voice::show_voice(bp, ui, f, top, View::Group(group_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Existing media/navigation tests synthesize their own known room set.
    // Supply its explicit trusted fixture count separately from the mocked
    // admission lease; production uses the real corroborating registry API.
    fn fixture_entry_with_rooms(state: &State, group: u64,
        live_room: impl FnMut(model::voice::VoiceSessionScope, u64, u64) -> bool)
        -> Option<GroupEntry> {
        let live_room = std::cell::RefCell::new(live_room);
        super::entry_with_rooms(state, group,
            |s,g,r| (live_room.borrow_mut())(s,g,r),
            |session, roster| {
                let members: std::collections::HashSet<_> =
                    crate::bigpicture::steam_ui::unique_group_voice_channels(roster)
                    .filter(|r| (live_room.borrow_mut())(session, roster.id, r.id))
                    .flat_map(|r| r.members_in_voice.iter().copied()).filter(|id| *id != 0).collect();
                Some(members.len())
            })
    }

    #[test]
    fn w53_group_voice_count_requires_current_state_readback_under_same_lease() {
        use model::{ChatGroup, ChatRoomChannel, voice::VoiceSessionScope};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let room = |id, members| ChatRoomChannel { id, voice_allowed:true, members_in_voice:members,
            ..Default::default() };
        let groups = |members| vec![
            ChatGroup { id:22, rooms:vec![room(8,members),room(9,vec![2,2,0])], ..Default::default() },
            ChatGroup { id:23, rooms:vec![room(8,vec![55])], ..Default::default() },
        ];
        let mut state = State::default();
        state.link=client::Link::Online;
        state.phase=client::state::Phase::LoggedIn;
        state.steam_id=session.account;
        state.voice_session_scope=Some(session);
        let subtitle = |state:&State, group| super::entry(state,&client,group).unwrap().subtitle;
        let first=client.test_publish_voice_roster(session, groups(vec![1,1,2,0])).unwrap();
        state.apply(&first);
        let original = client.voice_room_ticket(session,22,8).unwrap();
        assert_eq!(subtitle(&state,22),Some(i18n::t!("{n} in voice channels",n=2).to_string()));
        assert_eq!(subtitle(&state,23),Some(i18n::t!("{n} in voice channels",n=1).to_string()));
        let old=state.chat_groups[&22].clone();
        let next=client.test_publish_voice_roster(session,groups(vec![8,0,8])).unwrap();
        assert_eq!(client.voice_room_ticket(session,22,8),Some(original));
        // Actor already captured a different roster, State hasn't applied it.
        assert_eq!(subtitle(&state,22),None);
        assert_eq!(client.voice_room_member_count(original,&old.rooms[0]),None);
        state.apply(&next);
        assert_eq!(subtitle(&state,22),Some(i18n::t!("{n} in voice channels",n=2).to_string()));
        assert_eq!(client.voice_room_member_count(original,&state.chat_groups[&22].rooms[0]),Some(1));
        // Even an identical roster on same ID re-entry cannot reuse a version.
        let leave=client.test_publish_voice_roster(session, vec![]).unwrap();
        let rejoin=client.test_publish_voice_roster(session,groups(vec![8,0,8])).unwrap();
        let fresh=client.voice_room_ticket(session,22,8).unwrap();
        assert_ne!(fresh,original);
        assert_eq!(subtitle(&state,22),None);
        state.apply(&leave);
        state.apply(&rejoin);
        assert_eq!(subtitle(&state,22),Some(i18n::t!("{n} in voice channels",n=2).to_string()));
        assert_eq!(client.voice_room_member_count(original,&state.chat_groups[&22].rooms[0]),None);
        let empty=client.test_publish_voice_roster(session,vec![
            ChatGroup{id:22,rooms:vec![room(8,Vec::new())],..Default::default()}
        ]).unwrap();
        assert_eq!(subtitle(&state,22),None);
        state.apply(&empty);
        assert_eq!(subtitle(&state,22),Some(i18n::t!("{n} in voice channels",n=0).to_string()));
        // Same room/node under a new account/epoch is not a State receipt.
        let other=VoiceSessionScope { account:9,epoch:10 };
        let _=client.test_publish_voice_roster(other,groups(Vec::new())).unwrap();
        assert_eq!(client.voice_room_member_count(fresh,&state.chat_groups[&22].rooms[0]),None);
        assert_eq!(subtitle(&state,22),Some(i18n::t!("Voice session unavailable").to_owned()));
        assert!(rx.try_recv().is_err(),"readout cannot submit a voice operation");
    }


    #[test]
    fn w52_group_member_scroll_aliases_serialize_no_identity_and_survive_reorder() {
        use super::member_labels;
        let source: Vec<_> = (1000..1192).rev().map(|id| (id,
            if id % 2 == 0 { "Même nom • 同名".to_owned() } else { format!("Fixture {}", id - 1000) })).collect();
        let mut before = source.clone();
        let mut reordered = source;
        reordered.reverse();
        member_labels(&mut before);
        member_labels(&mut reordered);
        before.sort_unstable_by_key(|row| row.0);
        assert_eq!(before, reordered);
        assert_eq!(before[0].1, "#1 · Même nom • 同名");
        assert_eq!(before[1].1, "Fixture 1");
        assert_eq!(before[190].1, "#96 · Même nom • 同名");
        assert!(!before[190].1.contains("1190"));
    }

    #[test]
    fn m42b_member_action_captions_do_not_shadow_literal_member_after_reorder() {
        let roster = vec![(9004, "Sam".to_owned()), (9001, "#1 · Sam".to_owned()),
            (9002, "Sam".to_owned()), (9005, "#3 · Sam".to_owned())];
        let mut expected = vec![(9004, "#4 · Sam".to_owned()), (9001, "#1 · Sam".to_owned()),
            (9002, "#2 · Sam".to_owned()), (9005, "#3 · Sam".to_owned())];
        expected.sort_unstable();
        for reverse in [false, true] {
            let mut observed = roster.clone();
            if reverse { observed.reverse(); }
            member_labels(&mut observed);
            observed.sort_unstable();
            assert_eq!(observed, expected);
        }
    }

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
        let entry = |state:&client::State, group| fixture_entry_with_rooms(state, group,
            |s,g,r| s == session && g == 22 && r == 8);
        assert_eq!(entry(&state,22).unwrap().subtitle,
            Some(i18n::t!("{n} in voice channels",n=2).to_string()));
        assert_eq!(fixture_entry_with_rooms(&state,22,|_,_,_|false).unwrap().subtitle.as_deref(),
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
    fn m43q_group_entry_does_not_claim_a_retired_room_during_a_b_a() {
        use client::Event;
        use model::{ChatGroup, ChatRoomChannel, Relationship, voice::{
            Call, CallPhase, CallTarget, VoiceCallScope, VoiceEvent, VoiceInviteTicket,
            VoiceSessionScope, VoiceState,
        }};

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let call = |generation, room| VoiceCallScope {
            session, generation, target: CallTarget::Room { group: 22, room },
        };
        let (a, b, new_a) = (call(1, 8), call(2, 9), call(3, 8));
        let roster = |ids: &[u64]| vec![ChatGroup {
            id: 22,
            rooms: ids.iter().map(|&id| ChatRoomChannel {
                id, voice_allowed: true, ..Default::default()
            }).collect(),
            ..Default::default()
        }];
        let snapshot = |scope: VoiceCallScope, phase, muted, invite: Option<VoiceInviteTicket>| {
            Event::Voice(VoiceEvent::State(VoiceState {
                call: Some(Call { target: scope.target, phase, people: Vec::new(), muted,
                    deaf: false, mic_problem: None, speaker_problem: None }),
                incoming_tickets: invite.into_iter().collect(),
                ..Default::default()
            }))
        };
        let mut state = State::default();
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = session.account;
        state.apply(&Event::VoiceSessionScope(Some(session)));
        state.apply(&client.test_publish_voice_roster(session, roster(&[8, 9])).unwrap());

        let subtitle = |state: &State| super::entry(state, &client, 22).unwrap().subtitle.unwrap();
        let connected = i18n::t!("In voice chat");
        let unconfirmed = i18n::t!("Not confirmed");
        state.apply(&snapshot(a, CallPhase::InCall, true, None));
        state.apply(&Event::VoiceScope(Some(a)));
        assert_eq!(subtitle(&state), format!("{connected} · {}", i18n::t!("Muted")));

        state.apply(&Event::VoiceScope(None));
        assert_eq!(subtitle(&state), i18n::t!("{n} in voice channels", n = 0),
            "raw A must not retain the active-seat caption");
        let old_invite = VoiceInviteTicket {
            session: VoiceSessionScope { epoch: 7, ..session },
            peer: 31, voice_chat: 17, generation: 1,
        };
        state.friends.insert(old_invite.peer, Relationship::Friend);
        state.apply(&snapshot(b, CallPhase::InCall, false, Some(old_invite)));
        state.apply(&Event::VoiceScope(Some(b)));
        state.apply(&Event::VoiceScope(Some(a)));
        assert_eq!(state.voice_call_scope, Some(b), "late A cannot claim B's snapshot");
        assert!(state.voice.incoming_tickets.is_empty());
        assert_eq!(subtitle(&state), connected);
        state.apply(&Event::VoiceRejected("synthetic delayed refusal".into()));
        assert_eq!(subtitle(&state), connected, "unscoped refusal is not B's result");

        let remove_b = client.test_publish_voice_roster(session, roster(&[8])).unwrap();
        assert!(state.chat_groups[&22].rooms.iter().any(|row| row.id == 9));
        assert_eq!(subtitle(&state), unconfirmed, "actor retirement precedes the UI roster event");
        state.apply(&remove_b);
        assert_eq!(subtitle(&state), unconfirmed, "the exact safety entry remains available");
        assert_eq!(state.voice_call_scope, Some(b));

        state.apply(&Event::VoiceScope(None));
        state.apply(&snapshot(new_a, CallPhase::Connecting, false, None));
        state.apply(&Event::VoiceScope(Some(new_a)));
        state.apply(&Event::VoiceScope(Some(b)));
        assert_eq!(state.voice_call_scope, Some(new_a));
        assert_eq!(subtitle(&state), super::friends_voice::call_phase_label(CallPhase::Connecting));
        state.apply(&snapshot(new_a, CallPhase::InCall, false, None));
        assert_eq!(subtitle(&state), connected, "fresh A must not retain old A's mute or B's retirement");
        assert!(rx.try_recv().is_err(), "no voice or device command is sent by the entry");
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
        let subtitle = |s: &client::State, group| fixture_entry_with_rooms(s, group,
            |owner, current, room| owner == session && current == group && room == 8)
            .unwrap().subtitle.unwrap();
        let ours = subtitle(&state, 22);
        assert!(ours.contains(i18n::t!("Muted")) && ours.contains(i18n::t!("Sound off")));
        assert_eq!(subtitle(&state, 23), i18n::t!("{n} in voice channels", n = 1).to_string());
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert_eq!(subtitle(&state, 22), i18n::t!("Reconnecting audio…"));
        state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
        state.chat_groups.get_mut(&22).unwrap().rooms.clear();
        assert_eq!(subtitle(&state, 22), i18n::t!("Not confirmed"));
        state.link = client::Link::Offline;
        assert!(fixture_entry_with_rooms(&state, 22, |_, _, _| false).is_none());
    }

    fn w52_room_mic_status_fixture() -> (client::State, model::voice::VoiceSessionScope) {
        use model::{ChatGroup, ChatRoomChannel, voice::{Call, CallPhase, CallTarget, VoiceCallScope, VoiceSessionScope}};
        let mut state = client::State::default();
        state.link = client::Link::Online;
        state.phase = client::state::Phase::LoggedIn;
        state.steam_id = 7;
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        state.voice_session_scope = Some(session);
        for group in [22, 23] {
            state.chat_groups.insert(group, ChatGroup { id: group, rooms: vec![ChatRoomChannel {
                id: 8, voice_allowed: true, members_in_voice: vec![9], ..Default::default()
            }], ..Default::default() });
        }
        let target = CallTarget::Room { group: 22, room: 8 };
        state.voice_call_scope = Some(VoiceCallScope { session, generation: 1, target });
        state.voice.call = Some(Call { target, phase: CallPhase::InCall, people: vec![],
            muted: true, deaf: false, mic_problem: Some("synthetic microphone issue".into()),
            speaker_problem: Some("synthetic speaker issue".into()) });
        state.voice_settings.output_volume = 1.0;
        (state, session)
    }

    #[test]
    fn m43c_review_cannot_move_to_another_ticket_with_identical_members() {
        use model::{ChatGroup, ChatRoomChannel, voice::{VoiceRoomTicket, VoiceSessionScope}};

        let session = VoiceSessionScope { account: 7, epoch: 1 };
        let mut state = client::State::default();
        state.link = client::Link::Online;
        state.steam_id = session.account;
        state.voice_session_scope = Some(session);
        for group in [22, 23] {
            let rooms = [8, 9].into_iter().map(|id| ChatRoomChannel {
                id, voice_allowed: true, members_in_voice: vec![31, 0, 17, 31], ..Default::default()
            }).collect();
            state.chat_groups.insert(group, ChatGroup { id: group, rooms, ..Default::default() });
        }
        let original = VoiceRoomTicket { session, group: 22, room: 8, lease: 3 };
        let review = super::RoomMembership::read(&state, original).unwrap();
        state.chat_groups.get_mut(&22).unwrap().rooms[0].members_in_voice = vec![17, 31];
        assert!(review.current(&state, original), "same people, reordered and deduplicated");
        for replacement in [
            VoiceRoomTicket { group: 23, ..original },
            VoiceRoomTicket { room: 9, ..original },
            VoiceRoomTicket { lease: 4, ..original },
        ] {
            let fresh = super::RoomMembership::read(&state, replacement).unwrap();
            assert!(fresh.current(&state, replacement));
            assert!(!review.current(&state, replacement), "review adopted a new ticket: {replacement:?}");
        }
        state.chat_groups.get_mut(&22).unwrap().rooms[0].members_in_voice = vec![17, 32];
        assert!(!review.current(&state, original), "one member replaced at the same headcount");
        state.chat_groups.get_mut(&22).unwrap().rooms[0].members_in_voice = vec![17, 31];
        let renewed = VoiceRoomTicket { session: VoiceSessionScope { epoch: 2, ..session }, ..original };
        state.voice_session_scope = Some(renewed.session);
        assert!(super::RoomMembership::read(&state, renewed).unwrap().current(&state, renewed));
        assert!(!review.current(&state, renewed), "same account after reauthentication");
        assert!(!review.current(&state, original), "old session retired");
        state.link = client::Link::Offline;
        assert!(super::RoomMembership::read(&state, renewed).is_none());
    }

    #[test]
    fn m43c_party_handover_preserves_personal_mute_and_gain_not_the_old_name() {
        use client::{Event, State};
        use model::{Persona, voice::Participant};

        let (mut state, session) = w52_room_mic_status_fixture();
        state.account = "synthetic".into();
        let scope = state.voice_call_scope.unwrap();
        state.chat_groups.get_mut(&22).unwrap().rooms[0].members_in_voice = vec![31, 32];
        state.chat_groups.get_mut(&23).unwrap().rooms[0].members_in_voice = vec![32];
        for id in [31, 32] {
            state.personas.insert(id, Persona { steam_id: id, name: "Same name".into(), ..Default::default() });
        }
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.output_device.verified_route = Some((scope, "synthetic-out".into()));
        state.voice_settings.set_volume(31, 0.4);
        state.voice_settings.people_muted.insert(31);
        let person = |steam_id, stream_revision| Participant {
            steam_id, stream_revision, talking: true, ..Default::default()
        };
        let call = state.voice.call.as_mut().unwrap();
        call.speaker_problem = None;
        call.people = vec![person(31, 3)];
        let read = |s: &State| super::current_call_media(s, scope,
            |owner, group, room| owner == session && group == 22 && room == 8);
        let row = |s: &State| {
            let rows = read(s).unwrap().party_roster(s, scope);
            assert_eq!(rows.len(), 1);
            let row = rows.into_iter().next().unwrap();
            (row.name, row.activity, row.sound_off)
        };
        let idle = i18n::t!("In voice chat");
        let talking = i18n::t!("Talking");
        assert_eq!(row(&state), ("Same name".into(), idle, false));
        // Closing a panel drops a projection, not the call or the user's settings.
        drop(read(&state).unwrap());
        assert_eq!(state.voice_call_scope, Some(scope));
        assert_eq!(row(&state).1, idle);
        state.voice.call.as_mut().unwrap().people = vec![person(32, 4)];
        assert_eq!(row(&state), ("Same name".into(), talking, false));
        assert!(!state.voice_settings.muted_for_me(32));
        assert_eq!(state.voice_settings.volume_of(32), 1.0);
        state.voice_settings.set_volume(32, 0.0);
        assert_eq!(row(&state).1, idle);
        assert!(!state.voice_settings.muted_for_me(32), "zero gain is not a mute write");
        state.voice.call.as_mut().unwrap().people = vec![person(31, 5)];
        assert_eq!(row(&state).1, idle);
        assert!(state.voice_settings.muted_for_me(31));
        assert_eq!(state.voice_settings.volume_of(31), 0.4);
        let stale = read(&state).unwrap();
        state.apply(&Event::VoiceScope(None));
        assert!(read(&state).is_none(), "actual call retirement, unlike panel close");
        assert!(stale.party_roster(&state, scope).is_empty());

        // Another group reuses the same visible room number and member name.
        // A late output-route receipt for the previous call cannot light it up.
        let next = model::voice::VoiceCallScope {
            generation: scope.generation + 1,
            target: model::voice::CallTarget::Room { group: 23, room: 8 },
            ..scope
        };
        let next_call = state.voice.call.as_mut().unwrap();
        next_call.target = next.target;
        next_call.people = vec![person(32, 11)];
        state.voice_settings.set_volume(32, 1.0);
        state.apply(&Event::VoiceScope(Some(next)));
        assert!(read(&state).is_none());
        assert!(stale.party_roster(&state, next).is_empty());
        let next_activity = |s: &State| {
            let media = super::current_call_media(s, next,
                |owner, group, room| owner == session && group == 23 && room == 8).unwrap();
            let rows = media.party_roster(s, next);
            assert_eq!(rows.len(), 1);
            rows[0].activity
        };
        assert_eq!(next_activity(&state), idle);
        state.voice_settings.readback.output_device.verified_route = Some((next, "synthetic-out".into()));
        assert_eq!(next_activity(&state), talking);
        assert!(state.voice_settings.muted_for_me(31));
    }

    #[test]
    fn w52_room_mic_status_retains_independent_fault_mute_and_output_only_for_current_call() {
        use model::voice::{CallPhase, VoiceSessionScope};
        let (mut state, session) = w52_room_mic_status_fixture();
        let entry = |state: &client::State, group| fixture_entry_with_rooms(state, group,
            |owner, current, room| owner == session && current == group && room == 8);
        let subtitle = |state: &client::State, group| entry(state, group).unwrap().subtitle.unwrap();
        let mic = i18n::t!("Microphone unavailable");
        let muted = i18n::t!("Muted");
        let speakers = i18n::t!("Speakers unavailable");
        let phase = i18n::t!("In voice chat");
        assert_eq!(subtitle(&state, 22), format!("{mic} · {muted} · {speakers} · {phase}"));
        assert!(!subtitle(&state, 22).contains("synthetic"), "never publish raw driver text");
        assert_eq!(subtitle(&state, 23), i18n::t!("{n} in voice channels", n = 1).to_string());
        state.voice.call.as_mut().unwrap().deaf = true;
        assert_eq!(subtitle(&state, 22), format!("{mic} · {muted} · {} · {phase}", i18n::t!("Sound off")));
        state.voice.call.as_mut().unwrap().deaf = false;
        state.voice.call.as_mut().unwrap().mic_problem = None;
        assert_eq!(subtitle(&state, 22), format!("{speakers} · {phase} · {muted}"));
        state.voice.call.as_mut().unwrap().speaker_problem = None;
        assert_eq!(subtitle(&state, 22), format!("{phase} · {muted}"));
        state.voice.call.as_mut().unwrap().muted = false;
        assert_eq!(subtitle(&state, 22), phase);
        // Either direction can fail without explicit mute.
        state.voice.call.as_mut().unwrap().mic_problem = Some("synthetic microphone issue".into());
        assert_eq!(subtitle(&state, 22), format!("{mic} · {phase}"));
        state.voice.call.as_mut().unwrap().muted = true;
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert_eq!(subtitle(&state, 22), i18n::t!("Reconnecting audio…"));
        state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
        state.chat_groups.get_mut(&22).unwrap().rooms.clear();
        assert_eq!(subtitle(&state, 22), i18n::t!("Not confirmed"), "retired room is safety-navigation only");
        state.voice_call_scope = None;
        assert!(entry(&state, 22).is_none(), "cached call after leave is not an entry");
        state.voice_session_scope = Some(VoiceSessionScope { epoch: 9, ..session });
        assert!(entry(&state, 22).is_none());
        state.link = client::Link::Offline;
        assert!(entry(&state, 22).is_none());
    }

    #[test]
    fn w52_room_media_reorder_lease_loss_and_exact_recovery_are_read_only() {
        use model::{ChatRoomChannel, voice::{CallPhase, Participant, VoiceCallScope, VoiceSessionScope}};
        let (mut state, session) = w52_room_mic_status_fixture();
        let scope = state.voice_call_scope.unwrap();
        let read = |s: &client::State, live: bool| super::current_call_media(s, scope,
            |owner, group, room| live && owner == session && group == 22 && room == 8);
        let mic = i18n::t!("Microphone unavailable");
        let muted = i18n::t!("Muted");
        assert_eq!(read(&state, true).unwrap().mic_label(), format!("{mic} · {muted}"));
        assert_eq!(read(&state, true).unwrap().playback_label(), i18n::t!("Speakers unavailable"));
        let stale_roster = fixture_entry_with_rooms(&state, 22, |_, _, _| false).unwrap();
        assert_eq!(stale_roster.subtitle.as_deref(), Some(i18n::t!("Not confirmed")));
        assert!(read(&state, false).is_none(), "a retired lease retains no device or speaking state");
        let rooms = &mut state.chat_groups.get_mut(&22).unwrap().rooms;
        rooms.insert(0, ChatRoomChannel { id: 9, voice_allowed: true, ..Default::default() });
        rooms.swap(0, 1);
        assert_eq!(read(&state, true).unwrap().mic_label(), format!("{mic} · {muted}"));
        let who = Participant { steam_id: session.account, talking: true, ..Default::default() };
        let call = state.voice.call.as_mut().unwrap();
        call.people.push(who.clone());
        call.mic_problem = None;
        call.speaker_problem = None;
        state.voice_settings.input_volume = 1.0;
        state.voice_settings.input = None;
        state.voice_settings.output = None;
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.capture = Some((scope, 5));
        state.voice_settings.readback.output_device.verified_route = Some((scope, "fixture-out".into()));
        let old = VoiceCallScope { generation: scope.generation + 1, ..scope };
        state.voice_settings.readback.input_device.verified_route = Some((old, "fixture-in".into()));
        assert_eq!(read(&state, true).unwrap().mic_label(), muted, "output recovery cannot unmute");
        state.voice.call.as_mut().unwrap().muted = false;
        assert_eq!(read(&state, true).unwrap().mic_label(), i18n::t!("Selected, not yet verified"), "late input for another generation");
        state.voice_settings.readback.input_device.verified_route = Some((scope, "fixture-in".into()));
        assert_eq!(read(&state, true).unwrap().mic_label(), i18n::t!("Talking"));
        state.voice.call.as_mut().unwrap().people.push(who);
        assert_eq!(read(&state, true).unwrap().mic_label(), i18n::t!("Microphone allowed for this call"), "permission is not ambiguous speech");
        state.voice.call.as_mut().unwrap().people.pop();
        state.voice_settings.readback.capture = None;
        assert_eq!(read(&state, true).unwrap().mic_label(), i18n::t!("Selected, not yet verified"), "still no new capture grant");
        state.voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        assert!(read(&state, true).is_none());
        state.voice.call.as_mut().unwrap().phase = CallPhase::InCall;
        state.voice_call_scope = Some(old);
        assert!(read(&state, true).is_none(), "same room rejoin cannot use old scope");
        state.voice_call_scope = Some(scope);
        state.voice_session_scope = Some(VoiceSessionScope { epoch: session.epoch + 1, ..session });
        assert!(read(&state, true).is_none());
        assert_eq!(state.voice_settings.readback.capture, None);
    }

    #[test]
    fn w52_m25d_group_hud_events_keep_listening_and_talking_independent_and_retire_roster() {
        use client::{Event, State};
        use model::voice::{CallPhase, CallTarget, Participant, VoiceCallScope, VoiceEvent, VoiceSessionScope};
        let (mut state, session) = w52_room_mic_status_fixture();
        state.account = "synthetic".into();
        let old = state.voice_call_scope.unwrap();
        let read = |s: &State, expected: VoiceCallScope| super::current_call_media(s, expected,
            |owner, group, room| owner == expected.session
                && matches!(expected.target, CallTarget::Room { group: g, room: r } if g == group && r == room));
        let mut settings = state.voice_settings.clone();
        settings.push_to_talk = true;
        settings.push_to_talk_key = "V".into();
        settings.input_volume = 1.0;
        settings.output_volume = 1.0;
        settings.readback.session = Some(session);
        settings.readback.capture = Some((old, 9));
        settings.readback.input_device.verified_route = Some((old, "synthetic-in".into()));
        settings.readback.output_device.verified_route = Some((old, "synthetic-out".into()));
        state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
        let mut voice = state.voice.clone();
        let call = voice.call.as_mut().unwrap();
        call.muted = false;
        call.mic_problem = None;
        call.speaker_problem = None;
        call.people = vec![
            Participant { steam_id: session.account, ..Default::default() },
            Participant { steam_id: 9, stream_revision: 2, talking: true, ..Default::default() },
        ];
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        let labels = |s: &State, scope| read(s, scope).unwrap().party_roster(s, scope)
            .into_iter().map(|row| (row.activity, row.sound_off)).collect::<Vec<_>>();
        let idle = i18n::t!("In voice chat");
        let talking = i18n::t!("Talking");
        let muted = i18n::t!("Muted");
        assert_eq!(labels(&state, old), vec![(idle, false), (talking, false)]);
        assert_ne!(read(&state, old).unwrap().mic_label(), talking);
        // A bare talking bit is not a PTT receipt. Keep remote playback
        // independent while the unproven local sample stays dark.
        voice.call.as_mut().unwrap().people[0].talking = true;
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        assert_eq!(labels(&state, old), vec![(idle, false), (talking, false)]);
        assert_ne!(read(&state, old).unwrap().mic_label(), talking);

        // Exercise a fresh actor open-mic sample with the existing verified
        // capture route, not a process-global synthetic key press. Retire
        // the previous sample before changing settings.
        voice.call.as_mut().unwrap().people[0].talking = false;
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        settings.push_to_talk = false;
        state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
        assert_eq!(labels(&state, old), vec![(idle, false), (talking, false)]);
        voice.call.as_mut().unwrap().people[0].talking = true;
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        assert_eq!(labels(&state, old), vec![(talking, false), (talking, false)]);
        assert_eq!(read(&state, old).unwrap().mic_label(), talking);
        voice.call.as_mut().unwrap().people[0].talking = false;
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        assert_eq!(labels(&state, old), vec![(idle, false), (talking, false)]);
        // Mute dominates a lagging positive local sample; playback remains.
        let call = voice.call.as_mut().unwrap();
        call.muted = true;
        call.people[0].talking = true;
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        assert_eq!(labels(&state, old), vec![(muted, false), (talking, false)]);
        assert_eq!(read(&state, old).unwrap().mic_label(), muted);
        // Output off does not mutate any member's microphone state.
        voice.call.as_mut().unwrap().deaf = true;
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        assert_eq!(labels(&state, old), vec![(muted, true), (idle, false)]);
        let retired = read(&state, old).unwrap();
        voice.call.as_mut().unwrap().phase = CallPhase::Reconnecting;
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        assert!(read(&state, old).is_none());
        assert!(retired.party_roster(&state, old).is_empty());
        state.apply(&Event::VoiceScope(None));
        let next_session = VoiceSessionScope { epoch: session.epoch + 1, ..session };
        state.apply(&Event::VoiceSessionScope(Some(next_session)));
        let next = VoiceCallScope { session: next_session, generation: old.generation + 1,
            target: CallTarget::Room { group: 23, room: 8 } };
        let call = voice.call.as_mut().unwrap();
        call.target = next.target;
        call.phase = CallPhase::InCall;
        call.people = vec![Participant { steam_id: 11, stream_revision: 3, talking: true, ..Default::default() }];
        state.chat_groups.get_mut(&23).unwrap().rooms[0].members_in_voice = vec![11];
        call.deaf = false;
        state.apply(&Event::Voice(VoiceEvent::State(voice.clone())));
        state.apply(&Event::VoiceScope(Some(next)));
        // The new state/scope can precede the new Settings; an old receipt
        // cannot authorize the QAM roster even with the same room number.
        state.apply(&Event::Voice(VoiceEvent::Settings(settings.clone())));
        assert!(read(&state, next).is_some(), "Leave/safety and pending output status survive");
        assert!(labels(&state, next).is_empty());
        assert!(read(&state, old).is_none());
        settings.readback.session = Some(next_session);
        settings.readback.output_device.verified_route = Some((next, "synthetic-new-out".into()));
        settings.readback.capture = None;
        settings.readback.input_device.verified_route = None;
        state.apply(&Event::Voice(VoiceEvent::Settings(settings)));
        assert_eq!(labels(&state, next), vec![(talking, false)]);
        assert!(retired.party_roster(&state, next).is_empty(), "old media cannot adopt a replacement");
    }

    fn assert_narrow_native_room_fault(subtitle: &str, fault: &str) {
        use crate::bigpicture::{focus::Focus, steam_skin::SpTypography, steam_ui::primitives::sp_row_action};
        use egui::{Color32, Id, Pos2, Rect, Shape, vec2};
        use ui::{icons, widgets as w};
        let ctx = egui::Context::default();
        let mut textures = crate::test_textures::FrameTextures::default();
        ui::install_fonts(&ctx);
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(1024.0, 300.0));
        for scale in [1.0f32, 1.25, 1.5] {
            let mut focus = Focus::default();
            let mut out = ctx.run_ui(egui::RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                let p = ui.painter();
                // Same subtitle font, pads and right-arrow reservation as
                // the live voice_entry -> sp_row_action painter. Fit the
                // entire first fault but deliberately not the full subtitle.
                let fault_w = p.layout_no_wrap(fault.to_owned(),
                    w::font(SpTypography::FIELD_DESC * scale), Color32::WHITE).size().x;
                let arrow_w = p.layout_no_wrap(icons::CARET_RIGHT.to_owned(),
                    w::font(SpTypography::ACTIVITY_META * scale), Color32::WHITE).size().x;
                let width = fault_w + 24.0*scale + 28.0*scale + arrow_w + 12.0*scale;
                let row = Rect::from_min_size(Pos2::new(10.0, 10.0), vec2(width, 52.0*scale));
                focus.begin(ui, None, false);
                let _ = sp_row_action(ui, &mut focus, Id::new("synthetic-room-entry"), row, screen,
                    i18n::t!("Voice channels"), Some(subtitle), Some(icons::CARET_RIGHT), false, scale);
            });
            textures.with_frame(&mut out, |_, output| {
                let painted = output.shapes.iter().find_map(|shape| match &shape.shape {
                    Shape::Text(text) if text.galley.job.text == subtitle => Some(text),
                    _ => None,
                }).expect("actual native row subtitle");
                assert!(painted.galley.elided, "narrow fixture really crops the longer subtitle");
                let glyphs: String = painted.galley.rows.iter()
                    .flat_map(|row| row.row.glyphs.iter().map(|g| g.chr)).collect();
                assert!(glyphs.starts_with(fault), "complete leading route fault remains visible at {scale}x");
                assert!(glyphs.contains('…'));
            });
        }
    }

    #[test]
    fn w52_room_mic_status_narrow_native_row_retains_complete_fault_before_ellipsis() {
        let (state, _) = w52_room_mic_status_fixture();
        let subtitle = fixture_entry_with_rooms(&state, 22, |_, _, _| true).unwrap().subtitle.unwrap();
        assert_narrow_native_room_fault(&subtitle, i18n::t!("Microphone unavailable"));
    }

    #[test]
    fn m36b_room_speaker_fault_narrow_native_row_preserves_current_playback_status() {
        use model::voice::VoiceSettingsTicket;
        // Locale is process-global. Keep the bilingual synthetic frames out
        // of the process running the rest of the desktop test harness.
        const CHILD: &str = "AURORA_M36B_ROOM_SPEAKER_FAULT_FIXTURE";
        const DONE: &str = "m36b-room-speaker-fault-fixture-finished";
        if std::env::var_os(CHILD).is_none() {
            let thread = std::thread::current();
            let exact = thread.name().expect("named Rust test");
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", exact, "--nocapture", "--test-threads=1"])
                .env(CHILD, "1")
                .output()
                .expect("launch offline voice entry fixture");
            let stdout = String::from_utf8_lossy(&out.stdout);
            assert!(out.status.success() && stdout.contains(DONE),
                "{stdout}\n{}", String::from_utf8_lossy(&out.stderr));
            return;
        }

        for lang in [i18n::Lang::English, i18n::Lang::SimplifiedChinese] {
            i18n::set_language(lang);
            let (mut state, session) = w52_room_mic_status_fixture();
            let scope = state.voice_call_scope.unwrap();
            let subtitle = |state: &client::State, live| fixture_entry_with_rooms(state, 22,
                |owner, group, room| live && owner == session && group == 22 && room == 8)
                    .unwrap().subtitle.unwrap();
            let phase = i18n::t!("In voice chat");
            let mic = i18n::t!("Microphone unavailable");
            let speakers = i18n::t!("Speakers unavailable");
            let muted = i18n::t!("Muted");
            let sound_off = i18n::t!("Sound off");
            let switching = format!("{}: {}", i18n::t!("Microphone"), i18n::t!("Pending"));
            let ticket = VoiceSettingsTicket { session, call: Some(scope), revision: 1, request: 1 };

            // Both faults are independent, without moving the input fault.
            assert_eq!(subtitle(&state, true), format!("{mic} · {muted} · {speakers} · {phase}"));
            state.voice.call.as_mut().unwrap().mic_problem = None;
            let output_fault = subtitle(&state, true);
            assert_eq!(output_fault, format!("{speakers} · {phase} · {muted}"));
            assert_narrow_native_room_fault(&output_fault, speakers);
            // The safety entry survives retirement, but the room is no longer confirmed.
            assert_eq!(subtitle(&state, false), i18n::t!("Not confirmed"));

            // An input switch does not demote an independent output fault.
            state.voice_settings.readback.session = Some(session);
            state.voice_settings.readback.input_device.pending = Some((ticket, None));
            assert_eq!(subtitle(&state, true), format!("{speakers} · {phase} · {switching} · {muted}"));
            state.voice_settings.readback.input_device.pending = None;
            // A current output switch supersedes the old fault; intentional
            // Sound off and a recovered route must not inherit its priority.
            state.voice_settings.readback.output_device.pending = Some((ticket, None));
            assert_eq!(subtitle(&state, true), format!("{phase} · {muted}"));
            state.voice_settings.readback.output_device.pending = None;
            state.voice.call.as_mut().unwrap().deaf = true;
            assert_eq!(subtitle(&state, true), format!("{phase} · {muted} · {sound_off}"));
            let call = state.voice.call.as_mut().unwrap();
            call.deaf = false;
            call.speaker_problem = None;
            assert_eq!(subtitle(&state, true), format!("{phase} · {muted}"));
            state.voice.call.as_mut().unwrap().mic_problem = Some("synthetic microphone issue".into());
            assert_eq!(subtitle(&state, true), format!("{mic} · {muted} · {phase}"));
        }
        println!("{DONE}");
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
        assert!(fixture_entry_with_rooms(&state,22,|_,_,_|panic!("offline cannot obtain a room ticket")).is_none());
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

    #[test]
    fn m52h_room_membership_and_media_retire_on_same_group_successor_and_friend() {
        use model::{ChatRoomChannel, Relationship};
        use model::voice::{CallTarget, VoiceCallScope, VoiceRoomTicket, Participant};
        let (mut state, session) = w52_room_mic_status_fixture();
        let prior = state.voice_call_scope.unwrap();
        let old_peer = model::account_to_steam_id(9);
        let new_peer = model::account_to_steam_id(10);
        let old_ticket = VoiceRoomTicket { session, group: 22, room: 8, lease: 1 };
        let new_ticket = VoiceRoomTicket { session, group: 22, room: 9, lease: 2 };
        state.chat_groups.get_mut(&22).unwrap().rooms[0].name = "Same".into();
        state.chat_groups.get_mut(&22).unwrap().rooms.push(ChatRoomChannel {
            id: 9, name: "Same".into(), voice_allowed: true, members_in_voice: vec![10], ..Default::default()
        });
        let review = RoomMembership::read(&state, old_ticket).unwrap();
        assert!(!review.current(&state, new_ticket));
        state.voice_settings.readback.session = Some(session);
        let original = current_call_media(&state, prior, |_, g, r| g == 22 && r == 8).unwrap();
        let current = VoiceCallScope { target: new_ticket.target(), generation: prior.generation + 1, ..prior };
        // The old A scope must not act on a newly published B raw call.
        state.voice.call.as_mut().unwrap().target = current.target;
        assert!(current_call_media(&state, prior, |_, _, _| true).is_none());
        assert!(current_call_media(&state, current, |_, _, _| true).is_none());
        state.voice_call_scope = Some(current);
        state.voice.call.as_mut().unwrap().people = vec![
            Participant { steam_id: old_peer, stream_revision: 3, talking: true, muted: true, ..Default::default() },
            Participant { steam_id: new_peer, stream_revision: 4, ..Default::default() },
        ];
        assert!(original.party_roster(&state, current).is_empty(), "A readout cannot claim B");
        let media = current_call_media(&state, current, |_, g, r| g == 22 && r == 9).unwrap();
        let raw = state.voice.call.as_ref().unwrap();
        let roster = current_room(&state, 22, 9);
        assert_eq!(friends_voice::visible_participant_status(&state, current, raw, &raw.people[0], roster),
            (i18n::t!("Not confirmed"), None), "late A occupant cannot report sound off in B");
        assert_eq!(friends_voice::visible_participant_status(&state, current, raw, &raw.people[0], current_room(&state,22,8)),
            (i18n::t!("Not confirmed"), None), "same group's retired room cannot authorize B activity");
        state.friends.insert(new_peer, Relationship::Friend);
        let friend = VoiceCallScope { target: CallTarget::Friend(new_peer), generation: current.generation + 1, ..current };
        state.voice.call.as_mut().unwrap().target = friend.target;
        state.voice_call_scope = Some(friend);
        assert!(media.party_roster(&state, friend).is_empty(), "B readout cannot claim direct call");
        assert!(current_call_media(&state, current, |_, _, _| true).is_none());
        assert!(current_call_media(&state, friend, |_, _, _| true).unwrap().party_roster(&state, friend).is_empty());
        // An old same-name room refresh does not recreate the original reviewed ticket.
        state.chat_groups.get_mut(&22).unwrap().rooms[0].members_in_voice = vec![9, 10];
        assert!(!review.current(&state, old_ticket));
        let renewed = VoiceRoomTicket { lease: 5, ..old_ticket };
        assert!(!review.current(&state, renewed));
    }

    #[test]
    fn m27u_group_friend_handoff_keeps_default_mute_and_rejects_stale_member_or_ptt() {
        use model::voice::{CallTarget, Participant, VoiceCallScope, VoicePttActivity};
        let (mut state, session) = w52_room_mic_status_fixture();
        let room_scope = state.voice_call_scope.unwrap();
        let peer = 9;
        state.friends.insert(peer, model::Relationship::Friend);
        state.voice_settings.input_volume = 1.0;
        state.voice_settings.output_volume = 1.0;
        state.voice_settings.push_to_talk = true;
        state.voice_settings.push_to_talk_key = "V".into();
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.capture = Some((room_scope, 5));
        state.voice_settings.readback.input_device.verified_route = Some((room_scope, "mic".into()));
        state.voice_settings.readback.output_device.verified_route = Some((room_scope, "out".into()));
        let call = state.voice.call.as_mut().unwrap();
        call.mic_problem = None;
        call.speaker_problem = None;
        call.muted = false;
        call.people = vec![
            Participant {
                steam_id: session.account, talking: true,
                local_ptt_activity: Some(VoicePttActivity {
                    call: room_scope, capture_revision: 5, key: "V", key_epoch: 12,
                }),
                ..Default::default()
            },
            Participant { steam_id: peer, stream_revision: 4, talking: true, ..Default::default() },
        ];
        // Switch from group room to direct friend call: old room media and party roster retire.
        let friend_scope = VoiceCallScope {
            generation: room_scope.generation + 1,
            target: CallTarget::Friend(peer),
            ..room_scope
        };
        state.voice_call_scope = Some(friend_scope);
        let call = state.voice.call.as_mut().unwrap();
        call.target = friend_scope.target;
        call.muted = true;
        state.voice_settings.readback.capture = Some((friend_scope, 6));
        state.voice_settings.readback.input_device.verified_route = Some((friend_scope, "mic".into()));
        state.voice_settings.readback.output_device.verified_route = Some((friend_scope, "out".into()));
        let live_room = |s, g, r| s == session && g == 22 && r == 8;
        assert!(super::current_call_media(&state, room_scope, live_room).is_none());
        let friend_media = super::current_call_media(&state, friend_scope, live_room).unwrap();
        assert!(!friend_media.local_talking(), "default mute and old room PTT sample stay dark");
        assert!(friend_media.party_roster(&state, friend_scope).is_empty(),
            "friend call never inherits group party roster");
        // Group entry reverts to passive channel count rather than active call status.
        assert_eq!(fixture_entry_with_rooms(&state, 22, live_room).unwrap().subtitle,
            Some(i18n::t!("{n} in voice channels", n = 1).to_string()));
    }

    // One room, two independent route changes; stale route results and actor
    // membership counts must not reanimate old call media after its retirement.
    #[test]
    fn m56t_same_named_cross_group_return_cannot_reuse_retired_room_review() {
        use client::Event;
        use model::{ChatGroup, ChatRoomChannel, voice::{
            Call, CallPhase, CallTarget, VoiceCallScope, VoiceEvent, VoiceSessionScope, VoiceState,
        }};
        use crate::bigpicture::steam_ui::{voice_projection, voice_route_available, VoiceNoticeKey, VoiceRoute};
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let client = client::Client::from_sender(tx);
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let channel = |id| ChatRoomChannel {
            id, name: "Same synthetic voice channel".into(), voice_allowed: true,
            members_in_voice: vec![10, 10, 0, 11], ..Default::default()
        };
        let group = |id, rooms| ChatGroup {
            id, name: "Same synthetic group".into(), rooms, ..Default::default()
        };
        let both = || vec![group(22, vec![channel(8), channel(9)]), group(23, vec![channel(8)])];
        let mut state = State::default();
        state.account = "fixture".into();
        state.steam_id = session.account;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.apply(&Event::VoiceSessionScope(Some(session)));
        let original = client.test_publish_voice_roster(session, both()).unwrap();
        state.apply(&original);
        let old = client.voice_room_ticket(session, 22, 8).unwrap();
        let other = client.voice_room_ticket(session, 23, 8).unwrap();
        let review = RoomMembership::read(&state, old).unwrap();
        assert!(review.current(&state, old));
        assert!(!review.current(&state, other), "same names, channel number and members in another group are not the reviewed room");
        assert_eq!(rooms(&state, 22).iter().map(|r| r.id).collect::<Vec<_>>(), [8, 9]);
        let a = VoiceCallScope { session, generation: 1, target: old.target() };
        let b = VoiceCallScope { session, generation: 2, target: other.target() };
        let snapshot = |scope: VoiceCallScope, phase| Event::Voice(VoiceEvent::State(VoiceState {
            call: Some(Call { target: scope.target, phase, people: vec![], muted: true,
                deaf: false, mic_problem: None, speaker_problem: None }), ..Default::default()
        }));
        // Only in-memory connecting state is published; no Join or Leave.
        state.apply(&snapshot(a, CallPhase::Connecting));
        state.apply(&Event::VoiceScope(Some(a)));
        assert_eq!(voice_projection(&state).call, Some(VoiceNoticeKey::Call(a, CallPhase::Connecting, true)));
        let deletion = client.test_publish_voice_roster(session, vec![group(23, vec![channel(8)])]).unwrap();
        assert!(current_room(&state, 22, 8).is_some(), "actor can retire ahead of the UI roster");
        assert!(!live_voice_room(&client, session, 22, 8));
        assert!(live_voice_room(&client, session, 23, 8));
        assert!(client.voice_room_member_count(old, current_room(&state, 22, 8).unwrap()).is_none());
        state.apply(&deletion);
        assert!(rooms(&state, 22).is_empty());
        assert!(RoomMembership::read(&state, old).is_none());
        assert!(voice_route_available(&state, VoiceRoute::Group(22)), "exact existing call keeps its safety page even after room deletion");
        assert!(!live_voice_room(&client, session, 22, 8));
        assert_eq!(voice_projection(&state).call, Some(VoiceNoticeKey::Call(a, CallPhase::Connecting, true)));

        // The former safety route disappears on scoped call retirement;
        // a same-number channel in the other group never inherits it.
        state.apply(&Event::VoiceScope(None));
        state.apply(&Event::Voice(VoiceEvent::State(VoiceState::default())));
        assert!(voice_projection(&state).call.is_none());
        assert!(!voice_route_available(&state, VoiceRoute::Group(22)));
        assert!(voice_route_available(&state, VoiceRoute::Group(23)));
        state.apply(&snapshot(b, CallPhase::InCall));
        state.apply(&Event::VoiceScope(Some(b)));
        state.apply(&Event::VoiceScope(Some(a))); // delayed old connecting scope
        assert_eq!(voice_projection(&state).call, Some(VoiceNoticeKey::Call(b, CallPhase::InCall, true)));

        let returned = client.test_publish_voice_roster(session, both()).unwrap();
        let fresh = client.voice_room_ticket(session, 22, 8).unwrap();
        assert_ne!(fresh, old, "same-number room requires a new lease after deletion");
        assert!(RoomMembership::read(&state, fresh).is_none());
        state.apply(&returned);
        assert!(RoomMembership::read(&state, fresh).unwrap().current(&state, fresh));
        assert!(!review.current(&state, fresh));
        assert!(client.voice_room_member_count(old, current_room(&state, 22, 8).unwrap()).is_none());
        assert_eq!(voice_projection(&state).call, Some(VoiceNoticeKey::Call(b, CallPhase::InCall, true)));
        assert_eq!(fresh.target(), CallTarget::Room { group: 22, room: 8 });
        assert_eq!(b.target, CallTarget::Room { group: 23, room: 8 });
        assert!(rx.try_recv().is_err(), "read-only projection and fake publication emitted no voice/device command");
    }

    #[test]
    fn m55k_two_route_changes_then_same_room_successor_are_independent() {
        use model::{ChatGroup, ChatRoomChannel};
        use model::voice::{Call, CallPhase, CallTarget, Participant, VoiceCallScope,
            VoiceSessionScope, VoiceSettingsTicket, VoiceRoomTicket};
        let session = VoiceSessionScope { account: 7, epoch: 8 };
        let target = CallTarget::Room { group: 22, room: 8 };
        let old = VoiceCallScope { session, generation: 9, target };
        let next = VoiceCallScope { generation: 10, ..old };
        let ticket = VoiceRoomTicket { session, group: 22, room: 8, lease: 1 };
        let mut state = State::default();
        state.account = "synthetic".into();
        state.steam_id = session.account;
        state.phase = client::state::Phase::LoggedIn;
        state.link = client::Link::Online;
        state.voice_session_scope = Some(session);
        state.voice_call_scope = Some(old);
        state.chat_groups.insert(22, ChatGroup { id: 22, rooms: vec![ChatRoomChannel {
            id: 8, voice_allowed: true, members_in_voice: vec![7,9,9,0],
            voice_roster_version: 1, ..Default::default()
        }], ..Default::default() });
        let people = vec![Participant { steam_id: session.account, talking: true, ..Default::default() },
            Participant { steam_id: 9, stream_revision: 2, talking: true, ..Default::default() }];
        state.voice.call = Some(Call { target, phase: CallPhase::InCall, people,
            muted: false, deaf: false, mic_problem: None, speaker_problem: None });
        state.voice_settings.input_volume = 1.0;
        state.voice_settings.output_volume = 1.0;
        state.voice_settings.push_to_talk = false;
        state.voice_settings.readback.session = Some(session);
        state.voice_settings.readback.capture = Some((old, 5));
        state.voice_settings.readback.input_device.verified_route = Some((old, "old-in".into()));
        state.voice_settings.readback.output_device.verified_route = Some((old, "old-out".into()));
        let read = |s: &State, scope| current_call_media(s, scope, |owner,g,r|
            owner == session && g == 22 && r == 8);
        let activity = |s: &State, scope, witness| {
            read(s, scope).unwrap().party_roster_confirmed(s, scope, witness)
                .into_iter().map(|row| row.activity).collect::<Vec<_>>()
        };
        let count_calls = std::cell::Cell::new(0);
        let subtitle = |s:&State| entry_with_rooms(s,22,|owner,g,r| owner==session && g==22 && r==8,
            |_,_| { count_calls.set(count_calls.get()+1); Some(99) }).unwrap().subtitle.unwrap();
        let talking = i18n::t!("Talking");
        let idle = i18n::t!("In voice chat");
        let pending = i18n::t!("Pending");
        let no = i18n::t!("Not confirmed");
        let speaker = i18n::t!("Speakers or headphones");
        assert_eq!(activity(&state,old,Some((ticket,1))), vec![talking,talking]);
        assert_eq!(subtitle(&state), format!("{idle} · {talking}"));
        assert_eq!(count_calls.get(), 0, "call entry never reads unrelated member count");
        let switch = |request| VoiceSettingsTicket { session, call: Some(old), revision: 1, request };
        state.voice_settings.readback.input_device.pending = Some((switch(11),None));
        state.voice_settings.readback.output_device.pending = Some((switch(12),None));
        assert_eq!(read(&state,old).unwrap().mic_label(), pending);
        assert_eq!(read(&state,old).unwrap().playback_label(), format!("{speaker}: {pending}"));
        assert_eq!(activity(&state,old,Some((ticket,1))), vec![idle,idle]);
        // Input returns first; stale output graph cannot become ready while its
        // own ticket remains pending. A local mute is independent of playback.
        state.voice_settings.readback.input_device.pending = None;
        state.voice_settings.readback.input_device.verified_route = Some((old,"new-in".into()));
        assert_eq!(activity(&state,old,Some((ticket,1))), vec![talking,idle]);
        state.voice.call.as_mut().unwrap().muted = true;
        assert_eq!(read(&state,old).unwrap().mic_label(), i18n::t!("Muted"));
        assert_eq!(activity(&state,old,Some((ticket,1))), vec![i18n::t!("Muted"),idle]);
        state.voice_settings.readback.output_device.pending = None;
        state.voice_settings.readback.output_device.verified_route = Some((old,"new-out".into()));
        assert_eq!(activity(&state,old,Some((ticket,1))), vec![i18n::t!("Muted"),talking]);
        // Room roster changes while the displayed headcount is the same.
        let room = &mut state.chat_groups.get_mut(&22).unwrap().rooms[0];
        room.members_in_voice = vec![7,10,10,0];
        room.voice_roster_version = 2;
        assert_eq!(activity(&state,old,Some((ticket,1))), vec![i18n::t!("Muted"),no]);
        assert_eq!(activity(&state,old,Some((ticket,2))), vec![i18n::t!("Muted"),no]);
        let retired = read(&state,old).unwrap();
        // Scope retirement independently hides media, even with raw InCall.
        state.voice_call_scope = None;
        assert!(read(&state, old).is_none());
        assert!(retired.party_roster_confirmed(&state,old,Some((ticket,2))).is_empty());
        assert_eq!(subtitle(&state), i18n::t!("{n} in voice channels", n=99).to_string());
        assert_eq!(count_calls.get(), 1, "retired call has only passive count");
        state.voice_call_scope = Some(next);
        state.voice.call.as_mut().unwrap().muted = false;
        state.voice.call.as_mut().unwrap().people[1] =
            Participant { steam_id: 10, stream_revision: 3, talking: true, ..Default::default() };
        // Old pending tickets and graph receipts cannot bind the next call.
        state.voice_settings.readback.input_device.pending=Some((switch(11),None));
        state.voice_settings.readback.output_device.pending=Some((switch(12),None));
        assert_eq!(read(&state,next).unwrap().mic_label(), i18n::t!("Selected, not yet verified"));
        assert_eq!(read(&state,next).unwrap().playback_label(), format!("{speaker}: {no}"));
        assert_eq!(activity(&state,next,Some((ticket,2))), vec![idle,idle]);
        assert_eq!(subtitle(&state), idle);
        assert_eq!(count_calls.get(), 1, "new call does not adopt passive count");
        assert!(retired.party_roster_confirmed(&state,next,Some((ticket,2))).is_empty());
        state.voice_settings.readback.output_device.verified_route=Some((next,"next-out".into()));
        assert_eq!(activity(&state,next,Some((ticket,2))), vec![idle,talking]);
        state.voice_settings.readback.capture=Some((next,6));
        state.voice_settings.readback.input_device.verified_route=Some((next,"next-in".into()));
        assert_eq!(activity(&state,next,Some((ticket,2))), vec![talking,talking]);
    }

}
