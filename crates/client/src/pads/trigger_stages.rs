//! Native mapped trigger stages, with release admission independent of analog
//! output. One instance belongs to one existing NativeSourceGate/endpoint.
use super::haptics::{DualStageTriggerConfig, DualStageTriggerState, TriggerOutput};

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
        boundary: bool) -> (TriggerOutput, bool) {
        if !floor.is_finite() {
            *self = Self::default();
            return (TriggerOutput::default(), true);
        }
        let config = config.clamped();
        let floor = floor.clamp(0.0, 0.50);
        let value = f32::from(raw.max(0)) / 32767.0;
        if boundary || self.config != Some(config) || self.floor != floor {
            // Raising the calibration floor while a finger is still down
            // cannot manufacture its release. Preserve the lower observed
            // bound throughout any sequence of config changes while held.
            let release_floor = self.config.map_or(floor, |_| {
                let prior = self.floor.min(floor);
                if self.waiting { prior.min(self.release_floor) } else { prior }
            });
            self.config = Some(config);
            self.floor = floor;
            self.release_floor = release_floor;
            self.waiting = true;
            self.state.set_config(DualStageTriggerConfig {
                full_pull_threshold: config.full_pull_threshold.max(floor + 0.05),
                ..config
            });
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
        let (left, left_blocked) = self.axes[0].sample(raw[0], config[0], floor, boundary);
        let (right, right_blocked) = self.axes[1].sample(raw[1], config[1], floor, boundary);
        Sample { outputs: [left, right], blocked: [left_blocked, right_blocked] }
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
}
