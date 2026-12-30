//! Idle tracking for the connected reader instance. No persistent hardware
//! policy lives here: an idle polling tier is not a controller power-off.
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Activity {
    last_observed: Option<Instant>,
    last_input: Option<Instant>,
    was_active: bool,
}

impl Activity {
    /// An active level can start the fast window, but repeatedly reading the
    /// same held level cannot extend it. The reader separately wakes for
    /// changed launcher frames (including new buttons during a hold).
    pub fn observe(&mut self, now: Instant, active: bool) {
        if self.last_observed.is_some_and(|last| now < last) {
            self.last_input = None;
        }
        if active && !self.was_active {
            self.last_input = Some(now);
        }
        self.was_active = active;
        self.last_observed = Some(now);
    }

    pub fn reset(&mut self) {
        self.last_input = None;
        self.last_observed = None;
        // Losing read ownership is not proof of a physical release. Do not
        // arm from an already-held sample when this reader becomes eligible.
        self.was_active = true;
    }

    pub fn last_input(&self) -> Option<Instant> {
        self.last_input
    }

    pub fn is_recent(&self, now: Instant, duration: Duration) -> bool {
        self.last_input
            .and_then(|last| now.checked_duration_since(last))
            .is_some_and(|age| age < duration)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w10_k6_idle_losing_ownership_drops_only_that_instances_activity() {
        let now = Instant::now();
        let mut removed = Activity::default();
        let mut unaffected = Activity::default();
        removed.observe(now, true);
        unaffected.observe(now, true);
        removed.reset();
        assert_eq!(removed.last_input(), None);
        assert_eq!(unaffected.last_input(), Some(now));
    }

    #[test]
    fn w52_idle_held_snapshot_expires_at_the_original_deadline() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let window = Duration::from_millis(250);
        let mut activity = Activity::default();
        activity.observe(at(0), false);
        activity.observe(at(1), true);
        for ms in [2, 50, 125, 250, 251, 900, 2_000] {
            activity.observe(at(ms), true);
            assert_eq!(activity.last_input(), Some(at(1)));
            assert_eq!(activity.is_recent(at(ms), window), ms < 251);
        }

        activity.observe(at(2_001), false);
        assert!(!activity.is_recent(at(2_001), window));
        activity.observe(at(2_002), true);
        assert_eq!(activity.last_input(), Some(at(2_002)));
        assert!(activity.is_recent(at(2_002), window));
    }

    #[test]
    fn w52_idle_reacquisition_and_clock_rollback_do_not_rearm_a_held_level() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut activity = Activity::default();
        activity.observe(at(200), true);
        activity.reset();
        for ms in [201, 350, 600] {
            activity.observe(at(ms), true);
            assert_eq!(activity.last_input(), None);
        }

        activity.observe(at(601), false);
        assert_eq!(activity.last_input(), None);
        activity.observe(at(602), true);
        assert_eq!(activity.last_input(), Some(at(602)));
        activity.observe(at(1_000), true);
        assert!(!activity.is_recent(at(1_000), Duration::from_millis(250)));
        // Still later than the old input stamp, but earlier than the last
        // sample: a previously expired window must not become hot again.
        for ms in [750, 850, 1_100] {
            activity.observe(at(ms), true);
            assert_eq!(activity.last_input(), None);
        }

        activity.observe(at(1_101), false);
        activity.observe(at(1_102), true);
        assert_eq!(activity.last_input(), Some(at(1_102)));
    }

    #[test]
    fn w52_idle_clock_rollback_requires_fresh_input_to_resume_hot_polling() {
        let earlier = Instant::now();
        let t = earlier + Duration::from_millis(1);
        let window = Duration::from_millis(250);
        let mut activity = Activity::default();
        activity.observe(t, true);
        assert!(!activity.is_recent(earlier, window));
        activity.observe(earlier, false);
        activity.observe(t, false);
        assert_eq!(activity.last_input(), None);
        assert!(!activity.is_recent(t, window));
        activity.observe(t, true);
        assert!(activity.is_recent(t + window - Duration::from_millis(1), window));
        assert!(!activity.is_recent(t + window, window));
    }

    #[test]
    fn w08_k6_idle_is_per_instance_and_reconnect_starts_without_old_timer() {
        let now = Instant::now();
        let limit = Duration::from_millis(250);
        let mut first = Activity::default();
        let mut twin = Activity::default();
        first.observe(now, true);
        twin.observe(now, false);
        assert!(first.is_recent(now + limit / 2, limit));
        assert!(!twin.is_recent(now + limit / 2, limit));
        assert!(!first.is_recent(now + limit, limit));
        twin.observe(now + limit, true);
        assert!(twin.is_recent(now + limit, limit));
        let replacement = Activity::default();
        assert!(!replacement.is_recent(now + limit, limit));
    }
}
