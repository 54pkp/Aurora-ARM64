//! Visit-scoped read-only calibration samples. Only the Odin caller
//! subscribes to hardware. Tests supply observations through the same feed.
use crate::bigpicture::steam_ui::controller::controller_calibration_paint as cal_paint;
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
    pub(super) axes: [f32; 4],
}

impl CalPad {
    /// Shared calibration-only projection of the same detected report.
    /// Ordinary game input and device identity remain untouched.
    pub(super) fn from_pad(p: &client::DetectedController) -> Option<Self> {
        let device = CalDevice::from_pad(p)?;
        let mut axes = [p.live.raw_lx, p.live.raw_ly, p.live.raw_rx, p.live.raw_ry];
        // SDL publishes mapping presence with the same locked, instance-
        // fenced GetAxis report. Absent or unproved axes may contain numeric
        // zero placeholders. Never turn either one into a calibration point;
        // the existing finite/range check also rejects invalid proved values.
        // Other backends retain their previous policy; right is independent.
        if device.backend == "SDL3" && (p.live.pad_test.axes[0] != Some(true) || p.live.pad_test.axes[1] != Some(true)) {
            axes[0] = f32::NAN;
            axes[1] = f32::NAN;
        }
        Some(Self { device, axes })
    }

    pub(super) fn stick(&self, side: cal_paint::StickCalibrationSide) -> Option<(f32, f32)> {
        let i = (side == cal_paint::StickCalibrationSide::Right) as usize * 2;
        let (x, y) = (self.axes[i], self.axes[i + 1]);
        // Client axes use Y-up; the painter uses screen coordinates (Y-down).
        (x.is_finite() && y.is_finite() && x.abs() <= 1.0 && y.abs() <= 1.0).then_some((x, -y))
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
        }
    }

    pub(super) fn fresh(now: std::time::Instant, then: std::time::Instant) -> bool {
        now.checked_duration_since(then)
            .is_some_and(|age| age <= CAL_SAMPLE_MAX_AGE)
    }

    pub(super) fn revoke(&mut self) {
        self.sample = None;
        self.selected_pad = None;
        self.retired = true;
    }

    pub(super) fn ingest(
        &mut self,
        snapshot: &client::DetectionSnapshot,
        now: std::time::Instant,
        generation: impl FnOnce(&str) -> Option<u32>,
        proof: impl FnOnce(&client::DetectedController) -> Option<E>,
    ) {
        self.sample = None;
        self.selected_pad = None;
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
            },
        ));
    }

    pub(super) fn read(
        &self,
        now: std::time::Instant,
        generation: impl FnOnce(&str) -> Option<u32>,
        proof: impl FnOnce(&client::DetectedController) -> Option<E>,
    ) -> Option<ReadOnlyStickSample> {
        if self.retired || !Self::fresh(now, self.permitted_at) {
            return None;
        }
        let (at, sample) = self.sample?;
        let (id, expected) = self.bound.as_ref()?;
        if !Self::fresh(now, at) || generation(id) != Some(*expected) {
            return None;
        }
        if let Some(target) = &self.target
            && proof(self.selected_pad.as_ref()?).as_ref() != Some(&target.proof)
        {
            return None;
        }
        Some(sample)
    }
}
