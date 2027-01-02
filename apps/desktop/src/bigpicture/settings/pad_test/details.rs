//! Read-only projections for the existing, device-bound calibration tester.
use client::LiveInput;
use client::pads::{GyroReportStamp, GYRO_REPORT_MAX_AGE};
use std::time::{Duration, Instant};

pub(super) const MAX_SAMPLE_AGE: Duration = Duration::from_millis(500);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum Section {
    #[default]
    General,
    Left,
    Right,
    Sensors,
}

impl Section {
    const ALL: [Self; 4] = [Self::General, Self::Left, Self::Right, Self::Sensors];
    const INPUTS: [Self; 3] = [Self::General, Self::Left, Self::Right];

    pub(super) fn available(motion_capable: bool) -> &'static [Self] {
        if motion_capable { &Self::ALL } else { &Self::INPUTS }
    }

    fn shoulder(self, previous: Option<u16>, current: u16, motion_capable: bool) -> Self {
        let sections = Self::available(motion_capable);
        let Some(index) = sections.iter().position(|section| *section == self) else {
            return Self::General;
        };
        // Use only the selected reader's neutral -> standalone shoulder edge,
        // never launcher events from another pad or a Guide chord.
        let offset = match (previous, current) {
            (Some(0), 0x0100) => sections.len() - 1,
            (Some(0), 0x0200) => 1,
            _ => return self,
        };
        sections[(index + offset) % sections.len()]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Side {
    pub(super) raw: [Option<f32>; 2],
    pub(super) calibrated: [Option<f32>; 2],
    pub(super) trigger: [Option<f32>; 2],
}

impl Side {
    pub(super) fn complete(&self) -> bool {
        self.raw.iter().chain(&self.calibrated).chain(&self.trigger).all(Option::is_some)
    }

    pub(super) fn pair_from_live(live: &LiveInput) -> [Self; 2] {
        let [lx, ly, rx, ry, lt, rt] = live.pad_test.axes;
        [
            Self::from_axes([live.raw_lx, live.raw_ly], [live.lx, live.ly], [live.raw_lt, live.lt], [lx, ly, lt]),
            Self::from_axes([live.raw_rx, live.raw_ry], [live.rx, live.ry], [live.raw_rt, live.rt], [rx, ry, rt]),
        ]
    }

    fn from_axes(raw: [f32; 2], calibrated: [f32; 2], trigger: [f32; 2], exists: [Option<bool>; 3]) -> Self {
        let observed = |v, min, axis: usize| {
            numeric(v, min, 1.0, 100.0).filter(|_| exists[axis] == Some(true))
        };
        Self {
            raw: std::array::from_fn(|i| observed(raw[i], -1.0, i)),
            calibrated: std::array::from_fn(|i| observed(calibrated[i], -1.0, i)),
            trigger: trigger.map(|v| observed(v, 0.0, 2)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Sample {
    pub(super) left: Side,
    pub(super) right: Side,
    pub(super) raw_gyro: Option<[Option<f32>; 3]>,
    pub(super) gyro_rad_s: Option<[Option<f32>; 3]>,
    pub(super) accel: Option<[Option<f32>; 3]>,
}

impl Sample {
    fn hide_gyro(&mut self) {
        self.raw_gyro = None;
        self.gyro_rad_s = None;
    }

    fn from_live(live: &LiveInput, motion_capable: bool) -> Self {
        let motion_available = motion_capable && live.has_motion;
        let motion = |axes: [f32; 3]| axes.map(|v| numeric(v, -999.0, 999.0, 10.0));
        let [left, right] = Side::pair_from_live(live);
        Self {
            left,
            right,
            raw_gyro: motion_available.then(|| motion(live.raw_gyro)),
            gyro_rad_s: motion_available.then(|| motion(live.gyro)),
            // The existing provider can report gyro success while replacing an
            // unavailable accelerometer with [0; 3]. Don't present that as data.
            accel: (motion_available && live.accel.iter().all(|v| v.is_finite())
                && live.accel.iter().any(|v| *v != 0.0)).then(|| motion(live.accel)),
        }
    }
}

fn numeric(value: f32, min: f32, max: f32, scale: f32) -> Option<f32> {
    (min..=max).contains(&value).then(|| {
        let rounded = (value * scale).round() / scale;
        if rounded == 0.0 { 0.0 } else { rounded }
    })
}

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Tracking {
    pub(super) section: Section,
    motion_capable: bool,
    revision: u64,
    auxiliary_down: bool,
    sample: Option<Sample>,
    at: Option<Instant>,
    // The transport stamp belongs only to angular velocity, never the
    // ordinary controller publication or independently reported accel.
    gyro_report: Option<GyroReportStamp>,
}

impl Tracking {
    pub(super) fn motion_capable(&self) -> bool { self.motion_capable }

    pub(super) fn revision(&self) -> u64 { self.revision }

    pub(super) fn invalidate_selection(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    pub(super) fn select_at(&mut self, revision: u64, section: Section, now: Instant) -> bool {
        if self.revision != revision || self.sample(now).is_none() { return false; }
        self.select(section)
    }

    pub(super) fn select(&mut self, section: Section) -> bool {
        if section == self.section || !Section::available(self.motion_capable).contains(&section) {
            return false;
        }
        self.section = section;
        self.invalidate_selection();
        true
    }

    pub(super) fn ingest(&mut self, live: &LiveInput, previous_buttons: Option<u16>, now: Instant,
                         motion_capable: bool) {
        let continuous = self.sample(now).is_some() && self.motion_capable == motion_capable;
        // The root observer replaces Tracking on disconnect/rebind. In a
        // silent sampling gap the same Tracking can survive, so also retire
        // the old section and its shoulder/click state when freshness lapses.
        // A proved, calibrated trigger is another held control, despite not
        // occupying the digital raw_buttons mask. Use calibrated values so
        // raw deadzone noise cannot disable the normal shoulder navigation.
        let trigger_down = [(4, live.lt), (5, live.rt)].into_iter()
            .any(|(axis, value)| live.pad_test.axes[axis] == Some(true)
                && value.is_finite() && value > 0.0 && value <= 1.0);
        let auxiliary_down = live.misc || live.touchpad || live.pad_test.paired_click
            || live.paddles.iter().any(|&down| down) || trigger_down;
        let next = if !continuous {
            Section::General
        } else if !self.auxiliary_down && !auxiliary_down {
            self.section.shoulder(previous_buttons, live.raw_buttons, motion_capable)
        } else {
            self.section
        };
        self.auxiliary_down = auxiliary_down;
        if !continuous || next != self.section {
            self.invalidate_selection();
        }
        self.section = next;
        self.motion_capable = motion_capable;
        let mut sample = Sample::from_live(live, motion_capable);
        self.gyro_report = live.raw_gyro_report;
        // Invalid/future/expired stamped data cannot become visible later
        // merely by repainting. Preserve the legacy unstamped read-only getter.
        if self.gyro_report.is_some_and(|stamp| !stamp.is_fresh_at(now)) {
            sample.hide_gyro();
        }
        self.sample = Some(sample);
        self.at = Some(now);
    }

    pub(super) fn sample(&self, now: Instant) -> Option<(Sample, Duration)> {
        let age = now.checked_duration_since(self.at?)?;
        let mut remaining = MAX_SAMPLE_AGE.checked_sub(age)?;
        if remaining.is_zero() { return None; }
        let mut sample = self.sample?;
        if (sample.raw_gyro.is_some() || sample.gyro_rad_s.is_some())
            && let Some(stamp) = self.gyro_report
        {
            if stamp.is_fresh_at(now) {
                remaining = remaining.min(GYRO_REPORT_MAX_AGE - now.duration_since(stamp.received_at));
            } else {
                // Both displayed angular rates originate from this report;
                // losing it does not invalidate sticks or acceleration.
                sample.hide_gyro();
            }
        }
        Some((sample, remaining))
    }

    // Do not wake the frame for every unchanged publication. After a genuine
    // expiration the next accepted sample must wake even if values match.
    pub(super) fn compare_at(&mut self, next: &Self, now: Instant) -> bool {
        let previous_visible = self.sample(now).map(|(sample, _)| sample);
        let next_visible = next.sample(now).map(|(sample, _)| sample);
        let resumed = match (previous_visible, next_visible) {
            (None, Some(_)) => true,
            (Some(old), Some(new)) => {
                old.raw_gyro.is_some() != new.raw_gyro.is_some()
                    || old.gyro_rad_s.is_some() != new.gyro_rad_s.is_some()
            }
            _ => false,
        };
        // The host compares the aligned previous View with the new one.
        // Fresh identical rates need no extra frame, but expiry/reacquisition
        // must repaint even when the raw numerical values are unchanged.
        self.at = next.at;
        self.gyro_report = next.gyro_report;
        resumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn measured() -> client::pads::PadTestObservation {
        client::pads::PadTestObservation { axes: [Some(true); 6], ..Default::default() }
    }

    #[test]
    fn left_and_right_keep_raw_calibrated_and_trigger_values_separate() {
        let sample = Sample::from_live(&LiveInput {
            pad_test: measured(),
            raw_lx: -1.0, raw_ly: 0.08, lx: -1.0, ly: 0.0, raw_lt: 0.15, lt: 0.0,
            raw_rx: 0.75, raw_ry: 1.0, rx: 0.70, ry: 1.0, raw_rt: 1.0, rt: 0.93,
            ..Default::default()
        }, true);
        assert_eq!(sample.left.raw, [Some(-1.0), Some(0.08)]);
        assert_eq!(sample.left.calibrated, [Some(-1.0), Some(0.0)]);
        assert_eq!(sample.left.trigger, [Some(0.15), Some(0.0)]);
        assert_eq!(sample.right.raw, [Some(0.75), Some(1.0)]);
        assert_eq!(sample.right.calibrated, [Some(0.70), Some(1.0)]);
        assert_eq!(sample.right.trigger, [Some(1.0), Some(0.93)]);
    }

    #[test]
    fn invalid_fields_and_unattested_motion_are_not_zero() {
        let unavailable = Sample::from_live(&LiveInput {
            pad_test: measured(),
            raw_lx: f32::NAN, raw_ly: -2.0, raw_rt: f32::INFINITY,
            raw_gyro: [1.0, 2.0, 3.0], accel: [0.0, 9.8, 0.0], ..Default::default()
        }, true);
        assert_eq!(unavailable.left.raw, [None, None]);
        assert_eq!(unavailable.right.trigger[0], None);
        assert_eq!(unavailable.raw_gyro, None);
        assert_eq!(unavailable.accel, None);

        let gyro_only = LiveInput { has_motion: true, raw_gyro: [3.0, -1.5, 0.0], ..Default::default() };
        let sample = Sample::from_live(&gyro_only, true);
        assert_eq!(sample.raw_gyro, Some([Some(3.0), Some(-1.5), Some(0.0)]));
        assert_eq!(sample.accel, None);
        let sample = Sample::from_live(&LiveInput { accel: [0.0, 9.8, 0.0], ..gyro_only }, true);
        assert_eq!(sample.accel, Some([Some(0.0), Some(9.8), Some(0.0)]));
    }

    #[test]
    fn m29yr_paddle_or_aux_chord_with_shoulder_does_not_switch_read_only_section() {
        let now = Instant::now();
        for key in 0..6 {
            for shoulder in [0x0100, 0x0200] {
                let mut tracker = Tracking::default();
                let mut auxiliary = LiveInput::default();
                match key {
                    0..=3 => auxiliary.paddles[key] = true,
                    4 => auxiliary.misc = true,
                    _ => auxiliary.touchpad = true,
                }
                let neutral = LiveInput::default();
                tracker.ingest(&neutral, None, now, true);
                let mut chord = auxiliary.clone();
                chord.raw_buttons = shoulder;
                tracker.ingest(&chord, Some(0), now, true);
                assert_eq!(tracker.section, Section::General);
                tracker.ingest(&auxiliary, Some(shoulder), now, true);
                let standalone = LiveInput { raw_buttons: shoulder, ..Default::default() };
                // Releasing the modifier on the shoulder's edge is still
                // the tail of its previous chord, not a neutral transition.
                tracker.ingest(&standalone, Some(0), now, true);
                assert_eq!(tracker.section, Section::General);
                tracker.ingest(&neutral, Some(shoulder), now, true);
                tracker.ingest(&standalone, Some(0), now, true);
                assert_eq!(tracker.section, if shoulder == 0x0100 { Section::Sensors } else { Section::Left });
            }
        }
    }

    #[test]
    fn only_neutral_to_unmodified_selected_shoulders_switch_sections() {
        let mut state = Tracking::default();
        let now = Instant::now();
        for (previous, bits, expect) in [
            (None, 0x0200, Section::General),
            (Some(0x0200), 0x0200, Section::General),
            (Some(0), 0x0600, Section::General), // Guide chord
            (Some(0), 0x0300, Section::General), // two shoulders
            (Some(0), 0x0200, Section::Left),
            (Some(0), 0x0200, Section::Right),
            (Some(0), 0x0200, Section::Sensors),
            (Some(0), 0x0100, Section::Right),
        ] {
            state.ingest(&LiveInput { raw_buttons: bits, ..Default::default() }, previous, now, true);
            assert_eq!(state.section, expect);
        }
    }

    #[test]
    fn non_motion_device_cannot_select_or_cycle_to_sensors_even_with_inconsistent_payload() {
        let mut tracking = Tracking::default();
        let now = Instant::now();
        assert!(!tracking.select(Section::Sensors));
        let frame = LiveInput { raw_buttons: 0x0200, has_motion: true,
            raw_gyro: [1.0, 2.0, 3.0], gyro: [0.1, 0.2, 0.3], accel: [0.0, 9.8, 0.0],
            ..Default::default() };
        tracking.ingest(&LiveInput::default(), None, now, false);
        for expected in [Section::Left, Section::Right, Section::General] {
            tracking.ingest(&frame, Some(0), now, false);
            assert_eq!(tracking.section, expected);
            let (sample, _) = tracking.sample(now).unwrap();
            assert!(sample.raw_gyro.is_none() && sample.gyro_rad_s.is_none() && sample.accel.is_none());
            assert!(!tracking.select(Section::Sensors));
        }
        tracking.ingest(&frame, Some(0), now, true);
        assert!(tracking.select(Section::Sensors));
        let (sample, _) = tracking.sample(now).unwrap();
        assert_eq!(sample.raw_gyro, Some([Some(1.0), Some(2.0), Some(3.0)]));
        assert_eq!(sample.gyro_rad_s, Some([Some(0.1), Some(0.2), Some(0.3)]));
        tracking.ingest(&frame, Some(0), now, false);
        assert_eq!(tracking.section, Section::General);
        assert!(!tracking.motion_capable());
        assert!(!tracking.select(Section::Sensors));
    }

    #[test]
    fn partial_side_is_not_complete_and_missing_accel_has_no_zero_vector() {
        let neutral = Sample::from_live(&LiveInput { pad_test: measured(), ..Default::default() }, false);
        assert!(neutral.left.complete() && neutral.right.complete());
        let partial = Sample::from_live(&LiveInput { pad_test: measured(), raw_lt: f32::NAN, has_motion: true,
            gyro: [0.0, f32::NAN, 3.0], ..Default::default() }, true);
        assert!(!partial.left.complete() && partial.right.complete());
        assert_eq!(partial.gyro_rad_s, Some([Some(0.0), None, Some(3.0)]));
        assert!(partial.accel.is_none());
    }

    #[test]
    fn stale_click_revision_cannot_survive_section_round_trip_or_publication_gap() {
        let mut tracking = Tracking::default();
        let now = Instant::now();
        let empty = LiveInput::default();
        tracking.ingest(&empty, None, now, false);
        let initial = tracking.revision();
        assert!(tracking.select_at(initial, Section::Left, now));
        for section in [Section::Right, Section::General] {
            let previous = tracking.revision();
            assert!(tracking.select_at(previous, section, now));
        }
        assert_eq!(tracking.section, Section::General);
        assert!(!tracking.select_at(initial, Section::Left, now));
        let current = tracking.revision();
        let expired = now + MAX_SAMPLE_AGE;
        assert!(!tracking.select_at(current, Section::Left, expired));
        tracking.ingest(&empty, Some(0), expired, false);
        assert_ne!(tracking.revision(), current);
        assert!(!tracking.select_at(current, Section::Left, expired));
        let live = tracking.revision();
        assert!(tracking.select_at(live, Section::Left, expired));
        assert!(!tracking.select_at(tracking.revision(), Section::Sensors, expired));
    }

    #[test]
    fn w42_expired_input_snapshot_cannot_reapply_its_section_or_held_shoulder() {
        let now = Instant::now();
        let mut tracking = Tracking::default();
        let old = LiveInput { pad_test: measured(), raw_lx: 0.75, ..Default::default() };
        tracking.ingest(&old, None, now, true);
        assert!(tracking.select_at(tracking.revision(), Section::Sensors, now));
        let stale = tracking.revision();
        let reacquired = now + MAX_SAMPLE_AGE;
        assert!(tracking.sample(reacquired).is_none());
        let replacement = LiveInput { pad_test: measured(), raw_lx: -0.5, raw_buttons: 0x0200, ..Default::default() };
        tracking.ingest(&replacement, Some(0), reacquired, true);
        assert_eq!(tracking.section, Section::General);
        assert_eq!(tracking.sample(reacquired).unwrap().0.left.raw[0], Some(-0.5));
        assert!(!tracking.select_at(stale, Section::Sensors, reacquired));
        tracking.ingest(&replacement, Some(0x0200), reacquired + Duration::from_millis(20), true);
        assert_eq!(tracking.section, Section::General);
        tracking.ingest(&replacement, Some(0), reacquired + Duration::from_millis(40), true);
        assert_eq!(tracking.section, Section::Left);
    }

    fn stamped_motion(at: Instant, sequence: u64) -> LiveInput {
        LiveInput {
            pad_test: measured(),
            has_motion: true, raw_lx: 0.75, lx: 0.5, raw_buttons: 0,
            raw_gyro: [1.0, -2.0, 3.0], gyro: [0.1, -0.2, 0.3], accel: [0.0, 9.8, 0.0],
            raw_gyro_report: Some(GyroReportStamp {
                source: client::pads::GyroReportSource::SdlEvent,
                generation: 1, timestamp_ns: sequence, received_at: at,
            }),
            ..Default::default()
        }
    }

    #[test]
    fn w52_gyro_details_stamp_expires_at_150ms_despite_button_only_publications() {
        let t0 = Instant::now();
        let mut live = stamped_motion(t0, 1);
        let mut tracking = Tracking::default();
        tracking.ingest(&live, None, t0, true);
        assert_eq!(tracking.sample(t0).unwrap().1, GYRO_REPORT_MAX_AGE);
        assert!(tracking.select(Section::Sensors));
        for ms in [30, 60, 149, 150, 200, 400] {
            let now = t0 + Duration::from_millis(ms);
            let previous = live.raw_buttons;
            // Only the button publication is new, not the sensor report.
            live.raw_buttons ^= 0x1000;
            tracking.ingest(&live, Some(previous), now, true);
            let (sample, remaining) = tracking.sample(now).unwrap();
            assert_eq!(tracking.section, Section::Sensors);
            assert_eq!(sample.left.raw[0], Some(0.75));
            assert_eq!(sample.left.calibrated[0], Some(0.5));
            assert_eq!(sample.accel, Some([Some(0.0), Some(9.8), Some(0.0)]));
            if ms < 150 {
                assert_eq!(sample.raw_gyro, Some([Some(1.0), Some(-2.0), Some(3.0)]));
                assert_eq!(sample.gyro_rad_s, Some([Some(0.1), Some(-0.2), Some(0.3)]));
                assert_eq!(remaining, Duration::from_millis(150-ms));
                if ms == 149 {
                    let (expired, deadline) = tracking.sample(now + Duration::from_millis(1)).unwrap();
                    assert!(expired.raw_gyro.is_none() && expired.gyro_rad_s.is_none());
                    assert_eq!(expired.accel, sample.accel);
                    assert_eq!(expired.left, sample.left);
                    assert_eq!(deadline, MAX_SAMPLE_AGE - Duration::from_millis(1));
                }
            } else {
                assert!(sample.raw_gyro.is_none() && sample.gyro_rad_s.is_none(), "{ms}");
                assert_eq!(remaining, MAX_SAMPLE_AGE);
            }
        }
    }

    #[test]
    fn w52_gyro_details_same_value_new_report_wakes_only_after_expiration() {
        let t0 = Instant::now();
        let mut old = Tracking::default();
        old.ingest(&stamped_motion(t0, 1), None, t0, true);
        let t1 = t0 + Duration::from_millis(80);
        let mut next = old.clone();
        next.ingest(&stamped_motion(t1, 2), Some(0), t1, true);
        assert!(!old.compare_at(&next, t1), "fresh identical rate is not an extra repaint");
        assert_eq!(old, next);

        let expiry = t1 + GYRO_REPORT_MAX_AGE;
        let (expired, _) = next.sample(expiry).unwrap();
        assert!(expired.raw_gyro.is_none() && expired.gyro_rad_s.is_none());
        let mut reacquired = next.clone();
        reacquired.ingest(&stamped_motion(expiry, 3), Some(0), expiry, true);
        assert!(next.compare_at(&reacquired, expiry), "reacquired identical gyro must wake");
        assert_eq!(next, reacquired, "only the timed visibility transition required a wake");
        let (sample, next_deadline) = reacquired.sample(expiry).unwrap();
        assert!(sample.raw_gyro.is_some() && sample.gyro_rad_s.is_some());
        assert_eq!(next_deadline, GYRO_REPORT_MAX_AGE);
    }

    #[test]
    fn w52_gyro_details_future_or_invalid_stamp_is_hidden_without_losing_accel() {
        let now = Instant::now();
        let future = now + Duration::from_millis(10);
        for (received_at, generation, timestamp_ns) in [(future, 1, 1), (now, 0, 1), (now, 1, 0)] {
            let mut live = stamped_motion(received_at, timestamp_ns);
            live.raw_gyro_report.as_mut().unwrap().generation = generation;
            let mut tracking = Tracking::default();
            tracking.ingest(&live, None, now, true);
            for at in [now, future] {
                let (sample, remaining) = tracking.sample(at).unwrap();
                assert!(sample.raw_gyro.is_none() && sample.gyro_rad_s.is_none());
                assert_eq!(sample.accel, Some([Some(0.0), Some(9.8), Some(0.0)]));
                assert_eq!(sample.left.raw[0], Some(0.75));
                assert_eq!(remaining, MAX_SAMPLE_AGE - at.duration_since(now));
            }
        }
        // The existing unstamped getter fixture is not promoted to a
        // transport stamp: retain its original whole-snapshot lifetime.
        let mut legacy = stamped_motion(now, 1);
        legacy.raw_gyro_report = None;
        let mut tracking = Tracking::default();
        tracking.ingest(&legacy, None, now, true);
        let (sample, remaining) = tracking.sample(now + GYRO_REPORT_MAX_AGE).unwrap();
        assert!(sample.raw_gyro.is_some() && sample.gyro_rad_s.is_some());
        assert_eq!(remaining, MAX_SAMPLE_AGE - GYRO_REPORT_MAX_AGE);
        assert!(tracking.sample(now + MAX_SAMPLE_AGE).is_none());
    }

    #[test]
    fn expired_or_future_publication_is_hidden_and_renewal_wakes() {
        let mut state = Tracking::default();
        let now = Instant::now();
        let expire = now + MAX_SAMPLE_AGE;
        assert!(state.sample(now).is_none());
        state.ingest(&LiveInput::default(), None, now, false);
        assert!(state.sample(now.checked_sub(Duration::from_millis(1)).unwrap()).is_none());
        assert!(state.sample(expire - Duration::from_millis(1)).is_some());
        assert!(state.sample(expire).is_none());
        let mut renewed = state.clone();
        renewed.ingest(&LiveInput { raw_buttons: 0x0200, ..Default::default() }, Some(0), expire, false);
        assert_eq!(renewed.section, Section::General, "a stale neutral frame cannot arm a shoulder");
        assert!(state.compare_at(&renewed, expire));
        assert_ne!(state.revision(), renewed.revision());
        assert_eq!(state.sample(expire), renewed.sample(expire));
        let later = expire + Duration::from_millis(1);
        let mut continued = renewed.clone();
        continued.ingest(&LiveInput::default(), Some(0), later, false);
        assert!(!renewed.compare_at(&continued, later));
        assert_eq!(renewed, continued);
    }

    #[test]
    fn m54i_trigger_and_paired_click_chords_do_not_change_selected_section() {
        let now = Instant::now();
        for motion in [false, true] {
            for shoulder in [0x0100, 0x0200] {
                for modifier in 0..3 {
                    let neutral = LiveInput { pad_test: measured(), ..Default::default() };
                    let mut held = neutral.clone();
                    match modifier {
                        0 => { held.raw_lt = 0.81; held.lt = 0.70; }
                        1 => { held.raw_rt = 0.74; held.rt = 0.62; }
                        _ => held.pad_test.paired_click = true,
                    }
                    let standalone = LiveInput { raw_buttons: shoulder, ..neutral.clone() };
                    let chord = LiveInput { raw_buttons: shoulder, ..held.clone() };
                    let mut tracker = Tracking::default();
                    tracker.ingest(&neutral, None, now, motion);
                    let rev = tracker.revision();
                    tracker.ingest(&chord, Some(0), now + Duration::from_millis(1), motion);
                    assert_eq!(tracker.section, Section::General, "held trigger/paired click must not select another tab");
                    assert_eq!(tracker.revision(), rev);
                    if modifier < 2 {
                        let s = tracker.sample(now + Duration::from_millis(1)).unwrap().0;
                        let trigger = if modifier == 0 { s.left.trigger } else { s.right.trigger };
                        assert_eq!(trigger, if modifier == 0 { [Some(0.81), Some(0.70)] } else { [Some(0.74), Some(0.62)] });
                    }
                    tracker.ingest(&held, Some(shoulder), now + Duration::from_millis(2), motion);
                    tracker.ingest(&standalone, Some(0), now + Duration::from_millis(3), motion);
                    assert_eq!(tracker.section, Section::General, "release modifier on shoulder down is still the previous chord");
                    tracker.ingest(&neutral, Some(shoulder), now + Duration::from_millis(4), motion);
                    tracker.ingest(&standalone, Some(0), now + Duration::from_millis(5), motion);
                    let expected = if shoulder == 0x0200 { Section::Left }
                        else if motion { Section::Sensors } else { Section::Right };
                    assert_eq!(tracker.section, expected);
                    let old_revision = tracker.revision();
                    let resumed = now + MAX_SAMPLE_AGE + Duration::from_millis(10);
                    tracker.ingest(&chord, Some(0), resumed, motion);
                    assert_eq!(tracker.section, Section::General);
                    assert_ne!(tracker.revision(), old_revision);
                    assert!(!tracker.select_at(old_revision, expected, resumed));
                    tracker.ingest(&held, Some(shoulder), resumed + Duration::from_millis(1), motion);
                    tracker.ingest(&standalone, Some(0), resumed + Duration::from_millis(2), motion);
                    assert_eq!(tracker.section, Section::General, "held modifier after sample lapse still needs neutral");
                }
            }
        }
    }

    #[test]
    fn m54i_unproved_trigger_and_calibrated_deadzone_do_not_disable_shoulder() {
        let now = Instant::now();
        for (axis, raw, calibrated) in [(Some(true), 0.07, 0.0), (None, 0.9, 0.8),
            (Some(false), 0.9, 0.8), (Some(true), f32::NAN, f32::NAN)] {
            let neutral = LiveInput { pad_test: measured(), ..Default::default() };
            let mut shoulder = neutral.clone();
            shoulder.pad_test.axes[4] = axis; shoulder.raw_lt = raw; shoulder.lt = calibrated;
            shoulder.raw_buttons = 0x0200;
            let mut t = Tracking::default(); t.ingest(&neutral, None, now, false);
            t.ingest(&shoulder, Some(0), now, false);
            assert_eq!(t.section, Section::Left);
        }
    }
}
