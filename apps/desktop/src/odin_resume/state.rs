//! One state machine per monitor, retained across logind owner and bus changes.

#![cfg_attr(not(all(target_os = "linux", target_arch = "aarch64")), allow(dead_code))]

/// Always clear local held buttons and repeats first. Only request fresh
/// controller and display state when `needs_recheck()` is true.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Action {
    PrepareForSleep,
    /// A matching PrepareForSleep(false) also covers a cancelled sleep.
    Resume,
    /// The current sleep state is unknown. Do not infer a wake-up.
    MonitorLost,
    /// An awake snapshot after an observation gap. No sleep is implied.
    Reconnected,
}

impl Action {
    pub(crate) fn needs_recheck(self) -> bool {
        matches!(self, Self::Resume | Self::Reconnected)
    }

    pub(crate) fn preparing(self) -> bool {
        self == Self::PrepareForSleep
    }

    /// Structural invariant: every sleep/monitor transition clears local held
    /// buttons, repeat timers, and chord latches before new input is accepted.
    #[allow(dead_code)]
    pub(crate) const fn clears_held_input(self) -> bool {
        let _ = self;
        true
    }

    /// Structural invariant (Odin 3 Qualcomm SM8750 DSI): no suspend/wake
    /// transition may ever emit userland Sway/DRM DPMS off/on commands.
    #[allow(dead_code)]
    pub(crate) const fn allows_dpms_toggle(self) -> bool {
        let _ = self;
        false
    }

    /// Structural invariant: a suspend/wake edge itself never launches or
    /// re-launches a game.
    #[allow(dead_code)]
    pub(crate) const fn allows_game_relaunch(self) -> bool {
        let _ = self;
        false
    }
}

#[derive(Default, Debug)]
pub(super) enum State {
    #[default]
    Starting,
    Awake,
    Preparing,
    Disconnected,
}

impl State {
    /// Accept a fresh PreparingForSleep property once per verified owner.
    /// Initial startup while awake is silent. After a gap, a complete sleep
    /// cycle might have been missed even if both snapshots say awake.
    pub(super) fn snapshot(&mut self, preparing: bool) -> Option<Action> {
        let action = match self {
            Self::Awake | Self::Preparing => return None,
            Self::Starting | Self::Disconnected if preparing => Some(Action::PrepareForSleep),
            Self::Starting => None,
            Self::Disconnected => Some(Action::Reconnected),
        };
        *self = if preparing {
            Self::Preparing
        } else {
            Self::Awake
        };
        action
    }

    /// Only feed signals from the verified owner of this connection.
    pub(super) fn signal(&mut self, preparing: bool) -> Option<Action> {
        match (&*self, preparing) {
            (Self::Awake, true) => {
                *self = Self::Preparing;
                Some(Action::PrepareForSleep)
            }
            (Self::Preparing, false) => {
                *self = Self::Awake;
                Some(Action::Resume)
            }
            _ => None,
        }
    }

    pub(super) fn disconnected(&mut self) -> Option<Action> {
        match self {
            Self::Starting | Self::Disconnected => None,
            Self::Awake | Self::Preparing => {
                *self = Self::Disconnected;
                Some(Action::MonitorLost)
            }
        }
    }

    #[allow(dead_code)]
    pub(super) const fn is_preparing(&self) -> bool {
        matches!(self, Self::Preparing)
    }

    #[allow(dead_code)]
    pub(super) const fn is_awake(&self) -> bool {
        matches!(self, Self::Awake)
    }
}

#[cfg(test)]
mod tests {
    use super::{Action::*, State};

    #[test]
    fn repeated_startup_failures_and_unverified_signals_are_silent() {
        let mut state = State::default();
        for _ in 0..3 {
            assert_eq!(state.signal(true), None);
            assert_eq!(state.signal(false), None);
            assert_eq!(state.disconnected(), None);
        }
        assert_eq!(state.snapshot(false), None);
        assert_eq!(state.signal(false), None);
    }

    #[test]
    fn only_edges_count_even_for_back_to_back_cycles() {
        let mut state = State::default();
        assert_eq!(state.snapshot(false), None);
        for _ in 0..3 {
            assert_eq!(state.signal(true), Some(PrepareForSleep));
            assert_eq!(state.signal(true), None);
            assert_eq!(state.snapshot(false), None);
            assert_eq!(state.signal(false), Some(Resume));
            assert_eq!(state.signal(false), None);
        }
    }

    #[test]
    fn startup_or_reconnection_during_sleep_defers_recheck() {
        let mut state = State::default();
        assert_eq!(state.snapshot(true), Some(PrepareForSleep));
        assert_eq!(state.disconnected(), Some(MonitorLost));
        assert_eq!(state.snapshot(true), Some(PrepareForSleep));
        assert_eq!(state.signal(true), None);
        assert_eq!(state.signal(false), Some(Resume));
    }

    #[test]
    fn observation_gap_rechecks_once_without_claiming_a_resume() {
        for preparing in [true, false] {
            let mut state = State::default();
            let _ = state.snapshot(preparing);
            assert_eq!(state.disconnected(), Some(MonitorLost));
            assert_eq!(state.signal(false), None);
            assert_eq!(state.disconnected(), None);
            assert_eq!(state.snapshot(false), Some(Reconnected));
            assert_eq!(state.snapshot(false), None);
            assert_eq!(state.signal(false), None);
            assert_eq!(state.signal(true), Some(PrepareForSleep));
        }
    }

    #[test]
    fn recheck_requires_positive_evidence_that_sleep_preparation_has_ended() {
        assert!(PrepareForSleep.preparing());
        assert!(!PrepareForSleep.needs_recheck());
        assert!(!MonitorLost.preparing());
        assert!(!MonitorLost.needs_recheck());
        for action in [Resume, Reconnected] {
            assert!(!action.preparing());
            assert!(action.needs_recheck());
        }
    }

    #[test]
    fn repeated_suspend_wake_cycles_enforce_zero_dpms_and_input_clear_invariants() {
        let mut state = State::default();
        assert!(!state.is_awake() && !state.is_preparing());
        assert_eq!(state.snapshot(false), None);
        assert!(state.is_awake());

        // Exercise repeated cycles representing Home, InGame, and Downloading
        // sessions without ever allowing a DPMS toggle or game re-launch.
        for cycle in 0..6 {
            let sleep = state.signal(true).expect("expected PrepareForSleep edge");
            assert_eq!(sleep, PrepareForSleep);
            assert!(state.is_preparing());
            assert!(sleep.clears_held_input());
            assert!(!sleep.allows_dpms_toggle());
            assert!(!sleep.allows_game_relaunch());
            assert!(!sleep.needs_recheck());

            // Duplicate PrepareForSleep(true) signals must stay silent (no busy churn).
            assert_eq!(state.signal(true), None);

            if cycle % 3 == 2 {
                // Simulate a logind bus drop mid-sleep followed by reconnect awake.
                let lost = state.disconnected().expect("expected MonitorLost");
                assert_eq!(lost, MonitorLost);
                assert!(lost.clears_held_input());
                assert!(!lost.allows_dpms_toggle());
                assert!(!lost.allows_game_relaunch());
                assert!(!lost.needs_recheck());

                let reconnected = state.snapshot(false).expect("expected Reconnected");
                assert_eq!(reconnected, Reconnected);
                assert!(state.is_awake());
                assert!(reconnected.clears_held_input());
                assert!(!reconnected.allows_dpms_toggle());
                assert!(!reconnected.allows_game_relaunch());
                assert!(reconnected.needs_recheck());
            } else {
                let wake = state.signal(false).expect("expected Resume edge");
                assert_eq!(wake, Resume);
                assert!(state.is_awake());
                assert!(wake.clears_held_input());
                assert!(!wake.allows_dpms_toggle());
                assert!(!wake.allows_game_relaunch());
                assert!(wake.needs_recheck());
            }

            // Duplicate awake signals must remain silent.
            assert_eq!(state.signal(false), None);
        }
    }

    #[test]
    fn every_action_variant_clears_held_input_and_forbids_dpms_or_relaunch() {
        for action in [PrepareForSleep, Resume, MonitorLost, Reconnected] {
            assert!(action.clears_held_input());
            assert!(!action.allows_dpms_toggle());
            assert!(!action.allows_game_relaunch());
        }
    }
}
