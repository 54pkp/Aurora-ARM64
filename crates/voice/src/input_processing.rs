// SPDX-License-Identifier: MIT
//! Permitted 48 kHz mono input: legacy gate/AGC and independent duplex effects.
use crate::codec::{FRAME, SAMPLE_RATE};

mod echo;
mod noise;

const _: () = assert!(SAMPLE_RATE == 48_000 && FRAME == 960);
pub(crate) const PLAYED_WINDOW: usize = echo::WINDOW;

/// Independent opt-ins. Configured is not evidence that any PCM was processed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DuplexConfig {
    pub echo_cancellation: bool,
    pub noise_suppression: bool,
}

#[derive(Default)]
pub(crate) struct DuplexFilters {
    echo: echo::Echo,
    noise: noise::Noise,
}
impl DuplexFilters {
    pub(crate) fn prepare() {
        noise::Noise::prepare();
    }
    pub(crate) fn clear_echo(&mut self) {
        self.echo = echo::Echo::default();
    }
    pub(crate) fn echo(&mut self, mic: &mut [f32; FRAME], played: &[f32; PLAYED_WINDOW]) -> bool {
        self.echo.process(mic, played)
    }
    pub(crate) fn noise(&mut self, mic: &mut [f32; FRAME]) -> bool {
        self.noise.process(mic)
    }
}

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
const OPEN_SAMPLES: u32 = SAMPLE_RATE * 4 / 1000;
const CLOSE_SAMPLES: u32 = SAMPLE_RATE * 35 / 1000;
// Use a common integer denominator for both ramps. Repeated floating-point
// addition/subtraction leaves the gate shy of its endpoint at 192/1680
// samples; the exact level also survives a mid-ramp direction reversal.
const GATE_FULL: u32 = OPEN_SAMPLES * CLOSE_SAMPLES;
const FLOOR: f32 = 0.008; // never lift quiet input below about -42 dBFS RMS
const TARGET_RMS: f32 = 0.12;
const MIN_GAIN: f32 = 0.25;
const MAX_GAIN: f32 = 4.0;

pub(crate) struct InputProcessor {
    config: InputProcessingConfig,
    gate_open: bool,
    hold: u8,
    gate_level: u32,
    auto_gain: f32,
}

impl Default for InputProcessor {
    fn default() -> Self {
        Self {
            config: InputProcessingConfig::default(),
            gate_open: false,
            hold: 0,
            gate_level: GATE_FULL,
            auto_gain: 1.0,
        }
    }
}

impl InputProcessor {
    pub(crate) fn configure(&mut self, config: InputProcessingConfig) {
        if self.config.noise_gate != config.noise_gate {
            self.gate_open = false;
            self.hold = 0;
            self.gate_level = if config.noise_gate == NoiseGateLevel::Off { GATE_FULL } else { 0 };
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
        self.gate_level = if self.config.noise_gate == NoiseGateLevel::Off { GATE_FULL } else { 0 };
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
        let mut damaged = false;
        for x in samples.iter_mut() {
            *x = if x.is_finite() {
                x.clamp(-1.0, 1.0)
            } else {
                damaged = true;
                0.0
            };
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
        if damaged {
            // Render the surviving samples from a clean state, and don't use
            // the damaged frame to seed the next frame's gain or gate.
            self.reset();
        }
        if peak == 0.0 {
            // Keep the gate's normal hold/release, but never carry a speech
            // boost across hard silence.
            self.auto_gain = 1.0;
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
            // Respect attenuation, but include fader boosts in peak headroom.
            let cap = (0.96 / (peak * manual.max(1.0))).min(if voice { MAX_GAIN } else { 1.0 });
            let start = self.auto_gain.min(cap);
            // Below the RMS floor a sparse impulse can still exhaust peak
            // headroom after the manual fader. Bound both ends of the ramp.
            let desired = if voice { (TARGET_RMS / rms).clamp(MIN_GAIN, MAX_GAIN) } else { 1.0 };
            let desired = desired.min(cap);
            let approach = if desired < start { 0.55 } else { 0.08 };
            let end = start + (desired - start) * approach;
            self.auto_gain = end;
            (start, end)
        } else {
            (1.0, 1.0)
        };
        let delta = (end - start) / FRAME as f32;
        for (i, x) in samples.iter_mut().enumerate() {
            self.gate_level = if self.gate_open {
                (self.gate_level + CLOSE_SAMPLES).min(GATE_FULL)
            } else {
                self.gate_level.saturating_sub(OPEN_SAMPLES)
            };
            let gate_amp = self.gate_level as f32 / GATE_FULL as f32;
            let auto = start + (i + 1) as f32 * delta;
            *x = (*x * gate_amp * auto * manual).clamp(-1.0, 1.0);
        }
        if damaged {
            self.reset();
        }
    }
}

#[cfg(test)]
mod duplex_tests {
    use super::*;
    fn sequence<const N: usize>(seed: u32, amplitude: f32) -> [f32; N] {
        let mut state = seed;
        std::array::from_fn(|_| {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            ((state >> 8) as f32 / 16777216.0 * 2.0 - 1.0) * amplitude
        })
    }
    fn echo_of(r: &[f32; PLAYED_WINDOW]) -> [f32; FRAME] {
        std::array::from_fn(|i| {
            0.55 * r[i + echo::TAPS - 1 - 11] - 0.14 * r[i + echo::TAPS - 1 - 34]
        })
    }
    fn pow(s: &[f32]) -> f64 {
        s.iter().map(|x| f64::from(*x).powi(2)).sum()
    }
    fn error(x: &[f32], y: &[f32]) -> f64 {
        x.iter().zip(y).map(|(a, b)| f64::from(a - b).powi(2)).sum()
    }
    #[test]
    fn w52_duplex_48k_echo_multipath_double_talk_and_near_only() {
        let mut dsp = DuplexFilters::default();
        for k in 0..8 {
            let r = sequence(32147 + 71 * k, 0.27);
            let mut m = echo_of(&r);
            assert!(dsp.echo(&mut m, &r));
        }
        let r = sequence(728591, 0.27);
        let echo = echo_of(&r);
        let bg = sequence::<FRAME>(73412, 0.006);
        let mut mic = std::array::from_fn(|i| echo[i] + bg[i]);
        let before = pow(&mic);
        assert!(dsp.echo(&mut mic, &r));
        let erle = 10.0 * (before / pow(&mic)).log10();
        assert!(
            erle > 20.0 && pow(&mic) > 1e-6,
            "echo attenuation {erle:.2} dB"
        );
        let near = sequence::<FRAME>(940321, 0.15);
        let mut double = std::array::from_fn(|i| echo[i] + near[i] + bg[i]);
        assert!(dsp.echo(&mut double, &r));
        let near_snr = 10.0 * (pow(&near) / error(&double, &near)).log10();
        assert!(
            near_snr > 20.0,
            "double-talk near-end fidelity {near_snr:.2} dB"
        );
        let mut near_only = near;
        assert!(!dsp.echo(&mut near_only, &r));
        assert_eq!(near_only, near);
        let mut no_reference = near;
        assert!(!dsp.echo(&mut no_reference, &[0.0; PLAYED_WINDOW]));
        assert_eq!(no_reference, near);
    }
    #[test]
    fn w52_duplex_noise_raises_snr_without_gating_or_eating_impulses() {
        let mut dsp = DuplexFilters::default();
        for k in 0..12 {
            dsp.noise(&mut sequence(18201 + 57 * k, 0.025));
        }
        let noise = sequence::<FRAME>(341005, 0.025);
        let mut clean = noise;
        assert!(dsp.noise(&mut clean));
        let attenuation = 10.0 * (pow(&noise) / pow(&clean)).log10();
        assert!(
            attenuation > 6.0 && pow(&clean) > 0.001,
            "noise reduction {attenuation:.2} dB"
        );
        let near: [f32; FRAME] = std::array::from_fn(|i| {
            let t = i as f32 / 48000.0;
            0.15 * (std::f32::consts::TAU * 315.0 * t).sin()
                + 0.08 * (std::f32::consts::TAU * 809.0 * t).sin()
        });
        let mut mix = std::array::from_fn(|i| near[i] + noise[i]);
        let before = error(&mix, &near);
        assert!(dsp.noise(&mut mix));
        let improvement = 10.0 * (before / error(&mix, &near)).log10();
        let projection = mix
            .iter()
            .zip(&near)
            .map(|(x, y)| f64::from(x * y))
            .sum::<f64>()
            / pow(&near);
        assert!(
            improvement > 0.7 && (0.85..1.12).contains(&projection),
            "SNR delta {improvement:.2} dB, near projection {projection:.3}"
        );
        let mut pulse = [0.0; FRAME];
        pulse[447] = 0.8;
        let exact = pulse;
        assert!(!dsp.noise(&mut pulse));
        assert_eq!(pulse, exact);
        let mut silent = [0.0; FRAME];
        assert!(!dsp.noise(&mut silent));
        assert_eq!(silent, [0.0; FRAME]);
    }

    #[test]
    fn w52_echo_never_injects_reference_into_silent_runs() {
        let mut dsp = DuplexFilters::default();
        for k in 0..8 {
            let reference = sequence(32147 + 71 * k, 0.27);
            assert!(dsp.echo(&mut echo_of(&reference), &reference));
        }
        let reference = sequence(502_507, 0.27);
        let mut mic = echo_of(&reference);
        mic[..93].fill(0.0);
        mic[317..383].fill(0.0);
        assert!(dsp.echo(&mut mic, &reference));
        assert!(mic[..93].iter().all(|&x| x == 0.0));
        assert!(mic[317..383].iter().all(|&x| x == 0.0));

        let mut silence = [0.0; FRAME];
        assert!(!dsp.echo(&mut silence, &reference));
        assert_eq!(silence, [0.0; FRAME]);
        let near = sequence::<FRAME>(940_321, 0.20);
        let echo = echo_of(&reference);
        let mut actual = std::array::from_fn(|i| echo[i] + near[i]);
        let mut fresh = actual;
        assert_eq!(
            dsp.echo(&mut actual, &reference),
            DuplexFilters::default().echo(&mut fresh, &reference)
        );
        assert_eq!(actual, fresh);
    }

    #[test]
    fn w52_noise_preserves_unaligned_dropouts_and_reprimes_after_digital_silence() {
        let mut dsp = DuplexFilters::default();
        for k in 0..12 {
            dsp.noise(&mut sequence(18_201 + 57 * k, 0.025));
        }
        let mut partial = sequence::<FRAME>(341_005, 0.025);
        for (i, x) in partial.iter_mut().enumerate() {
            *x += if (i / 11) % 2 == 0 { -0.065 } else { 0.065 };
        }
        for (i, x) in partial[77..146].iter_mut().enumerate() {
            *x = if i % 2 == 0 { 0.0 } else { -0.0 };
        }
        let dry = partial;
        assert!(dsp.noise(&mut partial));
        for (input, out) in dry[77..146].iter().zip(&partial[77..146]) {
            assert_eq!(input.to_bits(), out.to_bits());
        }

        let mut silence = [-0.0; FRAME];
        assert!(!dsp.noise(&mut silence));
        assert!(silence.iter().all(|x| x.to_bits() == (-0.0_f32).to_bits()));
        let mut cold = DuplexFilters::default();
        let mut resumed = false;
        for k in 0..12 {
            let next = sequence::<FRAME>(100_019 + 57 * k, 0.008);
            let (mut actual, mut expected) = (next, next);
            let applied = dsp.noise(&mut actual);
            assert_eq!(applied, cold.noise(&mut expected));
            assert_eq!(actual, expected);
            if k < 3 {
                assert!(!applied);
                assert_eq!(actual, next);
            }
            resumed |= applied;
        }
        assert!(resumed);
    }

    #[test]
    fn w52_invalid_echo_window_keeps_mic_dry_and_forgets_the_previous_path() {
        for bad in [f32::NAN, f32::INFINITY, 1.01] {
            let mut dsp = DuplexFilters::default();
            for k in 0..8 {
                let reference = sequence(32_147 + 71 * k, 0.27);
                assert!(dsp.echo(&mut echo_of(&reference), &reference));
            }
            let reference = sequence(728_591, 0.27);
            let mut damaged = reference;
            damaged[PLAYED_WINDOW - 1] = bad;
            let near = sequence::<FRAME>(940_321, 0.20);
            let mut dry = near;
            assert!(!dsp.echo(&mut dry, &damaged));
            assert_eq!(dry, near);
            let echo = echo_of(&reference);
            let mut actual = std::array::from_fn(|i| near[i] + echo[i]);
            let mut expected = actual;
            assert_eq!(
                dsp.echo(&mut actual, &reference),
                DuplexFilters::default().echo(&mut expected, &reference)
            );
            assert_eq!(actual, expected);
        }
    }

    #[test]
    fn w52_noise_leaves_hop_edges_and_silent_hops_unchanged() {
        let mut dsp = DuplexFilters::default();
        for k in 0..12 {
            dsp.noise(&mut sequence(18201 + 57 * k, 0.025));
        }
        let mut pcm = sequence::<FRAME>(341_005, 0.025);
        pcm[32 * 8..32 * 9].fill(0.0);
        let dry = pcm;
        assert!(dsp.noise(&mut pcm));
        for (processed, input) in pcm.chunks_exact(32).zip(dry.chunks_exact(32)) {
            assert_eq!(processed[0], input[0]);
            assert_eq!(processed[31], input[31]);
        }
        assert_eq!(pcm[32 * 8..32 * 9], [0.0; 32]);
        assert!(pow(&pcm) < 0.35 * pow(&dry));

        let mut damaged = dry;
        damaged[17] = f32::NAN;
        assert!(!dsp.noise(&mut damaged));
        let mut next = dry;
        assert!(!dsp.noise(&mut next));
        assert_eq!(next, dry);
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
    fn w52_voice_processing_exact_gate_sample_endpoints_and_reopen() {
        let mut p = processor(NoiseGateLevel::Medium, false);
        // Non-musical rectangular pulse and low-level DC witness: no audio
        // fixture or device. The low witness makes the gate's tail measurable.
        let pulse = [0.125; FRAME];
        let quiet = [0.001; FRAME];
        let attack = render(&mut p, pulse, 1.0);
        let open = OPEN_SAMPLES as usize;
        assert!(attack[open - 2] < pulse[0]);
        assert_eq!(attack[open - 1], pulse[0]);
        assert!(attack[open..].iter().all(|&v| v == pulse[0]));
        for _ in 0..HOLD_FRAMES {
            assert_eq!(render(&mut p, quiet, 1.0), quiet);
        }
        let first = render(&mut p, quiet, 1.0);
        assert!(first[0] > first[FRAME - 1] && first[FRAME - 1] > 0.0);
        let second = render(&mut p, quiet, 1.0);
        let tail = CLOSE_SAMPLES as usize - FRAME;
        assert!(second[tail - 2] > 0.0);
        assert!(second[tail - 1..].iter().all(|&v| v == 0.0));

        render(&mut p, pulse, 1.0);
        for _ in 0..HOLD_FRAMES {
            render(&mut p, quiet, 1.0);
        }
        render(&mut p, quiet, 1.0);
        let level = p.gate_level;
        assert_eq!(level, GATE_FULL - FRAME as u32 * OPEN_SAMPLES);
        let reopened = render(&mut p, pulse, 1.0);
        assert_eq!(reopened[0], pulse[0] * ((level + CLOSE_SAMPLES) as f32 / GATE_FULL as f32));
        let remaining = (GATE_FULL - level).div_ceil(CLOSE_SAMPLES) as usize;
        assert!(reopened[remaining - 2] < pulse[0]);
        assert_eq!(reopened[remaining - 1], pulse[0]);
        p.reset();
        assert_eq!(p.gate_level, 0);
        assert_eq!(render(&mut p, pulse, 1.0), attack);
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

    #[test]
    fn w52_post_mute_subfloor_impulse_respects_manual_fader_peak_cap() {
        let mut p = processor(NoiseGateLevel::Off, true);
        let speech = [0.025; FRAME];
        for _ in 0..30 {
            render(&mut p, speech, 1.0);
        }
        for (i, level) in [(FRAME / 2, 0.245), (FRAME - 1, -0.245)] {
            let mut impulse = [0.0; FRAME];
            impulse[i] = level;
            assert!(rms(&impulse) < FLOOR);
            assert_eq!(render(&mut p, impulse, 0.0), [0.0; FRAME]);
            let out = render(&mut p, impulse, 4.0);
            assert!((out[i] - 0.96 * level.signum()).abs() < 1e-6);
            assert!(out.iter().enumerate().all(|(j, x)| j == i || *x == 0.0));
        }
    }

    #[test]
    fn w52_voice_processing_isolates_gain_across_hard_silence_and_damage() {
        let make = || processor(NoiseGateLevel::Off, true);
        let signal = [0.025; FRAME];
        let expected = render(&mut make(), signal, 1.0);
        let mut p = make();
        for damaged in [false, true] {
            for _ in 0..30 {
                render(&mut p, signal, 1.0);
            }
            let mut interrupted = [0.0; FRAME];
            if damaged {
                interrupted = signal;
                interrupted[0] = f32::INFINITY;
                interrupted[17] = f32::NAN;
            }
            let actual = render(&mut p, interrupted, 1.0);
            assert!(actual.iter().all(|v| v.is_finite()));
            assert_eq!(actual[0], 0.0);
            assert_eq!(actual[17], 0.0);
            assert_eq!(render(&mut p, signal, 1.0), expected);
        }

        let mut transient = signal;
        transient[FRAME / 2] = 0.7;
        for manual in [0.5, 1.0, 4.0] {
            let out = render(&mut p, transient, manual);
            assert!(out.iter().all(|x| x.abs() <= 0.960_001));
        }
    }
}
