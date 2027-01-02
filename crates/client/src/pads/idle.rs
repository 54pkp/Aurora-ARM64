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

    // Mirror the reader's aggregation, then call its actual cadence selector.
    // A frame change has an independent timestamp; neither is a power request.
    fn polling_interval(readers: &[Activity], last_frame: Option<Instant>, now: Instant) -> u64 {
        use super::super::{SDL_ACTIVE_HOLD_MS, adaptive_sdl_interval_ms};

        let window = Duration::from_millis(SDL_ACTIVE_HOLD_MS);
        let latest_input = readers
            .iter()
            .filter(|reader| reader.is_recent(now, window))
            .filter_map(Activity::last_input)
            .max();
        adaptive_sdl_interval_ms(false, readers.is_empty(), last_frame.max(latest_input), now)
    }

    #[test]
    fn m48x_idle_short_bursts_keep_the_latest_edge_without_stretching_it() {
        use super::super::SDL_ACTIVE_HOLD_MS;

        let start = Instant::now();
        let at = |us| start + Duration::from_micros(us);
        let window = Duration::from_millis(SDL_ACTIVE_HOLD_MS);
        let tick = Duration::from_micros(1);
        let mut reader = Activity::default();
        reader.observe(at(0), false);
        assert_eq!(polling_interval(std::slice::from_ref(&reader), None, at(0)), 16);

        // These transitions all occupy the same millisecond. A repeated true
        // is not an edge, but a new true immediately after false is.
        for (us, active, expected) in [
            (20, true, 20),
            (23, true, 20),
            (25, false, 20),
            (26, true, 26),
            (80, false, 26),
            (81, true, 81),
        ] {
            reader.observe(at(us), active);
            assert_eq!(reader.last_input(), Some(at(expected)));
            assert_eq!(polling_interval(std::slice::from_ref(&reader), None, at(us)), 4);
        }
        let readers = std::slice::from_mut(&mut reader);
        let deadline = at(81) + window;
        for (time, expected) in [(deadline - tick, 4), (deadline, 16), (deadline + tick, 16)] {
            readers[0].observe(time, true);
            assert_eq!(readers[0].last_input(), Some(at(81)));
            assert_eq!(polling_interval(readers, None, time), expected);
        }
        // A separate frame change still wakes polling after the held level
        // has expired, and it does not rewrite the input timestamp.
        assert_eq!(polling_interval(readers, Some(deadline), deadline + tick), 4);
        assert_eq!(readers[0].last_input(), Some(at(81)));
    }

    #[test]
    fn m48x_idle_reacquired_held_level_does_not_replace_live_or_expired_activity() {
        use super::super::SDL_ACTIVE_HOLD_MS;

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut readers = [Activity::default(), Activity::default()];
        readers[0].observe(at(1), true);
        readers[1].observe(at(2), true);

        // The first reader loses input ownership while the second remains
        // connected. A held sample upon reacquisition must not wake it.
        readers[0].reset();
        readers[0].reset();
        readers[0].observe(at(3), true);
        assert_eq!(readers[0].last_input(), None);
        assert_eq!(readers[1].last_input(), Some(at(2)));
        let deadline = at(2 + SDL_ACTIVE_HOLD_MS);
        assert_eq!(polling_interval(&readers, None, deadline - Duration::from_micros(1)), 4);
        assert_eq!(polling_interval(&readers, None, deadline), 16);

        // The other reader disconnects, and the first reader is sampled
        // again after a long gap. Neither event is a physical release.
        assert_eq!(polling_interval(&[], Some(at(2)), at(2_000)), 100);
        readers[0].observe(at(2_001), true);
        assert_eq!(polling_interval(&readers[..1], None, at(2_001)), 16);
        let mut replacement = Activity::default();
        replacement.observe(at(2_002), false);
        assert_eq!(polling_interval(&[replacement], None, at(2_002)), 16);

        readers[0].observe(at(2_003), false);
        assert_eq!(polling_interval(&readers[..1], None, at(2_003)), 16);
        readers[0].observe(at(2_003), true);
        assert_eq!(readers[0].last_input(), Some(at(2_003)));
        assert_eq!(polling_interval(&readers[..1], None, at(2_003)), 4);
    }

    // Mirror the reader's order: activity sees the calibrated sample before the
    // wake fence; only a changed published frame refreshes the separate clock.
    // Keep the frame comparison local, without touching the global subscriber.
    #[derive(Default)]
    struct IdleReplay {
        activity: Activity,
        fence: super::super::WakeLauncherFence,
        output: super::super::inspection::LauncherOutput,
        last_frame: Option<Instant>,
    }

    impl IdleReplay {
        fn update(
            &mut self,
            now: Instant,
            buttons: u16,
            drift: [f32; 2],
            flush: bool,
        ) -> (u16, u64) {
            use super::super::{PadCalibration, build_launcher_sample, has_active_launcher_input};

            let cal = PadCalibration {
                left_deadzone: 0.12,
                ..Default::default()
            };
            let sample = build_launcher_sample(
                17,
                buttons,
                false,
                drift[0],
                drift[1],
                0.0,
                0.0,
                0.0,
                0.0,
                Default::default(),
                &cal,
            );
            self.activity.observe(
                now,
                has_active_launcher_input(std::slice::from_ref(&sample)),
            );
            if flush {
                self.output.last = None;
            }
            let mut frame = self.fence.frame(vec![sample], flush);
            self.output.filter(&mut frame, false);
            let buttons = frame.pads[0].buttons;
            if self.output.last.as_ref() != Some(&frame) {
                self.output.last = Some(frame);
                self.last_frame = Some(now);
            }
            (
                buttons,
                polling_interval(std::slice::from_ref(&self.activity), self.last_frame, now),
            )
        }
    }

    #[test]
    fn m57m_calibrated_stick_drift_does_not_refresh_the_idle_clock() {
        use super::super::SDL_ACTIVE_HOLD_MS;

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut replay = IdleReplay::default();
        // The first connected neutral frame legitimately wakes the reader once.
        assert_eq!(replay.update(at(0), 0, [0.04, -0.03], false), (0, 4));
        let low = [0.04, -0.03];
        let high = [-0.08, 0.07];
        for (ms, drift) in [
            (SDL_ACTIVE_HOLD_MS - 1, low),
            (SDL_ACTIVE_HOLD_MS, high),
            (SDL_ACTIVE_HOLD_MS + 1, low),
            (2_000, high),
            (10_000, low),
        ] {
            assert_eq!(
                replay.update(at(ms), 0, drift, false),
                (0, if ms < SDL_ACTIVE_HOLD_MS { 4 } else { 16 })
            );
            let sample = replay.output.last.as_ref().unwrap().pads[0];
            assert_eq!((sample.lx, sample.ly), (0.0, 0.0));
            assert_eq!(replay.activity.last_input(), None);
            assert_eq!(replay.last_frame, Some(at(0)));
        }
        // A meaningful movement still starts a window; it is not a blanket mute.
        assert_eq!(replay.update(at(10_001), 0, [-0.18, 0.07], false), (0, 4));
        assert!(replay.output.last.as_ref().unwrap().pads[0].lx < 0.0);
        assert_eq!(replay.activity.last_input(), Some(at(10_001)));
    }

    #[test]
    fn m57m_first_back_after_wake_refreshes_cadence_but_static_holds_do_not() {
        use super::super::SDL_ACTIVE_HOLD_MS;

        const A: u16 = 0x1000;
        const BACK: u16 = 0x0020;
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut replay = IdleReplay::default();
        let drift = [0.04, -0.03];
        assert_eq!(replay.update(at(1), A, drift, false), (A, 4));
        let flush = 1 + SDL_ACTIVE_HOLD_MS;
        assert_eq!(replay.update(at(flush), A, drift, true), (0, 4));
        let idle = flush + SDL_ACTIVE_HOLD_MS;
        assert_eq!(replay.update(at(idle), A, drift, false), (0, 16));
        assert_eq!(replay.activity.last_input(), Some(at(1)));
        assert_eq!(replay.last_frame, Some(at(flush)));

        // A never lifted, so the pre-fence aggregate active bit cannot see
        // this edge. The independent frame clock must notice the fresh Back.
        let press = idle + 1;
        assert_eq!(replay.update(at(press), A | BACK, drift, false), (BACK, 4));
        assert_eq!(replay.activity.last_input(), Some(at(1)));
        assert_eq!(replay.last_frame, Some(at(press)));
        let deadline = press + SDL_ACTIVE_HOLD_MS;
        for ms in [press + 1, deadline - 1, deadline, deadline + 1, 10_000] {
            assert_eq!(
                replay.update(at(ms), A | BACK, drift, false),
                (BACK, if ms < deadline { 4 } else { 16 })
            );
            assert_eq!(replay.last_frame, Some(at(press)));
            assert_eq!(replay.activity.last_input(), Some(at(1)));
        }

        assert_eq!(replay.update(at(10_001), A, drift, false), (0, 4));
        assert_eq!(replay.update(at(10_002), A | BACK, drift, false), (BACK, 4));
        assert_eq!(replay.last_frame, Some(at(10_002)));
    }
}
