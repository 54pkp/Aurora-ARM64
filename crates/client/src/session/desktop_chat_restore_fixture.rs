use super::friend_request::{FriendRequestBook, FriendRequestScope};
use crate::{Event, Link, State};
use model::{ChatMessage, Relationship};
use proto::CMsgClientFriendsList;
use std::collections::HashMap;
use std::time::Instant;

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
}
