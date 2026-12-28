//! Read the effective privacy preference of the current accepted managed Hello.
//! This never initiates discovery, networking, IPC, or an authorization flow.

use super::Global;
use crate::protocol::Session;
use std::sync::Mutex;

/// Evaluate the complete current snapshot under a single nonblocking read of
/// the existing Global mutex. No other locks are acquired (and no callback is
/// invoked) while it is held. Do not recover a poisoned privacy snapshot.
pub(super) fn direct_peer_scope_in(state: &Mutex<Global>, me: u64, peer: u64) -> Option<(u32, u64, u64)> {
    let g = state.try_lock().ok()?;
    // Both the policy and the exact existing scope are from this one guard.
    permits_session_peer(g.session.as_ref(), g.stats.session_epoch, me, peer)
        .then(|| g.stats_scope()).flatten()
}

#[cfg(test)]
fn permits_direct_peer_in(state: &Mutex<Global>, me: u64, peer: u64) -> bool {
    direct_peer_scope_in(state, me, peer).is_some()
}

fn permits_session_peer(session: Option<&Session>, generation: u64, me: u64, peer: u64) -> bool {
    let Some(s) = session else { return false; };
    // The accepted Hello and its generation are read together. Never infer
    // authority from the game environment, a username, or a peer request.
    if generation == 0 || s.app_id == 0 || me == 0 || s.steam_id != me || s.offline
        || peer == 0 || peer == me {
        return false;
    }

    match s.steam_networking_share_ip {
        // These modes only decline to impose an extra privacy restriction.
        // Callers still apply the preexisting game/system/user route policy.
        0 | 3 => true,
        2 => {
            // The producer freezes mode 2 only with a complete, authenticated
            // roster in this Hello's owner/login generation; otherwise its
            // effective mode is 1. No separate cached friend list is consulted.
            let mut rows = s.friends.iter().filter(|friend| friend.steam_id == peer);
            let Some(friend) = rows.next() else { return false; };
            // Duplicate identities are ambiguous even when their values agree.
            // Only a visible known non-offline persona is positive evidence:
            // 0=offline, 7=invisible, and unknown future states are not.
            rows.next().is_none() && friend.relationship == 3 && matches!(friend.state, 1..=6)
        }
        // Never, invalid or unknown future preferences fail closed.
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Friend;

    const ME: u64 = 101;
    const PEER: u64 = 202;
    const OTHER: u64 = 303;

    fn friend(id: u64, relation: u32, state: u32) -> Friend {
        Friend { steam_id: id, relationship: relation, state, name: "same fixture name".into(), ..Default::default() }
    }

    fn fixture(mode: u8, friends: Vec<Friend>) -> Global {
        let mut g = Global::default();
        g.stats.session_epoch = 5;
        g.session = Some(Session {
            app_id: 480, steam_id: ME, offline: false, steam_networking_share_ip: mode,
            friends, ..Default::default()
        });
        g
    }

    #[test]
    fn w50_network_privacy_default_always_are_only_additional_permission_never_invalid_deny() {
        for mode in [0, 3] {
            let g = Mutex::new(fixture(mode, vec![]));
            assert!(permits_direct_peer_in(&g, ME, PEER)); // old route checks still required
        }
        for mode in [1, 2, 4, 255] {
            let g = Mutex::new(fixture(mode, vec![]));
            assert!(!permits_direct_peer_in(&g, ME, PEER));
        }
        let g = Mutex::new(fixture(1, vec![friend(PEER, 3, 1)]));
        assert!(!permits_direct_peer_in(&g, ME, PEER));
    }

    #[test]
    fn w50_network_privacy_requires_current_online_owner_app_generation_and_peer() {
        let g = Mutex::new(Global::default());
        assert!(!permits_direct_peer_in(&g, ME, PEER));
        for mode in [0, 2, 3] {
            let mut state = fixture(mode, vec![friend(PEER, 3, 1)]);
            assert!(permits_session_peer(state.session.as_ref(), state.stats.session_epoch, ME, PEER));
            for (me, peer) in [(0, PEER), (OTHER, PEER), (ME, 0), (ME, ME)] {
                assert!(!permits_session_peer(state.session.as_ref(), state.stats.session_epoch, me, peer));
            }
            assert!(!permits_session_peer(state.session.as_ref(), 0, ME, PEER));
            state.session.as_mut().unwrap().offline = true;
            assert!(!permits_session_peer(state.session.as_ref(), state.stats.session_epoch, ME, PEER));
            state.session.as_mut().unwrap().offline = false;
            state.session.as_mut().unwrap().app_id = 0;
            assert!(!permits_session_peer(state.session.as_ref(), state.stats.session_epoch, ME, PEER));
        }
    }

    #[test]
    fn w50_network_privacy_friends_only_uses_exact_unique_confirmed_visible_peer() {
        for status in 1..=6 {
            let state = Mutex::new(fixture(2, vec![friend(PEER, 3, status), friend(OTHER, 3, 1)]));
            assert!(permits_direct_peer_in(&state, ME, PEER));
        }
        for relationship in [0, 1, 2, 4, 5, 6, 255] {
            let state = Mutex::new(fixture(2, vec![friend(PEER, relationship, 1), friend(OTHER, 3, 1)]));
            assert!(!permits_direct_peer_in(&state, ME, PEER));
        }
        for status in [0, 7, 8, u32::MAX] {
            let state = Mutex::new(fixture(2, vec![friend(PEER, 3, status)]));
            assert!(!permits_direct_peer_in(&state, ME, PEER));
        }
        for other in [friend(PEER, 3, 1), friend(PEER, 1, 1), friend(PEER, 3, 0)] {
            let state = Mutex::new(fixture(2, vec![friend(PEER, 3, 1), other]));
            assert!(!permits_direct_peer_in(&state, ME, PEER));
        }
        let state = Mutex::new(fixture(2, vec![friend(OTHER, 3, 1)]));
        assert!(!permits_direct_peer_in(&state, ME, PEER)); // same name is not the same identity
    }

    #[test]
    fn w50_network_privacy_replacement_does_not_reuse_old_roster_or_owner() {
        let state = Mutex::new(fixture(2, vec![friend(PEER, 3, 1)]));
        assert!(permits_direct_peer_in(&state, ME, PEER));
        {
            let mut g = state.lock().unwrap();
            g.session = None;
            g.stats.session_epoch = 0;
        }
        assert!(!permits_direct_peer_in(&state, ME, PEER));
        {
            let mut g = state.lock().unwrap();
            g.session = fixture(2, vec![friend(OTHER, 3, 1)]).session;
            g.stats.session_epoch = 6;
        }
        assert!(!permits_direct_peer_in(&state, ME, PEER));
        assert!(permits_direct_peer_in(&state, ME, OTHER));
        {
            let mut g = state.lock().unwrap();
            g.session.as_mut().unwrap().steam_id = OTHER;
            g.stats.session_epoch = 7;
        }
        assert!(!permits_direct_peer_in(&state, ME, PEER));
        assert!(!permits_direct_peer_in(&state, OTHER, ME));
    }

    #[test]
    fn w50_network_privacy_direct_scope_distinguishes_same_owner_relaunch_and_policy_revocation() {
        let state = Mutex::new(fixture(2, vec![friend(PEER, 3, 1)]));
        let old = direct_peer_scope_in(&state, ME, PEER).unwrap();
        assert_eq!(old, (480, ME, 5));
        {
            let mut g = state.lock().unwrap();
            g.session = fixture(2, vec![friend(PEER, 3, 1)]).session;
            g.stats.session_epoch = 6;
        }
        let current = direct_peer_scope_in(&state, ME, PEER).unwrap();
        assert_eq!(current, (480, ME, 6));
        assert_ne!(old, current);
        {
            let mut g = state.lock().unwrap();
            g.session.as_mut().unwrap().steam_networking_share_ip = 1;
        }
        assert_eq!(direct_peer_scope_in(&state, ME, PEER), None);
        assert!(!permits_direct_peer_in(&state, ME, PEER));
    }

    #[test]
    fn w50_network_privacy_mutex_contention_and_poison_fail_closed_without_waiting() {
        let state = Mutex::new(fixture(3, vec![]));
        {
            let held = state.lock().unwrap();
            assert!(!permits_direct_peer_in(&state, ME, PEER));
            drop(held);
        }
        assert!(permits_direct_peer_in(&state, ME, PEER));
        let _ = std::panic::catch_unwind(|| {
            let _held = state.lock().unwrap();
            panic!("synthetic privacy snapshot poison");
        });
        assert!(state.is_poisoned());
        assert!(!permits_direct_peer_in(&state, ME, PEER));
    }
}
