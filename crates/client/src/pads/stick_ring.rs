//! Independent physical stick outer-ring command levels. No continuous-axis
//! routing, calibration mutation, or output authorization occurs here.
use super::{NativeSource, haptics::StickCurveConfig};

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
    response: [StickCurveConfig; 2],
}

impl RingGate {
    pub(super) fn sample_with_response(
        &mut self,
        raw: [i16; 4],
        effective: [[i16; 2]; 2],
        mapped: u32,
        menu: u8,
        boundary: bool,
        response: [StickCurveConfig; 2],
    ) -> (u32, u32) {
        let mut levels = 0;
        let mut blocked = 0;
        for (i, source) in NativeSource::RINGS.into_iter().enumerate() {
            let bit = source.bit();
            if mapped & bit == 0 {
                self.armed[i] = false;
                self.down[i] = false;
                continue;
            }
            // Match apply_stick_curve's normalization, including clamped,
            // non-finite and signed-zero settings.
            let response = response[i].clamped();
            // A different response can cross either threshold while the
            // physical stick has not moved. Retire this side's command
            // clock, without attributing a release to the old gesture.
            if boundary
                || (mapped ^ self.mapped) & bit != 0
                || menu & (1 << i) != 0
                || self.response[i] != response
            {
                self.armed[i] = false;
                self.down[i] = false;
            }
            self.response[i] = response;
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

    impl RingGate {
        fn sample(
            &mut self,
            raw: [i16; 4],
            effective: [[i16; 2]; 2],
            mapped: u32,
            menu: u8,
            boundary: bool,
        ) -> (u32, u32) {
            self.sample_with_response(raw, effective, mapped, menu, boundary, [StickCurveConfig::default(); 2])
        }
    }

    #[test]
    fn m43h_same_route_stick_response_edit_retires_only_that_ring_and_its_pair() {
        use super::super::{
            ActionDeviceDuration, ActionDeviceInstant, NativeActivator, NativeCommand,
            NativeCommandBank, NativeCommandProgram, NativeSourceGate, NativeTarget,
        };
        use crate::vpad::VirtualPadState;

        let [left, right] = NativeSource::RINGS;
        let entries = std::collections::BTreeMap::from([(right, NativeTarget::X)]);
        let commands = NativeCommandBank::from([(left, NativeCommandProgram {
            commands: vec![
                NativeCommand { id: 1, target: NativeTarget::A,
                    activator: NativeActivator::Press, subcommands: vec![] },
                NativeCommand { id: 2, target: NativeTarget::B,
                    activator: NativeActivator::DoublePress { window_ms: 200 }, subcommands: vec![] },
            ],
        })]);
        let scope = serde_json::json!({"preset": 4});
        let route = Some(((1, 2, 3, 4), Some(7), Some((&scope, None)), &entries, &commands));
        let normal = StickCurveConfig::default();
        let edited = StickCurveConfig { inner_deadzone: 0.50, outer_deadzone: 1.0, ..normal };
        let mut gate = NativeSourceGate::default();
        let start = ActionDeviceInstant::now();
        let mut sample = |ms, raw: [i16; 4], left_response| {
            let response = [left_response, normal];
            let shaped = |side: usize| {
                let x = f32::from(raw[2 * side]) / 32767.0;
                let y = f32::from(raw[2 * side + 1]) / 32767.0;
                let (x, y) = super::super::haptics::apply_stick_curve(x, y, &response[side]);
                [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
            };
            let [lx, ly] = shaped(0);
            let [rx, ry] = shaped(1);
            let analog = VirtualPadState { lx, ly, rx, ry, ..Default::default() };
            let now = start + ActionDeviceDuration::from_millis(ms);
            let (levels, blocked) = gate.sample_stick_rings(route, raw, analog, 0, now, response);
            let mut out = analog;
            gate.project_programs(route, levels, blocked, now).apply(&mut out);
            assert_eq!([out.lx, out.ly, out.rx, out.ry], [lx, ly, rx, ry]);
            (out.buttons, blocked)
        };
        let (a, b, x) = (NativeTarget::A.mask(), NativeTarget::B.mask(), NativeTarget::X.mask());
        let both = left.bit() | right.bit();
        let held = [19000, 19000, 30000, 0];
        let reverse = [-19000, -19000, 30000, 0];
        let center = [0, 0, 30000, 0];
        assert_eq!(sample(0, [0; 4], normal), (0, both));
        assert_eq!(sample(10, held, normal), (a | x, 0));
        assert_eq!(sample(20, held, edited), (x, left.bit()));
        assert_eq!(sample(30, held, normal), (x, left.bit()));
        assert_eq!(sample(40, reverse, normal), (x, left.bit()));
        assert_eq!(sample(50, center, normal), (x, left.bit()));
        assert_eq!(sample(60, held, normal), (a | x, 0)); // no false first release
        assert_eq!(sample(70, center, normal), (x, 0)); // real first release
        assert_eq!(sample(80, center, edited), (x, left.bit())); // pending pair expires
        assert_eq!(sample(90, center, normal), (x, left.bit()));
        assert_eq!(sample(100, reverse, normal), (a | x, 0));
        assert_eq!(sample(110, center, normal), (x, 0));
        assert_eq!(sample(120, held, normal), (a | b | x, 0)); // real new pair works
        assert_eq!(sample(130, [0; 4], normal), (0, 0));
    }

    #[test]
    fn m43h_normalized_stick_response_does_not_retire_an_equivalent_edit() {
        use super::super::configured_stick_response;

        let base = StickCurveConfig::default();
        // A game override masks both the device and ergonomic inner deadzones.
        let normal = configured_stick_response(0.15, base, Some(0.35));
        let equivalent = configured_stick_response(0.40, StickCurveConfig {
            inner_deadzone: 0.40, anti_deadzone: -0.0, ..base
        }, Some(0.35));
        let left = NativeSource::LeftStickRing.bit();
        let mut gate = RingGate::default();
        assert_eq!(gate.sample_with_response([0; 4], [[0; 2]; 2], left, 0, true, [normal, base]), (0, left));
        let held = [30000, 0, 0, 0];
        let shaped = [[30000, 0], [0, 0]];
        assert_eq!(gate.sample_with_response(held, shaped, left, 0, false, [normal, base]), (left, 0));
        assert_eq!(gate.sample_with_response(held, shaped, left, 0, false, [equivalent, base]), (left, 0));
        let invalid = configured_stick_response(0.15, base, Some(f32::NAN));
        assert_eq!(gate.sample_with_response(held, shaped, left, 0, false, [invalid, base]), (0, left));
        let normalized = configured_stick_response(0.15, base, Some(base.inner_deadzone));
        assert_eq!(gate.sample_with_response([0; 4], [[0; 2]; 2], left, 0, false, [invalid, base]), (0, left));
        assert_eq!(gate.sample_with_response(held, shaped, left, 0, false, [normalized, base]), (left, 0));
    }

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
    fn m48x_stick_ring_threshold_jitter_and_fast_reverse_release() {
        use super::super::haptics::apply_stick_curve;

        let [left, right] = NativeSource::RINGS.map(NativeSource::bit);
        let both = left | right;
        let linear = StickCurveConfig {
            inner_deadzone: 0.0,
            outer_deadzone: 1.0,
            ..StickCurveConfig::default()
        };
        let mut gate = RingGate::default();
        // These integer samples bracket 0.80 and 0.70 by exactly one count.
        const ENTER_IN: i16 = 26_213;
        const ENTER_OUT: i16 = 26_214;
        const EXIT_IN: i16 = 22_936;
        const EXIT_OUT: i16 = 22_937;
        // Opposite signs and orthogonal axes are deliberate: both rings use radius.
        for (index, (lx, ry, expected)) in [
            (0, 0, (0, both)),
            (ENTER_IN, -ENTER_OUT, (right, 0)),
            (-ENTER_OUT, ENTER_IN, (both, 0)),
            (-ENTER_IN, EXIT_OUT, (both, 0)),
            (-EXIT_OUT, EXIT_IN, (left, 0)),
            (EXIT_IN, -ENTER_IN, (0, 0)),
            (-ENTER_IN, ENTER_IN, (0, 0)),
            (ENTER_OUT, -ENTER_OUT, (both, 0)),
            (0, 0, (0, 0)),
            (-ENTER_OUT, ENTER_OUT, (both, 0)),
            (0, 0, (0, 0)),
            (0, 0, (0, 0)),
        ]
        .into_iter()
        .enumerate()
        {
            let shape = |x: i16, y: i16| {
                let (x, y) = apply_stick_curve(
                    f32::from(x) / 32767.0,
                    f32::from(y) / 32767.0,
                    &linear,
                );
                [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
            };
            let raw = [lx, 0, 0, ry];
            let effective = [shape(lx, 0), shape(0, ry)];
            assert_eq!(effective, [[lx, 0], [0, ry]], "linear fixture frame {index}");
            assert_eq!(
                gate.sample_with_response(raw, effective, both, 0, index == 0, [linear; 2]),
                expected,
                "ring state at frame {index}"
            );
        }
    }

    #[test]
    fn m48x_stick_ring_rearm_requires_raw_and_shaped_neutral() {
        use super::super::haptics::apply_stick_curve;

        let [left, right] = NativeSource::RINGS.map(NativeSource::bit);
        let both = left | right;
        let wide_inner = StickCurveConfig {
            inner_deadzone: 0.50,
            outer_deadzone: 1.0,
            ..StickCurveConfig::default()
        };
        let raised_floor = StickCurveConfig {
            inner_deadzone: 0.0,
            outer_deadzone: 1.0,
            anti_deadzone: 0.30,
            ..StickCurveConfig::default()
        };
        let response = [wide_inner, raised_floor];
        let mut gate = RingGate::default();
        let mut sample = |lx: i16, ry: i16, menu, boundary| {
            let raw = [lx, 0, 0, ry];
            let effective = std::array::from_fn(|i| {
                let (x, y) = apply_stick_curve(
                    f32::from(raw[2 * i]) / 32767.0,
                    f32::from(raw[2 * i + 1]) / 32767.0,
                    &response[i],
                );
                [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
            });
            gate.sample_with_response(raw, effective, both, menu, boundary, response)
        };
        // The two sides are on opposite sides of the physical 0.20 rearm
        // threshold. Left is shaped to zero; right is raised above 0.20.
        assert_eq!(sample(6_554, -6_553, 0, true), (0, both));
        assert_eq!(sample(-32_767, 32_767, 0, false), (0, both));
        // Left really enters neutral. The right remains retired even though
        // the raw position is inside the threshold.
        assert_eq!(sample(-6_553, 6_553, 0, false), (0, both));
        assert_eq!(sample(32_767, -32_767, 0, false), (left, right));
        assert_eq!(sample(32_767, 0, 0, false), (left, right));
        assert_eq!(sample(0, -32_767, 0, false), (right, 0));
        // Menu suppresses only the right side; reversing while still outside
        // must not revive it when the menu closes.
        assert_eq!(sample(-32_767, -32_767, 2, false), (left, right));
        assert_eq!(sample(-32_767, 32_767, 0, false), (left, right));
        assert_eq!(sample(0, 0, 0, false), (0, right));
        assert_eq!(sample(0, 32_767, 0, false), (right, 0));
        assert_eq!(sample(0, 0, 0, false), (0, 0));
        assert_eq!(sample(0, 0, 0, false), (0, 0));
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
                menu, now, [StickCurveConfig::default(); 2],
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
                route, [lx, 0, 0, 0], VirtualPadState { lx, ..Default::default() }, 0, now, [StickCurveConfig::default(); 2],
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

    #[test]
    fn m49s_menu_close_requires_new_ring_gesture_without_reclocking_trigger_stages() {
        use super::super::{
            ActionDeviceDuration, ActionDeviceInstant, NativeActivator, NativeCommand,
            NativeCommandBank, NativeCommandProgram, NativeSourceGate, NativeTarget,
            haptics::{DualStageTriggerConfig, TriggerResponseMode, apply_stick_curve},
        };
        use crate::{
            input_config::{NativeMenuBinding, NativeMenuPage, NativeMenus},
            vpad::VirtualPadState,
        };
        use NativeSource as S;
        use NativeTarget as T;

        let entries = std::collections::BTreeMap::from([
            (S::RightStickRing, T::Up),
            (S::RtSoft, T::X),
            (S::RtFull, T::Y),
        ]);
        let commands = NativeCommandBank::from([(
            S::LeftStickRing,
            NativeCommandProgram {
                commands: vec![
                    NativeCommand {
                        id: 1,
                        target: T::A,
                        activator: NativeActivator::Press,
                        subcommands: vec![],
                    },
                    NativeCommand {
                        id: 2,
                        target: T::B,
                        activator: NativeActivator::DoublePress { window_ms: 200 },
                        subcommands: vec![],
                    },
                ],
            },
        )]);
        let menus = NativeMenus::from([(
            NativeMenuPage::Radial,
            NativeMenuBinding {
                source: Some(S::LeftStickClick),
                targets: vec![T::Lb, T::Rb, T::Start, T::Back],
            },
        )]);
        let lease = (1, 2, 3, 4);
        let route = Some((lease, Some(7), None, &entries, &commands));
        let menu_route = Some(((lease, 7), &menus));
        let linear = StickCurveConfig {
            inner_deadzone: 0.0,
            outer_deadzone: 1.0,
            ..Default::default()
        };
        let config = [DualStageTriggerConfig {
            mode: TriggerResponseMode::SimpleThreshold,
            soft_pull_threshold: 0.25,
            full_pull_threshold: 0.90,
            ..Default::default()
        }; 2];
        let mut gate = NativeSourceGate::default();
        let start = ActionDeviceInstant::now();
        let mut sample = |ms, lx: i16, rx: i16, rt, menu_down, expected_blocked, expected: u16| {
            let now = start + ActionDeviceDuration::from_millis(ms);
            let sticks = [lx, 0, rx, 0];
            let shape = |x: i16| {
                (apply_stick_curve(f32::from(x) / 32767.0, 0.0, &linear).0 * 32767.0).round()
                    as i16
            };
            let mut out = VirtualPadState {
                lx: shape(lx), rx: shape(rx), lt: 61, rt: 117, ..Default::default()
            };
            let buttons = if menu_down { 0x0040 } else { 0 };
            let pads = [Default::default(); 2];
            let (triggers, trigger_blocked) = gate.sample_native_sources(
                route, buttons, [0, rt], config, 0.1, pads, [None; 2], [true; 2], now,
            );
            let held = super::super::NativeMenuGate::physical_held(buttons, pads);
            let menu = gate.menu.project(menu_route, triggers, held, sticks, pads);
            assert_eq!(menu.sticks, u8::from(menu_down), "frame {ms}: actual menu ownership");
            let (rings, ring_blocked) = gate.sample_stick_rings(
                route, sticks, out, menu.sticks, now, [linear; 2],
            );
            let projection = gate.project_programs(
                route, triggers | rings, menu.reserved | trigger_blocked | ring_blocked, now,
            );
            menu.neutralize_sticks(&mut out);
            projection.apply(&mut out);
            menu.input.apply(&mut out);
            assert_eq!(out.buttons, expected, "frame {ms}: mapped targets");
            assert_eq!(ring_blocked, expected_blocked, "frame {ms}: retired rings");
            assert_eq!((out.lt, out.rt), (61, 117), "frame {ms}: analog trigger preserved");
            assert_eq!(out.rx, shape(rx), "frame {ms}: opposite stick is not consumed");
            assert_eq!(out.lx, if menu_down { 0 } else { shape(lx) });
        };
        let (a, b, x, y, up, rb) =
            (T::A.mask(), T::B.mask(), T::X.mask(), T::Y.mask(), T::Up.mask(), T::Rb.mask());
        let left = S::LeftStickRing.bit();
        let right = S::RightStickRing.bit();

        sample(0,      0,      0,      0, false, left | right, 0);
        sample(10, 26_214, 26_214, 29_491, false, 0, a | up | x | y);
        sample(20, 22_936, 22_937, 28_835, false, 0, up | x | y); // prime left pair
        sample(30, 26_214, 22_937, 28_835, true,  left, rb | up | x | y);
        sample(40,-26_214, 22_937, 28_834, true,  left, rb | up | x);
        sample(50,-26_214, 22_937, 29_490, false, left, up | x); // first after menu, still held
        sample(60,  6_554, 22_937, 29_491, false, left, up | x | y); // not physically neutral
        sample(70, 26_214, 22_937, 28_835, false, left, up | x | y);
        sample(80,  6_553, 22_937, 28_835, false, left, up | x | y); // inert neutral witness
        sample(90, 26_213, 22_937, 28_835, false, 0, up | x | y); // one count short
        sample(100,26_214, 22_937, 28_835, false, 0, a | up | x | y); // old pair cannot replay
        sample(110,22_936, 22_937, 28_835, false, 0, up | x | y);
        sample(120,26_214, 22_937, 28_835, false, 0, a | b | up | x | y); // genuinely new pair
        sample(130,    0,      0,      0, false, 0, 0);
    }
    #[test]
    fn m54s_diagonal_jitter_unbind_and_rebind_do_not_repeat_an_old_ring_pair() {
        use super::super::{
            ActionDeviceDuration, ActionDeviceInstant, NativeActivator, NativeCommand,
            NativeCommandBank, NativeCommandProgram, NativeSourceGate, NativeTarget,
            haptics::apply_stick_curve,
        };
        use crate::vpad::VirtualPadState;
        use std::collections::BTreeMap;

        let [left, right] = NativeSource::RINGS;
        let entries = BTreeMap::from([(right, NativeTarget::X)]);
        let unbound = NativeCommandBank::new();
        let commands = NativeCommandBank::from([(
            left,
            NativeCommandProgram {
                commands: vec![
                    NativeCommand { id: 1, target: NativeTarget::A,
                        activator: NativeActivator::Press, subcommands: vec![] },
                    NativeCommand { id: 2, target: NativeTarget::B,
                        activator: NativeActivator::DoublePress { window_ms: 200 },
                        subcommands: vec![] },
                ],
            },
        )]);
        let scope = serde_json::json!({"preset": 4});
        let route = |enabled| {
            let bank = if enabled { &commands } else { &unbound };
            Some(((1, 2, 3, 4), Some(7), Some((&scope, None)), &entries, bank))
        };
        let linear = StickCurveConfig { inner_deadzone: 0.0, outer_deadzone: 1.0, ..Default::default() };
        let (a, b, x) = (NativeTarget::A.mask(), NativeTarget::B.mask(), NativeTarget::X.mask());
        let both = left.bit() | right.bit();

        // The calibrated pair is before scoped continuous-axis inversion.
        // Compare both physical polarities as well as asymmetric MIN/MAX.
        for (sx, sy) in [(1_i16, 1_i16), (-1, 1), (1, -1), (-1, -1)] {
            let mut gate = NativeSourceGate::default();
            let start = ActionDeviceInstant::now();
            let mut rising_edges = vec![];
            let mut prior = 0;
            let mut sample = |ms, pair: [i16; 2], right_held, enabled, expected_blocked, expected| {
                let [px, py] = pair;
                let [rx, ry] = if right_held { [i16::MIN, i16::MAX] } else { [0, 0] };
                let quantized = |x: i16, y: i16| {
                    let axis = |v| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
                    let (x, y) = apply_stick_curve(axis(x), axis(y), &linear);
                    [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
                };
                let [lx, ly] = quantized(px, py);
                let [qx, qy] = quantized(rx, ry);
                let analog = VirtualPadState { lx, ly, rx: qx, ry: qy, ..Default::default() };
                let now = start + ActionDeviceDuration::from_millis(ms);
                let route = route(enabled);
                let (levels, blocked) = gate.sample_stick_rings(
                    route, [px, py, rx, ry], analog, 0, now, [linear; 2],
                );
                let mut out = analog;
                gate.project_programs(route, levels, blocked, now).apply(&mut out);
                assert_eq!(blocked, expected_blocked, "frame {ms}: re-arm witness");
                assert_eq!(out.buttons, expected, "frame {ms}: no stale or duplicate target");
                assert_eq!([out.lx, out.ly, out.rx, out.ry], [lx, ly, qx, qy]);
                if out.buttons & !prior != 0 {
                    rising_edges.push((ms, out.buttons & !prior));
                }
                prior = out.buttons;
            };
            let diagonal = |n| [sx * n, sy * n];
            sample(0, [0, 0], false, true, both, 0);
            sample(10, diagonal(18_535), true, true, 0, x); // one count below enter
            sample(20, diagonal(18_536), true, true, 0, a | x);
            sample(30, diagonal(18_535), true, true, 0, a | x); // enter jitter stays held
            sample(40, [i16::MIN, i16::MAX], true, true, 0, a | x);
            sample(50, diagonal(-16_219), true, true, 0, a | x); // reversed, above exit
            sample(60, diagonal(-16_218), true, true, 0, x); // real release primes old pair
            sample(70, diagonal(18_536), true, false, 0, x); // remove only left mapping
            sample(80, diagonal(-18_536), true, false, 0, x);
            sample(90, diagonal(18_536), true, true, left.bit(), x); // rebind while held
            sample(100, diagonal(4_634), true, true, left.bit(), x); // above physical neutral
            sample(110, diagonal(18_536), true, true, left.bit(), x);
            sample(120, diagonal(4_633), true, true, left.bit(), x); // inert neutral witness
            sample(130, [0, 0], true, true, 0, x);
            sample(140, diagonal(-18_535), true, true, 0, x);
            sample(150, diagonal(-18_536), true, true, 0, a | x); // no old double-press
            sample(160, diagonal(-16_219), true, true, 0, a | x);
            sample(170, diagonal(-16_218), true, true, 0, x);
            sample(180, diagonal(18_536), true, true, 0, a | b | x);
            sample(190, diagonal(18_535), true, true, 0, a | b | x);
            sample(200, [0, 0], false, true, 0, 0);
            assert_eq!(rising_edges, [(10, x), (20, a), (150, a), (180, a | b)]);
        }
    }


    #[test]
    fn m54s_scope_axis_inversion_and_disable_do_not_retrigger_the_physical_ring() {
        use super::super::{
            ActionDeviceDuration, ActionDeviceInstant, NativeCommandBank, NativeSourceGate,
            NativeStickMode, NativeTarget, PadCalibration, ScopedAxisTuning,
            apply_stick_ergonomics, axis_controls::StickGate, configured_stick_response,
            haptics::ControllerErgonomicsProfile,
        };
        use crate::vpad::VirtualPadState;
        use std::collections::BTreeMap;

        let [left, right] = NativeSource::RINGS;
        let entries = BTreeMap::from([(left, NativeTarget::A), (right, NativeTarget::X)]);
        let commands = NativeCommandBank::new();
        let generation = (1, 2, 3, 4);
        let route = Some((generation, Some(7), None, &entries, &commands));
        let mut normal = ScopedAxisTuning::default();
        // Keep the genuine two-axis path active even when left inversion is off.
        normal.right_stick.invert_x = true;
        let mut inverted = normal;
        inverted.left_stick.invert_x = true;
        let mut disabled = inverted;
        disabled.left_stick.mode = NativeStickMode::Disabled;
        let cal = PadCalibration::default();
        let ergonomics = ControllerErgonomicsProfile::default();
        let response = [
            configured_stick_response(cal.left_deadzone, ergonomics.left_stick, None),
            configured_stick_response(cal.right_deadzone, ergonomics.right_stick, None),
        ];
        let mut stick_gate = StickGate::default();
        let mut source_gate = NativeSourceGate::default();
        let start = ActionDeviceInstant::now();
        let (a, x) = (NativeTarget::A.mask(), NativeTarget::X.mask());
        let mut prior = 0;
        let mut edges = vec![];
        let mut sample = |ms, raw: [i16; 4], tuning, expected_left_out: Option<bool>, expected_buttons| {
            let shape = |index: usize, floor, curve| {
                let axis = |v| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
                let (x, y) = apply_stick_ergonomics(
                    axis(raw[index]), axis(raw[index + 1]), floor, curve, None,
                );
                [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
            };
            let [lx, ly] = shape(0, cal.left_deadzone, ergonomics.left_stick);
            let [rx, ry] = shape(2, cal.right_deadzone, ergonomics.right_stick);
            let original = VirtualPadState { lx, ly, rx, ry, ..Default::default() };
            let mut out = original;
            stick_gate.project(Some((generation, tuning)), raw, &cal, &ergonomics, None, 0, &original, &mut out);
            let now = start + ActionDeviceDuration::from_millis(ms);
            // Match the live caller: analog writes out, ring samples original.
            let (levels, blocked) = source_gate.sample_stick_rings(route, raw, original, 0, now, response);
            source_gate.project_programs(route, levels, blocked, now).apply(&mut out);
            assert_eq!(out.buttons, expected_buttons, "frame {ms}: physical ring buttons");
            let pair = match expected_left_out {
                None => [0, 0],
                Some(false) => [lx, ly],
                Some(true) => [-lx, ly],
            };
            assert_eq!([out.lx, out.ly], pair, "frame {ms}: analog left output");
            if out.buttons & !prior != 0 {
                edges.push((ms, out.buttons & !prior));
            }
            prior = out.buttons;
        };

        let held = [i16::MAX, i16::MIN, 25_000, -25_000];
        let other_held = [0, 0, held[2], held[3]];
        sample(0, [0; 4], normal, None, 0);
        sample(10, held, normal, Some(false), a | x);
        sample(20, held, inverted, None, a | x); // analog side requires center, digital never drops
        sample(30, held, inverted, None, a | x);
        sample(40, other_held, inverted, None, x);
        sample(50, held, inverted, Some(true), a | x);
        sample(60, held, disabled, None, a | x); // analog Disabled does not unbind the ring
        sample(70, other_held, disabled, None, x);
        sample(80, held, disabled, None, a | x);
        sample(90, held, inverted, None, a | x); // re-enable does not fabricate another press
        sample(100, other_held, inverted, None, x);
        sample(110, held, inverted, Some(true), a | x);
        sample(120, [0; 4], inverted, None, 0);
        assert_eq!(edges, [(10, a | x), (50, a), (80, a), (110, a)]);
    }
    #[test]
    fn m57f_unplug_and_reacquire_never_commit_a_held_or_old_ring_pair() {
        use super::super::{
            ActionDeviceDuration, ActionDeviceInstant, NativeActivator, NativeCommand,
            NativeCommandBank, NativeCommandProgram, NativeSourceGate, NativeTarget,
            haptics::apply_stick_curve,
        };
        use crate::vpad::VirtualPadState;
        use std::collections::BTreeMap;
        let [left, right] = NativeSource::RINGS;
        let both = left.bit() | right.bit();
        let entries = BTreeMap::from([(right, NativeTarget::X)]);
        let commands = NativeCommandBank::from([(left, NativeCommandProgram {
            commands: vec![
                NativeCommand { id: 1, target: NativeTarget::A,
                    activator: NativeActivator::Press, subcommands: vec![] },
                NativeCommand { id: 2, target: NativeTarget::B,
                    activator: NativeActivator::DoublePress { window_ms: 200 }, subcommands: vec![] },
            ],
        })]);
        let scope = serde_json::json!({"preset": 7});
        let linear = StickCurveConfig { inner_deadzone: 0.0, outer_deadzone: 1.0, ..Default::default() };
        let (a, b, x) = (NativeTarget::A.mask(), NativeTarget::B.mask(), NativeTarget::X.mask());
        for generation_after in [7_u32, 8] {
            let mut gate = NativeSourceGate::default();
            let start = ActionDeviceInstant::now();
            let mut edges = vec![];
            let mut prior = 0;
            let mut sample = |ms, device: Option<u32>, raw: [i16; 4], blocked_expected, expected| {
                let route = device.map(|epoch| ((1, 2, 3, 4), Some(epoch), Some((&scope, None)), &entries, &commands));
                let shape = |i| {
                    let (x, y) = apply_stick_curve(f32::from(raw[i]) / 32767.0, f32::from(raw[i+1]) / 32767.0, &linear);
                    [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
                };
                let [lx, ly] = shape(0);
                let [rx, ry] = shape(2);
                let analog = VirtualPadState { lx, ly, rx, ry, ..Default::default() };
                let now = start + ActionDeviceDuration::from_millis(ms);
                let (levels, blocked) = gate.sample_stick_rings(route, raw, analog, 0, now, [linear; 2]);
                let mut out = analog;
                gate.project_programs(route, levels, blocked, now).apply(&mut out);
                assert_eq!((blocked, out.buttons), (blocked_expected, expected), "frame {ms}, replacement {generation_after}");
                assert_eq!([out.lx, out.ly, out.rx, out.ry], [lx, ly, rx, ry]);
                let rising = out.buttons & !prior;
                if rising != 0 { edges.push((ms, rising)); }
                prior = out.buttons;
            };
            let old = Some(7);
            let new = Some(generation_after);
            let held = [26_214, 0, 0, -26_214];
            let reversed = [-26_214, 0, 0, 26_214];
            let right_held = [0, 0, 0, -26_214];
            sample(0, old, [0; 4], both, 0);
            sample(10, old, held, 0, a | x);
            sample(20, old, [22_936, 0, 0, -26_213], 0, x); // old first release, other held
            sample(30, None, held, 0, 0); // unplug invalidates all output and programs
            sample(40, new, reversed, both, 0); // replacement deflection is not a press
            sample(50, new, [6_554, 0, 0, -26_214], both, 0); // not real center
            sample(60, new, right_held, both, 0); // left neutral witness only
            sample(70, new, held, right.bit(), a); // genuinely new left press, no old double
            sample(80, new, [26_213, 0, 0, 0], right.bit(), a); // right real neutral
            sample(90, new, [22_936, 0, 0, -26_214], 0, x);
            sample(100, new, reversed, 0, a | b | x); // new pair, unrelated right held
            sample(110, None, reversed, 0, 0); // unplug while two bindings active
            sample(120, new, reversed, both, 0);
            sample(130, new, [0; 4], both, 0);
            sample(140, new, held, 0, a | x);
            sample(150, new, [0; 4], 0, 0);
            assert_eq!(edges, [(10, a | x), (70, a), (90, x), (100, a | b), (140, a | x)]);
        }
    }

    #[test]
    fn m57f_outer_deadzone_edit_while_deflected_requires_new_neutral_before_crossing() {
        use super::super::haptics::apply_stick_curve;
        let [left, right] = NativeSource::RINGS.map(NativeSource::bit);
        let both = left | right;
        let wide = StickCurveConfig {
            inner_deadzone: 0.12, outer_deadzone: 0.95, anti_deadzone: 0.0, ..Default::default()
        };
        let narrow = StickCurveConfig { outer_deadzone: 0.50, ..wide };
        let mut g = RingGate::default();
        let mut sample = |raw: [i16; 4], left_response, boundary| {
            let responses = [left_response, wide];
            let effective = std::array::from_fn(|i| {
                let (x, y) = apply_stick_curve(f32::from(raw[i*2]) / 32767.0,
                    f32::from(raw[i*2+1]) / 32767.0, &responses[i]);
                [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]
            });
            (g.sample_with_response(raw, effective, both, 0, boundary, responses), effective)
        };
        let held = [16_384, 0, 0, 32_767]; // 0.50: wide below enter, narrow at outer edge.
        assert_eq!(sample([0;4], wide, true).0, (0,both));
        let (out, shaped) = sample(held, wide, false);
        assert_eq!(out, (right,0));
        assert!(radius(shaped[0]) < EXIT);
        let (out, shaped) = sample(held, narrow, false);
        assert_eq!(out, (right,left));
        assert!(radius(shaped[0]) >= ENTER);
        assert_eq!(sample([-held[0],0,0,held[3]], narrow, false).0, (right,left));
        // Reverting the outer deadzone is not a release. Re-enter narrow while still held.
        assert_eq!(sample(held, wide, false).0,(right,left));
        assert_eq!(sample(held, narrow, false).0,(right,left));
        assert_eq!(sample([0,0,0,held[3]], narrow, false).0,(right,left));
        assert_eq!(sample(held, narrow, false).0,(both,0));
        // Widen while active: release the old contribution, do not trigger during reverse.
        assert_eq!(sample(held, wide, false).0,(right,left));
        assert_eq!(sample([-32767,0,0,held[3]], wide, false).0,(right,left));
        assert_eq!(sample([0,0,0,held[3]], wide, false).0,(right,left));
        assert_eq!(sample([-32767,0,0,held[3]], wide, false).0,(both,0));
        assert_eq!(sample([0;4], wide, false).0,(0,0));
    }
}
