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
    pub(super) const ALL: [Self; 4] = [Self::General, Self::Left, Self::Right, Self::Sensors];

    fn shoulder(self, previous: Option<u16>, current: u16) -> Self {
        // Use only the selected reader's neutral -> standalone shoulder edge,
        // never launcher events from another pad or a Guide chord.
        let offset = match (previous, current) {
            (Some(0), 0x0100) => Self::ALL.len() - 1,
            (Some(0), 0x0200) => 1,
            _ => return self,
        };
        Self::ALL[(self as usize + offset) % Self::ALL.len()]
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Side {
    pub(super) raw: [Option<f32>; 2],
    pub(super) calibrated: [Option<f32>; 2],
    pub(super) trigger: [Option<f32>; 2],
}

impl Side {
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
    pub(super) accel: Option<[Option<f32>; 3]>,
}

impl Sample {
    fn from_live(live: &LiveInput) -> Self {
        let motion = |axes: [f32; 3]| axes.map(|v| numeric(v, -999.0, 999.0, 10.0));
        Self {
            left: Side::from_axes([live.raw_lx, live.raw_ly], [live.lx, live.ly], [live.raw_lt, live.lt]),
            right: Side::from_axes([live.raw_rx, live.raw_ry], [live.rx, live.ry], [live.raw_rt, live.rt]),
            raw_gyro: live.has_motion.then(|| motion(live.raw_gyro)),
            // The existing provider can report gyro success while replacing an
            // unavailable accelerometer with [0; 3]. Don't present that as data.
            accel: (live.has_motion && live.accel.iter().all(|v| v.is_finite())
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
    sample: Option<Sample>,
    at: Option<Instant>,
}

impl Tracking {
    pub(super) fn ingest(&mut self, live: &LiveInput, previous_buttons: Option<u16>, now: Instant) {
        let previous_buttons = previous_buttons.filter(|_| self.sample(now).is_some());
        self.section = self.section.shoulder(previous_buttons, live.raw_buttons);
        self.sample = Some(Sample::from_live(live));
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
        });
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
        });
        assert_eq!(unavailable.left.raw, [None, None]);
        assert_eq!(unavailable.right.trigger[0], None);
        assert_eq!(unavailable.raw_gyro, None);
        assert_eq!(unavailable.accel, None);

        let gyro_only = LiveInput { has_motion: true, raw_gyro: [3.0, -1.5, 0.0], ..Default::default() };
        let sample = Sample::from_live(&gyro_only);
        assert_eq!(sample.raw_gyro, Some([Some(3.0), Some(-1.5), Some(0.0)]));
        assert_eq!(sample.accel, None);
        let sample = Sample::from_live(&LiveInput { accel: [0.0, 9.8, 0.0], ..gyro_only });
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
            state.ingest(&LiveInput { raw_buttons: bits, ..Default::default() }, previous, now);
            assert_eq!(state.section, expect);
        }
    }

    #[test]
    fn expired_or_future_publication_is_hidden_and_renewal_wakes() {
        let mut state = Tracking::default();
        let now = Instant::now();
        let expire = now + MAX_SAMPLE_AGE;
        assert!(state.sample(now).is_none());
        state.ingest(&LiveInput::default(), None, now);
        assert!(state.sample(now.checked_sub(Duration::from_millis(1)).unwrap()).is_none());
        assert!(state.sample(expire - Duration::from_millis(1)).is_some());
        assert!(state.sample(expire).is_none());
        let mut renewed = state.clone();
        renewed.ingest(&LiveInput { raw_buttons: 0x0200, ..Default::default() }, Some(0), expire);
        assert_eq!(renewed.section, Section::General, "a stale neutral frame cannot arm a shoulder");
        assert!(state.compare_at(&renewed, expire));
        assert_eq!(state, renewed);
        assert!(!state.compare_at(&renewed, expire));
    }
}
