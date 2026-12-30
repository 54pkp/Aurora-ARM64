//! Independent physical stick outer-ring command levels. No continuous-axis
//! routing, calibration mutation, or output authorization occurs here.
use super::NativeSource;

// Radial enter/exit on the calibrated physical pair (before output swapping,
// gain, gyro, or touch contributions). A retired gesture must really return
// toward center; an output that was zeroed by a menu is not a release.
const ENTER: f32 = 0.80;
const EXIT: f32 = 0.70;
const REARM: f32 = 0.20;

fn radius(pair: [i16; 2]) -> f32 {
    let axis = |v| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
    axis(pair[0]).hypot(axis(pair[1]))
}

#[derive(Default)]
pub(super) struct RingGate {
    armed: [bool; 2],
    down: [bool; 2],
    mapped: u32,
}

impl RingGate {
    pub(super) fn sample(
        &mut self,
        raw: [i16; 4],
        effective: [[i16; 2]; 2],
        mapped: u32,
        menu: u8,
        boundary: bool,
    ) -> (u32, u32) {
        let mut levels = 0;
        let mut blocked = 0;
        for (i, source) in NativeSource::RINGS.into_iter().enumerate() {
            let bit = source.bit();
            if boundary || (mapped ^ self.mapped) & bit != 0 || menu & (1 << i) != 0 {
                self.armed[i] = false;
                self.down[i] = false;
            }
            if mapped & bit == 0 {
                continue;
            }
            let physical = radius([raw[2 * i], raw[2 * i + 1]]);
            let distance = radius(effective[i]);
            if menu & (1 << i) != 0 || !self.armed[i] {
                // Do not treat suppression, tuning, or a newly acquired
                // deflection as a release. The neutral sample itself is inert.
                self.armed[i] = menu & (1 << i) == 0 && physical <= REARM && distance <= REARM;
                blocked |= bit;
                continue;
            }
            self.down[i] = if self.down[i] { distance >= EXIT } else { distance >= ENTER };
            if self.down[i] {
                levels |= bit;
            }
        }
        self.mapped = mapped;
        (levels, blocked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_stick_ring_eight_directions_and_radial_hysteresis() {
        let left = NativeSource::LeftStickRing.bit();
        for [x, y] in [[30000,0],[21213,21213],[0,30000],[-21213,21213],
            [-30000,0],[-21213,-21213],[0,-30000],[21213,-21213]] {
            let mut g = RingGate::default();
            assert_eq!(g.sample([0;4], [[0;2];2], left, 0, true), (0,left));
            assert_eq!(g.sample([x,y,0,0], [[x,y],[0,0]], left, 0, false), (left,0));
            assert_eq!(g.sample([24500,0,0,0], [[24500,0],[0,0]], left, 0, false), (left,0));
            assert_eq!(g.sample([22500,0,0,0], [[22500,0],[0,0]], left, 0, false), (0,0));
            for v in [0, 100, -100, 24500, 24800, 25000] {
                assert_eq!(g.sample([v,0,0,0], [[v,0],[0,0]], left, 0, false), (0,0));
            }
            assert_eq!(g.sample([30000,0,0,0], [[30000,0],[0,0]], left, 0, false), (left,0));
        }
    }

    #[test]
    fn w52_stick_ring_dual_menu_retirement_requires_real_neutral() {
        let [left,right] = NativeSource::RINGS.map(NativeSource::bit);
        let both = left | right;
        let held = [30000,0,0,-30000];
        let levels = [[30000,0],[0,-30000]];
        let mut g = RingGate::default();
        assert_eq!(g.sample(held, levels, both, 0, true), (0,both));
        assert_eq!(g.sample(held, [[0;2];2], both, 0, false), (0,both));
        assert_eq!(g.sample([0;4], [[0;2];2], both, 0, false), (0,both));
        assert_eq!(g.sample(held, levels, both, 0, false), (both,0));
        assert_eq!(g.sample(held, levels, both, 1, false), (right,left));
        assert_eq!(g.sample(held, levels, both, 0, false), (right,left));
        assert_eq!(g.sample([0,0,0,-30000], [[0,0],levels[1]], both, 0, false), (right,left));
        assert_eq!(g.sample(held, levels, both, 0, false), (both,0));
        assert_eq!(g.sample(held, levels, right, 0, false), (right,0));
        assert_eq!(g.sample(held, levels, both, 0, false), (right,left));
        assert_eq!(g.sample(held, levels, both, 0, true), (0,both));
        assert_eq!(g.sample(held, levels, 0, 0, false), (0,0));
        assert_eq!(g.sample(held, levels, both, 0, false), (0,both));
    }

    #[test]
    fn w52_ring_and_trigger_long_presses_share_sample_order_not_clocks() {
        use super::super::{
            ActionDeviceDuration, ActionDeviceInstant, NativeActivator, NativeCommand,
            NativeCommandBank, NativeCommandProgram, NativeSourceGate, NativeTarget,
            haptics::{DualStageTriggerConfig, TriggerResponseMode},
        };
        use NativeSource as S;
        use NativeTarget as T;
        use crate::vpad::VirtualPadState;

        let entries = std::collections::BTreeMap::from([(S::LtSoft, T::A), (S::RtFull, T::X)]);
        let hold = |target, hold_ms| NativeCommandProgram {
            commands: vec![NativeCommand {
                id: 1, target, activator: NativeActivator::LongPress { hold_ms },
                subcommands: vec![],
            }],
        };
        let programs = NativeCommandBank::from([
            (S::LeftStickRing, hold(T::Y, 200)),
            (S::LtFull, hold(T::B, 150)),
        ]);
        assert!(programs.values().all(NativeCommandProgram::valid));
        let route = |layer| Some(((1, 2, 3, 4), Some(layer), None, &entries, &programs));
        let configs = [
            DualStageTriggerConfig { mode: TriggerResponseMode::HipFireAggressive,
                ..Default::default() },
            DualStageTriggerConfig::default(),
        ];
        let mut gate = NativeSourceGate::default();
        let start = ActionDeviceInstant::now();
        let mut sample = |layer, ms, lx, effective_lx, lt, rt, menu| {
            let route = route(layer);
            let now = start + ActionDeviceDuration::from_millis(ms);
            let (triggers, trigger_blocked) = gate.sample_native_sources(
                route, 0, [lt, rt], configs, 0.1, [Default::default(); 2],
                [None; 2], [true; 2], now,
            );
            let (rings, ring_blocked) = gate.sample_stick_rings(
                route, [lx, 0, 0, 0], VirtualPadState { lx: effective_lx, ..Default::default() },
                menu, now,
            );
            gate.project_programs(route, triggers | rings, trigger_blocked | ring_blocked, now).buttons
        };
        let (a, b, x, y) = (T::A.mask(), T::B.mask(), T::X.mask(), T::Y.mask());
        let full = 32767;
        let outer = 30000;
        let hysteresis_band = 24500;

        assert_eq!(sample(7, 0, outer, outer, full, full, 0), 0); // held during warmup
        assert_eq!(sample(7, 10, 0, 0, 0, 0, 0), 0);
        assert_eq!(sample(7, 20, outer, outer, full, full, 0), x); // skipped LT soft
        assert_eq!(sample(7, 169, hysteresis_band, hysteresis_band, full, full, 0), x);
        assert_eq!(sample(7, 170, hysteresis_band, hysteresis_band, full, full, 0), b | x);
        assert_eq!(sample(7, 219, hysteresis_band, hysteresis_band, full, full, 0), b | x);
        assert_eq!(sample(7, 220, hysteresis_band, hysteresis_band, full, full, 0), b | x | y);
        assert_eq!(sample(7, 221, 22500, 22500, 0, full, 0), x); // both left releases
        assert_eq!(sample(7, 222, hysteresis_band, hysteresis_band, 13000, full, 0), a | x);
        assert_eq!(sample(7, 223, outer, outer, full, full, 0), a | x); // phased upgrade
        assert_eq!(sample(7, 373, outer, outer, full, full, 0), a | b | x);
        assert_eq!(sample(7, 423, outer, outer, full, full, 0), a | b | x | y);

        assert_eq!(sample(8, 424, outer, outer, full, full, 0), 0);
        assert_eq!(sample(8, 425, 10000, 0, 0, full, 0), 0); // apparent ring center
        assert_eq!(sample(8, 426, outer, outer, full, 0, 0), 0);
        assert_eq!(sample(8, 576, outer, outer, full, full, 0), b | x);
        assert_eq!(sample(8, 577, outer, 0, full, full, 1), b | x);
        assert_eq!(sample(8, 578, outer, outer, full, full, 0), b | x);
        assert_eq!(sample(8, 579, 0, 0, 0, 0, 0), 0);
        assert_eq!(sample(8, 580, outer, outer, full, 0, 0), 0);
        assert_eq!(sample(8, 730, outer, outer, full, 0, 0), b);
        assert_eq!(sample(8, 780, outer, outer, full, 0, 0), b | y);
        assert_eq!(sample(8, 781, 0, 0, 0, 0, 0), 0);
    }

    #[test]
    fn m28u_ring_chord_releases_independently_and_double_pair_retires_on_fast_switch() {
        use super::super::{
            ActionDeviceDuration, ActionDeviceInstant, NativeActivator, NativeCommand,
            NativeCommandBank, NativeCommandProgram, NativeSourceGate, NativeTarget,
            haptics::DualStageTriggerConfig,
        };
        use crate::vpad::VirtualPadState;
        use NativeSource as S;
        use NativeTarget as T;

        let entries = std::collections::BTreeMap::new();
        let chord = |target, activator| NativeCommandProgram {
            commands: vec![NativeCommand { id: 1, target, activator, subcommands: vec![T::A] }],
        };
        let programs = NativeCommandBank::from([
            (S::LeftStickRing, chord(T::Y, NativeActivator::DoublePress { window_ms: 200 })),
            (S::LtSoft, chord(T::X, NativeActivator::Press)),
        ]);
        assert!(programs.values().all(NativeCommandProgram::valid));
        let mut gate = NativeSourceGate::default();
        let start = ActionDeviceInstant::now();
        let foot = serde_json::json!({"set": "Foot", "index": 7});
        let wheel = serde_json::json!({"set": "Wheel", "index": 8});
        let mut sample = |layer, ms, lx, lt| {
            let scope = if layer == 7 { &foot } else { &wheel };
            let route = Some(((1, 2, 3, 4), Some(42), Some((scope, None)), &entries, &programs));
            let now = start + ActionDeviceDuration::from_millis(ms);
            let (triggers, trigger_blocked) = gate.sample_native_sources(
                route, 0, [lt, 0], [DualStageTriggerConfig::default(); 2], 0.1,
                [Default::default(); 2], [None; 2], [true; 2], now,
            );
            let (rings, ring_blocked) = gate.sample_stick_rings(
                route, [lx, 0, 0, 0], VirtualPadState { lx, ..Default::default() }, 0, now,
            );
            let projected = gate.project_programs(route, triggers | rings,
                trigger_blocked | ring_blocked, now);
            let mut output = VirtualPadState::default();
            projected.apply(&mut output);
            output.buttons
        };
        let (a, x, y) = (T::A.mask(), T::X.mask(), T::Y.mask());
        let outer = 30000;
        let soft = 13000;
        assert_eq!(sample(7, 0, 0, 0), 0);
        assert_eq!(sample(7, 10, outer, soft), a | x);
        assert_eq!(sample(7, 20, 0, soft), a | x);
        assert_eq!(sample(7, 30, outer, soft), a | x | y);
        // Both chords share A. Releasing one cannot clear the other's A.
        assert_eq!(sample(7, 40, 0, soft), a | x);
        assert_eq!(sample(7, 50, outer, soft), a | x); // nonoverlapping third tap
        assert_eq!(sample(7, 60, 0, soft), a | x);

        assert_eq!(sample(8, 61, outer, soft), 0); // held sources + pending pair
        assert_eq!(sample(7, 62, outer, soft), 0); // fast switch back
        assert_eq!(sample(7, 63, outer, soft), 0);
        assert_eq!(sample(7, 64, 0, 0), 0);
        assert_eq!(sample(7, 65, outer, soft), a | x); // genuinely new first tap
        assert_eq!(sample(7, 66, 0, soft), a | x);
        assert_eq!(sample(7, 67, outer, soft), a | x | y);
        assert_eq!(sample(7, 68, outer, 0), a | y);
        assert_eq!(sample(7, 69, 0, 0), 0);
    }
}
