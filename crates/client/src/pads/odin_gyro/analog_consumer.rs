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
}
