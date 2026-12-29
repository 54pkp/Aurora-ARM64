// SPDX-License-Identifier: MIT
//! Call-local processing of permitted 48 kHz mono input. This is a level gate
//! and bounded automatic gain, not an echo canceller or a noise suppressor.
use crate::codec::{FRAME, SAMPLE_RATE};

/// Transmission threshold. Low is retained for legacy saved settings; the
/// current UI offers Off, Medium and High. These are RMS amplitude thresholds.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NoiseGateLevel {
    #[default]
    Off,
    Low,
    Medium,
    High,
}

impl NoiseGateLevel {
    fn threshold(self) -> Option<f32> {
        match self {
            Self::Off => None,
            Self::Low => Some(0.003_981_072),    // -48 dBFS
            Self::Medium => Some(0.015_848_933), // -36 dBFS
            Self::High => Some(0.079_432_82),    // -22 dBFS
        }
    }
}

/// Applied to the next authorized input frame by `Engine::set_input_processing`.
/// Both controls default to off, independently of the existing manual volume.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct InputProcessingConfig {
    pub noise_gate: NoiseGateLevel,
    pub auto_gain_control: bool,
}

// Twenty-millisecond blocks; measure once per frame, slew between samples.
const HOLD_FRAMES: u8 = 3;
const OPEN_STEP: f32 = 1.0 / (0.004 * SAMPLE_RATE as f32);
const CLOSE_STEP: f32 = 1.0 / (0.035 * SAMPLE_RATE as f32);
const FLOOR: f32 = 0.008; // never lift quiet input below about -42 dBFS RMS
const TARGET_RMS: f32 = 0.12;
const MIN_GAIN: f32 = 0.25;
const MAX_GAIN: f32 = 4.0;

pub(crate) struct InputProcessor {
    config: InputProcessingConfig,
    gate_open: bool,
    hold: u8,
    gate_amp: f32,
    auto_gain: f32,
}

impl Default for InputProcessor {
    fn default() -> Self {
        Self {
            config: InputProcessingConfig::default(),
            gate_open: false,
            hold: 0,
            gate_amp: 1.0,
            auto_gain: 1.0,
        }
    }
}

impl InputProcessor {
    pub(crate) fn configure(&mut self, config: InputProcessingConfig) {
        if self.config.noise_gate != config.noise_gate {
            self.gate_open = false;
            self.hold = 0;
            self.gate_amp = if config.noise_gate == NoiseGateLevel::Off { 1.0 } else { 0.0 };
        }
        if self.config.auto_gain_control != config.auto_gain_control {
            self.auto_gain = 1.0;
        }
        self.config = config;
    }

    /// Keep preferences, never the previous source's level, open gate or gain.
    pub(crate) fn reset(&mut self) {
        self.gate_open = false;
        self.hold = 0;
        self.gate_amp = if self.config.noise_gate == NoiseGateLevel::Off { 1.0 } else { 0.0 };
        self.auto_gain = 1.0;
    }

    /// In-place, no allocation or buffering. All authorized frames, including
    /// gate-closed frames, still traverse the same Opus/DTX and RTP clock.
    pub(crate) fn process(&mut self, samples: &mut [f32; FRAME], manual: f32) {
        if !manual.is_finite() || manual <= 0.0 {
            samples.fill(0.0);
            self.reset();
            return;
        }

        let manual = manual.min(4.0);
        let mut sum = 0.0f32;
        let mut peak = 0.0f32;
        let bypass = self.config == InputProcessingConfig::default();
        for x in samples.iter_mut() {
            *x = if x.is_finite() { x.clamp(-1.0, 1.0) } else { 0.0 };
            if bypass {
                *x = (*x * manual).clamp(-1.0, 1.0);
            } else {
                sum += *x * *x;
                peak = peak.max(x.abs());
            }
        }
        if bypass {
            return;
        }
        let rms = (sum / FRAME as f32).sqrt();
        if let Some(open) = self.config.noise_gate.threshold() {
            // Detect on the manual level, never on the automatically boosted
            // signal. Hysteresis and a short hold bridge syllable gaps.
            let level = rms * manual;
            if level >= open || (self.gate_open && level >= open * 0.7) {
                self.gate_open = true;
                self.hold = HOLD_FRAMES;
            } else if self.hold > 0 {
                self.hold -= 1;
            } else {
                self.gate_open = false;
            }
        } else {
            self.gate_open = true;
        }

        // Analyze pre-fader speech, so the AGC cannot undo manual attenuation.
        // Silence is not a target to normalize. Bound the *current* frame too:
        // the previous syllable's boost must not lift the noise floor or clip
        // a sudden peak while the gain controller catches up.
        let (start, end) = if self.config.auto_gain_control {
            let voice = self.gate_open && rms >= FLOOR;
            let cap = if voice { (0.96 / peak).min(MAX_GAIN) } else { 1.0 };
            let start = self.auto_gain.min(cap);
            let desired = if voice { (TARGET_RMS / rms).clamp(MIN_GAIN, MAX_GAIN).min(cap) } else { 1.0 };
            let approach = if desired < start { 0.55 } else { 0.08 };
            let end = start + (desired - start) * approach;
            self.auto_gain = end;
            (start, end)
        } else {
            (1.0, 1.0)
        };
        let delta = (end - start) / FRAME as f32;
        for (i, x) in samples.iter_mut().enumerate() {
            self.gate_amp = if self.gate_open {
                (self.gate_amp + OPEN_STEP).min(1.0)
            } else {
                (self.gate_amp - CLOSE_STEP).max(0.0)
            };
            let auto = start + (i + 1) as f32 * delta;
            *x = (*x * self.gate_amp * auto * manual).clamp(-1.0, 1.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{rms, synthetic_speech};

    fn speech(level: f32) -> [f32; FRAME] {
        let signal = synthetic_speech(7);
        let scale = level / rms(&signal);
        std::array::from_fn(|i| signal[i] * scale)
    }

    fn processor(gate: NoiseGateLevel, auto: bool) -> InputProcessor {
        let mut p = InputProcessor::default();
        p.configure(InputProcessingConfig { noise_gate: gate, auto_gain_control: auto });
        p
    }

    fn render(p: &mut InputProcessor, mut pcm: [f32; FRAME], gain: f32) -> [f32; FRAME] {
        p.process(&mut pcm, gain);
        pcm
    }

    #[test]
    fn w52_voice_processing_off_matches_legacy_pcm_and_sanitizes() {
        let mut pcm = speech(0.28);
        pcm[..6].copy_from_slice(&[f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0, -1.0, 1.0]);
        for gain in [0.25, 1.0, 3.0] {
            let out = render(&mut InputProcessor::default(), pcm, gain);
            for (&actual, &x) in out.iter().zip(&pcm) {
                let old = if x.is_finite() { (x * gain).clamp(-1.0, 1.0) } else { 0.0 };
                assert_eq!(actual.to_bits(), old.to_bits());
            }
        }
    }

    #[test]
    fn w52_voice_processing_thresholds_attack_hold_and_release() {
        use NoiseGateLevel::{High, Low, Medium};
        for (level, gate, opens) in [(0.008,Low,true),(0.008,Medium,false),
            (0.025,Medium,true),(0.025,High,false),(0.10,High,true)] {
            let mut p = processor(gate, false);
            let pcm = speech(level);
            let out = render(&mut p, pcm, 1.0);
            if opens {
                assert!(out[0].abs() < pcm[0].abs() * 0.02);
                assert_eq!(out[FRAME - 1], pcm[FRAME - 1]);
            } else {
                assert_eq!(out, [0.0; FRAME]);
            }
        }
        let mut p = processor(Medium, false);
        render(&mut p, speech(0.04), 1.0);
        let quiet = [0.001; FRAME];
        for _ in 0..HOLD_FRAMES {
            assert_eq!(render(&mut p, quiet, 1.0), quiet);
        }
        let fade = render(&mut p, quiet, 1.0);
        assert!(fade[0] > fade[FRAME-1] && fade[FRAME-1] > 0.0);
        render(&mut p, quiet, 1.0);
        assert_eq!(render(&mut p, quiet, 1.0), [0.0; FRAME]);
        assert_eq!(render(&mut processor(High, true), speech(0.10), 0.25), [0.0; FRAME]);
    }

    #[test]
    fn w52_voice_processing_agc_raises_weak_voice_but_not_floor_or_peaks() {
        let mut p = processor(NoiseGateLevel::Off, true);
        let quiet_voice = speech(0.025);
        let first = render(&mut p, quiet_voice, 1.0);
        assert!(first[0].abs() < quiet_voice[0].abs() * 1.01);
        assert!((0.025..0.035).contains(&rms(&first)));
        let mut out = first;
        for _ in 0..65 { out = render(&mut p, quiet_voice, 1.0); }
        assert!((0.09..=0.101).contains(&rms(&out)));
        let mut sudden_peak = quiet_voice;
        sudden_peak[FRAME/3] = 1.0;
        sudden_peak[3] = f32::NAN;
        let out = render(&mut p, sudden_peak, 1.0);
        assert_eq!(out[3], 0.0);
        assert!(out.iter().all(|x| x.is_finite() && x.abs() <= 0.960_001));
        for _ in 0..65 { render(&mut p, quiet_voice, 1.0); }
        let floor = speech(0.002);
        let out = render(&mut p, floor, 1.0);
        assert!(out.iter().zip(floor).all(|(x,input)| x.abs() <= input.abs()));
        assert_eq!(render(&mut p, [0.0; FRAME], 1.0), [0.0; FRAME]);
    }

    #[test]
    fn w52_voice_processing_manual_reset_reconfigure_and_bypass() {
        let signal = speech(0.03);
        let config = InputProcessingConfig { noise_gate: NoiseGateLevel::Low, auto_gain_control: true };
        let fresh = || processor(config.noise_gate, config.auto_gain_control);
        let reference = render(&mut fresh(), signal, 1.0);
        let (mut p, mut attenuated) = (fresh(), fresh());
        let mut last = reference;
        for _ in 0..40 {
            p.configure(config); // replaying an unchanged setting must not reset attack/AGC
            last = render(&mut p, signal, 1.0);
            let soft = render(&mut attenuated, signal, 0.5);
            assert!(last.iter().zip(soft).all(|(&full,half)| (full * 0.5 - half).abs() < 1e-6));
        }
        assert!(rms(&last) > 2.0 * rms(&reference));
        for invalid in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            assert_eq!(render(&mut p, signal, invalid), [0.0; FRAME]);
            assert_eq!(render(&mut p, signal, 1.0), reference);
        }
        p.reset();
        assert_eq!(render(&mut p, signal, 1.0), reference);
        p.configure(InputProcessingConfig::default());
        assert_eq!(render(&mut p, signal, 1.0), signal);
        p.configure(config);
        assert_eq!(render(&mut p, signal, 1.0), reference);
    }
}
