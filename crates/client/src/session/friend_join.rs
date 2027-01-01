//! A friend-menu click is bound to its login, presence and launch.
//! Never fall back from an in-game request to starting another copy.
use super::*;

#[cfg(target_os = "linux")]
const UNAVAILABLE: &str = "Unable to join. Check your friend's game and try again.";

static EPOCH_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn next_epoch() -> u64 {
    use std::sync::atomic::Ordering::Relaxed;
    // Exhaustion fails closed rather than ever reissuing a live epoch.
    EPOCH_COUNTER.fetch_update(Relaxed, Relaxed, |n| n.checked_add(1)).unwrap_or(0)
}

/// Account + connection-epoch token bound to a single pending game/lobby join.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PendingJoinToken {
    pub(crate) account: SteamId,
    pub(crate) epoch: u64,
    pub(crate) friend: SteamId,
    pub(crate) app_id: AppId,
    pub(crate) connect: String,
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    issued: u64,
}

/// Tracks the active logged-in account and connection epoch so any pending
/// lobby invite or join token issued before a disconnect, reconnect, or
/// account switch is strictly invalidated.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct JoinEpoch {
    account: SteamId,
    epoch: u64,
}

impl JoinEpoch {
    pub(crate) fn new(account: SteamId) -> Self {
        let epoch = if account != 0 { next_epoch() } else { 0 };
        Self { account, epoch }
    }

    pub(crate) fn invalidate(&mut self) {
        self.epoch = 0;
    }

    pub(crate) fn on_reconnect(&mut self, account: SteamId) {
        self.account = account;
        self.epoch = if account != 0 { next_epoch() } else { 0 };
    }

    pub(crate) fn on_account_switch(&mut self, new_account: SteamId) {
        self.account = new_account;
        self.epoch = if new_account != 0 { next_epoch() } else { 0 };
    }

    fn active_for(&self, account: SteamId, online: bool) -> bool {
        online && account != 0 && self.account == account && self.epoch != 0
    }

    fn permits_game(&self, account: SteamId, online: bool, app: AppId, live_game: Option<AppId>) -> bool {
        self.active_for(account, online) && app != 0 && live_game == Some(app)
    }

    pub(crate) fn issue_token(
        &self,
        friend: SteamId,
        app_id: AppId,
        connect: impl Into<String>,
    ) -> Option<PendingJoinToken> {
        let connect = connect.into();
        if self.account == 0
            || self.epoch == 0
            || friend == 0
            || friend == self.account
            || app_id == 0
            || !usable_connect(&connect)
        {
            return None;
        }
        Some(PendingJoinToken {
            account: self.account,
            epoch: self.epoch,
            friend,
            app_id,
            connect,
            #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
            issued: odin_stop::order(),
        })
    }

    pub(crate) fn validate_token(
        &self,
        token: &PendingJoinToken,
        online: bool,
        relation: Option<Relationship>,
        persona: Option<&Persona>,
    ) -> bool {
        self.active_for(token.account, online)
            && token.epoch == self.epoch
            && token.friend != self.account
            && relation == Some(Relationship::Friend)
            && valid_presence(persona, token.friend, token.app_id, &token.connect)
    }
}

/// A cached friend and Online label are not authorization. Reuse the actual
/// authenticated actor's full-roster witness, scoped to current owner/login/
/// transport; a demo/closed connection or retired observation yields false.
fn current_friend_authority(st: &Online) -> bool {
    st.friend_requests.ready_for(st.friend_request_scope())
}

/// A pending launch and the interval between Stop and process teardown are
/// not joinable even while the old playing-app value is still visible.
fn live_game(st: &Online) -> Option<AppId> {
    st.playing.filter(|app| {
        st.running.contains_key(app) && !st.pending_play.contains(app)
            && st.stop_flags.get(app).is_some_and(|f| !f.load(std::sync::atomic::Ordering::Acquire))
    })
}

/// Validate a direct `Command::JoinRunningGame` through the active `JoinEpoch`
/// and `PendingJoinToken` so stale, offline, cross-account, or mismatched-lobby
/// requests never reach IPC.
pub(super) fn allow_direct_join_running(
    st: &Online,
    token: &PendingJoinToken,
) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !st.stop_routes.get(&token.app_id).is_some_and(|gate| gate.accepts_join(token.issued)) {
        return false;
    }
    st.join_epoch.validate_token(
        token,
        current_friend_authority(st),
        st.friends.get(&token.friend).copied(),
        st.personas.get(&token.friend),
    ) && st.join_epoch.permits_game(st.me, st.link == Link::Online, token.app_id, live_game(st))
}

/// Validate an outgoing `Command::InviteToLobby` against the live online
/// session, current account, and active running game.
pub(super) fn allow_lobby_invite(
    st: &Online,
    owner: SteamId,
    app_id: AppId,
    lobby: u64,
    friend: SteamId,
) -> bool {
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    if !st.stop_routes.get(&app_id).is_some_and(|gate| gate.accepts_join(odin_stop::order())) {
        return false;
    }
    lobby != 0
        && st.join_epoch.permits_game(owner, current_friend_authority(st), app_id, live_game(st))
        && crate::chat_delivery::may_invite(
            st.me,
            owner,
            friend,
            st.friends.get(&friend).copied(),
        )
}


// Read-only actor admission for the explicit invite receipt. The UI
// playing_revision is NOT compared to an unrelated actor counter: the
// actor-minted StopReviewTicket binds the exact original native launch.
fn scoped_invite_witness(st: &Online, scope: &crate::invite_receipt::Scope)
    -> Result<crate::invite_receipt::LobbyWitness, crate::LobbyInviteStatus> {
    use crate::LobbyInviteStatus as Status;
    if scope.owner == 0 || scope.owner != st.me || scope.login == 0
        || scope.login != st.launch_epoch || st.playing != Some(scope.app) {
        return Err(Status::Expired);
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        if st.stop_reviews.ready != Some(scope.launch)
            || !scope.launch.matches(st.me, st.launch_epoch, scope.app) {
            return Err(Status::Expired);
        }
        if !st.live_social() || live_game(st) != Some(scope.app) {
            return Err(Status::Expired);
        }
        // Use the same full-roster authority as final submission. Losing it
        // also retires an offer already shown to the current friend page.
        if !current_friend_authority(st) || !st.voice.friends_ready
            || !crate::chat_delivery::may_invite(st.me, scope.owner, scope.friend,
                st.friends.get(&scope.friend).copied()) {
            return Err(Status::Denied);
        }
        let token = st.launch_tokens.get(&scope.app).ok_or(Status::Expired)?;
        st.ipc.invite_lobby_witness(token, crate::invite_receipt::LobbyContext {
            owner: st.me, login: st.launch_epoch, transport: st.generation, app: scope.app,
        }, scope.lobby).ok_or(Status::Expired)
    }
    // Existing legacy invite stays compatible on other platforms. No
    // authoritative native run proof there means no new receipt capability.
    #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
    { Err(Status::Denied) }
}

pub(super) fn invite_review_current(st: &Online, review: &crate::invite_receipt::ActorReview) -> bool {
    scoped_invite_witness(st, &review.scope).is_ok_and(|proof| review.current(&proof))
}

pub(super) fn handle_scoped_lobby_invite(st: &Online, request: crate::LobbyInviteRequest,
    review: &mut Option<crate::invite_receipt::ActorReview>) {
    use crate::{LobbyInviteResult as Result, LobbyInviteStatus as Status};
    use crate::invite_receipt::{ActorReview, Phase};
    let Some(work) = request.claim() else { return; }; // clone already consumed
    if !work.current() { work.finish(Result::Finished(Status::Expired)); return; }
    let scope = work.scope;
    let proof = match scoped_invite_witness(st, &scope) {
        Ok(proof) => proof,
        Err(error) => { work.finish(Result::Finished(error)); return; }
    };
    // Sole existing final invite permission check, not merely local queue
    // admission or a successful preflight. Never change recipient/destination.
    if !allow_lobby_invite(st, scope.owner, scope.app, scope.lobby, scope.friend) {
        work.finish(Result::Finished(Status::Denied)); return;
    }
    match &work.phase {
        Phase::Prepare => {
            let (active, offer) = ActorReview::new(scope, proof);
            *review = Some(active);
            work.finish(Result::Ready(offer));
        }
        Phase::Confirm(offer) => {
            let status = crate::invite_receipt::submit_once(review, offer, &proof,
                || work.commit_submission(),
                || crate::ipc::lobby_invite(&st.conn, scope.app, scope.lobby, scope.friend).is_ok());
            work.finish(Result::Finished(status));
        }
    }
}

fn usable_connect(connect: &str) -> bool {
    if connect.len() >= 256 {
        return false;
    }
    model::safe_connect_tokens(connect).is_ok_and(|args| match args.as_slice() {
        [kind, id] if matches!(kind.as_str(), "+connect_lobby" | "+invite") => {
            id.parse::<u64>().is_ok_and(|id| id != 0)
        }
        _ => !args.is_empty(),
    })
}

fn presence_visible(persona: &Persona) -> bool {
    !matches!(persona.state, PersonaState::Offline | PersonaState::Invisible)
}

/// Current join args usable by both the actor and the friend page. A
/// formatted string by itself is not evidence of a selectable destination.
pub fn friend_join_args(persona: &Persona) -> Option<String> {
    if persona.steam_id == 0
        || !persona.game_app_id.is_some_and(|app| app != 0)
        || !presence_visible(persona)
    {
        return None;
    }
    let args = persona.join_args()?;
    if let Some(lobby) = persona.lobby
        && args.starts_with("+connect_lobby ")
        && lobby_of(&args) != lobby
    {
        // Do not use an old rich-presence lobby over a newer explicit one.
        return None;
    }
    usable_connect(&args).then_some(args)
}

pub(super) fn valid_presence(
    persona: Option<&Persona>,
    friend: SteamId,
    app: AppId,
    connect: &str,
) -> bool {
    persona.is_some_and(|p| {
        p.steam_id == friend
            && p.game_app_id == Some(app)
            && friend_join_args(p).as_deref() == Some(connect)
    })
}

/// Evidence from a single synchronous CM persona update. Nested Options
/// distinguish an omitted field from an explicit withdrawal.
#[derive(Default)]
pub(super) struct JoinPresenceTargets {
    pub(super) lobby: Option<u64>,
    pub(super) server: Option<Option<String>>,
    pub(super) connect: Option<String>,
}

pub(super) fn apply_join_presence(
    persona: &mut Persona,
    game: Option<Option<AppId>>,
    targets: JoinPresenceTargets,
) -> bool {
    let old_app = persona.game_app_id;
    if let Some(game) = game {
        persona.game_app_id = game;
    }
    let game_changed = old_app != persona.game_app_id;
    if game_changed {
        persona.game_name = None;
    }
    if persona.game_app_id.is_none() || !presence_visible(persona) {
        persona.lobby = None;
        persona.server = None;
        persona.connect = None;
    } else if game_changed
        || targets.lobby.is_some()
        || targets.server.is_some()
        || targets.connect.is_some()
    {
        // The target sources arrive together when supplied. Do not carry
        // an omitted old server/connect into a new lobby or game, or let
        // an old lobby become the fallback after the target was withdrawn.
        persona.lobby = targets.lobby.filter(|&lobby| lobby != 0);
        persona.server = targets.server.flatten();
        persona.connect = targets.connect.filter(|connect| !connect.is_empty());
    }
    game_changed
}

// Only true for a fresh cold start. The ordinary launch branch still owns
// validation, cloud policy, conflicts and cancellation.
#[cfg(target_os = "linux")]
pub(super) fn allow_launch(
    st: &Online,
    cmd: &Command,
    (owner, friend): (SteamId, SteamId),
    login: u64,
    issued: u64,
    sink: &Sink,
) -> bool {
    if owner == 0 || owner != st.me || login == 0 || issued <= login {
        return false;
    }
    let (id, connect, running) = match cmd {
        Command::Launch { app_id, args, .. } => (*app_id, &args.connect, false),
        Command::JoinRunningGame {
            app_id,
            friend: target,
            connect,
        } if *target == friend => (*app_id, connect, true),
        _ => return false,
    };
    let valid = st
        .join_epoch
        .issue_token(friend, id, connect.as_str())
        .is_some_and(|token| {
            st.join_epoch.validate_token(
                &token,
                current_friend_authority(st),
                st.friends.get(&friend).copied(),
                st.personas.get(&friend),
            )
        });
    if valid
        && !running
        && st.playing.is_none()
        && !st.running.contains_key(&id)
        && !st.pending_play.contains(&id)
        && !st.shader_jobs.contains_key(&id)
    {
        return true;
    }
    let accepts_join = {
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        {
            st.stop_routes
                .get(&id)
                .is_some_and(|gate| gate.accepts_join(issued))
        }
        #[cfg(not(all(target_os = "linux", target_arch = "aarch64")))]
        {
            true
        }
    };
    if valid
        && running
        && connect.len() < 256
        && st.playing == Some(id)
        && st.running.contains_key(&id)
        && !st.pending_play.contains(&id)
        && accepts_join
        && st
            .stop_flags
            .get(&id)
            .is_some_and(|flag| !flag.load(std::sync::atomic::Ordering::Acquire))
        && let Some(token) = st.launch_tokens.get(&id)
        && st.ipc.try_join(
            token,
            id,
            crate::ipc::protocol::GameEvent::JoinRequested {
                lobby: lobby_of(connect),
                friend,
                connect: connect.clone(),
            },
        )
    {
        return false;
    }
    sink(Event::StoreError(UNAVAILABLE.into()));
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn require_live_friend_and_exact_join_target() {
        let mut p = Persona {
            steam_id: 31,
            game_app_id: Some(7),
            state: PersonaState::Online,
            lobby: Some(5),
            ..Default::default()
        };
        assert!(valid_presence(Some(&p), 31, 7, "+connect_lobby 5"));
        for (friend, game, args) in [
            (30, 7, "+connect_lobby 5"),
            (31, 8, "+connect_lobby 5"),
            (31, 7, "+connect_lobby 6"),
            (31, 7, ""),
            (31, 7, "+connect_lobby 5 -x"),
        ] {
            assert!(!valid_presence(Some(&p), friend, game, args));
        }
        p.lobby = Some(0);
        assert!(!valid_presence(Some(&p), 31, 7, "+connect_lobby 0"));
        p.connect = Some("+connect example.invalid:123".into());
        assert!(valid_presence(
            Some(&p),
            31,
            7,
            p.connect.as_deref().unwrap()
        ));
        p.state = PersonaState::Offline;
        assert!(!valid_presence(
            Some(&p),
            31,
            7,
            p.connect.as_deref().unwrap()
        ));
        p.state = PersonaState::Invisible;
        assert!(!valid_presence(
            Some(&p),
            31,
            7,
            p.connect.as_deref().unwrap()
        ));
        // Busy (DND) friend who is actively advertising a valid join target remains joinable when explicitly requested.
        p.state = PersonaState::Busy;
        assert!(valid_presence(
            Some(&p),
            31,
            7,
            p.connect.as_deref().unwrap()
        ));
        // Unsafe connect string with shell/extra flag injection is rejected.
        p.connect = Some("+connect 1.2.3.4;rm -rf /".into());
        assert!(!valid_presence(
            Some(&p),
            31,
            7,
            p.connect.as_deref().unwrap()
        ));
    }

    #[test]
    fn join_epoch_invalidates_pending_tokens_across_disconnect_reconnect_and_account_switch() {
        let mut epoch = JoinEpoch::new(100);
        let p = Persona {
            steam_id: 31,
            game_app_id: Some(7),
            state: PersonaState::Online,
            lobby: Some(55),
            ..Default::default()
        };
        let token = epoch.issue_token(31, 7, "+connect_lobby 55").unwrap();
        assert!(epoch.validate_token(&token, true, Some(Relationship::Friend), Some(&p)));

        // Offline immediately blocks delivery even with matching epoch.
        assert!(!epoch.validate_token(&token, false, Some(Relationship::Friend), Some(&p)));

        // Disconnect invalidates the current epoch; no new tokens can be issued while disconnected.
        epoch.invalidate();
        assert!(!epoch.validate_token(&token, true, Some(Relationship::Friend), Some(&p)));
        assert!(epoch.issue_token(31, 7, "+connect_lobby 55").is_none());

        // Same-account reconnect creates a fresh epoch: the old token stays permanently invalid.
        epoch.on_reconnect(100);
        assert!(!epoch.validate_token(&token, true, Some(Relationship::Friend), Some(&p)));
        let fresh = epoch.issue_token(31, 7, "+connect_lobby 55").unwrap();
        assert!(epoch.validate_token(&fresh, true, Some(Relationship::Friend), Some(&p)));

        // Switching accounts (and even switching back) invalidates prior tokens.
        epoch.on_account_switch(200);
        assert!(!epoch.validate_token(&fresh, true, Some(Relationship::Friend), Some(&p)));
        epoch.on_account_switch(100);
        assert!(!epoch.validate_token(&fresh, true, Some(Relationship::Friend), Some(&p)));
    }

    #[test]
    fn g14_friend_join_epoch_invalidates_stale_invite_across_reconnect_and_switch() {
        let mut epoch = JoinEpoch::new(100);
        let p = Persona {
            steam_id: 31, game_app_id: Some(7), state: PersonaState::Online,
            lobby: Some(55), ..Default::default()
        };
        let old = epoch.issue_token(31, 7, "+connect_lobby 55").unwrap();
        let valid = |e: &JoinEpoch, token: &PendingJoinToken| {
            e.validate_token(token, true, Some(Relationship::Friend), Some(&p))
        };
        assert!(valid(&epoch, &old) && epoch.permits_game(100, true, 7, Some(7)));
        // An exit or Stop immediately removes live_game even if the transport is up.
        assert!(!epoch.permits_game(100, true, 7, None));
        assert!(!epoch.permits_game(100, true, 7, Some(17)));
        epoch.invalidate();
        assert!(!valid(&epoch, &old) && !epoch.permits_game(100, true, 7, Some(7)));
        epoch.on_reconnect(100);
        assert!(!valid(&epoch, &old));
        let fresh = epoch.issue_token(31, 7, "+connect_lobby 55").unwrap();
        assert!(valid(&epoch, &fresh));
        epoch.on_account_switch(200);
        assert!(!valid(&epoch, &fresh) && !epoch.permits_game(100, true, 7, Some(7)));
        assert!(!epoch.permits_game(200, false, 7, Some(7)));
    }

    #[test]
    fn join_epoch_rejects_self_zero_oversized_and_mismatched_lobby_tokens() {
        let epoch = JoinEpoch::new(100);
        assert!(epoch.issue_token(0, 7, "+connect_lobby 5").is_none());
        assert!(epoch.issue_token(100, 7, "+connect_lobby 5").is_none());
        assert!(epoch.issue_token(31, 0, "+connect_lobby 5").is_none());
        assert!(epoch.issue_token(31, 7, "").is_none());
        assert!(epoch.issue_token(31, 7, "a".repeat(256)).is_none());

        let token = epoch.issue_token(31, 7, "+connect_lobby 5").unwrap();
        let mut p = Persona {
            steam_id: 31,
            game_app_id: Some(7),
            state: PersonaState::Online,
            lobby: Some(99),
            ..Default::default()
        };
        // Wrong lobby -> rejected.
        assert!(!epoch.validate_token(&token, true, Some(Relationship::Friend), Some(&p)));
        // Non-friend -> rejected even if lobby matches.
        p.lobby = Some(5);
        assert!(!epoch.validate_token(&token, true, Some(Relationship::None), Some(&p)));
        assert!(!epoch.validate_token(&token, true, None, Some(&p)));
        assert!(epoch.validate_token(&token, true, Some(Relationship::Friend), Some(&p)));
    }

    #[test]
    fn m44g_join_token_follows_current_game_and_target_not_cached_persona() {
        let epoch = JoinEpoch::new(100);
        let mut p = Persona {
            steam_id: 31,
            game_app_id: Some(7),
            state: PersonaState::Online,
            lobby: Some(55),
            ..Default::default()
        };
        let first = epoch.issue_token(31, 7, "+connect_lobby 55").unwrap();
        let valid = |p: &Persona, token: &PendingJoinToken| {
            epoch.validate_token(token, true, Some(Relationship::Friend), Some(p))
        };
        assert!(valid(&p, &first));

        p.lobby = Some(66);
        assert!(!valid(&p, &first));
        let second = epoch.issue_token(31, 7, "+connect_lobby 66").unwrap();
        assert!(valid(&p, &second));

        p.game_app_id = Some(8); // Identical lobby text cannot move between apps.
        assert!(!valid(&p, &second));
        let switched = epoch.issue_token(31, 8, "+connect_lobby 66").unwrap();
        assert!(valid(&p, &switched));
        p.game_app_id = None; // Game ended, even if an old destination is cached.
        assert!(!valid(&p, &switched));
        p.game_app_id = Some(8);
        p.lobby = None; // Lobby left while the game continues.
        assert!(!valid(&p, &switched));
        assert!(p.join_args().is_none());
    }

    #[test]
    fn m44g_join_token_rejects_empty_and_zero_destinations_at_admission() {
        let epoch = JoinEpoch::new(100);
        let mut p = Persona {
            steam_id: 31,
            game_app_id: Some(7),
            state: PersonaState::Online,
            lobby: Some(0),
            ..Default::default()
        };
        assert!(!valid_presence(Some(&p), 31, 7, "+connect_lobby 0"));
        for bad in ["", "   ", "+connect_lobby 0", "+connect_lobby 00", "+invite 0"] {
            assert!(epoch.issue_token(31, 7, bad).is_none(), "{bad:?}");
        }
        p.connect = Some("+invite 12".into());
        let token = epoch.issue_token(31, 7, "+invite 12").unwrap();
        assert!(epoch.validate_token(&token, true, Some(Relationship::Friend), Some(&p)));
    }

    #[test]
    fn m44g_persona_delta_retires_old_target_and_allows_only_fresh_reopen() {
        let epoch = JoinEpoch::new(100);
        let mut p = Persona {
            steam_id: 31,
            state: PersonaState::Online,
            ..Default::default()
        };
        let valid = |p: &Persona, token: &PendingJoinToken| {
            epoch.validate_token(token, true, Some(Relationship::Friend), Some(p))
        };
        assert!(apply_join_presence(&mut p, Some(Some(7)), JoinPresenceTargets {
            lobby: Some(55),
            server: Some(Some("fixture.invalid:123".into())),
            connect: Some("+connect fixture.invalid:123".into()),
        }));
        let start = epoch.issue_token(31, 7, "+connect fixture.invalid:123").unwrap();
        assert!(valid(&p, &start));
        p.state = PersonaState::Away;
        assert!(!apply_join_presence(&mut p, None, JoinPresenceTargets::default()));
        assert!(valid(&p, &start)); // A metadata/status-only delta isn't a game change.

        assert!(!apply_join_presence(&mut p, None, JoinPresenceTargets {
            lobby: Some(66), ..Default::default()
        }));
        assert!(!valid(&p, &start));
        assert!(p.server.is_none() && p.connect.is_none());
        let switched = epoch.issue_token(31, 7, "+connect_lobby 66").unwrap();
        assert!(valid(&p, &switched));
        assert!(!apply_join_presence(&mut p, None, JoinPresenceTargets {
            lobby: Some(0), ..Default::default()
        }));
        assert!(!valid(&p, &switched));
        assert!(friend_join_args(&p).is_none());

        assert!(apply_join_presence(&mut p, Some(Some(8)), JoinPresenceTargets::default()));
        assert!(friend_join_args(&p).is_none());
        apply_join_presence(&mut p, None, JoinPresenceTargets {
            lobby: Some(66), ..Default::default()
        });
        let reopened = epoch.issue_token(31, 8, "+connect_lobby 66").unwrap();
        assert!(valid(&p, &reopened));
        assert!(!valid(&p, &switched)); // Same lobby number on a different game.
        assert!(apply_join_presence(&mut p, Some(None), JoinPresenceTargets::default()));
        assert!(!valid(&p, &reopened));
        assert!(p.lobby.is_none() && friend_join_args(&p).is_none());

        apply_join_presence(&mut p, Some(Some(8)), JoinPresenceTargets {
            lobby: Some(77), ..Default::default()
        });
        p.state = PersonaState::Invisible;
        apply_join_presence(&mut p, None, JoinPresenceTargets {
            lobby: Some(88), ..Default::default()
        });
        p.state = PersonaState::Online;
        apply_join_presence(&mut p, None, JoinPresenceTargets::default());
        assert!(p.lobby.is_none() && friend_join_args(&p).is_none());
    }

    #[test]
    fn join_epoch_zero_account_and_logout_switch_block_tokens() {
        let zero = JoinEpoch::new(0);
        assert!(zero.issue_token(31, 7, "+connect_lobby 5").is_none());

        let mut active = JoinEpoch::new(100);
        let tok = active.issue_token(31, 7, "+connect_lobby 5").unwrap();
        let p = Persona {
            steam_id: 31,
            game_app_id: Some(7),
            state: PersonaState::Online,
            lobby: Some(5),
            ..Default::default()
        };
        assert!(active.validate_token(&tok, true, Some(Relationship::Friend), Some(&p)));

        // Logout clears account and epoch; old token and new token issuance both fail.
        active.on_account_switch(0);
        assert!(!active.validate_token(&tok, true, Some(Relationship::Friend), Some(&p)));
        assert!(active.issue_token(31, 7, "+connect_lobby 5").is_none());
    }
}
