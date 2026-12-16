//! A friend-menu click is bound to its login, presence and launch.
//! Never fall back from an in-game request to starting another copy.
use super::*;

const UNAVAILABLE: &str = "Unable to join. Check your friend's game and try again.";

pub(super) fn valid_presence(
    persona: Option<&Persona>,
    friend: SteamId,
    app: AppId,
    connect: &str,
) -> bool {
    friend != 0
        && app != 0
        && !connect.is_empty()
        && model::safe_connect_tokens(connect).is_ok_and(|args| {
            !args.is_empty() && (args[0] != "+connect_lobby" || lobby_of(connect) != 0)
        })
        && persona.is_some_and(|p| {
            p.steam_id == friend
                && p.game_app_id == Some(app)
                && !matches!(p.state, PersonaState::Offline | PersonaState::Invisible)
                && p.join_args().as_deref() == Some(connect)
        })
}

// Only true for a fresh cold start. The ordinary launch branch still owns
// validation, cloud policy, conflicts and cancellation.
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
    let valid = st.link == Link::Online
        && friend != owner
        && st.friends.get(&friend) == Some(&Relationship::Friend)
        && valid_presence(st.personas.get(&friend), friend, id, connect);
    if valid
        && !running
        && st.playing.is_none()
        && !st.running.contains_key(&id)
        && !st.pending_play.contains(&id)
        && !st.shader_jobs.contains_key(&id)
    {
        return true;
    }
    if valid
        && running
        && connect.len() < 256
        && st.playing == Some(id)
        && st.running.contains_key(&id)
        && !st.pending_play.contains(&id)
        && st
            .stop_routes
            .get(&id)
            .is_some_and(|gate| gate.accepts_join(issued))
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
}
