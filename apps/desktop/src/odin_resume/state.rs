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

    use super::super::{DelayEdge, Input, InputStamp, Transition, TransitionTracker, WAKE_DEBOUNCE, WakeDebouncer};
    use std::time::{Duration, Instant};

    // Same signal/debounce/watch path as the monitor and GUI, without a bus,
    // hardware or a sleep operation. The time line is synthetic.
    struct OfflineMonitor {
        state: State,
        debounce: WakeDebouncer,
        input: Input,
        publish: Box<dyn Fn(super::Action)>,
        watch: tokio::sync::watch::Receiver<InputStamp>,
        tracker: TransitionTracker,
    }

    impl OfflineMonitor {
        fn awake() -> Self {
            let (input, publish) = Input::test_pair();
            let mut monitor = Self {
                state: State::default(),
                debounce: WakeDebouncer::default(),
                watch: input.receiver(),
                input,
                publish: Box::new(publish),
                tracker: TransitionTracker::default(),
            };
            assert_eq!(monitor.state.snapshot(false), None);
            monitor
        }

        fn signal(&mut self, preparing: bool, now: Instant) -> DelayEdge {
            let (action, delay) =
                self.debounce.logind_signal(preparing, self.state.signal(preparing), now);
            if let Some(action) = action {
                (self.publish)(action);
            }
            delay
        }

        fn settle(&mut self, now: Instant) -> Option<super::Action> {
            let action = self.debounce.poll_settled(now);
            if let Some(action) = action {
                (self.publish)(action);
            }
            action
        }

        fn take(&mut self) -> Option<Transition> {
            let current = self.watch.borrow_and_update();
            self.tracker.observe(current.has_changed(), *current)
        }
    }

    #[test]
    fn w53_cancelled_prepare_then_rapid_wake_never_accepts_first_completion() {
        for gui_saw_second_prepare in [false, true] {
            let now = Instant::now();
            let mut monitor = OfflineMonitor::awake();
            let ctx = egui::Context::default();
            ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, monitor.input.clone()));
            Input::install_output_gate(&ctx);

            // A cancelled preparation is the matching 'false' signal, not a
            // second recovery or a permanently quiesced monitor.
            assert_eq!(monitor.signal(true, now), DelayEdge::None);
            assert_eq!(monitor.take().unwrap().action, PrepareForSleep);
            assert!(Input::output_blocked(&ctx));
            let cancel = now + Duration::from_millis(7);
            assert_eq!(monitor.signal(false, cancel), DelayEdge::Rearm);
            let first_due = cancel + WAKE_DEBOUNCE;
            assert_eq!(
                monitor.signal(false, first_due - Duration::from_millis(1)),
                DelayEdge::None
            );
            assert_eq!(monitor.settle(first_due - Duration::from_millis(1)), None);
            assert!(Input::output_blocked(&ctx));
            assert_eq!(monitor.take(), None);
            assert_eq!(monitor.settle(first_due), Some(Resume));
            assert_eq!(
                monitor.take(),
                Some(Transition { action: Resume, overtook_prepare: false })
            );
            let old = monitor.input.stamp();
            Input::output_cleanup(&ctx, old);
            assert!(Input::output_blocked(&ctx));

            // The recovery output for the first edge has not answered when the
            // next prepare/resume arrives, including a bounce inside the window.
            let prepare2 = first_due + Duration::from_millis(1);
            assert_eq!(monitor.signal(true, prepare2), DelayEdge::None);
            if gui_saw_second_prepare {
                assert_eq!(monitor.take().unwrap().action, PrepareForSleep);
            }
            assert!(Input::output_blocked(&ctx));
            let wake2 = prepare2 + Duration::from_millis(2);
            assert_eq!(monitor.signal(false, wake2), DelayEdge::Rearm);
            assert_eq!(
                monitor.signal(true, wake2 + Duration::from_millis(2)),
                DelayEdge::DropAlreadyQuiesced
            );
            assert_eq!(monitor.settle(wake2 + WAKE_DEBOUNCE), None);
            assert!(Input::output_blocked(&ctx));

            let last_false = wake2 + WAKE_DEBOUNCE + Duration::from_millis(1);
            assert_eq!(monitor.signal(false, last_false), DelayEdge::Rearm);
            let second_due = last_false + WAKE_DEBOUNCE;
            assert_eq!(monitor.settle(second_due - Duration::from_millis(1)), None);
            assert_eq!(monitor.settle(second_due), Some(Resume));
            assert_eq!(
                monitor.take(),
                Some(Transition { action: Resume, overtook_prepare: !gui_saw_second_prepare })
            );

            let current = monitor.input.stamp();
            assert_ne!(current, old);
            Input::output_cleanup(&ctx, current);
            Input::output_witness(&ctx, current, false, true);
            Input::output_cleanup(&ctx, old);
            Input::output_witness(&ctx, old, true, false);
            assert!(Input::output_blocked(&ctx), "first completion cannot release a newer wake");
            assert!(!Input::queued_native_edge_current(&ctx, Some(old)));

            Input::output_witness(&ctx, current, true, false);
            assert!(!Input::output_blocked(&ctx), "current completion must leave the busy gate");
            assert!(!Input::queued_native_edge_current(&ctx, Some(old)));
            assert!(Input::queued_native_edge_current(&ctx, Some(current)));
            assert_eq!(monitor.signal(false, second_due), DelayEdge::None);
            assert_eq!(monitor.settle(second_due + WAKE_DEBOUNCE), None);
            assert_eq!(monitor.take(), None);
            assert!(monitor.state.is_awake());
        }
    }

    #[test]
    fn w53_cancelled_prepare_then_monitor_gap_has_no_phantom_wake() {
        let now = Instant::now();
        let mut monitor = OfflineMonitor::awake();
        assert_eq!(monitor.signal(true, now), DelayEdge::None);
        assert_eq!(monitor.take().unwrap().action, PrepareForSleep);
        let cancel = now + Duration::from_millis(1);
        assert_eq!(monitor.signal(false, cancel), DelayEdge::Rearm);
        let lost = monitor.state.disconnected().unwrap();
        assert_eq!(lost, MonitorLost);
        let gap = cancel + Duration::from_millis(1);
        assert_eq!(monitor.debounce.on_action(lost, gap), Some(MonitorLost));
        (monitor.publish)(lost);
        assert_eq!(monitor.take().unwrap().action, MonitorLost);
        assert_eq!(monitor.signal(false, gap), DelayEdge::None);

        let connected = monitor.state.snapshot(false).unwrap();
        assert_eq!(connected, Reconnected);
        assert_eq!(monitor.debounce.on_action(connected, gap), Some(Reconnected));
        (monitor.publish)(connected);
        assert_eq!(
            monitor.take(),
            Some(Transition { action: Reconnected, overtook_prepare: false })
        );
        assert_eq!(monitor.settle(cancel + WAKE_DEBOUNCE), None);
        assert_eq!(monitor.signal(false, cancel + WAKE_DEBOUNCE), DelayEdge::None);
        assert_eq!(monitor.take(), None);
        assert!(monitor.state.is_awake());
    }

    #[test]
    fn w53_reconnect_requires_current_wake_and_rejects_delayed_pad_samples() {
        let now = Instant::now();
        let mut monitor = OfflineMonitor::awake();
        let ctx = egui::Context::default();
        ctx.data_mut(|d| d.insert_temp(egui::Id::NULL, monitor.input.clone()));
        Input::install_output_gate(&ctx);
        let gate = Input::output_gate(&ctx).unwrap();
        let mut reader = Input::sample_track();

        let initial = gate.capture(&monitor.input);
        assert_eq!(reader.observe(initial, true), Some(true));
        assert_eq!(monitor.signal(true, now), DelayEdge::None);
        assert_eq!(monitor.take().unwrap().action, PrepareForSleep);
        reader.transition(monitor.input.stamp());
        let first_false = now + Duration::from_millis(1);
        assert_eq!(monitor.signal(false, first_false), DelayEdge::Rearm);
        let first_due = first_false + WAKE_DEBOUNCE;
        assert_eq!(monitor.settle(first_due), Some(Resume));
        assert_eq!(monitor.take().unwrap().action, Resume);
        let first_wake = monitor.input.stamp();
        reader.transition(first_wake);
        Input::output_cleanup(&ctx, first_wake);
        Input::output_witness(&ctx, first_wake, true, false);
        let old_edge = gate.capture(&monitor.input);
        assert_eq!(reader.observe(old_edge, true), Some(true));

        let gap = first_due + Duration::from_millis(1);
        let lost = monitor.state.disconnected().unwrap();
        assert_eq!(monitor.debounce.on_action(lost, gap), Some(MonitorLost));
        (monitor.publish)(lost);
        assert_eq!(monitor.take().unwrap().action, MonitorLost);
        reader.transition(monitor.input.stamp());
        let local = gate.capture(&monitor.input);
        assert_eq!(reader.observe(local, true), Some(true), "keep fresh local exit");
        assert!(Input::queued_native_edge_current(&ctx, Some(local)));
        assert_eq!(reader.observe(old_edge, true), None);

        let connected = monitor.state.snapshot(false).unwrap();
        assert_eq!(monitor.debounce.on_action(connected, gap), Some(Reconnected));
        (monitor.publish)(connected);
        assert_eq!(monitor.take().unwrap().action, Reconnected);
        let reconnect = monitor.input.stamp();
        assert!(!reader.transition(reconnect), "an observation gap retires the old pad inventory");
        assert_eq!(reader.observe(local, false), None);
        Input::output_cleanup(&ctx, reconnect);
        Input::output_witness(&ctx, reconnect, false, true);
        Input::output_witness(&ctx, first_wake, true, false);
        assert!(Input::output_blocked(&ctx));
        assert_eq!(monitor.signal(false, gap), DelayEdge::None);
        assert_eq!(monitor.take(), None);
        let reconnect_sample = gate.capture(&monitor.input);
        assert_eq!(reader.observe(reconnect_sample, false), Some(false));

        let prepare = gap + Duration::from_millis(1);
        assert_eq!(monitor.signal(true, prepare), DelayEdge::None);
        assert_eq!(monitor.take().unwrap().action, PrepareForSleep);
        reader.transition(monitor.input.stamp());
        let second_false = prepare + Duration::from_millis(1);
        assert_eq!(monitor.signal(false, second_false), DelayEdge::Rearm);
        let second_due = second_false + WAKE_DEBOUNCE;
        assert_eq!(monitor.signal(false, second_due - Duration::from_millis(1)), DelayEdge::None);
        assert_eq!(monitor.settle(second_due - Duration::from_millis(1)), None);
        assert_eq!(monitor.settle(second_due), Some(Resume));
        assert_eq!(monitor.take().unwrap().action, Resume);
        let second_wake = monitor.input.stamp();
        reader.transition(second_wake);
        Input::output_cleanup(&ctx, second_wake);
        Input::output_witness(&ctx, second_wake, false, true);
        let captured_while_blocked = gate.capture(&monitor.input);

        Input::output_witness(&ctx, reconnect, true, false);
        assert!(Input::output_blocked(&ctx), "reconnect witness is not second-wake readiness");
        Input::output_witness(&ctx, second_wake, true, false);
        assert!(!Input::output_blocked(&ctx));
        assert_eq!(reader.observe(captured_while_blocked, true), Some(false));
        for retired in [old_edge, local, reconnect_sample] {
            assert_eq!(reader.observe(retired, true), None);
            assert!(!Input::queued_native_edge_current(&ctx, Some(retired)));
        }
        assert!(!Input::queued_native_edge_current(&ctx, Some(captured_while_blocked)));

        let fresh = gate.capture(&monitor.input);
        assert_eq!(reader.observe(fresh, true), Some(true));
        assert!(Input::queued_native_edge_current(&ctx, Some(fresh)));
        assert_eq!(monitor.signal(false, second_due), DelayEdge::None);
        assert_eq!(monitor.settle(second_due + WAKE_DEBOUNCE), None);
        assert_eq!(monitor.take(), None);
        assert_eq!(monitor.input.stamp(), second_wake);
    }
}
