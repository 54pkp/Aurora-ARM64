//! Invalidate queued presses and repeat timers across a sleep boundary.
//! No polling thread. Each input source stamps the sample before it queues it.
use super::Action;
use tokio::sync::watch;

#[derive(Clone)]
pub(crate) struct Input(pub(super) watch::Receiver<InputStamp>);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct InputStamp {
    generation: u64,
    sleep_seq: u64,
    resume_seq: u64,
    // A clock-only wake has been positively detected, but recovery is
    // deliberately not emitted until the existing debounce window settles.
    clock_settling: bool,
    pub(super) action: Option<Action>,
}

impl InputStamp {
    /// Every boundary, including a disconnected monitor, retires the old
    /// generation. No action can opt out or enqueue an old repeat afterwards.
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn invalidate(&mut self, action: Action) {
        self.generation = self.generation.wrapping_add(1);
        self.clock_settling = false;
        match action {
            Action::PrepareForSleep => self.sleep_seq = self.sleep_seq.wrapping_add(1),
            Action::Resume => self.resume_seq = self.resume_seq.wrapping_add(1),
            Action::MonitorLost | Action::Reconnected => {}
        }
        self.action = Some(action);
    }

    /// Retire input immediately on the *positive* clock-only wake observation.
    /// This is not a prepare edge or a settled resume. Preserve an already
    /// published prepare (including one the GUI has not consumed yet).
    #[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
    pub(super) fn begin_clock_settle(&mut self) -> bool {
        if self.blocks_input() {
            return false;
        }
        self.generation = self.generation.wrapping_add(1);
        self.clock_settling = true;
        self.action = None;
        true
    }

    pub(super) fn blocks_input(self) -> bool {
        self.clock_settling() || self.action.is_some_and(Action::preparing)
    }

    pub(super) fn clock_settling(self) -> bool {
        self.clock_settling
    }

    pub(super) fn sleep_seq(self) -> u64 {
        self.sleep_seq
    }
}

impl Input {
    #[cfg(test)]
    pub(crate) fn test_pair() -> (Self, impl Fn(Action)) {
        let (tx, rx) = watch::channel(InputStamp::default());
        (Self(rx), move |action| tx.send_modify(|stamp| stamp.invalidate(action)))
    }

    pub(crate) fn receiver(&self) -> watch::Receiver<InputStamp> {
        self.0.clone()
    }

    pub(crate) fn stamp(&self) -> InputStamp {
        *self.0.borrow()
    }

    /// Accept only events from the current generation and never while
    /// preparing. On bus loss, allow fresh local navigation to exit safely.
    pub(crate) fn accepts(&self, stamp: InputStamp) -> bool {
        self.if_current(stamp, || ()).is_some()
    }

    /// Serialize only the nonblocking enqueue with invalidation. The UI can
    /// drain the previous generation after observing a change without a late
    /// repeat racing back into its queue. Never wake egui under this lock.
    pub(crate) fn if_current<T>(
        &self,
        stamp: InputStamp,
        enqueue: impl FnOnce() -> T,
    ) -> Option<T> {
        let current = self.0.borrow();
        if *current != stamp
            || stamp.blocks_input()
            || self.0.has_changed().is_err()
        {
            return None;
        }
        Some(enqueue())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queued_input_and_repeats_cannot_cross_a_sleep_boundary() {
        let (tx, rx) = watch::channel(InputStamp::default());
        let pad = Input(rx);
        let ui = pad.clone();
        let before = pad.stamp();
        assert!(ui.accepts(before));
        tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
        let held = pad.stamp();
        assert!(!ui.accepts(before));
        assert!(!ui.accepts(held));
        tx.send_modify(|s| s.invalidate(Action::Resume));
        let after = pad.stamp();
        assert!(ui.accepts(after));
        assert!(!ui.accepts(held));
        assert!(!ui.accepts(before));
        // The last action is again Resume, but another whole cycle elapsed.
        tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
        tx.send_modify(|s| s.invalidate(Action::Resume));
        assert!(!ui.accepts(after));
        assert!(ui.accepts(pad.stamp()));
    }

    #[test]
    fn w52_clock_settling_retires_enqueue_and_allows_only_fresh_settled_generation() {
        let (tx, rx) = watch::channel(InputStamp::default());
        let input = Input(rx);
        let before = input.stamp();
        assert!(input.accepts(before));
        assert!(tx.send_if_modified(InputStamp::begin_clock_settle));
        let settling = input.stamp();
        assert_ne!(before, settling);
        assert!(settling.blocks_input());
        assert!(settling.clock_settling());
        assert!(settling.action.is_none());
        assert!(!input.accepts(before));
        assert!(!input.accepts(settling));
        assert!(!tx.send_if_modified(InputStamp::begin_clock_settle));
        assert_eq!(input.stamp(), settling);
        tx.send_modify(|s| s.invalidate(Action::Resume));
        let wake = input.stamp();
        assert!(!wake.clock_settling());
        assert!(input.accepts(wake));
        assert!(!input.accepts(settling));
        assert!(!input.accepts(before));
        // A true prepare must not be overwritten by an input-only stamp.
        tx.send_modify(|s| s.invalidate(Action::PrepareForSleep));
        let prepare = input.stamp();
        assert!(!tx.send_if_modified(InputStamp::begin_clock_settle));
        assert_eq!(prepare, input.stamp());
        assert_eq!(prepare.action, Some(Action::PrepareForSleep));
        assert!(!prepare.clock_settling());
        assert!(!input.accepts(prepare));
        tx.send_modify(|s| s.invalidate(Action::MonitorLost));
        assert!(input.accepts(input.stamp()));
        assert!(!input.accepts(wake));
        assert!(!input.accepts(prepare));
    }

    #[test]
    fn all_four_boundaries_retire_the_actual_enqueue_stamp() {
        let (input, transition) = Input::test_pair();
        for action in [Action::PrepareForSleep, Action::MonitorLost, Action::Reconnected, Action::Resume] {
            let queued = input.stamp();
            transition(action);
            assert_ne!(queued, input.stamp());
            assert_eq!(input.if_current(queued, || panic!("stale button or repeat escaped")), None::<()>);
            let fresh = input.if_current(input.stamp(), || ());
            assert_eq!(fresh.is_some(), action != Action::PrepareForSleep);
        }
    }

    #[test]
    fn losing_logind_discards_stale_input_but_preserves_local_exit() {
        let (tx, rx) = watch::channel(InputStamp::default());
        let input = Input(rx);
        let before = input.stamp();
        tx.send_modify(|s| s.invalidate(Action::MonitorLost));
        let fresh = input.stamp();
        assert!(!input.accepts(before));
        assert!(input.accepts(fresh));
        tx.send_modify(|s| s.invalidate(Action::Reconnected));
        assert!(!input.accepts(fresh));
        let current = input.stamp();
        drop(tx);
        assert!(!input.accepts(current));
    }
}
