//! Dual physical stick output using the existing calibrated radial pipeline.
//! This never tunes IMU or synthesizes a menu, button, or input permission.
use super::{apply_stick_ergonomics, haptics, NativeStickSide, PadCalibration, ScopedAxisTuning};
use crate::vpad::VirtualPadState;
type Route = ((u64,u64,u64,u64), ScopedAxisTuning);

#[derive(Default)]
pub(super) struct StickGate {
    route: Option<Route>,
    // Source-specific release witnesses, not a timeout or the zeroed output.
    armed: [bool; 2],
    retired: [bool; 2],
    // Reacquisition cannot widen the release zone of the retired route.
    release_limit: [Option<f32>; 2],
    response: [Option<haptics::StickCurveConfig>; 2],
}
impl StickGate {
    pub(super) fn has_boundary(&self) -> bool {
        self.route.is_some() || self.retired.iter().any(|&v| v)
    }
    pub(super) fn revoke(&mut self) {
        if self.route.take().is_some() { self.retired=[true;2]; }
        self.armed=[false;2];
    }

    fn carry_release_limit(&mut self, side: usize, current: f32) -> f32 {
        let limit = self.release_limit[side].map_or(current, |previous| previous.min(current));
        self.release_limit[side] = Some(limit);
        limit
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn project(&mut self, route: Option<Route>, raw: [i16;4],
        calibration: &PadCalibration, ergonomics: &haptics::ControllerErgonomicsProfile,
        game_deadzone: Option<f32>, menu: u8, original: &VirtualPadState, output: &mut VirtualPadState) {
        let route=route.filter(|(_,t)|t.valid() && t.stick_adjusted());
        let original_pairs=[[original.lx,original.ly],[original.rx,original.ry]];
        let cal=calibration.clamped();
        let deadzone=core::array::from_fn::<_,2,_>(|i| {
            let (dead,curve)=if i==0 {(cal.left_deadzone,ergonomics.left_stick)}
                else {(cal.right_deadzone,ergonomics.right_stick)};
            let base=game_deadzone.unwrap_or_else(||dead.max(curve.clamped().inner_deadzone));
            // A newly smaller explicit deadzone cannot make an old held
            // deflection look centered merely because the old curve zeroed it.
            let side=if i==0{NativeStickSide::Left}else{NativeStickSide::Right};
            route.and_then(|(_,t)|t.stick(side).deadzone_pct)
                .map_or(base,|pct|base.min(f32::from(pct)/100.0)).clamp(0.0,0.5)
        });
        let centered = |i: usize, limit: f32| {
            let magnitude=(f32::from(raw[2*i])/32767.0).hypot(f32::from(raw[2*i+1])/32767.0);
            original_pairs[i]==[0,0] && magnitude<=limit
        };
        let mut out=[[output.lx,output.ly],[output.rx,output.ry]];
        let Some(route)=route else {
            self.revoke();
            for i in 0..2 {
                if self.retired[i] {
                    out[i]=[0,0];
                    let limit = self.carry_release_limit(i, deadzone[i]);
                    self.retired[i]=!centered(i, limit) || menu&(1<<i)!=0;
                }
                if !self.retired[i] {
                    self.release_limit[i] = None;
                }
            }
            put(output,out);
            return;
        };
        if self.route!=Some(route) {
            self.route=Some(route);self.armed=[false;2];self.retired=[false;2];
        }
        let tuning=route.1;
        out=[[0;2];2];
        for side in [NativeStickSide::Left,NativeStickSide::Right] {
            let i=side.index();
            let config=tuning.stick(side);
            let (dead,mut curve)=if i==0 {(cal.left_deadzone,ergonomics.left_stick)}
                else {(cal.right_deadzone,ergonomics.right_stick)};
            if let Some(c)=config.curve { curve.curve=c; }
            let dz=config.deadzone_pct.map(|pct| f32::from(pct)/100.0).or(game_deadzone);
            let response = super::configured_stick_response(dead, curve, dz).clamped();
            // The effective radial mapping can change without replacing the scoped route.
            // Retire only the changed source and keep its previous physical release limit.
            if self.response[i].is_some_and(|previous| previous != response) {
                self.armed[i] = false;
            }
            self.response[i] = Some(response);
            let limit = self.carry_release_limit(i, deadzone[i]);
            let Some(target)=config.mode.target(side) else { self.armed[i]=false; continue; };
            // Menu captures the physical source and reserves its own output
            // axis: swapping cannot leak either into/out of the menu.
            if menu & ((1<<i)|(1<<target)) != 0 {
                self.armed[i]=false;continue;
            }
            if !self.armed[i] {
                self.armed[i]=centered(i, limit);
                if self.armed[i] {
                    // Keep the admitted route's own threshold for its next retirement.
                    self.release_limit[i] = Some(deadzone[i]);
                }
                continue;
            }
            self.release_limit[i] = Some(deadzone[i]);
            // With no explicit curve/deadzone, retain exact old quantized pair
            // and old right gain/Y arithmetic. A changed source is shaped once
            // from raw, never through a second radial curve.
            let input=if config.curve.is_none() && config.deadzone_pct.is_none() {
                original_pairs[i]
            } else {
                let (x,y)=apply_stick_ergonomics(
                    (f32::from(raw[2*i])/32767.0).clamp(-1.0,1.0),
                    (f32::from(raw[2*i+1])/32767.0).clamp(-1.0,1.0),dead,curve,dz);
                let q=|v:f32| (v.clamp(-1.0,1.0)*32767.0).round() as i16;
                [q(x),q(y)]
            };
            let transform=|value:i16,invert:bool| {
                let n=i32::from(value)*i32::from(tuning.stick_gain(side))*(if invert{-1}else{1})/100;
                n.clamp(-32767,32767) as i16
            };
            out[target]=[transform(input[0],config.invert_x),transform(input[1],tuning.stick_invert_y(side))];
        }
        put(output,out);
    }
}
fn put(state:&mut VirtualPadState,pairs:[[i16;2];2]) {
    [state.lx,state.ly]=pairs[0];[state.rx,state.ry]=pairs[1];
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input_config::NativeStickMode;

    #[test]
    fn w52_analog_swap_disable_menu_revoke_and_held_generation() {
        let mut t=ScopedAxisTuning::default();
        t.left_stick.mode=NativeStickMode::OtherStick;
        t.right_stick.mode=NativeStickMode::OtherStick;
        t.left_stick.invert_x=true;
        t.right_stick_gain_pct=150;t.right_stick_invert_y=true;
        let held=VirtualPadState{lx:4000,ly:2000,rx:10000,ry:-5000,buttons:8,..Default::default()};
        let center=VirtualPadState::default();
        let mut out=held;
        let mut gate=StickGate::default();
        let cal=PadCalibration::default();let ergo=haptics::ControllerErgonomicsProfile::default();
        let sample=|route,base:&VirtualPadState,menu,gate:&mut StickGate,out:&mut VirtualPadState| {
            *out=*base;
            gate.project(route,[base.lx,base.ly,base.rx,base.ry],&cal,&ergo,None,menu,base,out);
            [out.lx,out.ly,out.rx,out.ry]
        };
        let lease=Some(((1,2,3,4),t));
        assert_eq!(sample(lease,&held,0,&mut gate,&mut out),[0;4]);
        assert_eq!(sample(lease,&center,0,&mut gate,&mut out),[0;4]);
        assert_eq!(sample(lease,&held,0,&mut gate,&mut out),[15000,7500,-4000,2000]);
        assert_eq!(out.buttons,8);
        assert_eq!(sample(lease,&held,1,&mut gate,&mut out),[0;4]);
        assert_eq!(sample(lease,&held,0,&mut gate,&mut out),[0;4]);
        sample(lease,&center,0,&mut gate,&mut out);
        assert_eq!(sample(lease,&held,0,&mut gate,&mut out),[15000,7500,-4000,2000]);
        assert_eq!(sample(Some(((1,2,3,5),t)),&held,0,&mut gate,&mut out),[0;4]);
        assert_eq!(sample(None,&held,0,&mut gate,&mut out),[0;4]);
        assert_eq!(sample(None,&held,0,&mut gate,&mut out),[0;4]);
        sample(None,&center,0,&mut gate,&mut out);
        assert_eq!(sample(None,&held,0,&mut gate,&mut out),[4000,2000,10000,-5000]);
        t.right_stick.mode=NativeStickMode::Disabled;
        let lease=Some(((1,2,3,6),t));
        sample(lease,&center,0,&mut gate,&mut out);
        assert_eq!(sample(lease,&held,0,&mut gate,&mut out),[0,0,-4000,2000]);
    }

    #[test]
    fn m26h_wider_replacement_or_cleared_route_cannot_reuse_a_held_axis() {
        let cal = PadCalibration::default();
        let ergo = haptics::ControllerErgonomicsProfile::default();
        for side in [NativeStickSide::Left, NativeStickSide::Right] {
            let i = side.index();
            for clear in [false, true] {
                for sign in [-1i16, 1] {
                    let mut old = ScopedAxisTuning::default();
                    old.stick_mut(side).deadzone_pct = Some(0);
                    let old = Some(((1, 2, 3, 4), old));
                    let mut next = ScopedAxisTuning::default();
                    next.stick_mut(side).deadzone_pct = Some(30);
                    next.stick_mut(side).invert_x = true;
                    next.set_stick_invert_y(side, true);
                    let next = (!clear).then_some(((1, 2, 3, 5), next));
                    let mut gate = StickGate::default();
                    let mut sample = |route, x: i16, y: i16, menu| {
                        let mut raw = [0; 4];
                        raw[2*i] = x;
                        raw[2*i+1] = y;
                        let q = |v: f32| (v*32767.0).round() as i16;
                        let (bx, by) = apply_stick_ergonomics(f32::from(x)/32767.0,
                            f32::from(y)/32767.0, if i==0 {cal.left_deadzone} else {cal.right_deadzone},
                            if i==0 {ergo.left_stick} else {ergo.right_stick}, None);
                        let mut base = VirtualPadState::default();
                        if i==0 { (base.lx,base.ly)=(q(bx),q(by)); } else { (base.rx,base.ry)=(q(bx),q(by)); }
                        let mut out = base;
                        gate.project(route, raw, &cal, &ergo, None, menu, &base, &mut out);
                        if i==0 {[out.lx,out.ly]} else {[out.rx,out.ry]}
                    };
                    assert_eq!(sample(old, 0, 0, 0), [0,0]);
                    let low = sample(old, sign*1000, -sign*1000, 0);
                    assert_eq!([low[0].signum(), low[1].signum()], [sign,-sign]);
                    // Without returning to the old neutral zone, the same physical
                    // stroke first appears centered under the replacement and then grows.
                    assert_eq!(sample(next, sign*1000, -sign*1000, 0), [0,0]);
                    assert_eq!(sample(next, sign*15000, -sign*15000, 0), [0,0]);
                    assert_eq!(sample(next, 0, 0, 1<<i), [0,0]);
                    assert_eq!(sample(next, sign*15000, -sign*15000, 0), [0,0]);
                    assert_eq!(sample(next, 0, 0, 0), [0,0]);
                    let actual = sample(next, sign*15000, -sign*15000, 0);
                    let polarity = if clear { sign } else { -sign };
                    assert_eq!([actual[0].signum(), actual[1].signum()], [polarity, -polarity]);
                }
            }
        }
    }

    #[test]
    fn w52_analog_radial_curve_and_deadzone_from_raw_not_double_gain() {
        use haptics::StickResponseCurve;
        let mut t=ScopedAxisTuning::default();
        t.right_stick.curve=Some(StickResponseCurve::Linear);
        t.left_stick.deadzone_pct=Some(50);
        t.left_stick_gain_pct=200;
        t.right_stick_gain_pct=200;
        let cal=PadCalibration::default(); let ergo=haptics::ControllerErgonomicsProfile::default();
        let raw=[10000,10000,23000,23000];
        let old=VirtualPadState{lx:8000,ly:8000,rx:18000,ry:18000,..Default::default()};
        let mut gate=StickGate::default(); let mut out=VirtualPadState::default();
        let lease=Some(((1,1,1,1),t));
        let mut no_dead=t;
        no_dead.left_stick.deadzone_pct=Some(0);
        let no_dead_lease=Some(((1,1,1,2),no_dead));
        let apparent_center=VirtualPadState::default();
        gate.project(no_dead_lease,[200,0,0,0],&cal,&ergo,None,0,&apparent_center,&mut out);
        gate.project(no_dead_lease,[10000,0,0,0],&cal,&ergo,None,0,&old,&mut out);
        assert_eq!([out.lx,out.ly],[0,0]);
        gate.project(lease,[0;4],&cal,&ergo,None,0,&VirtualPadState::default(),&mut out);
        gate.project(lease,raw,&cal,&ergo,None,0,&old,&mut out);
        assert_eq!([out.lx,out.ly],[0,0]); // radial 0.431 < 0.50
        assert_eq!([out.rx,out.ry],[32767,32767]);
    }

    #[test]
    fn w52_stick_retirement_keeps_narrower_old_release_zone_across_wider_layers() {
        let mut narrow = ScopedAxisTuning::default();
        narrow.left_stick.deadzone_pct = Some(0);
        let mut wide = narrow;
        wide.left_stick.deadzone_pct = Some(30);
        let narrow = Some(((1, 2, 3, 4), narrow));
        let wide = Some(((1, 2, 3, 5), wide));
        let cal = PadCalibration::default();
        let ergo = haptics::ControllerErgonomicsProfile::default();
        let neutral = VirtualPadState::default();
        let held = VirtualPadState { lx: 20000, rx: 20000, ..neutral };
        for intermediate in [None, wide] {
            let mut gate = StickGate::default();
            let mut sample = |route, raw, original: VirtualPadState| {
                let mut out = original;
                gate.project(route, raw, &cal, &ergo, Some(0.10), 0, &original, &mut out);
                [out.lx, out.rx]
            };
            assert_eq!(sample(narrow, [0; 4], neutral), [0, 0]);
            assert!(sample(narrow, [24000, 0, 24000, 0], held)[0] > 0);

            // Global calibration reports left zero at raw 200, but the
            // previous explicit 0% deadzone has not seen physical center.
            let apparent_center = VirtualPadState { rx: held.rx, ..neutral };
            assert_eq!(sample(intermediate, [200, 0, 24000, 0], apparent_center)[0], 0);
            assert_eq!(sample(intermediate, [24000, 0, 24000, 0], held)[0], 0);
            // Preserve the narrower limit even across another layer change.
            assert_eq!(sample(wide, [200, 0, 0, 0], neutral), [0, 0]);
            let [left, right] = sample(wide, [24000, 0, 24000, 0], held);
            assert_eq!(left, 0);
            assert_eq!(right, held.rx); // each physical source has its own witness
            assert_eq!(sample(wide, [0, 0, 24000, 0], apparent_center), [0, held.rx]);
            assert!(sample(wide, [24000, 0, 24000, 0], held)[0] > 0);
        }
    }

    #[test]
    fn m46d_same_route_response_edit_retires_diagonal_until_actual_center() {
        use super::super::{configured_stick_response, stick_ring::RingGate, NativeSource};
        let mut tune = ScopedAxisTuning::default();
        tune.left_stick_gain_pct = 125;
        let route = Some(((1, 2, 3, 4), tune));
        let cal = PadCalibration::default();
        let old = haptics::ControllerErgonomicsProfile::default();
        let mut edited = old.clone();
        edited.left_stick.inner_deadzone = 0.42;
        edited.left_stick.outer_deadzone = 1.0;
        let mut equivalent = edited.clone();
        equivalent.left_stick.anti_deadzone = -0.0;
        let mut axes = StickGate::default();
        let mut rings = RingGate::default();
        let [left, right] = NativeSource::RINGS.map(NativeSource::bit);
        let mut poll = |raw: [i16; 4], profile: &haptics::ControllerErgonomicsProfile, menu| {
            let q = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            let shape = |x, y, dead, curve| {
                let (x, y) = apply_stick_ergonomics(
                    f32::from(x) / 32767.0, f32::from(y) / 32767.0, dead, curve, None,
                );
                [q(x), q(y)]
            };
            let l = shape(raw[0], raw[1], cal.left_deadzone, profile.left_stick);
            let r = shape(raw[2], raw[3], cal.right_deadzone, profile.right_stick);
            let original = VirtualPadState { lx: l[0], ly: l[1], rx: r[0], ry: r[1],
                buttons: 8, ..Default::default() };
            let mut out = original;
            axes.project(route, raw, &cal, profile, None, menu, &original, &mut out);
            let response = [
                configured_stick_response(cal.left_deadzone, profile.left_stick, None),
                configured_stick_response(cal.right_deadzone, profile.right_stick, None),
            ];
            let digital = rings.sample_with_response(raw, [l, r], left | right, menu, false, response);
            assert_eq!([out.rx, out.ry], r);
            assert_eq!(out.buttons, original.buttons);
            ([out.lx, out.ly], digital)
        };
        let held = [22000, -22000, 30000, 0];
        let right_only = [0, 0, 30000, 0];
        assert_eq!(poll([0; 4], &old, 0), ([0, 0], (0, left | right)));
        let (analogue, digital) = poll(held, &old, 0);
        assert!(analogue[0] > 0 && analogue[1] < 0);
        assert_eq!(digital, (left | right, 0));
        // The effective curve changes while the admitted route and raw sample do not.
        assert_eq!(poll(held, &edited, 0), ([0, 0], (right, left)));
        // An absent/neutral Y must not make the still-deflected X look centered.
        // The wider new deadzone makes this pair look zero in the output only.
        assert_eq!(poll([11000, 0, 30000, 0], &edited, 0), ([0, 0], (right, left)));
        assert_eq!(poll(held, &edited, 0), ([0, 0], (right, left)));
        assert_eq!(poll(right_only, &edited, 1), ([0, 0], (right, left)));
        assert_eq!(poll(held, &edited, 0), ([0, 0], (right, left)));
        assert_eq!(poll(right_only, &edited, 0), ([0, 0], (right, left)));
        let (fresh, digital) = poll(held, &edited, 0);
        assert!(fresh[0] > 0 && fresh[1] < 0);
        assert_eq!(digital, (left | right, 0));
        assert_eq!(poll(held, &equivalent, 0), (fresh, digital));
        assert_eq!(poll(right_only, &edited, 0), ([0, 0], (right, 0)));
    }

    #[test]
    fn m48x_saved_dual_axes_preserve_boundary_polarity_and_sparse_precision() {
        use haptics::StickResponseCurve;
        let mut tuning = ScopedAxisTuning::default();
        tuning.left_stick.deadzone_pct = Some(0);
        tuning.left_stick.curve = Some(StickResponseCurve::Linear);
        tuning.left_stick.invert_x = true;
        tuning.right_stick.deadzone_pct = Some(50);
        tuning.set_stick_gain(NativeStickSide::Left, 25);
        tuning.set_stick_gain(NativeStickSide::Right, 200);
        tuning.set_stick_invert_y(NativeStickSide::Right, true);

        let saved = serde_json::to_value(tuning).unwrap();
        assert_eq!(saved["left_stick"]["deadzone_pct"], 0);
        assert_eq!(saved["right_stick"]["deadzone_pct"], 50);
        let decoded: ScopedAxisTuning = serde_json::from_value(saved.clone()).unwrap();
        assert_eq!(decoded, tuning);
        assert_eq!(serde_json::to_value(decoded).unwrap(), saved);
        assert!(decoded.valid());
        let mut out_of_range = saved.clone();
        out_of_range["right_stick"]["deadzone_pct"] = 51.into();
        assert!(!serde_json::from_value::<ScopedAxisTuning>(out_of_range).unwrap().valid());
        let mut nonnumeric = saved;
        nonnumeric["left_stick"]["deadzone_pct"] = "NaN".into();
        assert!(serde_json::from_value::<ScopedAxisTuning>(nonnumeric).is_err());
        let mut invalid_gain = decoded;
        invalid_gain.set_stick_gain(NativeStickSide::Left, 24);
        assert!(!invalid_gain.valid());
        invalid_gain.set_stick_gain(NativeStickSide::Left, 201);
        assert!(!invalid_gain.valid());

        let calibration = PadCalibration::default();
        let ergonomics = haptics::ControllerErgonomicsProfile::default();
        let mut gate = StickGate::default();
        let mut sample = |raw: [i16; 4]| {
            let q = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            let shaped = |i: usize, dead, profile| {
                let normalize = |v| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
                let (x, y) = apply_stick_ergonomics(
                    normalize(raw[2 * i]), normalize(raw[2 * i + 1]), dead, profile, None,
                );
                [q(x), q(y)]
            };
            let [lx, ly] = shaped(0, calibration.left_deadzone, ergonomics.left_stick);
            let [rx, ry] = shaped(1, calibration.right_deadzone, ergonomics.right_stick);
            let base = VirtualPadState { lx, ly, rx, ry, buttons: 8, lt: 77, rt: 105 };
            let mut out = base;
            gate.project(Some(((1, 2, 3, 4), decoded)), raw, &calibration, &ergonomics,
                None, 0, &base, &mut out);
            assert_eq!((out.buttons, out.lt, out.rt), (8, 77, 105));
            [out.lx, out.ly, out.rx, out.ry]
        };
        assert_eq!(sample([i16::MAX, 0, 0, i16::MIN]), [0; 4]); // no release yet
        assert_eq!(sample([0; 4]), [0; 4]);
        assert_eq!(sample([i16::MAX, 0, 0, -16383]), [-8191, 0, 0, 0]);
        let outside = sample([i16::MAX, 0, 0, -16384]);
        assert_eq!(outside[..3], [-8191, 0, 0]);
        assert!(outside[3] > 0);
        assert_eq!(sample([i16::MIN, 0, 0, i16::MIN]), [8191, 0, 0, 32767]);
        assert_eq!(sample([0; 4]), [0; 4]);
    }

    #[test]
    fn m48x_nonfinite_calibration_and_curve_keep_the_same_admitted_axes() {
        let mut tuning = ScopedAxisTuning::default();
        tuning.left_stick_gain_pct = 150;
        tuning.right_stick.invert_x = true;
        let route = Some(((1, 2, 3, 4), tuning));
        let normal_calibration = PadCalibration::default();
        let normal_profile = haptics::ControllerErgonomicsProfile::default();
        let mut gate = StickGate::default();
        let mut sample = |raw: [i16; 4], cal: &PadCalibration,
                          profile: &haptics::ControllerErgonomicsProfile| {
            let q = |v: f32| (v.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            let sanitized = cal.clamped();
            let shape = |i: usize, dead, curve| {
                let (x, y) = apply_stick_ergonomics(f32::from(raw[2 * i]) / 32767.0,
                    f32::from(raw[2 * i + 1]) / 32767.0, dead, curve, None);
                [q(x), q(y)]
            };
            let [lx, ly] = shape(0, sanitized.left_deadzone, profile.left_stick);
            let [rx, ry] = shape(1, sanitized.right_deadzone, profile.right_stick);
            let base = VirtualPadState { lx, ly, rx, ry, ..Default::default() };
            let mut out = base;
            gate.project(route, raw, cal, profile, None, 0, &base, &mut out);
            [out.lx, out.ly, out.rx, out.ry]
        };
        assert_eq!(sample([0; 4], &normal_calibration, &normal_profile), [0; 4]);
        let held = [18000, -9000, -20000, 8000];
        let nominal = sample(held, &normal_calibration, &normal_profile);
        assert_eq!(nominal.map(i16::signum), [1, -1, 1, 1]);
        // Non-finite device data is normalized to the same effective values.
        // It must not look like a response edit and erase the admitted stroke.
        for malformed in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let cal = PadCalibration {
                left_deadzone: malformed, right_deadzone: malformed, ..normal_calibration
            };
            let mut profile = normal_profile.clone();
            profile.left_stick.inner_deadzone = malformed;
            profile.left_stick.outer_deadzone = malformed;
            profile.right_stick.anti_deadzone = malformed;
            assert_eq!(sample(held, &cal, &profile), nominal);
            assert_eq!(sample([0; 4], &cal, &profile), [0; 4]);
        }
        assert_eq!(sample(held, &normal_calibration, &normal_profile), nominal);
    }
    #[test]
    fn m49v_scoped_curve_preserves_raw_drift_outer_saturation_and_response_edit() {
        use haptics::{StickCurveConfig, StickResponseCurve};
        let cal = PadCalibration { left_deadzone: 0.15, right_deadzone: 0.25, ..Default::default() };
        let mut ergo = haptics::ControllerErgonomicsProfile::default();
        ergo.left_stick = StickCurveConfig { inner_deadzone: 0.12, outer_deadzone: 0.50,
            anti_deadzone: 0.20, curve: StickResponseCurve::Linear };
        ergo.right_stick = StickCurveConfig { inner_deadzone: 0.12, outer_deadzone: 0.75,
            anti_deadzone: 0.10, curve: StickResponseCurve::Linear };
        let mut tuning = ScopedAxisTuning::default();
        tuning.left_stick.deadzone_pct = Some(15);
        tuning.left_stick.curve = Some(StickResponseCurve::Aggressive);
        let route = |generation| Some(((1, 2, 3, generation), tuning));
        let mut gate = StickGate::default();
        let mut poll = |profile: &haptics::ControllerErgonomicsProfile, generation, raw: [i16; 4]| {
            let v = |n| (f32::from(n) / 32767.0).clamp(-1.0, 1.0);
            let q = |n: f32| (n.clamp(-1.0, 1.0) * 32767.0).round() as i16;
            // The existing calibrated pair is the actual downstream input. A
            // scoped curve override must instead shape the raw vector once.
            let (bx, by) = apply_stick_ergonomics(v(raw[0]), v(raw[1]), cal.left_deadzone,
                profile.left_stick, Some(0.25));
            let (rx, ry) = apply_stick_ergonomics(v(raw[2]), v(raw[3]), cal.right_deadzone,
                profile.right_stick, Some(0.25));
            let base = VirtualPadState { lx: q(bx), ly: q(by), rx: q(rx), ry: q(ry),
                buttons: 8, lt: 37, rt: 61 };
            let mut out = base;
            gate.project(route(generation), raw, &cal, profile, Some(0.25), 0, &base, &mut out);
            assert_eq!((out.buttons, out.lt, out.rt), (8, 37, 61));
            [out.lx, out.ly, out.rx, out.ry]
        };

        for sign in [-1i16, 1] {
            let pos = if sign < 0 { i16::MIN } else { i16::MAX };
            let generation = if sign < 0 { 4 } else { 5 };
            assert_eq!(poll(&ergo, generation, [0; 4]), [0; 4]);
            // Closest representable raw samples on either side of 15%.
            // In the base calibrated pair, both are still inside 25%.
            assert_eq!(poll(&ergo, generation, [4915 * sign, 0, 0, 0]), [0; 4]);
            let edge = poll(&ergo, generation, [4916 * sign, 0, 0, 0]);
            assert_eq!(edge[0].signum(), sign);
            assert!(edge[0].abs() >= 6553); // anti-deadzone floor, not a second deadzone
            assert_eq!(edge[1..], [0; 3]);
            let high = poll(&ergo, generation, [17000 * sign, 0, 25000 * sign, 0]);
            assert_eq!(high, [32767 * sign, 0, 32767 * sign, 0]);
            let saturated = poll(&ergo, generation, [pos, 0, pos, 0]);
            assert_eq!(saturated, high);
            let diag = poll(&ergo, generation, [24000 * sign, -24000 * sign, pos, 0]);
            assert_eq!([diag[0].signum(), diag[1].signum()], [sign, -sign]);
            assert!((f32::from(diag[0]).hypot(f32::from(diag[1])) - 32767.0).abs() <= 1.0);
            assert_eq!(diag[2], 32767 * sign);

            // Outer curve edit only, same inner deadzone and same route.
            // Held left axis is retired until a real center within its
            // existing raw limit; the right saturation remains untouched.
            let mut edited = ergo.clone();
            edited.left_stick.outer_deadzone = 0.75;
            assert_eq!(poll(&edited, generation, [pos, 0, pos, 0]), [0, 0, 32767 * sign, 0]);
            assert_eq!(poll(&edited, generation, [4916 * sign, 0, pos, 0]), [0, 0, 32767 * sign, 0]);
            assert_eq!(poll(&edited, generation, [4915 * sign, 0, pos, 0]), [0, 0, 32767 * sign, 0]);
            assert_eq!(poll(&edited, generation, [pos, 0, pos, 0]), saturated);
            // New device generation takes a new release from both sources.
            assert_eq!(poll(&edited, generation + 10, [pos, 0, pos, 0]), [0; 4]);
            assert_eq!(poll(&edited, generation + 10, [0; 4]), [0; 4]);
            assert_eq!(poll(&edited, generation + 10, [pos, 0, pos, 0]), saturated);
        }
    }

    #[test]
    fn m54j_saved_pair_curve_polarity_cancel_and_device_handoff_use_raw_once() {
        use crate::input_config::{NativeAxisGroup,NativeStickMode};
        use haptics::{StickCurveConfig,StickResponseCurve};
        use NativeStickSide::{Left,Right};
        let scope=serde_json::json!({"scope_version":2,"owner":76561197960265729u64,"login_epoch":7,
            "account":1,"game":42,"choice":"Auto","layout_sha256":"a".repeat(64),
            "copy_sha256":"b".repeat(64),"device":{"id":"fixture-A","backend":"SDL3","vendor":1,"product":2,
            "generation":7,"epoch":"fixture"},"set":"combat","index":0});
        let mut replaced=scope.clone();
        replaced["device"]["id"]="fixture-B".into();replaced["device"]["generation"]=8.into();
        let app=42;
        let cal=PadCalibration{left_deadzone:0.18,right_deadzone:0.23,..Default::default()};
        let mut ergo=haptics::ControllerErgonomicsProfile::default();
        ergo.left_stick=StickCurveConfig{inner_deadzone:0.19,outer_deadzone:0.90,anti_deadzone:0.08,curve:StickResponseCurve::Relaxed};
        ergo.right_stick=StickCurveConfig{inner_deadzone:0.24,outer_deadzone:0.83,anti_deadzone:0.07,curve:StickResponseCurve::Wide};
        let q=|v:f32| (v.clamp(-1.,1.)*32767.).round() as i16;
        let norm=|v:i16| (f32::from(v)/32767.).clamp(-1.,1.);
        let base_pair=|raw:[i16;4]| {
            let (lx,ly)=apply_stick_ergonomics(norm(raw[0]),norm(raw[1]),cal.left_deadzone,ergo.left_stick,Some(0.27));
            let (rx,ry)=apply_stick_ergonomics(norm(raw[2]),norm(raw[3]),cal.right_deadzone,ergo.right_stick,Some(0.27));
            VirtualPadState{lx:q(lx),ly:q(ly),rx:q(rx),ry:q(ry),buttons:8,lt:37,rt:61}
        };
        let expected=|raw:[i16;4],t:ScopedAxisTuning| {
            let base=base_pair(raw);
            let mut out=[0i16;4];
            for side in [Left,Right] {
                let i=side.index();let opt=t.stick(side);
                let (dead,mut profile)=if i==0{(cal.left_deadzone,ergo.left_stick)}else{(cal.right_deadzone,ergo.right_stick)};
                if let Some(curve)=opt.curve {profile.curve=curve;}
                let pair=if opt.curve.is_none()&&opt.deadzone_pct.is_none(){
                    if i==0{[base.lx,base.ly]}else{[base.rx,base.ry]}
                }else{
                    let (x,y)=apply_stick_ergonomics(norm(raw[2*i]),norm(raw[2*i+1]),dead,profile,
                        opt.deadzone_pct.map(|pct|f32::from(pct)/100.).or(Some(0.27)));
                    [q(x),q(y)]
                };
                let gain=i32::from(t.stick_gain(side));
                let scale=|v:i16,invert:bool| (i32::from(v)*gain*(if invert{-1}else{1})/100).clamp(-32767,32767) as i16;
                if let Some(target)=opt.mode.target(side){
                    out[2*target]=scale(pair[0],opt.invert_x);out[2*target+1]=scale(pair[1],t.stick_invert_y(side));
                }
            }
            out
        };
        let sample=|gate:&mut StickGate,route,raw:[i16;4]| {
            let base=base_pair(raw);let mut out=base;
            gate.project(route,raw,&cal,&ergo,Some(0.27),0,&base,&mut out);
            assert_eq!((out.buttons,out.lt,out.rt),(8,37,61));
            [out.lx,out.ly,out.rx,out.ry]
        };
        for lc in StickResponseCurve::ALL {
        for rc in StickResponseCurve::ALL {
            let empty=ScopedAxisTuning::default();
            let mut t=empty;
            t.left_stick.mode=NativeStickMode::OtherStick;t.right_stick.mode=NativeStickMode::OtherStick;
            t.left_stick.deadzone_pct=Some(12);t.right_stick.deadzone_pct=Some(22);
            t.left_stick.curve=Some(lc);t.right_stick.curve=Some(rc);
            t.left_stick.invert_x=true;t.set_stick_invert_y(Left,true);t.set_stick_invert_y(Right,true);
            t.set_stick_gain(Left,135);t.set_stick_gain(Right,75);
            let mut rows=vec![];
            assert!(t.valid()&&NativeAxisGroup::set(app,&mut rows,&scope,empty,t));
            let wire=serde_json::to_vec(&rows).unwrap();
            let mut rows:Vec<NativeAxisGroup>=serde_json::from_slice(&wire).unwrap();
            let saved=NativeAxisGroup::desired(app,&rows,&scope).unwrap();
            assert_eq!(saved,t);
            let mut gate=StickGate::default();
            let lease=Some(((1,2,3,7),saved));
            let held=[13000,-16000,-18000,14500];
            assert_eq!(sample(&mut gate,lease,held),[0;4]);
            assert_eq!(sample(&mut gate,lease,[0;4]),[0;4]);
            let drift=[4000,0,7300,0]; // both above scoped, both below base 27%.
            let base=base_pair(drift);
            assert_eq!([base.lx,base.ly,base.rx,base.ry],[0;4]);
            let single=sample(&mut gate,lease,drift);
            assert_eq!(single,expected(drift,saved));assert!(single[0]>0&&single[2]<0);
            for raw in [held,[-13000,16000,18000,-14500],
                [32767,-32768,-32768,32767],[5000,14500,0,-30000]] {
                assert_eq!(sample(&mut gate,lease,raw),expected(raw,saved),"once-shaped raw and exact source polarity");
            }
            let mut draft=saved;draft.left_stick.invert_x=false;draft.right_stick.curve=None;
            draft.right_stick.deadzone_pct=None;
            // Cancel: no CAS, no runtime release reset or output change.
            assert_ne!(draft,saved);assert_eq!(NativeAxisGroup::desired(app,&rows,&scope),Some(saved));
            assert_eq!(sample(&mut gate,lease,held),expected(held,saved));
            // New same-name endpoint has its own config; old proposal cannot migrate.
            assert_eq!(NativeAxisGroup::desired(app,&rows,&replaced),Some(empty));
            assert!(!NativeAxisGroup::set(app,&mut rows,&replaced,saved,draft));
            assert_eq!(serde_json::to_vec(&rows).unwrap(),wire);
            let mut next=empty;
            next.left_stick.mode=NativeStickMode::OtherStick;next.right_stick.mode=NativeStickMode::OtherStick;
            next.left_stick.deadzone_pct=Some(35);next.left_stick.curve=Some(StickResponseCurve::ExtraWide);
            next.right_stick.curve=Some(StickResponseCurve::Aggressive); // inherit game deadzone
            next.set_stick_gain(Left,80);next.set_stick_invert_y(Left,true);
            assert!(NativeAxisGroup::set(app,&mut rows,&replaced,empty,next));
            let new=NativeAxisGroup::desired(app,&rows,&replaced).unwrap();assert_eq!(new,next);
            let new_route=Some(((1,2,3,8),new));
            assert_eq!(sample(&mut gate,None,held),[0;4]);
            assert_eq!(sample(&mut gate,new_route,held),[0;4]);
            assert_eq!(sample(&mut gate,new_route,[5000,0,held[2],held[3]]),[0;4],
                "new wider deadzone alone cannot rearm old non-centered raw");
            assert_eq!(sample(&mut gate,new_route,held),[0;4],"an almost-center on the old source cannot arm the new route");
            assert_eq!(sample(&mut gate,new_route,[0,0,held[2],held[3]]),[0;4]);
            let mixed=sample(&mut gate,new_route,held);
            assert_eq!(mixed[..2],[0,0]);assert_eq!(mixed[2..],expected(held,new)[2..]);
            let one_center=[held[0],held[1],0,0];
            assert_eq!(sample(&mut gate,new_route,one_center),expected(one_center,new));
            assert_eq!(sample(&mut gate,new_route,held),expected(held,new));
            assert_eq!(NativeAxisGroup::desired(app,&rows,&scope),Some(saved));
        }}
    }
}
