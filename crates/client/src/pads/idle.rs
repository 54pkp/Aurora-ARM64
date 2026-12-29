//! Idle tracking for the connected reader instance. No persistent hardware
//! policy lives here: an idle polling tier is not a controller power-off.
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Activity {
    last_input: Option<Instant>,
}

impl Activity {
    pub fn observe(&mut self, now: Instant, active: bool) {
        if active {
            self.last_input = Some(now);
        } else if self.last_input.is_some_and(|last| now < last) {
            // Retire the previous clock's activity; a later quiet sample must
            // not reheat this reader just by catching up with the old clock.
            self.reset();
        }
    }

    pub fn reset(&mut self) {
        self.last_input = None;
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
