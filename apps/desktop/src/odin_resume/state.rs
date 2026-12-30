//! One state machine per monitor, retained across logind owner and bus changes.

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

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default, Debug)]
pub(super) enum State {
    #[default]
    Starting,
    Awake,
    Preparing,
    Disconnected,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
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
        if preparing && self.is_awake() {
            *self = Self::Preparing;
            Some(Action::PrepareForSleep)
        } else if !preparing && self.is_preparing() {
            *self = Self::Awake;
            Some(Action::Resume)
        } else {
            None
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

    pub(super) const fn is_preparing(&self) -> bool {
        matches!(self, Self::Preparing)
    }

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
    fn repeated_cycles_expose_only_real_edges_after_a_monitor_gap() {
        let mut state = State::default();
        assert!(!state.is_awake() && !state.is_preparing());
        assert_eq!(state.snapshot(false), None);
        for cycle in 0..6 {
            assert_eq!(state.signal(true), Some(PrepareForSleep));
            assert!(state.is_preparing());
            assert_eq!(state.signal(true), None);
            if cycle % 3 == 2 {
                assert_eq!(state.disconnected(), Some(MonitorLost));
                assert_eq!(state.signal(false), None);
                assert_eq!(state.snapshot(false), Some(Reconnected));
            } else {
                assert_eq!(state.signal(false), Some(Resume));
            }
            assert!(state.is_awake());
            assert_eq!(state.signal(false), None);
        }
    }

    #[test]
    fn w52_m28o_multi_cycle_disconnect_duplicate_resume_and_setup_sleep_edges() {
        let mut state = State::default();
        assert_eq!(state.snapshot(false), None);
        assert!(state.is_awake());

        for cycle in 0..8 {
            // Duplicate awake snapshots or spurious resumes never emit a wake.
            assert_eq!(state.snapshot(false), None);
            assert_eq!(state.signal(false), None);
            assert_eq!(state.signal(false), None);

            match cycle % 4 {
                0 => {
                    // Normal suspend/resume with duplicate prepare and duplicate resume messages.
                    assert_eq!(state.signal(true), Some(PrepareForSleep));
                    assert!(state.is_preparing());
                    assert_eq!(state.signal(true), None);
                    assert_eq!(state.snapshot(true), None);
                    assert_eq!(state.signal(false), Some(Resume));
                    assert!(state.is_awake());
                    assert_eq!(state.signal(false), None);
                    assert_eq!(state.signal(false), None);
                }
                1 => {
                    // Disconnect while awake, repeated disconnect notifications, then awake reconnect.
                    assert_eq!(state.disconnected(), Some(MonitorLost));
                    assert_eq!(state.disconnected(), None);
                    assert_eq!(state.signal(false), None);
                    assert_eq!(state.signal(true), None);
                    assert_eq!(state.snapshot(false), Some(Reconnected));
                    assert!(state.is_awake());
                    assert_eq!(state.snapshot(false), None);
                    assert_eq!(state.signal(false), None);
                }
                2 => {
                    // Disconnect during sleep preparation, reconnect while still preparing, then resume.
                    assert_eq!(state.signal(true), Some(PrepareForSleep));
                    assert_eq!(state.disconnected(), Some(MonitorLost));
                    assert_eq!(state.disconnected(), None);
                    assert_eq!(state.snapshot(true), Some(PrepareForSleep));
                    assert!(state.is_preparing());
                    assert_eq!(state.signal(true), None);
                    assert_eq!(state.signal(false), Some(Resume));
                    assert!(state.is_awake());
                    assert_eq!(state.signal(false), None);
                }
                _ => {
                    // Disconnect while awake; a full sleep/wake pair queues during Session::open
                    // (`saw_prepare == true`, `preparing == false`), producing PrepareForSleep then Resume once.
                    assert_eq!(state.disconnected(), Some(MonitorLost));
                    assert_eq!(state.snapshot(true), Some(PrepareForSleep));
                    assert!(state.is_preparing());
                    let resumed = state.signal(false);
                    assert_eq!(resumed, Some(Resume));
                    assert!(resumed.unwrap().needs_recheck());
                    assert!(state.is_awake());
                    assert_eq!(state.signal(false), None);
                    assert_eq!(state.snapshot(false), None);
                }
            }
        }
    }
}
