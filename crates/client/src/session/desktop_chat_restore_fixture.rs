use super::friend_request::{FriendRequestBook, FriendRequestScope};
use crate::{FriendRequestAction, FriendRequestDecision, FriendRequestReceipt};
use crate::{Event, Link, State};
#[cfg(any(test, debug_assertions))]
use model::ChatMessage;
use model::Relationship;
use proto::CMsgClientFriendsList;
use std::collections::HashMap;
use std::time::{Duration, Instant};

// Reserved non-public universe, individual account type and synthetic IDs.
// No identity, relationship, packet or State is supplied by the observer.
const OWNER: u64 = 0x7f10_0001_0000_000b;
const PEER: u64 = 0x7f10_0001_0000_0063;

fn packet(present: bool, full: bool) -> CMsgClientFriendsList {
    // Build the same protobuf row the actor receives, without a connection.
    let mut list = CMsgClientFriendsList {
        bincremental: Some(!full),
        ..Default::default()
    };
    list.friends.push(Default::default());
    list.friends[0].ulfriendid = Some(PEER);
    list.friends[0].efriendrelationship = Some(if present { 3 } else { 0 });
    list
}

#[cfg(any(test, debug_assertions))]
fn roster(
    emit: &mut impl FnMut(&'static str, Event),
    book: &mut FriendRequestBook,
    friends: &mut HashMap<u64, Relationship>,
    epoch: u64,
    list: CMsgClientFriendsList,
    raw: &'static str,
    typed: &'static str,
) {
    let (touched, valid) = super::apply_friend_list_rows(&list, friends, |_| {});
    emit(
        raw,
        Event::Friends(friends.iter().map(|(k, v)| (*k, *v)).collect()),
    );
    let current = book
        .observe(
            FriendRequestScope::live(OWNER, epoch, 0, true).filter(|_| valid),
            !list.bincremental(),
            &touched,
            friends,
            Instant::now(),
        )
        .expect("the same packet gate as the actor must attest these synthetic rows");
    emit(typed, Event::FriendRequestRoster(current));
}

#[cfg(any(test, debug_assertions))]
fn history(times: &[u64]) -> Event {
    Event::History {
        friend: PEER,
        messages: times
            .iter()
            .map(|&time| ChatMessage {
                friend: PEER,
                from: PEER,
                time,
                text: format!("synthetic {time}"),
                invite: None,
                group_invite: None,
                media: vec![],
            })
            .collect(),
    }
}

fn login(emit: &mut impl FnMut(&'static str, Event), epoch: u64) {
    emit(
        "login",
        Event::LoggedIn {
            steam_id: OWNER,
            account: "synthetic".into(),
        },
    );
    emit(
        "epoch",
        Event::LaunchEpoch {
            owner: OWNER,
            epoch,
        },
    );
    emit("online", Event::Link(Link::Online));
}

/// Replay one closed synthetic trace through the actor's real typed publisher
/// and the public reducer. The observer cannot mutate this state or issue
/// commands; there is deliberately no factory for caller-selected principals.
#[cfg(any(test, debug_assertions))]
pub fn replay(mut observe: impl FnMut(&'static str, &State, &Event)) {
    let mut state = State::default();
    let mut book = FriendRequestBook::default();
    let mut friends = HashMap::new();
    let mut emit = |stage, event| {
        state.apply(&event);
        observe(stage, &state, &event);
    };
    login(&mut emit, 7);
    roster(
        &mut emit,
        &mut book,
        &mut friends,
        7,
        packet(true, true),
        "first-raw",
        "first-typed",
    );
    emit("first-history", history(&[20, 30]));
    emit("prepend", history(&[10, 20]));
    emit("offline", Event::Link(Link::Offline));
    login(&mut emit, 8);
    roster(
        &mut emit,
        &mut book,
        &mut friends,
        8,
        packet(true, true),
        "reconnect-raw",
        "reconnect-typed",
    );
    emit("reloaded-history", history(&[10, 20, 30]));
    roster(
        &mut emit,
        &mut book,
        &mut friends,
        8,
        packet(false, false),
        "removed-raw",
        "removed-typed",
    );
    roster(
        &mut emit,
        &mut book,
        &mut friends,
        8,
        packet(true, false),
        "readded-raw",
        "readded-typed",
    );
}

/// A fixed, non-network search roster trace sharing the chat test publisher.
/// No caller-supplied identity, relationship or packet can mint a witness.
#[cfg(any(test, debug_assertions))]
pub fn replay_search_roster(mut observe: impl FnMut(&'static str, &State)) {
    let mut state = State::default();
    let mut book = FriendRequestBook::default();
    let mut friends = HashMap::new();
    let mut emit = |stage, event| {
        state.apply(&event);
        observe(stage, &state);
    };
    login(&mut emit, 7);
    let empty = CMsgClientFriendsList { bincremental: Some(false), ..Default::default() };
    roster(&mut emit, &mut book, &mut friends, 7, empty, "empty-raw", "empty-typed");
    roster(&mut emit, &mut book, &mut friends, 7, packet(true, false),
        "added-raw", "added-typed");
    emit("offline", Event::Link(Link::Offline));
    login(&mut emit, 8);
    roster(&mut emit, &mut book, &mut friends, 8, packet(true, true),
        "reconnect-raw", "reconnect-typed");
    roster(&mut emit, &mut book, &mut friends, 8, packet(false, false),
        "removed-raw", "removed-typed");
}


/// Replay fixed synthetic outgoing decisions through the real actor book and
/// state reducer; no observer-controlled identity, transport or send callback.
pub fn replay_invite_cancel(
    mut observe: impl FnMut(&'static str, &State, &[FriendRequestReceipt], Option<&Event>),
) {
    const PEERS: [u64; 4] = [PEER, PEER + 1, PEER + 2, PEER + 3];
    const EPOCH: u64 = 7;
    let now = Instant::now();
    let scope = FriendRequestScope::live(OWNER, EPOCH, 0, true);
    let mut state = State::default();
    let mut book = FriendRequestBook::default();
    let mut friends = HashMap::new();
    login(&mut |_, event| state.apply(&event), EPOCH);

    let publish = |state: &mut State, book: &mut FriendRequestBook,
                   friends: &mut HashMap<u64, Relationship>, list: &CMsgClientFriendsList| {
        let (touched, valid) = super::apply_friend_list_rows(list, friends, |_| {});
        assert!(valid);
        state.apply(&Event::Friends(friends.iter().map(|(&id, &relation)| (id, relation)).collect()));
        let typed = book.observe(scope, !list.bincremental(), &touched, friends, now).unwrap();
        state.apply(&Event::FriendRequestRoster(typed));
    };
    let mut full = CMsgClientFriendsList { bincremental: Some(false), ..Default::default() };
    for target in PEERS {
        let mut row = packet(true, true).friends.remove(0);
        row.ulfriendid = Some(target);
        row.efriendrelationship = Some(4); // RequestInitiator, not an established friend.
        full.friends.push(row);
    }
    publish(&mut state, &mut book, &mut friends, &full);
    let mut actions = Vec::new();
    let mut receipts = Vec::new();
    for (index, target) in PEERS.into_iter().enumerate() {
        let witness = state.friend_request_witness(target).unwrap();
        let start = if index == 3 { now + Duration::from_secs(10) } else { now };
        let (action, receipt) = FriendRequestAction::new(witness, FriendRequestDecision::Cancel, start);
        assert!(book.admit(&action, scope, &friends, start));
        assert!(!book.admit(&action, scope, &friends, start)); // admission is exactly once
        if index != 1 {
            action.submitted(true);
        }
        actions.push(action);
        receipts.push(receipt);
    }
    // A failing transport transitions directly from Queued, before submission.
    // Use its actual actor action accordingly; the first poll must see pending.
    observe("pending", &state, &receipts, None);
    actions[1].submitted(false);
    publish(&mut state, &mut book, &mut friends, &packet(false, false));
    book.expire(now + Duration::from_secs(21));
    observe("terminal-away", &state, &receipts, None);
    observe("reopen", &state, &receipts, None);

    book.retire();
    let offline = Event::Link(Link::Offline);
    state.apply(&offline);
    observe("offline", &state, &receipts, Some(&offline));
    login(&mut |_, event| {
        state.apply(&event);
        observe("relogin", &state, &receipts, Some(&event));
    }, EPOCH + 1);
    let other = Event::LoggedIn { steam_id: OWNER + 1, account: "other-synthetic".into() };
    state.apply(&other);
    let other_epoch = Event::LaunchEpoch { owner: OWNER + 1, epoch: EPOCH + 2 };
    state.apply(&other_epoch);
    observe("other-account", &state, &receipts, Some(&other));
}


/// Fixed mixed-room trace for the desktop restore consumer. The display names
/// intentionally collide and a room ID is also the DM peer ID. No observer can
/// supply an account, event or command, and no send endpoint is constructed.
#[cfg(any(test, debug_assertions))]
pub fn replay_mixed_restore(mut observe: impl FnMut(&'static str, &State, &Event)) {
    use model::{ChatGroup, ChatRoleActions, ChatRoomChannel, GroupMessage, Persona};
    const GROUP: u64 = 0x7f00_0000_0000_00a1;
    const TWIN: u64 = GROUP + 1;
    let mut state = State::default();
    let mut book = FriendRequestBook::default();
    let mut friends = HashMap::new();
    let mut emit = |stage, event| {
        state.apply(&event);
        observe(stage, &state, &event);
    };
    let groups = |joined_twin| Event::ChatGroups([ (GROUP, 9), (TWIN, joined_twin) ]
        .into_iter().map(|(id, time_joined)| ChatGroup {
            id, name: "synthetic same title".into(), time_joined, my_rank: 20,
            default_role_id: 7,
            role_actions: vec![ChatRoleActions { role_id: 7, can_chat: true,
                can_view_history: true, ..Default::default() }],
            rooms: vec![ChatRoomChannel { id: PEER, name: "synthetic same title".into(),
                ..Default::default() }], ..Default::default()
        }).collect());
    let page = |group, time, ordinal| Event::GroupHistory {
        group_id: group, chat_id: PEER, prepend: false, more: true,
        messages: vec![GroupMessage { group_id: group, chat_id: PEER, from: PEER,
            text: format!("synthetic room {group}/{time}/{ordinal}"), time, ordinal,
            invite: None, group_invite: None, deleted: false, server_msg: None,
            reactions: vec![], mentioned_me: false, media: vec![] }],
    };
    let persona = || Event::Personas(vec![Persona { steam_id: PEER,
        name: "synthetic same title".into(), ..Default::default() }]);
    login(&mut emit, 7);
    roster(&mut emit, &mut book, &mut friends, 7, packet(true, true), "first-raw", "first-typed");
    emit("first-names", persona());
    emit("first-groups", groups(9));
    emit("first-dm", history(&[20, 30]));
    emit("first-group", page(GROUP, 50, 2));
    emit("first-twin", page(TWIN, 60, 3));
    emit("offline", Event::Link(Link::Offline));
    // No raw current roster may resurrect a group page while disconnected.
    emit("offline-late-page", page(GROUP, 51, 4));
    login(&mut emit, 8);
    roster(&mut emit, &mut book, &mut friends, 8, packet(true, true),
        "reconnect-raw", "reconnect-typed");
    emit("reconnect-names", persona());
    emit("reconnect-groups", groups(10)); // same GROUP, rejoined TWIN
    emit("reconnect-dm", history(&[20, 30]));
    emit("reconnect-group", page(GROUP, 50, 2));
    emit("reconnect-group-duplicate", page(GROUP, 50, 2));
    emit("reconnect-twin", page(TWIN, 80, 4));

    // The next account shares BOTH numeric room keys and rendered names.
    // No LoggedOut or link transition supplies an accidental cache reset.
    let other = OWNER + 1;
    emit("other-login", Event::LoggedIn { steam_id: other, account: "other-synthetic".into() });
    emit("other-epoch", Event::LaunchEpoch { owner: other, epoch: 9 });
    emit("other-online", Event::Link(Link::Online));
    let fresh = packet(true, true);
    let (touched, valid) = super::apply_friend_list_rows(&fresh, &mut friends, |_| {});
    assert!(valid);
    emit("other-raw", Event::Friends(friends.iter().map(|(&id, &rel)| (id, rel)).collect()));
    let proof = book.observe(FriendRequestScope::live(other, 9, 0, true),
        true, &touched, &friends, Instant::now()).unwrap();
    emit("other-typed", Event::FriendRequestRoster(proof));
    emit("other-names", persona());
    emit("other-groups", groups(10));
    // A negative old-epoch/owner receipt with the same group and room cannot
    // publish. It deliberately supplies no current actor/read witness.
    let retired = crate::GroupHistoryReadTicket {
        owner: OWNER, epoch: 8, group: GROUP, room: PEER, before: None,
        membership: 1, visit: 1, order: 1,
    };
    let Event::GroupHistory { messages, .. } = page(GROUP, 99, 5) else { unreachable!() };
    emit("other-late-read", Event::GroupHistoryReadback { ticket: retired,
        outcome: crate::GroupHistoryOutcome::Page { more: false, messages } });
    emit("other-dm", history(&[100]));
    emit("other-group", page(GROUP, 110, 6));
    emit("other-twin", page(TWIN, 120, 7));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_dm_restore_rejects_malformed_friend_publication() {
        let mut book = FriendRequestBook::default();
        let mut friends = HashMap::new();
        let mut missing = packet(true, true);
        missing.friends[0].efriendrelationship = None;
        let mut duplicate = packet(true, true);
        duplicate.friends.push(duplicate.friends[0].clone());
        for list in [missing, duplicate] {
            let (touched, valid) =
                super::super::apply_friend_list_rows(&list, &mut friends, |_| {});
            assert!(!valid);
            let scope = FriendRequestScope::live(OWNER, 7, 0, true).filter(|_| valid);
            assert!(
                book.observe(scope, true, &touched, &friends, Instant::now())
                    .is_none()
            );
        }
    }

    #[test]
    fn w52_dm_restore_actor_reducer_trace_has_typed_boundaries() {
        let mut typed = vec![];
        let mut histories = vec![];
        replay(|stage, state, event| {
            if let Event::FriendRequestRoster(_) = event {
                assert!(state.friend_request_roster_ready(), "{stage}");
                typed.push((stage, state.launch_epoch, state.friends.get(&PEER).copied()));
            } else if matches!(event, Event::Friends(_) | Event::Link(Link::Offline)) {
                assert!(!state.friend_request_roster_ready(), "{stage}");
            } else if matches!(event, Event::History { .. }) {
                histories.push(
                    state
                        .chats
                        .get(&PEER)
                        .unwrap()
                        .iter()
                        .map(|m| m.time)
                        .collect::<Vec<_>>(),
                );
            }
        });
        let friend = Some(Relationship::Friend);
        assert_eq!(
            typed,
            [
                ("first-typed", 7, friend),
                ("reconnect-typed", 8, friend),
                ("removed-typed", 8, None),
                ("readded-typed", 8, friend)
            ]
        );
        assert_eq!(
            histories,
            [vec![20, 30], vec![10, 20, 30], vec![10, 20, 30]]
        );
    }

    #[test]
    fn w53_dm_restore_reconnect_replayed_history_does_not_duplicate_or_unread() {
        let mut state = State::default();
        let publish = |state: &mut State, epoch| {
            login(&mut |_, event| state.apply(&event), epoch)
        };
        let incoming = match history(&[30]) {
            Event::History { mut messages, .. } => Event::Message(messages.remove(0)),
            _ => unreachable!(),
        };
        let page = history(&[20, 30]);
        let assert_rows = |state: &State| {
            let rows = state.chats.get(&PEER).unwrap();
            assert_eq!(rows.iter().map(|m| m.time).collect::<Vec<_>>(), [20, 30]);
            assert!(rows.iter().all(|m| m.friend == PEER && m.from == PEER));
        };

        publish(&mut state, 7);
        state.apply(&incoming);
        assert_eq!(state.unread.get(&PEER), Some(&1));
        state.apply(&page);
        assert_rows(&state);
        state.apply(&Event::Link(Link::Offline));
        assert!(state.chats.get(&PEER).is_none());
        assert!(state.unread.get(&PEER).is_none());

        publish(&mut state, 8);
        assert_eq!(state.launch_epoch, 8);
        state.apply(&page);
        state.apply(&page); // same restored page delivered twice
        state.apply(&incoming); // overlap with the restored page
        assert_rows(&state);
        assert!(state.unread.get(&PEER).is_none());
        let Event::History { mut messages, .. } = history(&[30]) else { unreachable!() };
        let mut distinct = messages.remove(0);
        distinct.text = "different message in the same second".into();
        state.apply(&Event::Message(distinct));
        assert_eq!(state.chats.get(&PEER).unwrap().len(), 3);
        assert_eq!(state.unread.get(&PEER), Some(&1));
    }

    #[test]
    fn w53_dm_restore_same_peer_cannot_reuse_previous_account_rows_or_roster() {
        let other = OWNER + 1;
        let mut state = State::default();
        let mut book = FriendRequestBook::default();
        let mut friends = HashMap::new();
        let mut old = None;
        login(&mut |_, event| state.apply(&event), 7);
        roster(
            &mut |_, event| {
                state.apply(&event);
                if matches!(&event, Event::FriendRequestRoster(_)) { old = Some(event); }
            },
            &mut book, &mut friends, 7, packet(true, true), "raw", "typed",
        );
        assert!(state.friend_request_roster_ready());
        state.apply(&history(&[10, 20]));
        assert_eq!(state.chats.get(&PEER).unwrap().len(), 2);

        // A switch need not go through LoggedOut; both accounts know PEER.
        state.apply(&Event::LoggedIn { steam_id: other, account: "other-synthetic".into() });
        state.apply(&Event::LaunchEpoch { owner: other, epoch: 8 });
        assert_eq!(state.steam_id, other);
        assert!(state.chats.get(&PEER).is_none());
        assert!(!state.friends.contains_key(&PEER));
        let list = packet(true, true);
        let (touched, valid) = super::super::apply_friend_list_rows(&list, &mut friends, |_| {});
        assert!(valid);
        state.apply(&Event::Friends(friends.iter().map(|(&id, &relation)| (id, relation)).collect()));
        assert_eq!(state.friends.get(&PEER), Some(&Relationship::Friend));
        state.apply(&old.unwrap()); // same peer and relation are not an identity witness
        assert!(!state.friend_request_roster_ready());
        assert!(state.chats.get(&PEER).is_none());
        let current = book.observe(
            FriendRequestScope::live(other, 8, 0, true), true, &touched, &friends, Instant::now(),
        ).unwrap();
        state.apply(&Event::FriendRequestRoster(current));
        assert!(state.friend_request_roster_ready());
        state.apply(&history(&[40]));
        let current_rows = state.chats.get(&PEER).unwrap();
        assert_eq!(current_rows.iter().map(|m| m.time).collect::<Vec<_>>(), [40]);
    }

    #[test]
    fn m50q_mixed_restore_separates_same_named_rooms_and_different_owners() {
        const GROUP:u64 = 0x7f00_0000_0000_00a1;
        const TWIN:u64 = GROUP + 1;
        let rows = |state: &State, group| state.group_messages.get(&(group, PEER))
            .map(|rows| rows.iter().map(|m| (m.time,m.ordinal)).collect::<Vec<_>>());
        let dm = |state: &State| state.chats.get(&PEER)
            .map(|rows| rows.iter().map(|m| m.time).collect::<Vec<_>>());
        let mut checked = 0;
        replay_mixed_restore(|stage, state, _| {
            match stage {
                "first-twin" => {
                    assert_eq!(state.personas[&PEER].name, state.chat_groups[&GROUP].name);
                    assert_eq!(state.chat_groups[&GROUP].name,state.chat_groups[&TWIN].name);
                    assert_eq!(dm(state),Some(vec![20,30]));
                    assert_eq!(rows(state,GROUP),Some(vec![(50,2)]));
                    assert_eq!(rows(state,TWIN),Some(vec![(60,3)]));
                    assert_eq!(state.group_history_cursor(GROUP,PEER),Some((50,2)));
                }
                "offline" | "offline-late-page" | "other-login" | "other-epoch" |
                "reconnect-groups" | "other-groups" | "other-late-read" => {
                    assert_eq!(dm(state),None,"{stage}");
                    assert_eq!(rows(state,GROUP),None,"{stage}");
                    assert_eq!(rows(state,TWIN),None,"{stage}");
                    assert_eq!(state.group_history_cursor(GROUP,PEER),None,"{stage}");
                    assert!(!state.unread.contains_key(&PEER));
                }
                "reconnect-group-duplicate" => {
                    assert_eq!(dm(state),Some(vec![20,30]));
                    assert_eq!(rows(state,GROUP),Some(vec![(50,2)]));
                    assert_eq!(rows(state,TWIN),None);
                    assert_eq!(state.group_history_cursor(GROUP,PEER),Some((50,2)));
                }
                "reconnect-twin" => {
                    assert_eq!(rows(state,GROUP),Some(vec![(50,2)]));
                    assert_eq!(rows(state,TWIN),Some(vec![(80,4)]));
                    assert_eq!(state.group_history_cursor(TWIN,PEER),Some((80,4)));
                }
                "other-twin" => {
                    assert_eq!(state.steam_id, OWNER+1);
                    assert_eq!(dm(state),Some(vec![100]));
                    assert_eq!(rows(state,GROUP),Some(vec![(110,6)]));
                    assert_eq!(rows(state,TWIN),Some(vec![(120,7)]));
                    assert_eq!(state.group_history_cursor(GROUP,PEER),Some((110,6)));
                    assert!(!state.unread.contains_key(&PEER));
                }
                _ => return,
            }
            checked += 1;
        });
        assert_eq!(checked, 11);
    }
}
