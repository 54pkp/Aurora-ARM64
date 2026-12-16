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
}
