//! Native mapped trigger stages, with release admission independent of analog
//! output. One instance belongs to one existing NativeSourceGate/endpoint.
use super::haptics::{
    DualStageTriggerConfig, DualStageTriggerState, TriggerOutput, TRIGGER_STAGE_RELEASE_BAND,
};

// Explicit scoped digital entries/programs require proof of the physical
// axis even when the independent analog route has its default options.
pub(super) fn digital_required(
    entries: &std::collections::BTreeMap<super::NativeSource, super::NativeTarget>,
    commands: &super::NativeCommandBank,
) -> [bool; 2] {
    use super::NativeSource as S;
    [[S::LtSoft, S::LtFull], [S::RtSoft, S::RtFull]].map(|sources| {
        sources.into_iter().any(|source| entries.contains_key(&source) || commands.contains_key(&source))
    })
}

pub(super) fn physical_presence(
    analog: [bool; 2], digital: [bool; 2], before: [bool; 2], after: [bool; 2],
) -> [bool; 2] {
    // Keep the existing analog requirement; a scoped digital release must
    // also have capability before the raw sample (not a late reappearance).
    std::array::from_fn(|side| (!analog[side] || after[side])
        && (!digital[side] || (before[side] && after[side])))
}

pub(super) fn digital_capabilities_changed(
    required: [bool; 2], sampled: [bool; 2], current: [bool; 2],
) -> bool {
    (0..2).any(|side| required[side] && sampled[side] != current[side])
}

#[derive(Default)]
struct Axis {
    config: Option<DualStageTriggerConfig>,
    floor: f32,
    state: DualStageTriggerState,
    waiting: bool,
    release_floor: f32,
}

impl Axis {
    /// The returned deny flag is for the mapped source clocks, including the
    /// neutral retirement/re-arm sample. It is not a virtual analog axis.
    fn sample(&mut self, raw: i16, config: DualStageTriggerConfig, floor: f32,
        boundary: bool, present:bool) -> (TriggerOutput, bool) {
        if !floor.is_finite() {
            // A bad calibration sample is retirement, not a physical lift.
            // Keep the lower release bound across recovery; without any
            // prior floor only real raw neutral can re-arm.
            self.release_floor = if self.waiting {
                self.release_floor.min(self.floor)
            } else {
                self.floor
            };
            self.waiting = true;
            self.state.reset();
            return (TriggerOutput::default(), true);
        }
        let config = config.clamped();
        let floor = floor.clamp(0.0, 0.50);
        // Compare the actual evaluated thresholds: two saved values masked
        // by the same calibration floor must not retire an active gesture.
        let config = DualStageTriggerConfig {
            soft_pull_threshold: if config.soft_pull_threshold <= floor {
                floor + TRIGGER_STAGE_RELEASE_BAND
            } else {
                config.soft_pull_threshold
            },
            full_pull_threshold: config.full_pull_threshold.max(floor + 0.05),
            ..config
        }
        .clamped();
        let value = f32::from(raw.max(0)) / 32767.0;
        if boundary || self.config != Some(config) || self.floor != floor {
            // Raising the calibration floor while a finger is still down
            // cannot manufacture its release. Preserve the lower observed
            // bound throughout any sequence of config changes while held.
            let prior = self.config.map_or(floor, |_| self.floor.min(floor));
            let release_floor = if self.waiting {
                prior.min(self.release_floor)
            } else {
                prior
            };
            self.config = Some(config);
            self.floor = floor;
            self.release_floor = release_floor;
            self.waiting = true;
            self.state.set_config(config);
        }
        if !present {
            self.release_floor=if self.waiting{self.release_floor.min(floor)}else{floor};
            self.waiting=true;
            self.state.reset();
            return (TriggerOutput::default(), true);
        }
        if self.waiting {
            if value <= self.release_floor {
                self.waiting = false;
            }
            // Clear the old mapped command clock even when this frame proves
            // release; only a later physical sample can begin a new gesture.
            return (TriggerOutput::default(), true);
        }
        if value <= floor {
            self.state.reset();
            return (TriggerOutput::default(), false);
        }
        (self.state.evaluate(value), false)
    }
}

#[derive(Default)]
pub(super) struct TriggerStages {
    axes: [Axis; 2],
}

pub(super) struct Sample {
    pub(super) outputs: [TriggerOutput; 2],
    pub(super) blocked: [bool; 2],
}

impl TriggerStages {
    pub(super) fn sample(&mut self, raw: [i16; 2], config: [DualStageTriggerConfig; 2],
        floor: f32, boundary: bool) -> Sample {
        self.sample_with_presence(raw,config,floor,boundary,[true;2])
    }

    pub(super) fn sample_with_presence(&mut self, raw:[i16;2],config:[DualStageTriggerConfig;2],
        floor:f32,boundary:bool,present:[bool;2])->Sample {
        let (left, left_blocked) = self.axes[0].sample(raw[0], config[0], floor, boundary,present[0]);
        let (right, right_blocked) = self.axes[1].sample(raw[1], config[1], floor, boundary,present[1]);
        Sample { outputs: [left, right], blocked: [left_blocked, right_blocked] }
    }
}

// Analog output is independent of the soft/full digital stages. Once
// a physical source had an explicit route, revocation/remap requires a
// genuine physical release even when the next frame returns to legacy.
use crate::input_config::NativeTriggerOptions;
use std::time::{Duration, Instant};
type AnalogLease = (u64,u64,u64,u64);
#[derive(Default)]
struct AnalogAxis {
    options: NativeTriggerOptions,
    waiting: bool,
    floor: Option<f32>,
    release_floor: f32,
}
#[derive(Default)]
pub(super) struct AnalogTriggers {
    identity: Option<(AnalogLease,serde_json::Value)>,
    axes: [AnalogAxis;2],
    last: Option<Instant>,
}
impl AnalogTriggers {
    pub(super) fn required_sources(&self)->[bool;2] {
        self.axes.each_ref().map(|axis| !axis.options.is_default() || axis.waiting)
    }
    pub(super) fn has_boundary(&self) -> bool {
        self.required_sources().into_iter().any(|required|required)
    }
    pub(super) fn revoke(&mut self) {
        self.identity=None;
        self.last=None;
        for axis in &mut self.axes {
            if !axis.options.is_default() {
                let floor=axis.floor.unwrap_or(0.0);
                axis.release_floor=if axis.waiting {axis.release_floor.min(floor)} else {floor};
                axis.waiting=true;
            }
        }
    }
    pub(super) fn sample(&mut self, route: Option<(AnalogLease,&serde_json::Value,[NativeTriggerOptions;2])>,
        raw:[i16;2], floor:f32, caps:[bool;2], now:Instant, mut value:impl FnMut(usize, NativeTriggerOptions)->u8) -> [u8;2] {
        if !floor.is_finite() {
            self.revoke();
            return [0;2];
        }
        let floor=floor.clamp(0.0,0.5);
        let options=route.map_or([NativeTriggerOptions::default();2],|(_,_,options)|options);
        let boundary=match (&self.identity,route) {
            (Some((lease,scope)),Some((next,next_scope,_)))=>*lease!=next || scope!=next_scope,
            (None,None)=>false,
            _=>true,
        } || self.last.is_some_and(|at| now.checked_duration_since(at).is_none_or(|d| d>Duration::from_millis(250)));
        if boundary { self.identity=route.map(|(lease,scope,_)|(lease,scope.clone())); }
        self.last=Some(now);
        let [left,right]=[options[0].output.target(0),options[1].output.target(1)];
        let valid=options.iter().all(|v|v.valid()) && (left.is_none()||right.is_none()||left!=right);
        let mut out=[0;2];
        for (side,axis) in self.axes.iter_mut().enumerate() {
            let next=options[side];
            let previous=axis.floor.unwrap_or(floor);
            let adjusted=!axis.options.is_default() || !next.is_default();
            if axis.options!=next || (boundary && adjusted) || (adjusted && axis.floor!=Some(floor)) || !valid {
                axis.release_floor=if axis.waiting { axis.release_floor.min(previous).min(floor) }
                    else { previous.min(floor) };
                axis.waiting=true;
            }
            axis.options=next;axis.floor=Some(floor);
            // Loss of hardware proof cannot manufacture the release of an
            // explicit source; retain a guarded zero until it is proved again.
            if (adjusted || axis.waiting) && !caps[side] {
                axis.release_floor=if axis.waiting {axis.release_floor.min(previous).min(floor)}
                    else {previous.min(floor)};
                axis.waiting=true;
                continue;
            }
            if axis.waiting {
                if valid && f32::from(raw[side].max(0))/32767.0 <= axis.release_floor {
                    axis.waiting=false;
                }
                continue;
            }
            if valid && let Some(target)=next.output.target(side) {
                out[target]=value(side,next);
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::haptics::TriggerResponseMode as Mode;

    fn raw(value: f32) -> i16 { (value * 32767.0).round() as i16 }
    fn config(mode: Mode) -> DualStageTriggerConfig {
        DualStageTriggerConfig { mode, ..Default::default() }
    }
    fn output(soft_active: bool, full_active: bool) -> TriggerOutput {
        TriggerOutput { soft_active, full_active }
    }

    #[test]
    fn w52_trigger_analog_swaps_off_and_rearms_only_affected_physical_sources() {
        use crate::input_config::NativeTriggerOutput::*;
        let s=serde_json::json!({"set":"fixture"});
        let mut gate=AnalogTriggers::default();
        let now=Instant::now();
        let mut pick=|lease:Option<AnalogLease>,opts:[NativeTriggerOptions;2],scope:&serde_json::Value,raws:[i16;2],ms:u64|{
            gate.sample(lease.map(|g|(g,scope,opts)),raws,0.1,[true;2],now+Duration::from_millis(ms),
                |side,_| (f32::from(raws[side].max(0))/32767.0*255.0).round() as u8)
        };
        let first=(1,2,3,4);
        let mut opts=[NativeTriggerOptions::default();2];
        assert_eq!(pick(None,opts,&s,[raw(0.6),raw(0.8)],0),[153,204]);
        opts[0].output=Rt;opts[1].output=Lt;
        assert_eq!(pick(Some(first),opts,&s,[raw(0.6),raw(0.8)],1),[0,0]);
        assert_eq!(pick(Some(first),opts,&s,[0,raw(0.8)],2),[0,0]);
        assert_eq!(pick(Some(first),opts,&s,[raw(0.6),raw(0.8)],3),[0,153]);
        assert_eq!(pick(Some(first),opts,&s,[raw(0.6),0],4),[0,153]);
        assert_eq!(pick(Some(first),opts,&s,[raw(0.6),raw(0.8)],5),[204,153]);
        opts[0].output=Off;opts[1].output=Rt;
        assert_eq!(pick(Some((1,2,3,5)),opts,&s,[raw(0.6),raw(0.8)],6),[0,0]);
        assert_eq!(pick(Some((1,2,3,5)),opts,&s,[0,0],7),[0,0]);
        assert_eq!(pick(Some((1,2,3,5)),opts,&s,[raw(0.6),raw(0.8)],8),[0,204]);
        assert_eq!(pick(None,opts,&s,[raw(0.6),raw(0.8)],9),[0,0]);
        assert_eq!(pick(None,opts,&s,[0,0],10),[0,0]);
        assert_eq!(pick(None,opts,&s,[raw(0.6),raw(0.8)],11),[153,204]);
    }

    #[test]
    fn w52_trigger_analog_missing_axis_never_counts_as_release_or_replays_held_input() {
        use crate::input_config::NativeTriggerOutput::*;
        let mut gate=AnalogTriggers::default();
        let scope=serde_json::json!({"set":"fixture"});
        let opts=[NativeTriggerOptions{output:Lt,start_pct:Some(10),..Default::default()},Default::default()];
        let route=Some(((1,2,3,4),&scope,opts));
        let now=Instant::now();
        let mut sample=|route,caps,raws:[i16;2],ms:u64|gate.sample(route,raws,0.1,caps,now+Duration::from_millis(ms),|side,_|if raws[side]>0{200}else{0});
        assert_eq!(sample(route,[true;2],[0,0],0),[0,0]);
        assert_eq!(sample(route,[true;2],[raw(0.8),raw(0.8)],1),[200,200]);
        assert_eq!(sample(route,[false,true],[0,raw(0.8)],2),[0,200]);
        assert_eq!(sample(route,[true;2],[raw(0.8),raw(0.8)],3),[0,200]);
        assert_eq!(sample(route,[true;2],[0,raw(0.8)],4),[0,200]);
        assert_eq!(sample(route,[true;2],[raw(0.8),raw(0.8)],5),[200,200]);
        assert_eq!(sample(None,[false,true],[0,raw(0.8)],6),[0,200]);
        assert_eq!(sample(None,[true;2],[raw(0.8),raw(0.8)],7),[0,200]);
    }

    #[test]
    fn w52_trigger_digital_clock_does_not_rearm_from_missing_analog_source() {
        let mut stages=TriggerStages::default();
        let cfg=[config(Mode::SimpleThreshold);2];
        stages.sample_with_presence([0;2],cfg,0.1,true,[true;2]);
        assert_eq!(stages.sample_with_presence([raw(0.95);2],cfg,0.1,false,[true;2]).outputs,
            [output(true,true);2]);
        assert_eq!(stages.sample_with_presence([0,raw(0.95)],cfg,0.1,false,[false,true]).blocked,[true,false]);
        assert_eq!(stages.sample_with_presence([raw(0.95);2],cfg,0.1,false,[true;2]).outputs,
            [output(false,false),output(true,true)]);
        assert_eq!(stages.sample_with_presence([0,raw(0.95)],cfg,0.1,false,[true;2]).blocked,[true,false]);
        assert_eq!(stages.sample_with_presence([raw(0.95);2],cfg,0.1,false,[true;2]).outputs,
            [output(true,true);2]);
    }

    #[test]
    fn w52_native_trigger_stages_all_modes_direct_and_phased() {
        for (mode, direct, phased) in [
            (Mode::SimpleThreshold, output(true, true), output(true, true)),
            (Mode::HairTrigger, output(true, true), output(true, true)),
            (Mode::HipFireExclusive, output(false, true), output(true, false)),
            (Mode::HipFireAggressive, output(false, true), output(true, true)),
        ] {
            let mut stages = TriggerStages::default();
            let config = [config(mode); 2];
            let neutral = stages.sample([0; 2], config, 0.1, true);
            assert_eq!(neutral.blocked, [true; 2]);
            // Different histories on the two axes, including direct-to-full.
            assert_eq!(stages.sample([0, raw(0.4)], config, 0.1, false).outputs,
                [output(false, false), output(true, false)]);
            assert_eq!(stages.sample([raw(0.95); 2], config, 0.1, false).outputs,
                [direct, phased]);
            assert_eq!(stages.sample([0; 2], config, 0.1, false).outputs,
                [output(false, false); 2]);
            assert_eq!(stages.sample([raw(0.95); 2], config, 0.1, false).outputs,
                [direct; 2]);
        }
    }

    #[test]
    fn w52_native_trigger_stages_floor_and_each_axis_rearm_require_physical_release() {
        let base = [config(Mode::SimpleThreshold); 2];
        let mut stages = TriggerStages::default();
        // Initial held sample (even below configured soft threshold) is not a press.
        assert_eq!(stages.sample([raw(0.15), 0], base, 0.1, true).blocked, [true; 2]);
        assert_eq!(stages.sample([raw(0.95); 2], base, 0.1, false).outputs,
            [output(false, false), output(true, true)]);
        stages.sample([0, raw(0.95)], base, 0.1, false);
        assert_eq!(stages.sample([raw(0.95); 2], base, 0.1, false).outputs,
            [output(true, true); 2]);
        let changed = [config(Mode::HipFireExclusive), base[1]];
        let edit = stages.sample([raw(0.95); 2], changed, 0.1, false);
        assert_eq!(edit.blocked, [true, false]);
        assert_eq!(edit.outputs, [output(false, false), output(true, true)]);
        // Raising the floor must not interpret a partial physical pull as release.
        assert_eq!(stages.sample([raw(0.3), raw(0.95)], changed, 0.5, false).blocked,
            [true, true]);
        assert_eq!(stages.sample([raw(0.95); 2], changed, 0.5, false).outputs,
            [output(false, false); 2]);
        assert_eq!(stages.sample([0; 2], changed, 0.5, false).blocked, [true; 2]);
        assert_eq!(stages.sample([raw(0.95); 2], changed, 0.5, false).outputs,
            [output(false, true), output(true, true)]);
        // Existing strict floor and full floor+0.05 remain intact.
        let low = DualStageTriggerConfig { soft_pull_threshold: 0.05,
            full_pull_threshold: 0.50, ..Default::default() };
        stages.sample([0; 2], [low; 2], 0.50, false);
        assert_eq!(stages.sample([raw(0.49), raw(0.53)], [low; 2], 0.50, false).outputs,
            [output(false, false), output(true, false)]);
        assert_eq!(stages.sample([raw(0.56), raw(0.49)], [low; 2], 0.50, false).outputs,
            [output(true, true), output(false, false)]);
    }

    #[test]
    fn m28u_scoped_digital_trigger_requires_bracketed_capability_without_analog_tuning() {
        use super::super::{NativeSource as S, NativeTarget as T, NativeCommandBank,
            NativeActivator, NativeCommand, NativeCommandProgram};
        let entries = std::collections::BTreeMap::from([(S::RtFull, T::B), (S::LeftStickClick, T::Y)]);
        let commands = NativeCommandBank::from([(S::LtSoft, NativeCommandProgram {
            commands: vec![NativeCommand { id: 1, target: T::A,
                activator: NativeActivator::Press, subcommands: vec![] }],
        })]);
        let analog = [false; 2];
        let required = digital_required(&entries, &commands);
        assert_eq!(required, [true; 2]);
        let present = |before, after| physical_presence(analog, required, before, after);
        let cfg = [config(Mode::SimpleThreshold); 2];
        let mut gate = TriggerStages::default();
        gate.sample_with_presence([0; 2], cfg, 0.1, true, present([true; 2], [true; 2]));
        assert_eq!(gate.sample_with_presence([raw(0.95); 2], cfg, 0.1, false,
            present([true; 2], [true; 2])).outputs, [output(true, true); 2]);
        // The missing axis zero and a zero sampled before proof returned
        // cannot acknowledge release; the opposite trigger stays live.
        for before in [[true; 2], [false, true]] {
            let after = if before[0] { [false, true] } else { [true; 2] };
            let retired = gate.sample_with_presence([0, raw(0.95)], cfg, 0.1, false,
                present(before, after));
            assert_eq!(retired.blocked, [true, false]);
            assert_eq!(retired.outputs, [output(false, false), output(true, true)]);
        }
        assert_eq!(gate.sample_with_presence([raw(0.95); 2], cfg, 0.1, false,
            present([true; 2], [true; 2])).outputs, [output(false, false), output(true, true)]);
        assert_eq!(gate.sample_with_presence([0, raw(0.95)], cfg, 0.1, false,
            present([true; 2], [true; 2])).blocked, [true, false]);
        assert_eq!(gate.sample_with_presence([raw(0.95); 2], cfg, 0.1, false,
            present([true; 2], [true; 2])).outputs, [output(true, true); 2]);
        assert!(digital_capabilities_changed(required, [true; 2], [false, true]));
        assert!(digital_capabilities_changed(required, [false, true], [true; 2]));

        let none = digital_required(&Default::default(), &Default::default());
        assert_eq!(none, [false; 2]);
        assert_eq!(physical_presence(analog, none, [false; 2], [false; 2]), [true; 2]);
        assert!(!digital_capabilities_changed([true, false], [true; 2], [true, false]));
        assert_eq!(physical_presence([true, false], none, [false; 2], [false, true]), [false, true]);
    }

    #[test]
    fn m28u_invalid_floor_retires_without_forgetting_physical_release_bound() {
        let cfg = [config(Mode::SimpleThreshold); 2];
        let mut stages = TriggerStages::default();
        stages.sample([0; 2], cfg, 0.1, true);
        assert_eq!(stages.sample([raw(0.95); 2], cfg, 0.1, false).outputs,
            [output(true, true); 2]);
        let invalid = stages.sample([0; 2], cfg, f32::NAN, false);
        assert_eq!(invalid.blocked, [true; 2]);
        assert_eq!(invalid.outputs, [output(false, false); 2]);

        // Raising the floor after an invalid sample cannot turn a partial
        // pull into release. The other side may independently prove a lift.
        assert_eq!(stages.sample([raw(0.3), 0], cfg, 0.5, false).blocked, [true; 2]);
        let held = stages.sample([raw(0.95); 2], cfg, 0.5, false);
        assert_eq!(held.blocked, [true, false]);
        assert_eq!(held.outputs, [output(false, false), output(true, true)]);
        assert_eq!(stages.sample([raw(0.3), raw(0.95)], cfg, f32::INFINITY, false).blocked,
            [true; 2]);
        assert_eq!(stages.sample([raw(0.07), 0], cfg, 0.5, false).blocked, [true; 2]);
        assert_eq!(stages.sample([raw(0.95); 2], cfg, 0.5, false).outputs,
            [output(true, true); 2]);

        let mut fresh = TriggerStages::default();
        fresh.sample([0; 2], cfg, f32::NAN, true);
        fresh.sample([raw(0.3), 0], cfg, 0.5, false);
        assert_eq!(fresh.sample([raw(0.95); 2], cfg, 0.5, false).outputs,
            [output(false, false), output(true, true)]);
    }

    #[test]
    fn m27a_trigger_calibrated_neutral_cannot_repeatedly_press() {
        let cfg = DualStageTriggerConfig {
            soft_pull_threshold: 0.05, full_pull_threshold: 0.50, ..Default::default()
        };
        let mut stages = TriggerStages::default();
        let first = stages.sample([0; 2], [cfg; 2], 0.50, true);
        assert_eq!(first.blocked, [true; 2]);

        for value in [0.496, 0.507, 0.498, 0.514] {
            assert_eq!(stages.sample([raw(value), 0], [cfg; 2], 0.50, false).outputs[0],
                output(false, false));
        }
        assert_eq!(stages.sample([raw(0.528), 0], [cfg; 2], 0.50, false).outputs[0],
            output(true, false));
        assert_eq!(stages.sample([raw(0.509), 0], [cfg; 2], 0.50, false).outputs[0],
            output(true, false));
        // The old full threshold floor+0.05 and strict immediate neutral apply.
        assert_eq!(stages.sample([raw(0.557), 0], [cfg; 2], 0.50, false).outputs[0],
            output(true, true));
        assert_eq!(stages.sample([0; 2], [cfg; 2], 0.50, false).outputs[0],
            output(false, false));
        assert_eq!(stages.sample([raw(0.509), 0], [cfg; 2], 0.50, false).outputs[0],
            output(false, false));
    }

    #[test]
    fn m27a_hip_fire_keeps_direct_full_phase_during_soft_threshold_dither() {
        for mode in [Mode::HipFireExclusive, Mode::HipFireAggressive] {
            let cfg = [config(mode); 2];
            let mut stages = TriggerStages::default();
            stages.sample([0; 2], cfg, 0.1, true);
            for v in [0.905, 0.894, 0.905] {
                assert_eq!(stages.sample([raw(v), 0], cfg, 0.1, false).outputs[0],
                    output(false, true));
            }
            for v in [0.865, 0.254, 0.246, 0.254] {
                assert_eq!(stages.sample([raw(v), 0], cfg, 0.1, false).outputs[0],
                    output(false, false));
            }
            assert_eq!(stages.sample([raw(0.217), 0], cfg, 0.1, false).outputs[0],
                output(false, false));
            assert_eq!(stages.sample([raw(0.254), 0], cfg, 0.1, false).outputs[0],
                output(true, false));
        }
    }

    #[test]
    fn w52_native_hair_trigger_hysteresis_and_axis_isolation() {
        let configs = [config(Mode::HairTrigger); 2];
        let mut stages = TriggerStages::default();
        stages.sample([0; 2], configs, 0.1, true);
        assert_eq!(stages.sample([raw(1.0); 2], configs, 0.1, false).outputs,
            [output(true, true); 2]);
        for _ in 0..5 {
            assert_eq!(stages.sample([raw(0.91), raw(1.0)], configs, 0.1, false).outputs,
                [output(false, false), output(true, true)]);
        }
        assert_eq!(stages.sample([raw(1.0), raw(0.89)], configs, 0.1, false).outputs,
            [output(true, true), output(false, false)]);
        // Right crossed below full threshold, so a fresh recross can be small;
        // right soft still needs its own peak/trough delta.
        assert_eq!(stages.sample([raw(1.0), raw(0.91)], configs, 0.1, false).outputs,
            [output(true, true), output(false, true)]);
        // A live change to just the release delta is also a configuration
        // boundary, independent of the other axis's current full stage.
        let edited = [DualStageTriggerConfig { hair_trigger_release_delta: 0.12,
            ..configs[0] }, configs[1]];
        let change = stages.sample([raw(1.0), raw(0.91)], edited, 0.1, false);
        assert_eq!(change.blocked, [true, false]);
        assert_eq!(change.outputs, [output(false, false), output(false, true)]);
        stages.sample([0, raw(0.91)], edited, 0.1, false);
        assert_eq!(stages.sample([raw(1.0), raw(0.91)], edited, 0.1, false).outputs,
            [output(true, true), output(false, true)]);
    }

    #[test]
    fn m43h_equivalent_calibrated_threshold_edits_keep_the_active_stages() {
        let initial = DualStageTriggerConfig {
            soft_pull_threshold: 0.05,
            full_pull_threshold: 0.50,
            ..Default::default()
        };
        let edited = DualStageTriggerConfig {
            soft_pull_threshold: 0.45,
            full_pull_threshold: 0.54,
            ..initial
        };
        let cfg = [initial; 2];
        let same_effective = [edited, initial];
        let mut stages = TriggerStages::default();
        stages.sample([0; 2], cfg, 0.50, true);
        assert_eq!(
            stages.sample([raw(0.95); 2], cfg, 0.50, false).outputs,
            [output(true, true); 2]
        );
        // Saved values changed, but actual press points (0.52 and 0.55),
        // release bands and route remain identical.
        let held = stages.sample([raw(0.54), raw(0.95)], same_effective, 0.50, false);
        assert_eq!(held.blocked, [false; 2]);
        assert_eq!(held.outputs, [output(true, true); 2]);
        // Full lifts first and cannot chatter back below its press point.
        for left in [0.527, 0.546, 0.507] {
            let sample = stages.sample([raw(left), raw(0.95)], same_effective, 0.50, false);
            assert_eq!(sample.blocked, [false; 2]);
            assert_eq!(sample.outputs, [output(true, false), output(true, true)]);
        }
        assert_eq!(
            stages.sample([raw(0.49), raw(0.95)], same_effective, 0.50, false).outputs,
            [output(false, false), output(true, true)]
        );
        assert_eq!(
            stages.sample([raw(0.53), raw(0.95)], same_effective, 0.50, false).outputs,
            [output(true, false), output(true, true)]
        );
    }

    #[test]
    fn m43h_real_stage_changes_and_route_boundaries_still_retire_held_gestures() {
        let cfg = [config(Mode::SimpleThreshold); 2];
        let changed = [DualStageTriggerConfig { soft_pull_threshold: 0.40, ..cfg[0] }, cfg[1]];
        let mut stages = TriggerStages::default();
        stages.sample([0; 2], cfg, 0.10, true);
        assert_eq!(
            stages.sample([raw(0.95); 2], cfg, 0.10, false).outputs,
            [output(true, true); 2]
        );
        let edit = stages.sample([raw(0.95); 2], changed, 0.10, false);
        assert_eq!(edit.blocked, [true, false]);
        assert_eq!(edit.outputs, [output(false, false), output(true, true)]);
        stages.sample([0, raw(0.95)], changed, 0.10, false);
        assert_eq!(
            stages.sample([raw(0.41), raw(0.95)], changed, 0.10, false).outputs,
            [output(true, false), output(true, true)]
        );
        let switch = stages.sample([raw(0.95); 2], changed, 0.10, true);
        assert_eq!(switch.blocked, [true; 2]);
        let missing = stages.sample_with_presence([0; 2], changed, 0.10, false, [false, true]);
        assert_eq!(missing.blocked, [true; 2]);
        let held = stages.sample([raw(0.95); 2], changed, 0.10, false);
        assert_eq!(held.blocked, [true, false]);
        assert_eq!(held.outputs, [output(false, false), output(true, true)]);
        stages.sample([0, raw(0.95)], changed, 0.10, false);
        assert_eq!(
            stages.sample([raw(0.95); 2], changed, 0.10, false).outputs,
            [output(true, true); 2]
        );
    }

    #[test]
    fn m46d_exclusive_trigger_retires_command_bank_on_layer_switch_and_poll_gap() {
        use super::super::{
            ActionDeviceDuration, ActionDeviceInstant, NativeActivator, NativeCommand,
            NativeCommandBank, NativeCommandProgram, NativeSource as S, NativeSourceGate,
            NativeTarget as T,
        };
        let a = serde_json::json!({"device":"synthetic","set":"default","layer":"base"});
        let b = serde_json::json!({"device":"synthetic","set":"default","layer":"shift"});
        let entries = std::collections::BTreeMap::new();
        let program = |id, target, activator| NativeCommandProgram {
            commands: vec![NativeCommand { id, target, activator, subcommands: vec![] }],
        };
        let a_bank = NativeCommandBank::from([
            (S::LtSoft, program(1, T::A, NativeActivator::LongPress { hold_ms: 150 })),
            (S::LtFull, program(2, T::B, NativeActivator::Press)),
        ]);
        let b_bank = NativeCommandBank::from([
            (S::LtSoft, program(3, T::X, NativeActivator::Press)),
            (S::LtFull, program(4, T::Y, NativeActivator::Press)),
        ]);
        let route_a = Some(((1, 2, 3, 4), Some(7), Some((&a, None)), &entries, &a_bank));
        let route_b = Some(((1, 2, 3, 4), Some(7), Some((&b, None)), &entries, &b_bank));
        let cfg = [config(Mode::HipFireExclusive); 2];
        let start = ActionDeviceInstant::now();
        let mut gate = NativeSourceGate::default();
        let mut at = |route, travel, present: bool, ms| {
            let now = start + ActionDeviceDuration::from_millis(ms);
            let (down, blocked) = gate.sample_native_sources(
                route, 0, [raw(travel), 0], cfg, 0.10, [Default::default(); 2],
                [None; 2], [present, true], now,
            );
            let mut state = crate::vpad::VirtualPadState::default();
            gate.project_programs(route, down, blocked, now).apply(&mut state);
            assert_eq!((state.lt, state.rt), (0, 0), "digital frames cannot write analog");
            (state.buttons, blocked & (S::LtSoft.bit() | S::LtFull.bit()) != 0)
        };

        assert_eq!(at(route_a, 0.00, true, 0), (0, true));
        assert_eq!(at(route_a, 0.40, true, 10), (0, false));
        assert_eq!(at(route_a, 0.40, true, 160), (T::A.mask(), false));
        // No intermediate report: the layer changes as travel jumps to full.
        assert_eq!(at(route_b, 0.96, true, 170), (0, true));
        assert_eq!(at(route_b, 0.40, true, 180), (0, true));
        assert_eq!(at(route_b, 0.00, false, 190), (0, true)); // missing != released
        assert_eq!(at(route_b, 0.96, true, 200), (0, true));
        assert_eq!(at(route_b, 0.00, true, 210), (0, true));
        assert_eq!(at(route_b, 0.96, true, 220), (T::Y.mask(), false));
        assert_eq!(at(route_b, 0.40, true, 230), (0, false)); // no soft on reversed travel
        assert_eq!(at(route_b, 0.96, true, 240), (T::Y.mask(), false));
        // A stale poll must not reuse the full stage, even without a route change.
        assert_eq!(at(route_b, 0.96, true, 491), (0, true));
        assert_eq!(at(route_b, 0.00, true, 500), (0, true));
        assert_eq!(at(route_b, 0.40, true, 510), (T::X.mask(), false));
        assert_eq!(at(route_b, 0.96, true, 520), (T::X.mask(), false)); // exclusive
        assert_eq!(at(route_a, 0.96, true, 530), (0, true));
        assert_eq!(at(route_a, 0.00, true, 540), (0, true));
        assert_eq!(at(route_a, 0.96, true, 550), (T::B.mask(), false));
        assert_eq!(at(route_a, 0.00, true, 560), (0, false));
        assert_eq!(at(route_a, 0.40, true, 570), (0, false));
        assert_eq!(at(route_a, 0.40, true, 720), (T::A.mask(), false)); // fresh clock
    }

    use super::super::{
        ActionDeviceDuration, ActionDeviceInstant, NativeActivator, NativeCommand, NativeCommandBank,
        NativeCommandProgram, NativeSource as S, NativeSourceGate, NativeTarget as T,
    };

    #[test]
    fn m48x_quantized_stage_edges_keep_real_double_and_independent_hold() {
        // Neighbouring ADC codes at each entry/exit threshold, not separated
        // samples that would also pass without the hysteresis band.
        let (soft_in, soft_out) = (8_192, 7_536);
        let (full_in, full_out) = (29_491, 28_834);
        let left = S::LtSoft.bit() | S::LtFull.bit();
        let right = S::RtSoft.bit() | S::RtFull.bit();
        let scope = serde_json::json!({"device":"synthetic","set":"triggers"});
        let entries = std::collections::BTreeMap::from([(S::LtSoft, T::A)]);
        let program = |id, target, activator| NativeCommandProgram {
            commands: vec![NativeCommand { id, target, activator, subcommands: vec![] }],
        };
        let commands = NativeCommandBank::from([
            (S::LtFull, program(1, T::B, NativeActivator::DoublePress { window_ms: 100 })),
            (S::RtSoft, program(2, T::X, NativeActivator::LongPress { hold_ms: 150 })),
        ]);
        let route = Some(((1, 2, 3, 4), Some(17), Some((&scope, None)), &entries, &commands));
        let cfg = [config(Mode::SimpleThreshold); 2];
        let required = digital_required(&entries, &commands);
        assert_eq!(required, [true; 2]);
        let mut gate = NativeSourceGate::default();
        let start = ActionDeviceInstant::now();
        let mut check = |ms, l, r, before, after, down, blocked, buttons| {
            let now = start + ActionDeviceDuration::from_millis(ms);
            let present = physical_presence([false; 2], required, [before, true], [after, true]);
            let observed = gate.sample_native_sources(
                route, 0, [l, r], cfg, 0.10, [Default::default(); 2], [None; 2], present, now,
            );
            assert_eq!(observed, (down, blocked), "frame {ms}: exact source bits");
            let mut pad = crate::vpad::VirtualPadState { lt: 61, rt: 117, ..Default::default() };
            gate.project_programs(route, observed.0, observed.1, now).apply(&mut pad);
            assert_eq!((pad.buttons, pad.lt, pad.rt), (buttons, 61, 117), "frame {ms}: mapped outputs");
        };
        let a = T::A.mask();
        let b = T::B.mask();
        let x = T::X.mask();
        let ls = S::LtSoft.bit();
        let rs = S::RtSoft.bit();
        let held = raw(0.42);
        check(0, 0, 0, true, true, 0, left | right, 0);
        check(5, soft_in - 1, 0, true, true, 0, 0, 0);
        check(10, soft_in, held, true, true, ls | rs, 0, a);
        check(15, soft_out + 1, held, true, true, ls | rs, 0, a);
        check(20, soft_out, held, true, true, rs, 0, 0);
        check(25, full_in - 1, held, true, true, ls | rs, 0, a);
        check(30, full_in, held, true, true, left | rs, 0, a);
        check(35, full_out + 1, held, true, true, left | rs, 0, a);
        check(40, full_in, held, true, true, left | rs, 0, a); // chatter is not a second press
        check(45, full_out, held, true, true, ls | rs, 0, a);
        check(50, full_in - 1, held, true, true, ls | rs, 0, a);
        check(55, full_in, held, true, true, left | rs, 0, a | b);
        check(60, full_out + 1, held, true, true, left | rs, 0, a | b);
        check(65, full_out, held, true, true, ls | rs, 0, a);
        check(70, full_in, held, true, true, left | rs, 0, a); // pair does not overlap
        check(75, full_out, held, true, true, ls | rs, 0, a); // prime a new pair
        check(80, 0, held, true, false, rs, left, 0);
        check(85, 0, held, false, true, rs, left, 0);
        check(90, full_in, held, true, true, rs, left, 0);
        check(95, 0, held, true, true, rs, left, 0);
        check(100, full_in, held, true, true, left | rs, 0, a); // retired pair cannot replay
        check(105, full_out, held, true, true, ls | rs, 0, a);
        check(110, full_in, held, true, true, left | rs, 0, a | b);
        check(159, full_out, held, true, true, ls | rs, 0, a);
        check(160, full_out, held, true, true, ls | rs, 0, a | x);
        check(161, 0, 0, true, true, 0, 0, 0);
    }

    #[test]
    fn m54s_live_trigger_thresholds_and_action_set_switch_preserve_exact_edges() {
        let first = serde_json::json!({"device":"synthetic","set":"first"});
        let second = serde_json::json!({"device":"synthetic","set":"second"});
        let entries = std::collections::BTreeMap::new();
        let program = |id, target| NativeCommandProgram {
            commands: vec![NativeCommand {
                id, target, activator: NativeActivator::Press, subcommands: vec![],
            }],
        };
        let right_soft = program(3, T::Rb);
        let right_full = program(4, T::Lb);
        let first_bank = NativeCommandBank::from([
            (S::LtSoft, program(1, T::A)), (S::LtFull, program(2, T::B)),
            (S::RtSoft, right_soft.clone()), (S::RtFull, right_full.clone()),
        ]);
        let second_bank = NativeCommandBank::from([
            (S::LtSoft, program(5, T::X)), (S::LtFull, program(6, T::Y)),
            (S::RtSoft, right_soft), (S::RtFull, right_full),
        ]);
        let first_route = Some(((1, 2, 3, 4), Some(7), Some((&first, None)), &entries, &first_bank));
        let second_route = Some(((1, 2, 3, 4), Some(7), Some((&second, None)), &entries, &second_bank));
        let original = [config(Mode::SimpleThreshold); 2];
        // Raise soft and lower full together, on the left side only.
        let changed = [DualStageTriggerConfig {
            soft_pull_threshold: 0.40, full_pull_threshold: 0.70, ..original[0]
        }, original[1]];
        let ls = S::LtSoft.bit();
        let left = ls | S::LtFull.bit();
        let rs = S::RtSoft.bit();
        let right = rs | S::RtFull.bit();
        let [a, b, x, y, rb, lb] = [T::A, T::B, T::X, T::Y, T::Rb, T::Lb].map(T::mask);
        let cases = [
            (0, 0.00, 0.00, 0, left | right, 0),
            (10, 0.95, 0.60, left | rs, 0, a | b | rb),
            (20, 0.95, 0.60, left | rs, 0, a | b | rb),
            (30, 0.95, 0.60, rs, left, rb), // Shifting the live thresholds retires left only.
            (40, 0.45, 0.60, rs, left, rb),
            (50, 0.00, 0.60, rs, left, rb), // Return to neutral: re-arm the next sample.
            (60, 0.72, 0.60, left | rs, 0, a | b | rb), // One sample crosses both new thresholds.
            (70, 0.62, 0.60, ls | rs, 0, a | rb),
            (80, 0.30, 0.60, rs, 0, rb), // Above the old soft threshold, below the new release point.
            (90, 0.72, 0.60, left | rs, 0, a | b | rb),
            (100, 0.59, 0.60, 0, left | right, 0), // Same endpoint, different action set while falling.
            (110, 0.23, 0.60, 0, left | right, 0), // Falling below both stages is not neutral.
            (120, 0.00, 0.60, 0, left | right, 0),
            (130, 0.72, 0.60, left, right, x | y),
            (140, 0.62, 0.00, ls, right, x),
            (150, 0.00, 0.95, right, 0, rb | lb),
            (160, 0.00, 0.00, 0, 0, 0),
        ];
        let mut gate = NativeSourceGate::default();
        let epoch = ActionDeviceInstant::now();
        let mut previous = 0_u16;
        let mut edges = [(0, 0); 6];
        for (ms, l, r, down, blocked, buttons) in cases {
            let route = if ms < 100 { first_route } else { second_route };
            let cfg = if ms < 30 { original } else { changed };
            let now = epoch + ActionDeviceDuration::from_millis(ms);
            let sampled = gate.sample_native_sources(
                route, 0, [raw(l), raw(r)], cfg, 0.10, [Default::default(); 2],
                [None; 2], [true; 2], now,
            );
            assert_eq!(sampled, (down, blocked), "frame {ms}: exact down and reserved bits");
            let mut pad = crate::vpad::VirtualPadState { lt: 61, rt: 117, ..Default::default() };
            gate.project_programs(route, sampled.0, sampled.1, now).apply(&mut pad);
            assert_eq!((pad.buttons, pad.lt, pad.rt), (buttons, 61, 117), "frame {ms}: projected state");
            for (edges, mask) in edges.iter_mut().zip([a, b, x, y, rb, lb]) {
                edges.0 += u8::from((pad.buttons & !previous & mask) != 0);
                edges.1 += u8::from((previous & !pad.buttons & mask) != 0);
            }
            previous = pad.buttons;
        }
        assert_eq!(edges, [(3, 3), (3, 3), (1, 1), (1, 1), (2, 2), (1, 1)]);
    }
    #[test]
    fn m57m_capability_edges_retire_only_mapped_stage_clocks_and_keep_fresh_press() {
        // A late capability arrival is not a neutral report, and a missing
        // sample is not a release that can seed the next double-press.
        let scope = serde_json::json!({"device":"synthetic","set":"edge"});
        let entries = std::collections::BTreeMap::from([(S::LtSoft, T::A)]);
        let program = |id, target, activator| NativeCommandProgram {
            commands: vec![NativeCommand { id, target, activator, subcommands: vec![] }],
        };
        let commands = NativeCommandBank::from([
            (S::LtFull, program(1, T::B, NativeActivator::DoublePress { window_ms: 100 })),
            (S::RtFull, program(2, T::Y, NativeActivator::Press)),
        ]);
        let route = Some(((1, 2, 3, 4), Some(17), Some((&scope, None)), &entries, &commands));
        let cfg = [config(Mode::SimpleThreshold); 2];
        let required = digital_required(&entries, &commands);
        assert_eq!(required, [true; 2]);
        assert!(digital_capabilities_changed(required, [true;2], [false,true]));
        assert!(digital_capabilities_changed(required, [true,false], [true;2]));
        assert!(!digital_capabilities_changed(required, [true;2], [true;2]));
        assert!(!digital_capabilities_changed([false,true], [true;2], [false,true]));
        // Analog-only mapping still requires post-sample proof; digital
        // requires both, and an entirely unmapped axis retains legacy behavior.
        assert_eq!(physical_presence([true,false], [false,true], [false,false], [true,true]), [true,false]);
        assert_eq!(physical_presence([false,false], [false,true], [false,true], [false,false]), [true,false]);

        let mut gate = NativeSourceGate::default();
        let start = ActionDeviceInstant::now();
        let ls = S::LtSoft.bit();
        let left = ls | S::LtFull.bit();
        let rf = S::RtFull.bit();
        let right = rf | S::RtSoft.bit();
        let a = T::A.mask();
        let b = T::B.mask();
        let y = T::Y.mask();
        let mut check = |ms, l, r, before, after, down, blocked, buttons| {
            let now = start + ActionDeviceDuration::from_millis(ms);
            let present = physical_presence([false;2], required, before, after);
            let observed = gate.sample_native_sources(
                route, 0, [l, r], cfg, 0.10, [Default::default(); 2],
                [None; 2], present, now,
            );
            assert_eq!(observed, (down, blocked), "frame {ms}: exact source bits");
            let mut pad = crate::vpad::VirtualPadState { lt: 61, rt: 117, ..Default::default() };
            gate.project_programs(route, observed.0, observed.1, now).apply(&mut pad);
            assert_eq!((pad.buttons, pad.lt, pad.rt), (buttons, 61, 117), "frame {ms}: mapped output");
        };
        let both = [true;2];
        let missing_right = [true,false];
        let missing_left = [false,true];
        let full = 29_491;
        let full_band = 28_835;
        let soft = 8_192;
        // Gradual left press, instantaneous right full; right loss/recovery
        // while left's first full tap is primed must not retire the left clock.
        check(0, 0, 0, both, both, 0, left|right, 0);
        check(10, soft, full, both, both, ls|right, 0, a|y);
        check(20, full, full_band, both, both, left|right, 0, a|y);
        check(30, full_band, full, both, both, left|right, 0, a|y);
        check(40, 28_834, 0, both, missing_right, ls, right, a);
        check(45, full-1, 0, missing_right, both, ls, right, a);
        check(50, full, full, both, both, left, right, a|b);
        check(60, full_band, 0, both, both, left, right, a|b);
        check(70, 28_834, full, both, both, ls|right, 0, a|y);
        // Left loss while soft is still held, then a second absence at
        // recovery: stale release and old tap pair cannot activate a new one.
        check(80, 0, full, both, missing_left, right, left, y);
        check(85, 0, full, missing_left, both, right, left, y);
        check(90, full, full, both, both, right, left, y);
        check(95, 0, full, both, both, right, left, y);
        check(100, full, full, both, both, left|right, 0, a|y);
        check(105, full_band, full, both, both, left|right, 0, a|y);
        check(110, 0, full, both, both, right, 0, y);
        check(120, full, full, both, both, left|right, 0, a|b|y);
        check(130, 0, 0, both, both, 0, 0, 0);
    }
}
