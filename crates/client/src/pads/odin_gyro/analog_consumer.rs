//! Final read fences for an existing native game controller. No I/O or authority.
use std::time::{Duration, Instant};

/// Raw Deck coordinates are diagnostic source data, not a calibrated game
/// frame. The caller already checked this exact input report's framing.
pub(super) fn packet_right(bytes: &[u8]) -> Option<[i16; 2]> {
    let [a,b,c,d]: [u8;4] = bytes.get(52..56)?.try_into().ok()?;
    let axes = [i16::from_le_bytes([a,b]), i16::from_le_bytes([c,d])];
    (!axes.contains(&i16::MIN)).then_some(axes)
}

/// Revocation is terminal. Check this before even taking the one-shot packet
/// so an old consumer cannot starve its replacement while returning manual axes.
pub(super) fn may_take(retired: bool, last_poll: Instant, now: Instant) -> bool {
    !retired && now >= last_poll
}

/// Never follow a new reader, source focus grant, or calibration revision on an old arm.
pub(super) fn same_source_arm(
    bound: &mut Option<(u64, u64, u64)>,
    reader: u64,
    grant: u64,
    revision: u64,
) -> bool {
    if reader == 0 || grant == 0 || revision == 0 { return false; }
    let observed = (reader, grant, revision);
    *bound.get_or_insert(observed) == observed
}

/// A real source grant must still be the same after looking up/reducing the
/// packet. A focus loss or an intervening regrant discards the candidate.
pub(super) fn on_same_grant<T>(
    mut live: impl FnMut() -> Option<u64>, read: impl FnOnce(u64) -> Option<T>,
) -> Option<T> {
    let epoch = live().filter(|epoch| *epoch != 0)?;
    let result = read(epoch)?;
    (live() == Some(epoch)).then_some(result)
}

/// The real calibrated pair wins as a unit. None means no current projection,
/// not a neutral physical sample. Even a physical read may have expired while
/// the consumer was checking the independent source and foreground.
pub(super) fn finish_read(
    physical: [i16; 2], observed: Instant, now: Instant, max_age: Duration, projection: Option<[i16; 2]>,
) -> Option<[i16; 2]> {
    let age = now.checked_duration_since(observed)?;
    if age >= max_age { return None; }
    Some(if physical == [0, 0] { projection.unwrap_or(physical) } else { physical })
}

/// A sample cannot outlive the settings or activation that authorized it, even within its TTL.
pub(in crate::pads) fn native_settings_match(sampled: (u64, u64), current: Option<(u64, u64)>) -> bool {
    current == Some(sampled)
}

#[cfg(test)]
#[test]
fn native_sample_rejects_revoked_settings_before_ttl() {
    assert!(native_settings_match((3, 7), Some((3, 7))));
    assert!(!native_settings_match((3, 7), None));
    assert!(!native_settings_match((3, 7), Some((3, 8))));
    assert!(!native_settings_match((3, 7), Some((4, 7))));
}

/// Preserve the player's actual stick vector through manual release. An
/// interrupted pose also retires any cached motion, even within its TTL.
/// Only a report newer than the boundary can contribute again. The caller
/// still owns source identity, calibration, foreground and explicit enablement.
pub(in crate::pads) fn allow_native_right(
    blocked_through: &mut Option<Instant>, released: &mut bool,
    unmapped: [i16; 2], mapped: [i16; 2], reported_at: Option<Instant>, now: Instant,
) -> bool {
    let mark_boundary = |floor: &mut Option<Instant>| {
        *floor = Some(floor.map_or(now, |previous| previous.max(now)));
    };
    if unmapped != [0, 0] || mapped != [0, 0] {
        mark_boundary(blocked_through);
        *released = false;
        return false;
    }
    if !*released {
        mark_boundary(blocked_through);
        *released = true;
        return false;
    }
    let Some(at) = reported_at.filter(|at| now.checked_duration_since(*at)
        .is_some_and(|age| age < Duration::from_millis(20))) else {
        mark_boundary(blocked_through);
        return false;
    };
    blocked_through.is_none_or(|floor| at > floor)
}

#[cfg(test)]
#[path="../../../../steamclient/src/native_right_wire.rs"]
mod native_test_wire;
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_sample_to_real_wire_and_getter_contract_without_transport_io(){
        use super::native_test_wire as wire;
        use std::time::{Duration,Instant};
        let start=Instant::now();let mut manual=None;let mut released=false;
        let mut read=|dt:u64,stamp:u64,physical:[i16;2],focus:bool,connected:bool|{
            let at=start+Duration::from_millis(dt);
            let allow=allow_native_right(&mut manual,&mut released,physical,physical,
                Some(start+Duration::from_millis(stamp)),at);
            let effective=if allow{[900,-700]}else{physical};
            wire::selected([("right_joystick","joystick_move",1)].into_iter(),||{
                let f=wire::make_response(wire::READ,(3,8),||focus,||connected.then_some((3,8,physical,effective,15_000)))?;
                Some(wire::Axes::decode(&f,(3,8),Duration::from_micros(350))?.output)
            })
        };
        assert_eq!(read(1,1,[42,0],true,true),Some([42,0]));
        assert_eq!(read(2,1,[0,0],true,true),Some([0,0]));
        assert_eq!(read(3,3,[0,0],true,true),Some([900,-700]));
        assert_eq!(read(4,4,[0,0],false,true),None);
        assert_eq!(read(5,5,[0,0],true,false),None);
    }
    #[test]
    fn native_physical_or_remapped_pair_wins_through_release() {
        let at = Instant::now();
        let t = |ms| at + Duration::from_millis(ms);
        for (physical, mapped) in [([0,1],[0,0]), ([0,0],[-1,0]), ([7,-9],[3,4])] {
            let (mut until, mut released) = (None, true);
            let mut ok = |p, m, report, now| allow_native_right(&mut until, &mut released,
                p, m, report, now);
            assert!(!ok(physical, mapped, Some(t(1)), t(1)));
            assert!(!ok([0;2], [0;2], Some(t(2)), t(2)), "release itself is not aim");
            assert!(!ok([0;2], [0;2], Some(t(2)), t(3)), "cached motion is not new");
            assert!(ok([0;2], [0;2], Some(t(4)), t(4)));
            assert!(!ok([0;2], [0;2], None, t(5)));
            assert!(!ok([0;2], [0;2], Some(t(6)), t(5)));
            assert!(!ok([0;2], [0;2], Some(t(5)), t(25)), "original 20ms age is exclusive");
        }
    }
    #[test]
    fn an_unexpired_pose_does_not_reappear_after_a_gap_or_reactivation() {
        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        let mut floor = None;
        let mut released = true;
        let mut read = |at, report: Option<u64>| allow_native_right(
            &mut floor, &mut released, [0; 2], [0; 2], report.map(t), t(at),
        );
        assert!(read(1, Some(1)));
        assert!(read(2, Some(1)), "the live absolute vector may be held");
        assert!(!read(3, None));
        assert!(!read(4, Some(1)), "expiry alone does not fence an interrupted pose");
        assert!(!read(5, Some(3)), "the boundary timestamp itself is not a later report");
        assert!(read(6, Some(6)));
        assert!(!read(7, Some(1)), "recovery must not erase the interruption fence");
        assert!(read(8, Some(6)));
    }

    #[test]
    fn native_stick_handoff_keeps_an_independent_controllers_mapped_pair() {
        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        let project = |state: &mut (Option<Instant>, bool), ms, stamp: Option<u64>, raw, mapped| {
            let allowed = allow_native_right(&mut state.0, &mut state.1, raw, mapped, stamp.map(at), at(ms));
            finish_read(mapped, at(ms), at(ms), Duration::from_millis(20), allowed.then_some([900, -700]))
        };
        let (mut first, mut peer) = ((None, true), (None, true));
        assert_eq!(project(&mut first, 1, Some(1), [0; 2], [0; 2]), Some([900, -700]));
        // The peer's deliberate single-axis remap must survive intact, not
        // share the first pad's gyro component or its release boundary.
        assert_eq!(project(&mut peer, 2, Some(1), [0; 2], [0, -1300]), Some([0, -1300]));
        assert_eq!(project(&mut first, 3, None, [0; 2], [0; 2]), Some([0; 2]));
        assert_eq!(project(&mut peer, 4, Some(4), [0; 2], [0; 2]), Some([0; 2]));
        assert_eq!(project(&mut first, 5, Some(2), [0; 2], [0; 2]), Some([0; 2]));
        assert_eq!(project(&mut peer, 6, Some(6), [0; 2], [0; 2]), Some([900, -700]));
        assert_eq!(project(&mut first, 7, Some(7), [17, 0], [0; 2]), Some([0; 2]));
        assert_eq!(project(&mut first, 8, Some(7), [0; 2], [0; 2]), Some([0; 2]));
        assert_eq!(project(&mut first, 9, Some(9), [0; 2], [0; 2]), Some([900, -700]));
    }

    #[test]
    fn scoped_gyro_resume_uses_current_saved_gate_response_and_connection_bias() {
        use crate::pads::{gyro_with_scoped_gate, gyro_with_scoped_response, GyroOutputCapability,
            LiveInput, ScopedAxisTuning, ScopedGyroGate, ScopedGyroMode, ScopedGyroResponse};
        use crate::pads::gyro::{AimStream, GyroActivation, GyroBehavior, GyroBias, GyroConfig,
            GyroOrientation, GyroOutput, GyroTriggerState};

        let saved = |mask, sensitivity, deadzone| ScopedAxisTuning {
            gyro_mode: ScopedGyroMode::AsRightStick,
            gyro_gate: Some(ScopedGyroGate { activation: GyroActivation::ButtonHold, button_mask: mask }),
            gyro_stick_response: ScopedGyroResponse {
                sensitivity_pct: Some(sensitivity), deadzone_deg_s: Some(deadzone),
            },
            ..Default::default()
        };
        let base = GyroConfig { behavior: GyroBehavior::AsRightStick,
            orientation: GyroOrientation::HandheldPortrait, ..Default::default() };
        let configure = |tuning: ScopedAxisTuning| gyro_with_scoped_response(
            gyro_with_scoped_gate(Some(base), tuning.gyro_gate,
                Default::default(), GyroOutputCapability::NativePad), Some(tuning),
        ).unwrap();
        let previous = configure(saved(0x0200, 100, 1));
        let current = configure(saved(0x0100, 200, 5));

        let now = Instant::now();
        let at = |ms| now + Duration::from_millis(ms);
        let mut stream = AimStream::default();
        let mut floor = None;
        let mut released = true;
        let raw = [18.0, 0.0, 0.0];
        let mut poll = |stream: &mut AimStream, cfg: GyroConfig, ms, sample: Option<u64>,
                        owned, same_scope, fresh, raw_buttons| {
            let input = LiveInput { raw_buttons, ..Default::default() };
            let trigger = GyroTriggerState::from_live_input(&input, false, cfg.activation_button_mask);
            let live = stream.admit_scoped_live(owned && sample.is_some(), same_scope, fresh, trigger);
            let take = allow_native_right(&mut floor, &mut released, [0; 2], [0; 2],
                sample.map(at), at(ms));
            (live && take).then(|| stream.gamepad(Some(raw), trigger)).flatten()
        };
        let old_bias = GyroBias { calibrated: true, offset_deg_s: [12.0, 0.0, 0.0] };
        let current_bias = GyroBias { calibrated: true, offset_deg_s: [4.0, 0.0, 0.0] };
        assert!(stream.configure(42, Some(previous), old_bias));
        assert_eq!(poll(&mut stream, previous, 1, Some(1), true, false, true, 0x0200), None);
        let Some(GyroOutput::RightStick { x: before, y }) =
            poll(&mut stream, previous, 2, Some(2), true, true, true, 0x0200)
        else { panic!("the old live scope should project its calibrated input"); };
        assert_eq!(y, 0.0);
        assert!((before - 5.0 / previous.stick_full_scale_deg_s).abs() < 1e-6);
        assert_eq!(poll(&mut stream, previous, 3, None, false, false, false, 0x0200), None);
        assert_eq!(poll(&mut stream, previous, 4, Some(2), true, true, false, 0x0200), None);

        assert!(stream.configure(42, Some(current), current_bias));
        assert_eq!(poll(&mut stream, current, 5, Some(5), true, false, true, 0x0200), None);
        assert_eq!(poll(&mut stream, current, 6, Some(6), true, false, true, 0x0100), None);
        assert_eq!(poll(&mut stream, current, 7, Some(6), true, true, false, 0x0100), None);
        let Some(GyroOutput::RightStick { x: resumed, y }) =
            poll(&mut stream, current, 8, Some(8), true, true, true, 0x0100)
        else { panic!("a new stamped sample should use the active saved set"); };
        assert_eq!(y, 0.0);
        assert!((resumed - 18.0 / current.stick_full_scale_deg_s).abs() < 1e-6);
        assert!(!native_settings_match((3, 7), Some((4, 8))));
    }

    #[test]
    fn same_packet_axes_are_not_the_calibrated_read() {
        let mut packet = [0u8;64];
        packet[..4].copy_from_slice(&[1,0,9,64]);
        packet[20..22].copy_from_slice(&(-1234i16).to_le_bytes());
        packet[52..54].copy_from_slice(&927i16.to_le_bytes());
        packet[54..56].copy_from_slice(&(-1600i16).to_le_bytes());
        assert_eq!(packet_right(&packet),Some([927,-1600]));
        let at = Instant::now();
        let actual_calibrated = [0,-144];
        assert_eq!(finish_read(actual_calibrated,at,at,Duration::from_millis(20),Some([91,17])),Some(actual_calibrated));
        assert_eq!(packet_right(&packet[..55]),None);
        packet[54..56].copy_from_slice(&i16::MIN.to_le_bytes());
        assert_eq!(packet_right(&packet),None);
    }
    #[test]
    fn retired_or_backdated_reader_does_not_take_the_successors_packet() {
        let now = Instant::now();
        let mut packet = Some([73,-19]);
        for (retired, at) in [(true,now),(false,now-Duration::from_millis(1))] {
            assert_eq!(may_take(retired,now,at).then(||packet.take()).flatten(), None);
            assert!(packet.is_some());
        }
        assert_eq!(may_take(false,now,now).then(||packet.take()).flatten(),Some([73,-19]));
        assert!(packet.is_none());
    }
    #[test]
    fn source_generation_grant_and_calibration_cannot_be_relabelled() {
        let mut bound = None;
        assert!(!same_source_arm(&mut bound, 0, 8, 9));
        assert_eq!(bound, None);
        assert!(same_source_arm(&mut bound, 7, 8, 9));
        assert!(same_source_arm(&mut bound, 7, 8, 9));
        for (r,g,c) in [(6,8,9),(7,2,9),(7,8,3),(7,0,9),(7,8,0)] {
            assert!(!same_source_arm(&mut bound, r, g, c));
            assert_eq!(bound, Some((7,8,9)));
        }
    }
    #[test]
    fn nonzero_calibrated_axis_always_returns_the_whole_manual_pair() {
        let at = Instant::now();
        let budget = Duration::from_millis(20);
        for held in [[0,1],[-1,0],[i16::MIN,i16::MAX]] {
            assert_eq!(finish_read(held,at,at,budget,Some([97,-38])),Some(held));
        }
        assert_eq!(finish_read([0,0],at,at,budget,Some([97,-38])), Some([97,-38]));
    }
    #[test]
    fn loss_or_regrant_during_the_packet_reduction_discards_the_projection() {
        use std::cell::Cell;
        for next in [None, Some(12), Some(11)] {
            let live = Cell::new(Some(11));
            let result = on_same_grant(|| live.get(), |expected| {
                assert_eq!(expected,11);
                live.set(next);
                Some([-100,44])
            });
            assert_eq!(result, if next == Some(11) { Some([-100,44]) } else { None });
        }
        assert_eq!(on_same_grant(|| None, |_| -> Option<u8> { panic!("no focus") }),None);
    }
    #[test]
    fn focus_loss_and_expiry_are_not_new_neutral_observations() {
        let at=Instant::now();
        let d=Duration::from_millis(20);
        assert_eq!(finish_read([0,0],at,at,d,None), Some([0,0]));
        assert_eq!(finish_read([0,-41],at,at,d,None), Some([0,-41]));
        assert_eq!(finish_read([1,-1],at,at+d,d,Some([9,2])),None);
        assert_eq!(finish_read([0,0],at+d,at,d,None),None);
    }

    #[test]
    fn m29d_native_right_timestamp_regression_stream_resume_game_switch_and_recenter() {
        use crate::pads::gyro::{
            AimStream, CalibrationSampleOutcome, EvdevReports, FreshSdlRates, GyroActivation,
            GyroBehavior, GyroCalibrator, GyroConfig, GyroOrientation, GyroOutput,
            GyroTriggerState, MotionClock, TimedRate,
        };

        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let budget = Duration::from_millis(20);
        let cfg = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            orientation: GyroOrientation::HandheldLandscape,
            sensitivity: 1.0,
            deadzone_deg_s: 0.0,
            stick_full_scale_deg_s: 100.0,
            ..Default::default()
        };
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let released = GyroTriggerState::default();

        // Stationary zero-rate calibration, spike rejection, cancel preserving prior bias, and recenter.
        let mut cal = GyroCalibrator::with_params(true, 4, 15.0);
        assert!(cal.start().is_ok());
        for _ in 0..3 {
            assert!(matches!(cal.push_sample([0.0, -1.0, 0.0]), Ok(CalibrationSampleOutcome::Accepted { .. })));
        }
        let Ok(CalibrationSampleOutcome::Completed(bias_a)) = cal.push_sample([0.0, -1.0, 0.0])
        else { panic!("calibration should commit stationary bias_a"); };
        assert!(cal.start().is_ok());
        assert!(matches!(cal.push_sample([0.0, 40.0, 0.0]), Ok(CalibrationSampleOutcome::RejectedSpike { .. })));
        assert_eq!(cal.cancel(), bias_a, "cancel must preserve committed bias");

        let mut sdl = FreshSdlRates::default();
        let mut aim = AimStream::default();
        let mut floor = None;
        let mut stick_released = true;
        let mut arm = None;
        assert!(same_source_arm(&mut arm, 7, 11, 1));
        assert!(aim.configure(42, Some(cfg), bias_a));

        let step_stick = |sdl: &mut FreshSdlRates, aim: &mut AimStream, floor: &mut Option<Instant>,
                          stick_released: &mut bool, ms: u64, sample: Option<(u64, [f32; 3])>,
                          trigger: GyroTriggerState, physical: [i16; 2], scope_same: bool| -> [i16; 2] {
            let now = at(ms);
            let expired = sdl.expire(now);
            let mut fresh = false;
            if let Some((ns, rate)) = sample {
                fresh = sdl.accept(TimedRate { clock: MotionClock::SdlDevice, ns, degrees_per_second: rate }, now);
            }
            let discontinuity = sdl.take_discontinuity() | sdl.take_clock_change();
            if expired || discontinuity {
                aim.retire_live();
            }
            let live_report = sdl.current_report(now);
            let live = aim.admit_scoped_live(live_report.is_some(), scope_same && !expired && !discontinuity, fresh, trigger);
            let allow = allow_native_right(floor, stick_released, physical, physical,
                live_report.map(|(_, received)| received), now);
            let projection = (live && allow)
                .then(|| aim.gamepad(live_report.map(|(r, _)| r.degrees_per_second), trigger))
                .flatten()
                .and_then(|out| match out {
                    GyroOutput::RightStick { x, y } => Some([(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]),
                    _ => None,
                });
            finish_read(physical, now, now, budget, projection).unwrap()
        };

        let half_right = [(0.5_f32 * 32767.0).round() as i16, 0];
        // Cold activation anchor stays neutral, then calibrated stick projects +0.5 X (and 0 at rest bias).
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 1, Some((1_000_000, [0.0, -51.0, 0.0])), held, [0, 0], false), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 2, Some((2_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), half_right);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 3, Some((3_000_000, [0.0, -1.0, 0.0])), held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 4, Some((4_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), half_right);

        // Physical IMU timestamp regression discards live pose immediately and keeps stick neutral until re-anchored.
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 5, Some((3_500_000, [0.0, -51.0, 0.0])), held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 6, Some((4_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 7, Some((7_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 8, Some((8_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), half_right);

        // Evdev physical IMU path also rejects regressed kernel timestamp and requires fresh seed.
        let mut evdev = EvdevReports::default();
        assert!(evdev.seed([(0, 0), (0, 0), (0, 0), (0, 10), (-510, 10), (0, 10)], 10));
        assert!(evdev.event(0, 0, 0, Some(100), 105).unwrap().is_some());
        assert!(evdev.event(0, 0, 0, Some(99), 106).is_err());
        assert!(evdev.needs_seed());

        // Short stream drop (> 20ms right-stick TTL) and full IMU discontinuity (>= 150ms)
        // both keep stick neutral and require a fresh post-boundary anchor before resuming.
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 30, None, held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 31, Some((31_000_000, [0.0, -51.0, 0.0])), held, [0, 0], false), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 32, Some((32_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), half_right);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 200, None, held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 201, Some((201_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 202, Some((202_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), half_right);

        // Release and reactivate gate: strictly neutral before reactivation and on activation edge.
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 203, Some((203_000_000, [0.0, -51.0, 0.0])), released, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 204, Some((204_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 205, Some((205_000_000, [0.0, -51.0, 0.0])), held, [0, 0], true), half_right);

        // Game switch / settings change + recenter onto new bias_b ([0.0, 0.5, 0.0]).
        assert!(!native_settings_match((1, 2), Some((2, 2))));
        assert!(!same_source_arm(&mut arm, 7, 12, 1));
        assert!(cal.start().is_ok());
        for _ in 0..3 {
            assert!(matches!(cal.push_sample([0.0, 0.5, 0.0]), Ok(CalibrationSampleOutcome::Accepted { .. })));
        }
        let Ok(CalibrationSampleOutcome::Completed(bias_b)) = cal.push_sample([0.0, 0.5, 0.0])
        else { panic!("recenter should commit bias_b"); };
        assert!(aim.configure(99, Some(cfg), bias_b));
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 206, Some((206_000_000, [0.0, -49.5, 0.0])), held, [0, 0], false), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 207, Some((207_000_000, [0.0, 0.5, 0.0])), held, [0, 0], true), [0, 0]);
        assert_eq!(step_stick(&mut sdl, &mut aim, &mut floor, &mut stick_released, 208, Some((208_000_000, [0.0, -49.5, 0.0])), held, [0, 0], true), half_right);
        assert_eq!(on_same_grant(|| Some(12), |_| Some(half_right)), Some(half_right));
    }

    #[test]
    fn m43h_native_reconnect_jitter_preserves_center_and_first_live_pair() {
        use crate::pads::gyro::{
            AimStream, FreshSdlRates, GyroActivation, GyroBehavior, GyroBias, GyroConfig,
            GyroOrientation, GyroOutput, GyroTriggerState, MotionClock, TimedRate,
        };

        #[derive(Default)]
        struct Pad {
            arm: Option<(u64, u64, u64)>,
            aim: AimStream,
            reports: FreshSdlRates,
            floor: Option<Instant>,
            released: bool,
        }

        let start = Instant::now();
        let t = |ms| start + Duration::from_millis(ms);
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let config = GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            orientation: GyroOrientation::HandheldLandscape,
            sensitivity: 1.0,
            deadzone_deg_s: 4.0,
            stick_full_scale_deg_s: 100.0,
            ..Default::default()
        };
        let make_pad = |bias_y| {
            let mut pad = Pad { released: true, ..Default::default() };
            assert!(pad.aim.configure(42, Some(config), GyroBias {
                calibrated: true, offset_deg_s: [0.0, bias_y, 0.0],
            }));
            pad
        };
        let frame = |pad: &mut Pad, ms: u64, identity: (u64, u64, u64),
                     sample: Option<(u64, [f32; 3])>, scope_same: bool,
                     raw: [i16; 2], mapped: [i16; 2]| {
            let now = t(ms);
            let same_arm = same_source_arm(&mut pad.arm, identity.0, identity.1, identity.2);
            let expired = pad.reports.expire(now);
            let fresh = same_arm && sample.is_some_and(|(ns, degrees_per_second)| {
                pad.reports.accept(TimedRate {
                    clock: MotionClock::SdlDevice, ns, degrees_per_second,
                }, now)
            });
            let interrupted =
                expired | pad.reports.take_discontinuity() | pad.reports.take_clock_change();
            if interrupted {
                pad.aim.retire_live();
            }
            let live_report = (same_arm && sample.is_some())
                .then(|| pad.reports.current_report(now)).flatten();
            let live = pad.aim.admit_scoped_live(
                live_report.is_some(), scope_same && same_arm && !interrupted, fresh, held,
            );
            let allowed = allow_native_right(&mut pad.floor, &mut pad.released, raw, mapped,
                live_report.map(|(_, at)| at), now);
            let projection = if live && allowed {
                match pad.aim.gamepad(live_report.map(|(r, _)| r.degrees_per_second), held) {
                    Some(GyroOutput::RightStick { x, y }) =>
                        Some([(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]),
                    other => panic!("active configured aim should return right-stick output: {other:?}"),
                }
            } else {
                None
            };
            finish_read(mapped, now, now, Duration::from_millis(20), projection).unwrap()
        };
        let old = (7, 11, 1);
        let replacement = (8, 12, 2);
        let motion = |stamp: u64, xyz| Some((stamp * 1_000_000, xyz));
        let center = [0, 0];
        let x = |v: f32| [(v * 32767.0).round() as i16, 0];
        let mut first = make_pad(-1.0);
        assert_eq!(frame(&mut first, 1, old, motion(1, [0.0, -21.0, 0.0]), false, center, center), center);
        assert_eq!(frame(&mut first, 2, old, motion(2, [0.0, -21.0, 0.0]), true, center, center), x(0.16));
        assert_eq!(frame(&mut first, 3, old, None, true, center, center), center);
        assert_eq!(frame(&mut first, 4, replacement, motion(4, [0.0, -20.0, 0.0]), true, center, [0, -129]), [0, -129]);

        // A new controller has independent calibration, scope, and manual state.
        let mut second = make_pad(2.0);
        assert_eq!(frame(&mut second, 5, replacement, motion(5, [0.0, -20.0, 0.0]), false, center, center), center);
        assert_eq!(frame(&mut second, 6, replacement, motion(6, [0.0, 3.0, 1.5]), true, center, center), center);
        assert_eq!(frame(&mut second, 7, replacement, motion(7, [0.0, 1.0, -1.5]), true, center, center), center);
        assert_eq!(frame(&mut second, 8, replacement, motion(8, [0.0, -20.0, 0.0]), true, center, center), x(0.18));
        assert_eq!(frame(&mut second, 9, replacement, motion(9, [0.0, -20.0, 0.0]), true, center, [17, -42]), [17, -42]);
        assert_eq!(frame(&mut second, 10, replacement, motion(10, [0.0, -20.0, 0.0]), true, center, center), center);
        assert_eq!(frame(&mut second, 11, replacement, motion(10, [0.0, -20.0, 0.0]), true, center, center), center);
        assert_eq!(frame(&mut second, 12, replacement, motion(12, [0.0, -20.0, 0.0]), true, center, center), x(0.18));

        // After sleep the first fresh packet may anchor but may not replay gyro;
        // the first eligible later packet uses this pad's same calibrated bias.
        assert_eq!(frame(&mut second, 200, replacement, None, false, center, center), center);
        assert_eq!(frame(&mut second, 201, replacement, motion(201, [0.0, -20.0, 0.0]), false, center, center), center);
        assert_eq!(frame(&mut second, 202, replacement, motion(202, [0.0, -20.0, 0.0]), true, center, center), x(0.18));
    }

    #[test]
    fn m48p_calibration_and_reverse_gate_share_the_fresh_motion_boundary() {
        use crate::pads::gyro::{
            sdl_motion_frame, AimStream, FreshSdlRates, GyroActivation, GyroBehavior, GyroBias,
            GyroConfig, GyroOrientation, GyroOutput, GyroTriggerState, MotionClock, TimedRate,
        };
        use crate::pads::LiveInput;

        let setup = |activation, mask| GyroConfig {
            behavior: GyroBehavior::AsRightStick,
            orientation: GyroOrientation::HandheldPortrait,
            activation, activation_button_mask: mask,
            deadzone_deg_s: 5.0, sensitivity: 1.0, stick_full_scale_deg_s: 100.0,
            ..Default::default()
        };
        let previous = setup(GyroActivation::ButtonHold, 0x1000);
        let current = setup(GyroActivation::ButtonNotHeld, 0x2000);
        let bias = |x, y| GyroBias { calibrated: true, offset_deg_s: [x, y, 0.0] };
        let mut aim = AimStream::default();
        let mut readings = FreshSdlRates::default();
        let (mut floor, mut released) = (None, true);
        let zero = [0, 0];
        let t0 = Instant::now();
        let mut frame = |aim: &mut AimStream, config: GyroConfig, tick, raw_buttons,
                         observed: bool, axes, sample: Option<(u64, [f32; 3])>| {
            let now = t0 + Duration::from_millis(tick);
            let expired = readings.expire(now);
            // An invalid/absent sensor observation retires held motion, but
            // does not let the same timed packet renew its original age.
            if !observed {
                readings.discard();
                aim.retire_live();
            }
            let fresh = sample.is_some_and(|(ns, rate)| {
                let rad_s = rate.map(f32::to_radians);
                let (_, rate) = sdl_motion_frame(false, [0.0; 3], true, rad_s).unwrap();
                readings.accept(TimedRate {
                    clock: MotionClock::SdlDevice,
                    ns: ns * 1_000_000,
                    degrees_per_second: rate.map(f32::to_degrees),
                }, now)
            });
            let interrupted = expired | readings.take_discontinuity() | readings.take_clock_change();
            if interrupted { aim.retire_live(); }

            let report = observed.then(|| readings.current_report(now)).flatten();
            let trigger = GyroTriggerState::from_live_input(
                &LiveInput { raw_buttons, ..Default::default() },
                false, if observed { config.activation_button_mask } else { 0 },
            );
            let admitted = aim.admit_scoped_live(report.is_some(), !interrupted && observed, fresh, trigger);
            let permitted = allow_native_right(
                &mut floor, &mut released, axes, axes, report.map(|(_, at)| at), now,
            );
            let projection = if admitted && permitted {
                match aim.gamepad(report.map(|(rate, _)| rate.degrees_per_second), trigger) {
                    Some(GyroOutput::RightStick { x, y }) =>
                        Some([(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]),
                    other => panic!("live calibrated stick projection expected, got {other:?}"),
                }
            } else {
                None
            };
            finish_read(axes, now, now, Duration::from_millis(20), projection).unwrap()
        };
        let diagonal = |x: f32, y: f32| [(x * 32767.0).round() as i16, (y * 32767.0).round() as i16];

        assert!(aim.configure(42, Some(previous), bias(1.0, -1.0)));
        let old_rate = [13.0, -17.0, 0.0]; // corrected [12,-16], mag=20; x*=.75,y*=.75.
        assert_eq!(frame(&mut aim, previous, 1, 0x1000, true, zero, Some((1, old_rate))), zero);
        assert_eq!(frame(&mut aim, previous, 2, 0x1000, true, zero, Some((2, old_rate))), diagonal(0.09, -0.12));

        // Change the calibration when the new reverse gate first observes
        // release. Neither the still-live old tuple nor an identical replay
        // may acquire the new scope. The calibrated rest must stay centered.
        assert!(aim.configure(42, Some(current), bias(-4.0, 3.0)));
        assert_eq!(frame(&mut aim, current, 3, 0, true, zero, Some((2, old_rate))), zero);
        assert_eq!(frame(&mut aim, current, 4, 0, true, zero, Some((4, [-4.0, 3.0, 0.0]))), zero);
        let outside = [-16.0, 19.0, 0.0]; // corrected [-12,16], symmetric direction.
        assert_eq!(frame(&mut aim, current, 5, 0, true, zero, Some((5, outside))), diagonal(-0.09, 0.12));

        // Explicit interruption is shorter than either timeout. The same
        // report cannot return; even the first *new* large sample only anchors.
        assert_eq!(frame(&mut aim, current, 6, 0, false, zero, None), zero);
        assert_eq!(frame(&mut aim, current, 7, 0, true, zero, Some((5, outside))), zero);
        assert_eq!(frame(&mut aim, current, 8, 0, true, zero, Some((8, outside))), zero);
        assert_eq!(frame(&mut aim, current, 9, 0, true, zero, Some((9, [-2.0, 1.0, 0.0]))), zero);
        assert_eq!(frame(&mut aim, current, 10, 0, true, zero, Some((10, outside))), diagonal(-0.09, 0.12));
        assert_eq!(frame(&mut aim, current, 11, 0, true, [0, -73], Some((11, outside))), [0, -73]);
        assert_eq!(frame(&mut aim, current, 12, 0, true, zero, Some((12, outside))), zero);
        assert_eq!(frame(&mut aim, current, 13, 0, true, zero, Some((12, outside))), zero);
        assert_eq!(frame(&mut aim, current, 14, 0, true, zero, Some((14, outside))), diagonal(-0.09, 0.12));
        assert_eq!(frame(&mut aim, current, 15, 0x2000, true, zero, Some((15, outside))), zero);
    }

    #[test]
    fn m51a_native_regrant_shared_release_and_clock_rollback_keep_both_axes_neutral() {
        use crate::pads::gyro::{AimStream, FreshSdlRates, GyroActivation, GyroBehavior,
            GyroBias, GyroConfig, GyroOrientation, GyroOutput, GyroTriggerState, MotionClock, TimedRate};
        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        let held = GyroTriggerState { button_hold: true, ..Default::default() };
        let release = GyroTriggerState::default();
        let cfg = GyroConfig {
            activation: GyroActivation::ButtonHold,
            activation_button_mask: 0x1000,
            behavior: GyroBehavior::AsRightStick,
            orientation: GyroOrientation::HandheldLandscape,
            sensitivity: 1.0, deadzone_deg_s: 5.0, stick_full_scale_deg_s: 100.0,
            ..Default::default()
        };
        let mut aim = AimStream::default();
        let mut samples = FreshSdlRates::default();
        let (mut floor, mut released) = (None, true);
        let rate = [20.0, -30.0, 0.0];
        let center = [0, 0];
        let mut step = |aim: &mut AimStream, samples: &mut FreshSdlRates, ms: u64, ns: Option<u64>,
                        trigger, owned: bool, scope_same: bool, raw, mapped, revoke_at_write: bool| {
            let now = at(ms);
            let expired = samples.expire(now);
            if !owned { samples.discard(); aim.retire_live(); }
            let fresh = owned && ns.is_some_and(|n| samples.accept(TimedRate {
                clock: MotionClock::SdlDevice, ns: n * 1_000_000,
                degrees_per_second: rate,
            }, now));
            let interrupted = expired | samples.take_discontinuity() | samples.take_clock_change();
            if interrupted { aim.retire_live(); }
            let motion = owned.then(|| samples.current_report(now)).flatten();
            let live = aim.admit_scoped_live(owned && motion.is_some(), scope_same && !interrupted, fresh, trigger);
            let allow = allow_native_right(&mut floor, &mut released, raw, mapped,
                motion.map(|(_, stamp)| stamp), now);
            let projected = if live && allow {
                match aim.gamepad(motion.map(|(m, _)| m.degrees_per_second), trigger) {
                    Some(GyroOutput::RightStick { x, y }) => Some([(x * 32767.0).round() as i16, (y * 32767.0).round() as i16]),
                    other => panic!("unexpected output {other:?}"),
                }
            } else { None };
            // Final grant check is the same helper as the native same-report
            // handoff; simulate loss during reduction, never issue an input.
            let epoch = std::cell::Cell::new(owned.then_some(11));
            let admitted = on_same_grant(|| epoch.get(), |_| {
                if revoke_at_write { epoch.set(Some(12)); }
                projected
            });
            finish_read(mapped, now, now, Duration::from_millis(20), admitted).unwrap()
        };
        assert!(aim.configure(41, Some(cfg), GyroBias::default()));
        assert_eq!(step(&mut aim, &mut samples, 1, Some(1), held, true, false, center, center, false), center);
        let a = step(&mut aim, &mut samples, 2, Some(2), held, true, true, center, center, false);
        assert!(a[0] != 0 && a[1] != 0);
        // Sub-TTL Guide/QAM cover and game change while both remapped stick
        // and activation are still held. Manual mapped side remains exact.
        assert_eq!(step(&mut aim, &mut samples, 3, None, held, false, false, [7,-2], [912,-413], false), [912,-413]);
        let bias = GyroBias { calibrated: true, offset_deg_s: [20., -30., 0.] };
        assert!(aim.configure(42, Some(cfg), bias));
        // Same clock old packet after cover + release is never a new frame.
        assert_eq!(step(&mut aim, &mut samples, 4, Some(2), release, true, false, center, center, false), center);
        // New game bias deliberately makes this rate centered even after
        // two fresh held reports. A previous game's vector must not leak.
        for ms in [5,6] {
            assert_eq!(step(&mut aim, &mut samples, ms, Some(ms), held, true, true, center, center, false), center);
        }
        assert!(aim.configure(42, Some(cfg), GyroBias { calibrated: true, offset_deg_s: [0.,0.,0.] }));
        assert_eq!(step(&mut aim, &mut samples, 7, Some(7), held, true, false, center, center, false), center);
        let b = step(&mut aim, &mut samples, 8, Some(8), held, true, true, center, center, false);
        assert!(b[0] != 0 && b[1] != 0);
        // A one-axis raw manual movement may be remapped to the other axis.
        assert_eq!(step(&mut aim, &mut samples, 9, Some(9), held, true, true, [0,11], [513,0], false), [513,0]);
        assert_eq!(step(&mut aim, &mut samples, 10, Some(10), held, true, true, center, center, false), center);
        // Exact release report may be held by SDL but cannot escape the
        // native manual release floor on the following unexpired frame.
        assert_eq!(step(&mut aim, &mut samples, 11, Some(10), held, true, true, center, center, false), center);
        assert_eq!(step(&mut aim, &mut samples, 12, Some(12), held, true, true, center, center, true), center);
        assert_eq!(step(&mut aim, &mut samples, 13, Some(13), held, true, true, center, center, false), b);
        // Physical activation release and a regressed clock arrive together.
        assert_eq!(step(&mut aim, &mut samples, 14, Some(12), release, true, true, center, center, false), center);
        assert_eq!(step(&mut aim, &mut samples, 15, Some(13), held, true, true, center, center, false), center);
        assert_eq!(step(&mut aim, &mut samples, 16, Some(16), held, true, true, center, center, false), center);
        assert_eq!(step(&mut aim, &mut samples, 17, Some(17), held, true, true, center, center, false), b);
    }

    #[test]
    fn m57m_repeated_native_yield_and_same_device_regrant_fence_final_getter() {
        use super::native_test_wire as wire;
        use crate::pads::{native_right_sample_frame, NativeRightSample};
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

        let origin = Instant::now();
        let at = |ms| origin + Duration::from_millis(ms);
        let budget = Duration::from_millis(20);
        let center = [0, 0];
        let old = (17, 8);
        let new = (18, 8); // same physical controller, new authorization epoch
        let old_settings = (3, 7);
        let new_settings = (3, 8);
        let old_layer = Arc::new(AtomicBool::new(true));
        let new_layer = Arc::new(AtomicBool::new(true));
        let read = |sample: &NativeRightSample, now, expected, settings| {
            wire::selected([("right_joystick", "joystick_move", 1)].into_iter(), || {
                let f = wire::make_response(wire::READ, expected, || true, || {
                    native_right_sample_frame(sample, || settings, || at(now), at(50))
                })?;
                Some(wire::Axes::decode(&f, expected, Duration::from_micros(1))?.output)
            })
        };

        for (raw, mapped) in [([0, 91], [0, 0]), ([0, 0], [-307, 0]), ([15, -39], [-123, 421])] {
            let (mut floor, mut released) = (None, true);
            let mut produce = |now, stamp, raw, mapped, projected, identity: (u64, u32),
                               settings, layer: &Arc<AtomicBool>| {
                let allowed = allow_native_right(
                    &mut floor, &mut released, raw, mapped, Some(at(stamp)), at(now),
                );
                let axes = finish_read(mapped, at(now), at(now), budget,
                    allowed.then_some(projected)).unwrap();
                let layer = layer.clone();
                NativeRightSample {
                    epoch: identity.0, device: identity.1, settings,
                    physical: mapped, axes, at: at(stamp),
                    layer_current: Some(Arc::new(move || layer.load(Ordering::SeqCst))),
                }
            };
            old_layer.store(true, Ordering::SeqCst);
            new_layer.store(true, Ordering::SeqCst);
            let a = [901, -509];
            let b = [-717, 1201];
            let sample = produce(1, 1, center, center, a, old, old_settings, &old_layer);
            assert_eq!(read(&sample, 2, old, Some(old_settings)), Some(a));
            let manual = produce(2, 1, raw, mapped, a, old, old_settings, &old_layer);
            assert_eq!(read(&manual, 2, old, Some(old_settings)), Some(mapped));
            let up = produce(3, 3, center, center, a, old, old_settings, &old_layer);
            assert_eq!(read(&up, 3, old, Some(old_settings)), Some(center));
            let duplicate = produce(4, 3, center, center, a, old, old_settings, &old_layer);
            assert_eq!(read(&duplicate, 4, old, Some(old_settings)), Some(center));
            let fresh = produce(5, 5, center, center, a, old, old_settings, &old_layer);
            assert_eq!(read(&fresh, 6, old, Some(old_settings)), Some(a));

            // Recheck exact producer revision, layer witness AND wire identity
            // separately; all old records remain within the original TTL.
            assert_eq!(read(&fresh, 6, old, Some(new_settings)), None);
            assert_eq!(read(&fresh, 6, new, Some(old_settings)), None);
            old_layer.store(false, Ordering::SeqCst);
            assert_eq!(read(&fresh, 6, old, Some(old_settings)), None);
            let manual = produce(6, 5, raw, mapped, b, new, new_settings, &new_layer);
            assert_eq!(read(&manual, 6, new, Some(new_settings)), Some(mapped));
            let up = produce(7, 7, center, center, b, new, new_settings, &new_layer);
            assert_eq!(read(&up, 7, new, Some(new_settings)), Some(center));
            let duplicate = produce(8, 7, center, center, b, new, new_settings, &new_layer);
            assert_eq!(read(&duplicate, 8, new, Some(new_settings)), Some(center));
            let fresh = produce(9, 9, center, center, b, new, new_settings, &new_layer);
            assert_eq!(read(&fresh, 9, new, Some(new_settings)), Some(b));
            let hold = produce(10, 9, center, center, b, new, new_settings, &new_layer);
            assert_eq!(read(&hold, 10, new, Some(new_settings)), Some(b));
            assert_eq!(read(&hold, 10, old, Some(new_settings)), None);
            assert_eq!(read(&hold, 29, new, Some(new_settings)), None, "original TTL, not poll time");
        }
    }

}
