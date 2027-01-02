//! Visit-scoped read-only calibration samples. Only the Odin caller
//! subscribes to hardware. Tests supply observations through the same feed.
use crate::bigpicture::steam_ui::controller::{
    SelectedStickCalibration, controller_calibration_paint as cal_paint,
};
use client::pads::NativeEndpoint;

pub(super) const CAL_SAMPLE_MAX_AGE: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct CalDevice {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) backend: &'static str,
    pub(super) vendor: u16,
    pub(super) product: u16,
    pub(super) slot: Option<usize>,
    pub(super) transport: client::ConnectionKind,
    pub(super) key: String,
}

impl CalDevice {
    pub(super) fn from_pad(p: &client::DetectedController) -> Option<Self> {
        if !matches!(p.backend, "SDL3" | "XInput" | "evdev" | "js") || p.id.is_empty() {
            return None;
        }
        let key = client::pads::device_calibration_key(p.vendor_id, p.product_id, &p.name);
        if key.is_empty() {
            return None;
        }
        Some(Self {
            id: p.id.clone(),
            name: p.name.clone(),
            backend: p.backend,
            vendor: p.vendor_id,
            product: p.product_id,
            slot: p.slot,
            transport: p.connection,
            key,
        })
    }
}

#[derive(Clone)]
pub(super) struct CalPad {
    pub(super) device: CalDevice,
    sticks: [Option<(f32, f32)>; 2],
}

impl CalPad {
    /// Shared calibration-only projection of the same detected report.
    /// Ordinary game input and device identity remain untouched.
    pub(super) fn from_pad(p: &client::DetectedController) -> Option<Self> {
        let device = CalDevice::from_pad(p)?;
        // SDL can return a numeric zero for an unmapped axis. Require this
        // report's proof for each pair independently, including true center.
        let project = |axis: usize, x: f32, y: f32| {
            if p.backend == "SDL3" && p.live.pad_test.axes[axis..axis + 2] != [Some(true); 2] {
                return None;
            }
            // Client axes use Y-up; the painter uses screen coordinates (Y-down).
            (x.is_finite() && y.is_finite() && x.abs() <= 1.0 && y.abs() <= 1.0).then_some((x, -y))
        };
        let sticks = [
            project(0, p.live.raw_lx, p.live.raw_ly),
            project(2, p.live.raw_rx, p.live.raw_ry),
        ];
        Some(Self { device, sticks })
    }

    pub(super) fn stick(&self, side: cal_paint::StickCalibrationSide) -> Option<(f32, f32)> {
        self.sticks[(side == cal_paint::StickCalibrationSide::Right) as usize]
    }
}

/// One source-beat, four raw axes. A UI frame may renew permission to observe,
/// but only the passive client callback assigns a new observation number.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ReadOnlyStickSample {
    pub instance: u32,
    pub observation: u64,
    pub left: Option<(f32, f32)>,
    pub right: Option<(f32, f32)>,
    pub calibration: Option<SelectedStickCalibration>,
}

// The saved key identifies the model, not a native connection.
enum ObservedCalibrationKey {
    Unique(String),
    Shared,
}

pub(super) fn selected_stick_calibration(
    key: Option<&str>,
    read: impl FnOnce() -> client::ControllerSettings,
) -> SelectedStickCalibration {
    let Some(key) = key else { return SelectedStickCalibration::SharedModel };
    let settings = read();
    let cal = settings.calibration_for(key);
    let fractions = [cal.left_deadzone, cal.right_deadzone];
    if settings.device_calibrations.contains_key(key) {
        SelectedStickCalibration::SavedDeviceKey(fractions)
    } else {
        // A verified, unshared key inherits through the actual lookup. This
        // is distinct from falling back when the device is unverified.
        SelectedStickCalibration::InheritedGlobal(fractions)
    }
}

pub(super) trait ReadOnlyStickCalibrationSource {
    fn selected_calibration(key: Option<&str>) -> Option<SelectedStickCalibration>;
}

impl ReadOnlyStickCalibrationSource for NativeEndpoint {
    fn selected_calibration(key: Option<&str>) -> Option<SelectedStickCalibration> {
        Some(selected_stick_calibration(key, client::controller_settings))
    }
}

#[cfg(test)]
impl ReadOnlyStickCalibrationSource for u32 {
    fn selected_calibration(_: Option<&str>) -> Option<SelectedStickCalibration> {
        None // Synthetic callers opt in through read_with_calibration.
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReadOnlyStickTarget<E = NativeEndpoint> {
    id: String,
    generation: u32,
    proof: E,
}

impl ReadOnlyStickTarget {
    pub(super) fn from_native(proof: NativeEndpoint) -> Self {
        Self {
            id: proof.id().into(),
            generation: proof.generation(),
            proof,
        }
    }
}

#[cfg(test)]
impl ReadOnlyStickTarget<u32> {
    pub(super) fn synthetic(id: &str, generation: u32, proof: u32) -> Self {
        Self {
            id: id.into(),
            generation,
            proof,
        }
    }
}

pub(super) struct ReadOnlyStickFeed<E = NativeEndpoint> {
    pub(super) permitted_at: std::time::Instant,
    pub(super) target: Option<ReadOnlyStickTarget<E>>,
    bound: Option<(String, u32)>,
    pub(super) retired: bool,
    next_observation: u64,
    sample: Option<(std::time::Instant, ReadOnlyStickSample)>,
    selected_pad: Option<client::DetectedController>,
    calibration_key: Option<ObservedCalibrationKey>,
}

impl<E: PartialEq> ReadOnlyStickFeed<E> {
    pub(super) fn new(now: std::time::Instant, target: Option<ReadOnlyStickTarget<E>>) -> Self {
        Self {
            permitted_at: now,
            target,
            bound: None,
            retired: false,
            next_observation: 0,
            sample: None,
            selected_pad: None,
            calibration_key: None,
        }
    }

    pub(super) fn fresh(now: std::time::Instant, then: std::time::Instant) -> bool {
        now.checked_duration_since(then)
            .is_some_and(|age| age <= CAL_SAMPLE_MAX_AGE)
    }

    fn clear_report(&mut self) {
        self.sample = None;
        self.selected_pad = None;
        self.calibration_key = None;
    }

    pub(super) fn revoke(&mut self) {
        self.clear_report();
        self.retired = true;
    }

    pub(super) fn ingest(
        &mut self,
        snapshot: &client::DetectionSnapshot,
        now: std::time::Instant,
        generation: impl FnOnce(&str) -> Option<u32>,
        proof: impl FnOnce(&client::DetectedController) -> Option<E>,
    ) {
        self.clear_report();
        if self.retired || !Self::fresh(now, self.permitted_at) {
            return;
        }
        let pad = if let Some(target) = &self.target {
            // Count rows by captured ID before resolving proof. A duplicate with
            // mismatched metadata cannot make an otherwise ambiguous ID valid.
            let mut selected = snapshot
                .controllers
                .iter()
                .filter(|pad| pad.id == target.id);
            let (Some(pad), None) = (selected.next(), selected.next()) else {
                self.revoke();
                return;
            };
            match proof(pad) {
                Some(actual) if actual == target.proof => pad,
                Some(_) => {
                    self.revoke();
                    return;
                }
                // The producer can be stale or briefly busy. Never use an old
                // reading, and only the same proof can authorize a new one.
                None => return,
            }
        } else {
            let [pad] = snapshot.controllers.as_slice() else {
                if self.bound.is_some() {
                    self.revoke();
                }
                return;
            };
            pad
        };
        let Some(cal_pad) = CalPad::from_pad(pad) else {
            if self.bound.is_some() {
                self.revoke();
            }
            return;
        };
        let device = &cal_pad.device;
        let Some(instance) = generation(&device.id).filter(|&g| g != 0) else {
            return;
        };
        if self
            .target
            .as_ref()
            .is_some_and(|target| instance != target.generation)
            || self
                .bound
                .as_ref()
                .is_some_and(|(id, g)| id != &device.id || *g != instance)
        {
            self.revoke();
            return;
        }
        self.bound.get_or_insert((device.id.clone(), instance));
        if self.target.is_some() {
            self.selected_pad = Some(pad.clone());
            // Take the membership from the same passive observation as the axes.
            let shared = snapshot.controllers.iter().any(|other| {
                !std::ptr::eq(other, pad)
                    && client::pads::device_calibration_key(
                        other.vendor_id, other.product_id, &other.name,
                    ) == device.key
            });
            self.calibration_key = Some(if shared {
                ObservedCalibrationKey::Shared
            } else {
                ObservedCalibrationKey::Unique(device.key.clone())
            });
        }
        let left = cal_pad.stick(cal_paint::StickCalibrationSide::Left);
        let right = cal_pad.stick(cal_paint::StickCalibrationSide::Right);
        if left.is_none() && right.is_none() {
            return;
        }
        let Some(observation) = self.next_observation.checked_add(1) else {
            self.revoke();
            return;
        };
        self.next_observation = observation;
        self.sample = Some((
            now,
            ReadOnlyStickSample {
                instance,
                observation,
                left,
                right,
                calibration: None,
            },
        ));
    }

    pub(super) fn read(
        &mut self,
        now: std::time::Instant,
        generation: impl FnOnce(&str) -> Option<u32>,
        proof: impl FnOnce(&client::DetectedController) -> Option<E>,
    ) -> Option<ReadOnlyStickSample>
    where
        E: ReadOnlyStickCalibrationSource,
    {
        self.read_with_calibration(now, generation, proof, E::selected_calibration)
    }

    pub(super) fn read_with_calibration(
        &mut self,
        now: std::time::Instant,
        generation: impl FnOnce(&str) -> Option<u32>,
        proof: impl FnOnce(&client::DetectedController) -> Option<E>,
        lookup: impl FnOnce(Option<&str>) -> Option<SelectedStickCalibration>,
    ) -> Option<ReadOnlyStickSample> {
        if self.retired || !Self::fresh(now, self.permitted_at) {
            return None;
        }
        let (at, sample) = self.sample?;
        let (id, expected) = self.bound.as_ref()?;
        if !Self::fresh(now, at) {
            return None;
        }
        // The native rosters can change on a redraw before the next input
        // callback. Restoring permission is not a new source observation.
        let same_source = match generation(id).filter(|&g| g != 0) {
            None => None,
            Some(current) if current != *expected => Some(false),
            Some(_) => match &self.target {
                None => Some(true),
                Some(target) => self
                    .selected_pad
                    .as_ref()
                    .and_then(proof)
                    .map(|current| current == target.proof),
            },
        };
        match same_source {
            Some(true) => {
                let calibration = self.calibration_key.as_ref().and_then(|key| {
                    lookup(match key {
                        ObservedCalibrationKey::Unique(key) => Some(key.as_str()),
                        ObservedCalibrationKey::Shared => None,
                    })
                });
                Some(ReadOnlyStickSample { calibration, ..sample })
            }
            Some(false) => {
                self.revoke(); // A confirmed replacement cannot inherit the visit.
                None
            }
            None => {
                self.clear_report(); // Temporary loss: accept a new matching beat.
                None
            }
        }
    }
}

#[cfg(test)]
mod m42m_feed_tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn report(id: &str, axes: [f32; 4]) -> client::DetectionSnapshot {
        let [raw_lx, raw_ly, raw_rx, raw_ry] = axes;
        client::DetectionSnapshot {
            backend: "SDL3",
            controllers: vec![client::DetectedController {
                id: id.into(),
                name: "Synthetic pad".into(),
                family: client::ControllerFamily::Generic,
                vendor_id: 1,
                product_id: 2,
                connection: client::ConnectionKind::Wired,
                slot: Some(0),
                battery_percent: None,
                backend: "SDL3",
                has_rumble: false,
                has_gyro: false,
                live: client::LiveInput {
                    raw_lx,
                    raw_ly,
                    raw_rx,
                    raw_ry,
                    pad_test: client::pads::PadTestObservation {
                        axes: [Some(true); 6],
                        ..Default::default()
                    },
                    ..Default::default()
                },
            }],
            note: None,
        }
    }

    #[test]
    fn m42m_read_gap_requires_a_new_axis_beat() {
        let now = Instant::now();
        let next = now + Duration::from_millis(1);
        let old = report("same-slot", [0.75, -0.25, -1.0, 0.5]);
        let live = |_: &str| Some(7);
        let endpoint = |_: &client::DetectedController| Some(21u32);
        // A transient loss of either gate is not a disconnect. Stay on this visit,
        // but restoring the gate alone is not a new measurement.
        for lose_proof in [false, true] {
            let mut feed = ReadOnlyStickFeed::new(
                now,
                Some(ReadOnlyStickTarget::synthetic("same-slot", 7, 21)),
            );
            feed.ingest(&old, now, live, endpoint);
            let first = feed.read(now, live, endpoint).unwrap();
            assert_eq!(
                (first.left, first.right),
                (Some((0.75, 0.25)), Some((-1.0, -0.5)))
            );
            assert_eq!(feed.read(next, live, endpoint), Some(first)); // ordinary redraw
            if lose_proof {
                assert_eq!(feed.read(next, live, |_| None), None);
            } else {
                assert_eq!(feed.read(next, |_| None, endpoint), None);
            }
            assert_eq!(feed.read(next, live, endpoint), None, "no new source beat");
            assert!(!feed.retired);

            // Unusable input cannot fill the gap. An invalid axis pair does not
            // poison the other stick, and an actual centered release is data.
            feed.ingest(&report("same-slot", [f32::NAN; 4]), next, live, endpoint);
            assert_eq!(feed.read(next, live, endpoint), None);
            feed.ingest(
                &report("same-slot", [0.0, 0.0, f32::INFINITY, 0.25]),
                next,
                live,
                endpoint,
            );
            let release = feed.read(next, live, endpoint).unwrap();
            assert_eq!(
                (release.observation, release.left, release.right),
                (2, Some((0.0, 0.0)), None)
            );
            feed.ingest(
                &report("same-slot", [-0.25, 0.5, 0.125, -0.5]),
                next,
                live,
                endpoint,
            );
            let moving = feed.read(next, live, endpoint).unwrap();
            assert_eq!(
                (moving.observation, moving.left, moving.right),
                (3, Some((-0.25, -0.5)), Some((0.125, 0.5)))
            );
        }
    }

    #[test]
    fn m42m_replacement_seen_on_redraw_retires_only_the_old_visit() {
        let now = Instant::now();
        let a = report("same-slot", [0.75, -0.5, 0.25, 0.0]);
        let b = report("same-slot", [-0.25, 0.0, 0.0, 0.0]);
        // Same slot, printed ID and model. The producer can publish the new
        // identity before delivering its axes to the passive subscriber.
        for (targeted, replacement_gen, replacement_proof) in
            [(false, 8, 21), (true, 8, 21), (true, 7, 22)]
        {
            let target = |g, p| targeted.then(|| ReadOnlyStickTarget::synthetic("same-slot", g, p));
            let mut feed = ReadOnlyStickFeed::new(now, target(7, 21));
            feed.ingest(&a, now, |_| Some(7), |_| Some(21));
            assert!(feed.read(now, |_| Some(7), |_| Some(21)).is_some());
            assert_eq!(
                feed.read(now, |_| Some(replacement_gen), |_| Some(replacement_proof)),
                None
            );
            assert_eq!(
                feed.read(now, |_| Some(7), |_| Some(21)),
                None,
                "old cached axes must not return"
            );
            feed.ingest(&a, now, |_| Some(7), |_| Some(21)); // late beat from the old route
            assert!(feed.retired && feed.read(now, |_| Some(7), |_| Some(21)).is_none());

            let mut reopened =
                ReadOnlyStickFeed::new(now, target(replacement_gen, replacement_proof));
            assert_eq!(
                reopened.read(now, |_| Some(replacement_gen), |_| Some(replacement_proof)),
                None
            );
            reopened.ingest(
                &b,
                now,
                |_| Some(replacement_gen),
                |_| Some(replacement_proof),
            );
            let first = reopened
                .read(now, |_| Some(replacement_gen), |_| Some(replacement_proof))
                .unwrap();
            assert_eq!(
                (first.instance, first.observation, first.left, first.right),
                (replacement_gen, 1, Some((-0.25, 0.0)), Some((0.0, 0.0)))
            );
            let empty = client::DetectionSnapshot {
                backend: "SDL3",
                controllers: vec![],
                note: None,
            };
            reopened.ingest(
                &empty,
                now,
                |_| Some(replacement_gen),
                |_| Some(replacement_proof),
            );
            assert!(
                reopened.retired
                    && reopened
                        .read(now, |_| Some(replacement_gen), |_| Some(replacement_proof))
                        .is_none()
            );
        }
    }
    #[test]
    fn m46l_same_visit_requalifies_calibration_only_on_fresh_selected_axes() {
        let now = Instant::now();
        let live = |id: &str| { assert_eq!(id, "id-A"); Some(7) };
        let proof = |pad: &client::DetectedController| { assert_eq!(pad.id, "id-A"); Some(21u32) };
        let key = client::pads::device_calibration_key(1, 2, "Synthetic pad");
        let lookup = |k: Option<&str>| {
            assert_eq!(k, Some(key.as_str()));
            Some(SelectedStickCalibration::SavedDeviceKey([0.30, 0.05]))
        };
        let mut feed = ReadOnlyStickFeed::new(now, Some(ReadOnlyStickTarget::synthetic("id-A", 7, 21)));
        let a = report("id-A", [0.75, -0.25, -0.25, 0.5]);
        let noisy_same_model = report("id-B", [1.0, 1.0, -1.0, -1.0]);
        feed.ingest(&a, now, live, proof);
        let first = feed.read_with_calibration(now, live, proof, lookup).unwrap();
        assert_eq!((first.observation, first.left, first.right),
            (1, Some((0.75, 0.25)), Some((-0.25, -0.5))));
        assert_eq!(first.calibration, Some(SelectedStickCalibration::SavedDeviceKey([0.30, 0.05])));

        let shared_at = now + Duration::from_millis(10);
        let mut shared = noisy_same_model.clone();
        shared.controllers.extend(a.controllers.clone()); // B first, same HID model, not selected.
        feed.ingest(&shared, shared_at, live, proof);
        let shared_sample = feed.read_with_calibration(shared_at, live, proof, |k| {
            assert!(k.is_none());
            Some(selected_stick_calibration(k, || panic!("ambiguous model must not read a saved setting")))
        }).unwrap();
        assert_eq!((shared_sample.observation, shared_sample.left, shared_sample.right),
            (2, first.left, first.right));
        assert_eq!(shared_sample.calibration, Some(SelectedStickCalibration::SharedModel));

        // The UI visit remains open through the quiet source. Repaint renews
        // permission, not observation and not the previous model comparison.
        let gap = shared_at + CAL_SAMPLE_MAX_AGE + Duration::from_millis(1);
        feed.permitted_at = gap;
        assert!(feed.read_with_calibration(gap, live, proof, |_| panic!("expired source")).is_none());
        assert!(!feed.retired);
        let restored = gap + Duration::from_millis(1);
        assert!(feed.read_with_calibration(restored, live, proof, |_| panic!("no new beat")).is_none());
        let mut reversed = report("id-A", [-0.5, 0.125, 0.875, -0.75]);
        reversed.controllers[0].live.pad_test.axes[2] = None;
        feed.ingest(&reversed, restored, live, proof); // B gone; only fresh left data.
        let left_only = feed.read_with_calibration(restored, live, proof, lookup).unwrap();
        assert_eq!((left_only.observation, left_only.left, left_only.right),
            (3, Some((-0.5, -0.125)), None));
        assert_eq!(left_only.calibration, first.calibration);
        // The old right point was not resurrected by the requalified model.
        reversed.controllers[0].live.pad_test.axes[0] = None;
        reversed.controllers[0].live.pad_test.axes[2] = Some(true);
        let right_at = restored + Duration::from_millis(1);
        feed.ingest(&reversed, right_at, live, proof);
        let right_only = feed.read_with_calibration(right_at, live, proof, lookup).unwrap();
        assert_eq!((right_only.observation, right_only.left, right_only.right),
            (4, None, Some((0.875, 0.75))));
        assert_eq!(right_only.calibration, first.calibration);
        assert!(feed.read_with_calibration(right_at, |_| Some(8), proof, |_| panic!("replacement")).is_none());
        assert!(feed.retired);
    }

    #[test]
    fn w53_m48v_same_slot_collision_retires_an_expired_selected_visit() {
        let now = Instant::now();
        let old = report("same-slot", [0.875, -0.5, 0.75, 0.25]);
        let mut replacement = report("same-slot", [0.0, 0.0, 0.75, -1.0]);
        replacement.controllers[0].product_id = 3;
        replacement.controllers[0].live.pad_test.axes[2] = Some(false);

        let old_generation = |id: &str| (id == "same-slot").then_some(7);
        let new_generation = |id: &str| (id == "same-slot").then_some(8);
        let endpoint = |pad: &client::DetectedController| match pad.product_id {
            2 => Some(21),
            3 => Some(22),
            _ => None,
        };
        let mut feed =
            ReadOnlyStickFeed::new(now, Some(ReadOnlyStickTarget::synthetic("same-slot", 7, 21)));
        feed.ingest(&old, now, old_generation, endpoint);
        let first = feed.read(now, old_generation, endpoint).unwrap();
        assert_eq!(
            (first.instance, first.observation, first.left, first.right),
            (7, 1, Some((0.875, 0.5)), Some((0.75, -0.25)))
        );

        let boundary = now + CAL_SAMPLE_MAX_AGE;
        feed.permitted_at = boundary;
        assert_eq!(feed.read(boundary, old_generation, endpoint), Some(first));
        let expired = boundary + Duration::from_millis(1);
        feed.permitted_at = expired;
        assert!(
            feed.read(expired, old_generation, endpoint).is_none(),
            "renewing the view must not renew the old axis pair"
        );

        // Hotplug overlap can publish two rows with the same captured ID.
        // A mismatched endpoint on the second row does not make the first
        // unambiguous, even though the prior proof is still readable.
        let mut overlap = old.clone();
        overlap.controllers.extend(replacement.controllers.clone());
        feed.ingest(&overlap, expired, old_generation, endpoint);
        assert!(feed.retired, "same-ID overlap must retire the selected visit");
        feed.ingest(&old, expired, old_generation, endpoint);
        assert!(feed.read(expired, old_generation, endpoint).is_none());

        let mut reopened = ReadOnlyStickFeed::new(
            expired,
            Some(ReadOnlyStickTarget::synthetic("same-slot", 8, 22)),
        );
        assert!(reopened.read(expired, new_generation, endpoint).is_none());
        reopened.ingest(&replacement, expired, new_generation, endpoint);
        let release = reopened.read(expired, new_generation, endpoint).unwrap();
        assert_eq!(
            (release.instance, release.observation, release.left, release.right),
            (8, 1, Some((0.0, 0.0)), None),
            "a real center on the new left stick is data, not missing; the absent right is not"
        );

        let next = expired + Duration::from_millis(1);
        replacement.controllers[0].live.raw_lx = f32::NAN;
        replacement.controllers[0].live.pad_test.axes[2] = Some(true);
        reopened.ingest(&replacement, next, new_generation, endpoint);
        let right_only = reopened.read(next, new_generation, endpoint).unwrap();
        assert_eq!(
            (right_only.observation, right_only.left, right_only.right),
            (2, None, Some((0.75, 1.0)))
        );
    }
    #[test]
    fn m54i_live_gauge_never_paints_stale_axes_as_centered_input() {
        use cal_paint::StickCalibrationSide::{Left, Right};
        use egui::{Color32, Context, LayerId, Pos2, RawInput, Rect, Shape, pos2, vec2};
        use std::f32::consts::FRAC_1_SQRT_2;

        // Inspect actual egui shapes, with reference geometry independent of
        // the painter's projection and palette constants.
        let view = Rect::from_min_size(pos2(30.0, 20.0), vec2(428.0, 309.0));
        let close = |a: f32, b: f32| assert!((a - b).abs() < 0.001, "{a} != {b}");
        let ctx = Context::default();
        let paint = |side, axes: Option<(f32, f32)>, deadzone, offset: Option<(f32, f32)>| {
            let gauge = cal_paint::StickDeadzoneGaugeLayout::compute(view, side, 1.0);
            let mut frame = ctx.run_ui(RawInput { screen_rect: Some(view), ..Default::default() }, |ui| {
                cal_paint::paint_stick_deadzone_gauge(
                    &ui.ctx().layer_painter(LayerId::background()).with_clip_rect(view),
                    &gauge, side, deadzone, axes.unwrap_or((f32::NAN, f32::NAN)),
                );
            });
            crate::test_textures::finish_frame(&ctx, &mut frame);
            let circles = |fill| frame.shapes.iter().filter_map(move |clipped| match &clipped.shape {
                Shape::Circle(c) if c.fill == fill => {
                    assert_eq!(clipped.clip_rect, view);
                    Some((c.center, c.radius))
                }
                _ => None,
            }).collect::<Vec<_>>();
            let center = view.min + vec2(if side == Left { 192.0 } else { 232.3 }, 111.7);
            let assert_point = |a: Pos2, b: Pos2| {
                close(a.x, b.x);
                close(a.y, b.y);
            };
            let outer = circles(Color32::from_rgb(0x3a, 0x40, 0x4c));
            assert_eq!(outer.len(), 1);
            assert_point(outer[0].0, center);
            close(outer[0].1, 91.5);
            let inner = circles(Color32::from_rgb(0x57, 0x78, 0x89));
            if deadzone == 0 {
                assert!(inner.is_empty());
            } else {
                assert_eq!(deadzone, 10_000);
                assert_eq!(inner.len(), 1);
                assert_point(inner[0].0, center);
                close(inner[0].1, 28.9);
            }
            let core = circles(Color32::from_rgb(0xe0, 0xe6, 0xea));
            let halo = circles(Color32::from_rgb(0xb6, 0xc4, 0xcc));
            if let Some((x, y)) = offset {
                assert_eq!((core.len(), halo.len()), (2, 1));
                let expected = center + vec2(86.5 * x, 86.5 * y);
                for (p, _) in core.iter().chain(&halo) {
                    assert_point(*p, expected);
                }
                close(core[0].1, 5.0);
                close(core[1].1, 2.1);
                close(halo[0].1, 3.5);
            } else {
                assert!(core.is_empty() && halo.is_empty(), "{side:?}: missing sample painted a marker");
            }
        };

        let now = Instant::now();
        let live = |id: &str| (id == "A").then_some(7);
        let endpoint = |pad: &client::DetectedController| (pad.id == "A").then_some(21u32);
        let mut feed = ReadOnlyStickFeed::new(now, Some(ReadOnlyStickTarget::synthetic("A", 7, 21)));
        feed.ingest(&report("A", [1.0, 0.0, -1.0, 1.0]), now, live, endpoint);
        let first = feed.read(now, live, endpoint).expect("selected device sample");
        paint(Left, first.left, 10_000, Some((1.0, 0.0)));
        paint(Right, first.right, 0, Some((-FRAC_1_SQRT_2, -FRAC_1_SQRT_2)));

        // Suspend sample permission, then restore it without a new beat.
        let resumed = now + CAL_SAMPLE_MAX_AGE + Duration::from_millis(1);
        assert!(feed.read(resumed, live, endpoint).is_none());
        feed.permitted_at = resumed;
        let expired = feed.read(resumed, live, endpoint);
        assert!(expired.is_none());
        paint(Left, expired.and_then(|s| s.left), 10_000, None);
        paint(Right, expired.and_then(|s| s.right), 0, None);

        // A genuine rest on one axis pair is data; a fault on the other
        // can't reuse the old dot or fabricate one at the center.
        feed.ingest(&report("A", [0.0, 0.0, f32::INFINITY, 0.0]), resumed, live, endpoint);
        let fresh = feed.read(resumed, live, endpoint).expect("fresh neutral sample");
        assert_eq!(fresh.observation, first.observation + 1);
        paint(Left, fresh.left, 10_000, Some((0.0, 0.0)));
        paint(Right, fresh.right, 0, None);

        let disconnected = resumed + Duration::from_millis(1);
        let replacement_report = report("B", [f32::NAN, 0.0, 0.0, -1.0]);
        feed.ingest(&replacement_report, disconnected, live, endpoint);
        assert!(feed.retired);
        let retired = feed.read(disconnected, live, endpoint);
        assert!(retired.is_none());
        paint(Left, retired.and_then(|s| s.left), 10_000, None);

        let next_live = |id: &str| (id == "B").then_some(8);
        let next_endpoint = |pad: &client::DetectedController| (pad.id == "B").then_some(22u32);
        let mut next = ReadOnlyStickFeed::new(
            disconnected, Some(ReadOnlyStickTarget::synthetic("B", 8, 22)),
        );
        let before_beat = next.read(disconnected, next_live, next_endpoint);
        assert!(before_beat.is_none());
        paint(Right, before_beat.and_then(|s| s.right), 10_000, None);
        next.ingest(&replacement_report, disconnected, next_live, next_endpoint);
        let observed = next.read(disconnected, next_live, next_endpoint).expect("new device beat");
        assert_eq!((observed.instance, observed.observation), (8, 1));
        paint(Left, observed.left, 0, None);
        paint(Right, observed.right, 10_000, Some((0.0, 1.0)));
    }

    #[test]
    fn m49v_reselected_pad_reads_its_actual_saved_or_inherited_deadzone_and_raw_edges() {
        let at = Instant::now();
        let key_a = client::pads::device_calibration_key(1, 2, "Synthetic pad");
        let key_b = client::pads::device_calibration_key(1, 3, "Synthetic pad");
        assert_ne!(key_a, key_b);
        let mut settings = client::ControllerSettings::default();
        settings.calibration.left_deadzone = 0.50;
        settings.calibration.right_deadzone = 0.0;
        settings.device_calibrations.insert(key_a.clone(), client::PadCalibration {
            left_deadzone: 0.15, right_deadzone: 0.25, ..Default::default()
        });
        let lo = 4915.0f32 / 32767.0;
        let hi = 4916.0f32 / 32767.0;
        let mut old = report("slot", [lo, -hi, -1.0, 1.0]);
        // Deliberately different from raw: paint is not calibrated game input.
        old.controllers[0].live.lx = 0.0;
        old.controllers[0].live.ly = 0.0;
        old.controllers[0].live.rx = -0.5;
        old.controllers[0].live.ry = 0.5;
        let a = |id: &str| (id == "slot").then_some(7);
        let b = |id: &str| (id == "slot").then_some(8);
        let proof = |pad: &client::DetectedController| match pad.product_id {
            2 => Some(21), 3 => Some(22), _ => None,
        };
        let lookup = |key: Option<&str>| Some(selected_stick_calibration(key, || settings.clone()));
        let mut feed = ReadOnlyStickFeed::new(at,
            Some(ReadOnlyStickTarget::synthetic("slot", 7, 21)));
        feed.ingest(&old, at, a, proof);
        let sample = feed.read_with_calibration(at, a, proof, lookup).unwrap();
        assert_eq!((sample.left, sample.right), (Some((lo, hi)), Some((-1.0, -1.0))));
        assert_eq!(sample.calibration, Some(SelectedStickCalibration::SavedDeviceKey([0.15, 0.25])));

        // Old model calibration and axes are inaccessible on the next
        // generation, even before its own source beat arrives.
        let next = at + Duration::from_millis(1);
        assert!(feed.read_with_calibration(next, b, proof, |_| panic!("old visit")).is_none());
        assert!(feed.retired);
        feed.ingest(&old, next, a, proof);
        assert!(feed.read_with_calibration(next, a, proof, |_| panic!("old beat")).is_none());

        let mut reopened = ReadOnlyStickFeed::new(next,
            Some(ReadOnlyStickTarget::synthetic("slot", 8, 22)));
        assert!(reopened.read_with_calibration(next, b, proof, |_| panic!("no fresh axes")).is_none());
        let mut replaced = report("slot", [-hi, lo, 1.0, -1.0]);
        replaced.controllers[0].product_id = 3;
        reopened.ingest(&replaced, next, b, proof);
        let actual = reopened.read_with_calibration(next, b, proof, lookup).unwrap();
        assert_eq!((actual.instance, actual.observation, actual.left, actual.right),
            (8, 1, Some((-hi, -lo)), Some((1.0, 1.0))));
        assert_eq!(actual.calibration, Some(SelectedStickCalibration::InheritedGlobal([0.50, 0.0])));
        // The same saved settings' actual clamping applies to the new key.
        settings.device_calibrations.insert(key_b, client::PadCalibration {
            left_deadzone: 0.75, right_deadzone: -0.25, ..Default::default()
        });
        let fresh = next + Duration::from_millis(1);
        replaced.controllers[0].live.pad_test.axes[2] = Some(false);
        reopened.ingest(&replaced, fresh, b, proof);
        let sample = reopened.read_with_calibration(fresh, b, proof,
            |key| Some(selected_stick_calibration(key, || settings.clone()))).unwrap();
        assert_eq!((sample.observation, sample.left, sample.right),
            (2, Some((-hi, -lo)), None));
        assert_eq!(sample.calibration, Some(SelectedStickCalibration::SavedDeviceKey([0.50, 0.0])));
    }

    #[test]
    fn m56d_cancelled_visit_rejects_late_rebound_and_new_device_requires_own_sample() {
        let at = Instant::now();
        let mut first = ReadOnlyStickFeed::new(at, Some(ReadOnlyStickTarget::synthetic("old",7,21)));
        let old = report("old", [0.75,-0.5,-0.25,0.375]);
        let gen_a = |id: &str| (id == "old").then_some(7);
        let proof_a = |pad: &client::DetectedController| (pad.id == "old").then_some(21u32);
        first.ingest(&old, at, gen_a, proof_a);
        assert_eq!(first.read(at,gen_a,proof_a).unwrap().left, Some((0.75,0.5)));
        let cancelled = at+Duration::from_millis(1);
        first.revoke();
        // A late neutral report from the cancelled visit is not a fresh center
        // for any later controller, even while the old proof still resolves.
        first.permitted_at = cancelled;
        first.ingest(&report("old",[0.0;4]),cancelled, gen_a, proof_a);
        assert!(first.read_with_calibration(cancelled,gen_a,proof_a, |_| panic!("cancelled visit must not look up calibration")).is_none());
        let mut next = ReadOnlyStickFeed::new(cancelled,Some(ReadOnlyStickTarget::synthetic("new",8,22)));
        let gen_b = |id: &str| (id == "new").then_some(8);
        let proof_b = |pad: &client::DetectedController| (pad.id == "new").then_some(22u32);
        assert!(next.read(cancelled,gen_b,proof_b).is_none());
        let mut same_model = report("new",[1.125,0.5,0.0,0.0]);
        // Another model-identical live controller is present. Its axes
        // cannot supply the invalid left pair; only the target right center is real.
        same_model.controllers.push(old.controllers[0].clone());
        next.ingest(&same_model,cancelled,gen_b,proof_b);
        let sample = next.read_with_calibration(cancelled,gen_b,proof_b, |key| {
            assert!(key.is_none());
            Some(SelectedStickCalibration::SharedModel)
        }).unwrap();
        assert_eq!((sample.instance,sample.observation,sample.left,sample.right),
            (8,1,None,Some((0.0,0.0))));
        assert_eq!(sample.calibration,Some(SelectedStickCalibration::SharedModel));
        let rebound = cancelled+Duration::from_millis(2);
        let fresh = report("new",[0.0625,-0.125,0.75,-0.25]);
        next.ingest(&fresh,rebound,gen_b,proof_b);
        let sample = next.read(rebound,gen_b,proof_b).unwrap();
        assert_eq!((sample.instance,sample.observation,sample.left,sample.right),
            (8,2,Some((0.0625,0.125)),Some((0.75,0.25))));
        assert!(first.retired && first.read(rebound,gen_a,proof_a).is_none());
    }
}
