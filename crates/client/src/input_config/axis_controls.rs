//! Sparse per-source native stick choices, encoded in the existing scoped CAS.
use super::ScopedAxisTuning;
use crate::pads::haptics::StickResponseCurve;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeStickMode {
    #[default]
    Inherit,
    Disabled,
    OtherStick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NativeStickSide { Left, Right }
impl NativeStickSide {
    pub fn index(self) -> usize { if self == Self::Left { 0 } else { 1 } }
}
impl NativeStickMode {
    pub fn target(self, source: NativeStickSide) -> Option<usize> {
        match self {
            Self::Inherit => Some(source.index()),
            Self::Disabled => None,
            Self::OtherStick => Some(1 - source.index()),
        }
    }
    fn is_inherit(&self) -> bool { *self == Self::Inherit }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NativeStickOptions {
    #[serde(skip_serializing_if = "NativeStickMode::is_inherit")]
    pub mode: NativeStickMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub deadzone_pct: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub curve: Option<StickResponseCurve>,
    #[serde(skip_serializing_if = "is_false")]
    pub invert_x: bool,
}
impl NativeStickOptions {
    pub fn is_default(&self) -> bool { *self == Self::default() }
    fn valid(self) -> bool { self.deadzone_pct.is_none_or(|v| v <= 50) }
}
pub(super) fn unity_gain() -> u16 { 100 }
pub(super) fn is_unity_gain(value: &u16) -> bool { *value == 100 }
pub(super) fn is_false(value: &bool) -> bool { !*value }

impl ScopedAxisTuning {
    pub fn stick(self, side: NativeStickSide) -> NativeStickOptions {
        match side { NativeStickSide::Left => self.left_stick, NativeStickSide::Right => self.right_stick }
    }
    pub fn stick_mut(&mut self, side: NativeStickSide) -> &mut NativeStickOptions {
        match side { NativeStickSide::Left => &mut self.left_stick, NativeStickSide::Right => &mut self.right_stick }
    }
    pub fn stick_gain(self, side: NativeStickSide) -> u16 {
        match side { NativeStickSide::Left => self.left_stick_gain_pct, NativeStickSide::Right => self.right_stick_gain_pct }
    }
    pub fn stick_invert_y(self, side: NativeStickSide) -> bool {
        match side { NativeStickSide::Left => self.left_stick_invert_y, NativeStickSide::Right => self.right_stick_invert_y }
    }
    pub fn set_stick_gain(&mut self, side: NativeStickSide, value: u16) {
        match side { NativeStickSide::Left => self.left_stick_gain_pct=value, NativeStickSide::Right=>self.right_stick_gain_pct=value }
    }
    pub fn set_stick_invert_y(&mut self, side: NativeStickSide, value: bool) {
        match side { NativeStickSide::Left => self.left_stick_invert_y=value, NativeStickSide::Right=>self.right_stick_invert_y=value }
    }
    pub(super) fn sticks_valid(self) -> bool {
        let left=self.left_stick.mode.target(NativeStickSide::Left);
        let right=self.right_stick.mode.target(NativeStickSide::Right);
        self.left_stick.valid() && self.right_stick.valid() && (25..=200).contains(&self.left_stick_gain_pct)
            && (left.is_none() || right.is_none() || left != right)
    }
    /// Detect only the new dual-source behavior; a legacy right gain/Y
    /// record still uses the original right-only processing and release gate.
    pub(crate) fn stick_adjusted(self) -> bool {
        !self.left_stick.is_default() || !self.right_stick.is_default()
            || self.left_stick_gain_pct != 100 || self.left_stick_invert_y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_analog_scoped_cas_and_imu_reject_no_implicit_device_migration() {
        use super::super::{scoped_native_base,BindingChoice,NativeAxisGroup};
        use std::path::Path;
        let device=|generation|serde_json::json!({"id":"sdl-fixture","backend":"SDL3","vendor":1,
            "product":2,"generation":generation,"epoch":"fixture"});
        let scope=|generation|scoped_native_base(76561197960265729,7,42,&BindingChoice::Auto,
            &"a".repeat(64),Path::new("copy-a"),&device(generation)).unwrap();
        let a=scope(1);let b=scope(2);
        let mut imu=a.clone();imu["device"]["gyro_source"]="sdl".into();
        let prior=ScopedAxisTuning::default();
        let mut next=prior;next.left_stick_gain_pct=125;next.right_stick.invert_x=true;
        let mut scopes=vec![];
        assert!(NativeAxisGroup::set(42,&mut scopes,&a,prior,next));
        assert_eq!(NativeAxisGroup::desired(42,&scopes,&a),Some(next));
        assert_eq!(NativeAxisGroup::desired(42,&scopes,&b),Some(prior));
        assert!(!NativeAxisGroup::set(42,&mut scopes,&a,prior,prior));
        assert!(!NativeAxisGroup::set(42,&mut scopes,&imu,prior,next));
        assert_eq!(serde_json::from_value::<Vec<NativeAxisGroup>>(serde_json::to_value(&scopes).unwrap()).unwrap(),scopes);
        assert!(NativeAxisGroup::set(42,&mut scopes,&a,next,prior));
        assert!(scopes.is_empty());
    }

    #[test]
    fn m53l_axis_sparse_reset_one_physical_side_retains_other_and_legacy_pad() {
        use super::super::{scoped_native_base, BindingChoice, NativeAxisGroup};
        use NativeStickSide::{Left, Right};
        use std::path::Path;

        let device = serde_json::json!({"id":"sdl-fixture","backend":"SDL3",
            "vendor":1,"product":2,"generation":1,"epoch":"fixture"});
        let scope = scoped_native_base(76561197960265729, 7, 42, &BindingChoice::Auto,
            &"a".repeat(64), Path::new("copy-a"), &device).unwrap();
        let legacy_wire = serde_json::json!({"right_stick_gain_pct":150,
            "right_pad_gain_pct":125,"right_stick_invert_y":true,"right_pad_invert_y":true});
        let legacy: ScopedAxisTuning = serde_json::from_value(legacy_wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(legacy).unwrap(), legacy_wire);
        assert!(!legacy.stick_adjusted());
        for reset in [Left, Right] {
            let keep = if reset == Left { Right } else { Left };
            let mut groups = vec![];
            assert!(NativeAxisGroup::set(42, &mut groups, &scope, ScopedAxisTuning::default(), legacy));
            let mut left = legacy;
            left.set_stick_gain(Left, 25);
            left.set_stick_invert_y(Left, true);
            left.stick_mut(Left).invert_x = true;
            left.stick_mut(Left).deadzone_pct = Some(0);
            left.stick_mut(Left).curve = Some(StickResponseCurve::Linear);
            assert!(NativeAxisGroup::set(42, &mut groups, &scope, legacy, left));
            let mut both = left;
            both.set_stick_gain(Right, 200);
            both.set_stick_invert_y(Right, false);
            both.stick_mut(Right).invert_x = true;
            both.stick_mut(Right).deadzone_pct = Some(50);
            both.stick_mut(Right).curve = Some(StickResponseCurve::Wide);
            assert!(NativeAxisGroup::set(42, &mut groups, &scope, left, both));
            let wire = serde_json::to_value(&groups).unwrap();
            assert_eq!(wire[0]["tuning"]["left_stick"]["deadzone_pct"], 0);
            assert_eq!(wire[0]["tuning"]["left_stick"]["curve"], "linear");
            assert_eq!(wire[0]["tuning"]["right_stick"]["deadzone_pct"], 50);
            assert_eq!(wire[0]["tuning"]["right_stick_invert_y"], false);
            let mut reopened = NativeAxisGroup::from_entry(42,
                &serde_json::json!({"native_axes": wire})).unwrap();
            assert_eq!(NativeAxisGroup::desired(42, &reopened, &scope), Some(both));

            let mut restored = both;
            *restored.stick_mut(reset) = NativeStickOptions::default();
            restored.set_stick_gain(reset, 100);
            restored.set_stick_invert_y(reset, false);
            assert!(NativeAxisGroup::set(42, &mut reopened, &scope, both, restored));
            let saved = serde_json::to_value(&reopened).unwrap();
            let tuning = saved[0]["tuning"].as_object().unwrap();
            let reset_key = if reset == Left { "left_stick" } else { "right_stick" };
            assert!(!tuning.contains_key(reset_key));
            if reset == Left {
                assert!(!tuning.contains_key("left_stick_gain_pct"));
                assert!(!tuning.contains_key("left_stick_invert_y"));
            } else {
                // Legacy right-side fields remain explicit, even at defaults.
                assert_eq!(tuning["right_stick_gain_pct"], 100);
                assert_eq!(tuning["right_stick_invert_y"], false);
            }
            let reloaded = NativeAxisGroup::from_entry(42,
                &serde_json::json!({"native_axes": saved})).unwrap();
            let actual = NativeAxisGroup::desired(42, &reloaded, &scope).unwrap();
            assert_eq!(actual, restored);
            assert_eq!(actual.stick(reset), NativeStickOptions::default());
            assert_eq!(actual.stick_gain(reset), 100);
            assert!(!actual.stick_invert_y(reset));
            assert_eq!(actual.stick(keep), both.stick(keep));
            assert_eq!(actual.stick_gain(keep), both.stick_gain(keep));
            assert_eq!(actual.stick_invert_y(keep), both.stick_invert_y(keep));
            assert_eq!((actual.right_pad_gain_pct, actual.right_pad_invert_y), (125, true));
            assert!(actual.stick_adjusted());
            assert!(!NativeAxisGroup::set(42, &mut reopened, &scope, both, legacy));
            assert_eq!(reopened, reloaded);
        }
    }

    #[test]
    fn m53l_axis_invalid_gain_and_deadzone_cas_leave_both_sides_unchanged() {
        use super::super::{scoped_native_base, BindingChoice, NativeAxisGroup};
        use NativeStickSide::{Left, Right};
        use std::path::Path;
        let device = serde_json::json!({"id":"sdl-fixture","backend":"SDL3",
            "vendor":1,"product":2,"generation":1,"epoch":"fixture"});
        let scope = scoped_native_base(76561197960265729, 7, 42, &BindingChoice::Auto,
            &"b".repeat(64), Path::new("copy-b"), &device).unwrap();
        let mut saved = ScopedAxisTuning::default();
        saved.set_stick_gain(Left,25);
        saved.set_stick_gain(Right,200);
        saved.set_stick_invert_y(Left,true);
        saved.stick_mut(Right).invert_x = true;
        assert!(saved.valid());
        let mut groups = vec![];
        assert!(NativeAxisGroup::set(42,&mut groups,&scope,ScopedAxisTuning::default(),saved));
        let initial = groups.clone();
        for side in [Left,Right] {
            for invalid in [0,24,201,u16::MAX] {
                let mut bad = saved;
                bad.set_stick_gain(side,invalid);
                assert!(!bad.valid());
                assert!(!NativeAxisGroup::set(42,&mut groups,&scope,saved,bad));
                assert_eq!(groups,initial);
            }
            let mut bad = saved;
            bad.stick_mut(side).deadzone_pct = Some(51);
            assert!(!bad.valid());
            assert!(!NativeAxisGroup::set(42,&mut groups,&scope,saved,bad));
            assert_eq!(groups,initial);
        }
        assert_eq!(NativeAxisGroup::desired(42,&groups,&scope),Some(saved));
    }

    #[test]
    fn w52_analog_legacy_sparse_fields_and_collision_validation() {
        let old=serde_json::json!({"right_stick_gain_pct":150,"right_pad_gain_pct":100,
            "right_stick_invert_y":true,"right_pad_invert_y":false});
        let t: ScopedAxisTuning=serde_json::from_value(old.clone()).unwrap();
        assert_eq!(serde_json::to_value(t).unwrap(),old);
        assert!(!t.stick_adjusted());
        let mut next=t;
        next.left_stick.mode=NativeStickMode::OtherStick;
        assert!(!next.valid()); // duplicate right target
        next.right_stick.mode=NativeStickMode::OtherStick;
        next.left_stick.deadzone_pct=Some(0);
        next.left_stick.curve=Some(StickResponseCurve::Wide);
        assert!(next.valid());
        assert_eq!(next.stick_gain(NativeStickSide::Right),150);
        assert!(next.stick_invert_y(NativeStickSide::Right));
        assert_eq!(serde_json::from_value::<ScopedAxisTuning>(serde_json::to_value(next).unwrap()).unwrap(),next);
        next.right_stick.mode=NativeStickMode::Disabled;
        assert!(next.valid());
        next.left_stick.deadzone_pct=Some(51);
        assert!(!next.valid());
    }
}
