//! Read-only projections for the existing, device-bound calibration tester.
use client::LiveInput;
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

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Side {
    pub(super) raw: [Option<f32>; 2],
    pub(super) calibrated: [Option<f32>; 2],
    pub(super) trigger: [Option<f32>; 2],
}

impl Side {
    pub(super) fn complete(&self) -> bool {
        self.raw.iter().chain(&self.calibrated).chain(&self.trigger).all(Option::is_some)
    }

    fn from_axes(raw: [f32; 2], calibrated: [f32; 2], trigger: [f32; 2]) -> Self {
        Self {
            raw: raw.map(|v| numeric(v, -1.0, 1.0, 100.0)),
            calibrated: calibrated.map(|v| numeric(v, -1.0, 1.0, 100.0)),
            trigger: trigger.map(|v| numeric(v, 0.0, 1.0, 100.0)),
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
    fn from_live(live: &LiveInput, motion_capable: bool) -> Self {
        let motion_available = motion_capable && live.has_motion;
        let motion = |axes: [f32; 3]| axes.map(|v| numeric(v, -999.0, 999.0, 10.0));
        Self {
            left: Side::from_axes([live.raw_lx, live.raw_ly], [live.lx, live.ly], [live.raw_lt, live.lt]),
            right: Side::from_axes([live.raw_rx, live.raw_ry], [live.rx, live.ry], [live.raw_rt, live.rt]),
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
    sample: Option<Sample>,
    at: Option<Instant>,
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
        let next = if continuous {
            self.section.shoulder(previous_buttons, live.raw_buttons, motion_capable)
        } else {
            Section::General
        };
        if !continuous || next != self.section {
            self.invalidate_selection();
        }
        self.section = next;
        self.motion_capable = motion_capable;
        self.sample = Some(Sample::from_live(live, motion_capable));
        self.at = Some(now);
    }

    pub(super) fn sample(&self, now: Instant) -> Option<(Sample, Duration)> {
        let age = now.checked_duration_since(self.at?)?;
        let remaining = MAX_SAMPLE_AGE.checked_sub(age)?;
        (!remaining.is_zero()).then_some((self.sample?, remaining))
    }

    // Do not wake the frame for every unchanged publication. After a genuine
    // expiration the next accepted sample must wake even if values match.
    pub(super) fn compare_at(&mut self, next: &Self, now: Instant) -> bool {
        let resumed = self.sample(now).is_none() && next.sample(now).is_some();
        self.at = next.at;
        resumed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn left_and_right_keep_raw_calibrated_and_trigger_values_separate() {
        let sample = Sample::from_live(&LiveInput {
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
        let neutral = Sample::from_live(&LiveInput::default(), false);
        assert!(neutral.left.complete() && neutral.right.complete());
        let partial = Sample::from_live(&LiveInput { raw_lt: f32::NAN, has_motion: true,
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
        let old = LiveInput { raw_lx: 0.75, ..Default::default() };
        tracking.ingest(&old, None, now, true);
        assert!(tracking.select_at(tracking.revision(), Section::Sensors, now));
        let stale = tracking.revision();
        let reacquired = now + MAX_SAMPLE_AGE;
        assert!(tracking.sample(reacquired).is_none());
        let replacement = LiveInput { raw_lx: -0.5, raw_buttons: 0x0200, ..Default::default() };
        tracking.ingest(&replacement, Some(0), reacquired, true);
        assert_eq!(tracking.section, Section::General);
        assert_eq!(tracking.sample(reacquired).unwrap().0.left.raw[0], Some(-0.5));
        assert!(!tracking.select_at(stale, Section::Sensors, reacquired));
        tracking.ingest(&replacement, Some(0x0200), reacquired + Duration::from_millis(20), true);
        assert_eq!(tracking.section, Section::General);
        tracking.ingest(&replacement, Some(0), reacquired + Duration::from_millis(40), true);
        assert_eq!(tracking.section, Section::Left);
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
}
