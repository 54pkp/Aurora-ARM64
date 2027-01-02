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
// Same pre-fader frame energy threshold and quiet interval as the noise
// analyser (its orthonormal subband energy is also sum(sample^2)).
const QUIET_FRAME_ENERGY: f32 = 1e-9;
const QUIET_RESET_FRAMES: u8 = 6; // 120 ms, not an ordinary syllable pause
const FLOOR: f32 = 0.008; // never lift quiet input below about -42 dBFS RMS
const TARGET_RMS: f32 = 0.12;
const MIN_GAIN: f32 = 0.25;
const MAX_GAIN: f32 = 4.0;

fn sub_analysis_sample(x: f32) -> bool {
    x * x <= QUIET_FRAME_ENERGY / FRAME as f32
}

/// A sustained sub-analysis run can start and finish inside nonquiet packets.
/// Count only samples individually proved quiet enough for a whole frame;
/// retain the existing summed-energy rule for nonuniform whole quiet packets.
/// The 120 ms threshold exceeds a packet, so only its prefix/suffix can cross it.
fn sustained_quiet_edge(samples: &[f32; FRAME], previous_tail: usize) -> (bool, usize) {
    const LIMIT: usize = FRAME * QUIET_RESET_FRAMES as usize;
    let quiet = |x: &&f32| sub_analysis_sample(**x);
    let leading = samples.iter().take_while(quiet).count();
    let joined = previous_tail + leading;
    let tail = if leading == FRAME {
        joined.min(LIMIT)
    } else {
        samples.iter().rev().take_while(quiet).count()
    };
    (joined >= LIMIT, tail)
}

pub(crate) struct InputProcessor {
    config: InputProcessingConfig,
    gate_open: bool,
    hold: u8,
    gate_level: u32,
    auto_gain: f32,
    trailing_agc_zeros: usize,
    agc_quiet_frames: u8,
    agc_quiet_tail: usize,
}

impl Default for InputProcessor {
    fn default() -> Self {
        Self {
            config: InputProcessingConfig::default(),
            gate_open: false,
            hold: 0,
            gate_level: GATE_FULL,
            auto_gain: 1.0,
            trailing_agc_zeros: 0,
            agc_quiet_frames: 0,
            agc_quiet_tail: 0,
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
            self.trailing_agc_zeros = 0;
            self.agc_quiet_frames = 0;
            self.agc_quiet_tail = 0;
        }
        self.config = config;
    }

    /// Keep preferences, never the previous source's level, open gate or gain.
    pub(crate) fn reset(&mut self) {
        self.gate_open = false;
        self.hold = 0;
        self.gate_level = if self.config.noise_gate == NoiseGateLevel::Off { GATE_FULL } else { 0 };
        self.auto_gain = 1.0;
        self.trailing_agc_zeros = 0;
        self.agc_quiet_frames = 0;
        self.agc_quiet_tail = 0;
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
        if self.config.auto_gain_control {
            // A nonzero but sub-analysis gap can retire the old source's
            // attenuation just like the upstream noise estimator. Small
            // isolated pauses keep their gain; this changes neither PCM
            // eligibility nor noise-gate hold, and does not buffer samples.
            if sum <= QUIET_FRAME_ENERGY {
                self.agc_quiet_frames =
                    self.agc_quiet_frames.saturating_add(1).min(QUIET_RESET_FRAMES);
                if self.agc_quiet_frames == QUIET_RESET_FRAMES {
                    self.auto_gain = 1.0;
                }
            } else {
                self.agc_quiet_frames = 0;
            }

            // A full 20 ms dropout may straddle two nonempty captures. Forget
            // the former source's gain regardless of packet alignment, while
            // leaving the gate's ordinary syllable hold/release untouched.
            let leading = samples.iter().take_while(|&&x| x == 0.0).count();
            let (sustained, quiet_tail) = sustained_quiet_edge(samples, self.agc_quiet_tail);
            self.agc_quiet_tail = quiet_tail;
            if self.trailing_agc_zeros + leading >= FRAME || sustained {
                self.auto_gain = 1.0;
            }
            self.trailing_agc_zeros = if leading == FRAME {
                FRAME
            } else {
                samples.iter().rev().take_while(|&&x| x == 0.0).count()
            };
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
    fn m57c_quiet_input_gap_retires_history_on_samples_not_packet_alignment() {
        let run = |noise: bool, agc: bool, head: usize, length: usize, interrupt: bool| {
            let chain = || {
                let mut input = InputProcessor::default();
                input.configure(InputProcessingConfig {
                    noise_gate: NoiseGateLevel::Off, auto_gain_control: agc,
                });
                (DuplexFilters::default(), input)
            };
            let render = |c: &mut (DuplexFilters, InputProcessor), mut pcm: [f32; FRAME]| {
                let applied = noise && c.0.noise(&mut pcm);
                c.1.process(&mut pcm, 1.0);
                (applied, pcm)
            };
            let quiet = std::array::from_fn(|i| if i % 2 == 0 { 2e-8 } else { -2e-8 });
            let mut active = chain();
            for n in 0..36 {
                render(&mut active, sequence::<FRAME>(18_201 + 57 * n, 0.45));
            }
            let tail = length - 5 * FRAME - head;
            let mut left = sequence::<FRAME>(77_443, 0.45);
            left[FRAME - tail - 1] = 0.20;
            left[FRAME - tail..].copy_from_slice(&quiet[FRAME - tail..]);
            render(&mut active, left);
            for packet in 0..5 {
                let mut gap = quiet;
                if interrupt && packet == 2 {
                    gap[FRAME / 2] = 0.04;
                }
                render(&mut active, gap);
            }
            // No digital zeros: this is a quiet analog gap, not a 20 ms dropout.
            // A low-level synthetic bipolar pulse train is the first returning input.
            let mut first = std::array::from_fn(|i| if i % 10 < 5 { 0.027 } else { -0.027 });
            first[..head].copy_from_slice(&quiet[..head]);
            let actual = render(&mut active, first);
            let mut cold = chain();
            let expected = render(&mut cold, first);
            assert!(actual.1.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
            let delta = error(&actual.1[head..], &expected.1[head..]);
            let next = sequence::<FRAME>(94_305, 0.025);
            let continued = render(&mut active, next);
            let fresh_next = render(&mut cold, next);
            if length >= 6 * FRAME && !interrupt {
                assert!(actual == expected,
                    "old level survived: noise={noise} agc={agc} leading={head} gap={length} squared error={delta}");
                assert_eq!(continued, fresh_next);
            } else {
                // Five returning samples alone are a protected sparse transient:
                // even the warm noise filter must leave it dry. The next full
                // packet must still show retention of the old model or gain.
                assert!(error(&continued.1, &fresh_next.1) > 1e-7,
                    "ordinary/interrupted pause lost history: noise={noise} agc={agc} leading={head} gap={length}");
                if noise && !agc && FRAME - head == 5 {
                    assert!(!actual.0);
                    assert_eq!(actual.1, first);
                }
            }
        };
        for (noise, agc) in [(true, false), (false, true), (true, true)] {
            for head in [33, 503, FRAME - 5] {
                for length in [6 * FRAME - 1, 6 * FRAME, 6 * FRAME + 1] {
                    run(noise, agc, head, length, false);
                }
            }
            run(noise, agc, 503, 6 * FRAME + 1, true);
        }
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
    fn w53_echo_preserves_short_digital_gaps_across_capture_edges() {
        let mut dsp = DuplexFilters::default();
        for k in 0..8 {
            let r = sequence(32_147 + 71 * k, 0.27);
            assert!(dsp.echo(&mut echo_of(&r), &r));
        }
        // A 32-sample gap can have just one sample in either packet. Also
        // protect interior short gaps without skipping surrounding echo.
        for (tail, head) in [(1, 31), (16, 16), (31, 1)] {
            let r = sequence(710_301, 0.27);
            let mut left = echo_of(&r);
            left[FRAME - tail..].fill(-0.0);
            left[273..276].fill(0.0);
            let left_power = pow(&left);
            assert!(dsp.echo(&mut left, &r));
            assert!(pow(&left) < left_power);
            assert!(left[FRAME - tail..].iter().all(|x| x.to_bits() == (-0.0_f32).to_bits()));
            assert!(left[273..276].iter().all(|x| x.to_bits() == 0));

            let next = sequence(710_327, 0.27);
            let mut right = echo_of(&next);
            right[..head].fill(-0.0);
            assert!(dsp.echo(&mut right, &next));
            assert!(right[..head].iter().all(|x| x.to_bits() == (-0.0_f32).to_bits()));
        }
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
    fn m48k_chained_noise_and_agc_resume_at_split_silence_boundary() {
        let mut warm = || {
            let mut filters = DuplexFilters::default();
            let mut input = InputProcessor::default();
            input.configure(InputProcessingConfig {
                noise_gate: NoiseGateLevel::Off, auto_gain_control: true,
            });
            let mut learned = false;
            for hop in 0..40 {
                let mut pcm = sequence::<FRAME>(18_201 + 57 * hop, 0.48);
                learned = filters.noise(&mut pcm);
                input.process(&mut pcm, 1.0);
            }
            assert!(learned, "synthetic old source must train the real filter");
            (filters, input)
        };
        let fresh = || {
            let mut input = InputProcessor::default();
            input.configure(InputProcessingConfig {
                noise_gate: NoiseGateLevel::Off, auto_gain_control: true,
            });
            (DuplexFilters::default(), input)
        };
        let step = |chain: &mut (DuplexFilters, InputProcessor), mut pcm: [f32; FRAME]| {
            let applied = chain.0.noise(&mut pcm);
            chain.1.process(&mut pcm, 1.5);
            assert_eq!(pcm.len(), FRAME);
            assert!(pcm.iter().all(|x| x.is_finite() && x.abs() <= 0.960_001));
            (applied, pcm.map(f32::to_bits))
        };

        for leading in [7, 487, FRAME - 7] {
            for gap in [FRAME - 1, FRAME, FRAME + 1] {
                let mut chain = warm();
                let tail = gap - leading;
                let mut old = sequence::<FRAME>(77_443, 0.38);
                old[FRAME - tail..].fill(-0.0);
                let (_, old_output) = step(&mut chain, old);
                assert!(old_output[FRAME - tail..].iter().all(|&x| x == (-0.0f32).to_bits()));
                let mut resumed = sequence::<FRAME>(341_005, 0.030);
                resumed[..leading].fill(-0.0);
                let got = step(&mut chain, resumed);
                assert!(got.1[..leading].iter().all(|&x| x == (-0.0f32).to_bits()));
                let expected = step(&mut fresh(), resumed);
                if gap < FRAME {
                    assert_ne!(got, expected, "short pause must retain source history");
                } else {
                    assert_eq!(got, expected, "old filter/gain survived dropout {gap}, leading {leading}");
                }
            }
        }

        for quiet_count in [1, 5, 6] {
            let mut chain = warm();
            let tiny = sequence::<FRAME>(77_443, 1e-8);
            for _ in 0..quiet_count {
                assert!(!step(&mut chain, tiny).0);
            }
            let current = sequence::<FRAME>(941_005, 0.030);
            let got = step(&mut chain, current);
            let expected = step(&mut fresh(), current);
            if quiet_count < 6 {
                assert!(got.0, "ordinary quiet pause retired the old model");
                assert_ne!(got, expected);
            } else {
                assert_eq!(got, expected, "old filter/gain survived a sustained quiet run");
            }
        }

        for damaged in [false, true] {
            let mut chain = warm();
            let mut gap = [-0.0; FRAME];
            if damaged {
                gap[3] = f32::NAN;
                gap[FRAME - 1] = f32::INFINITY;
            }
            let (applied, bits) = step(&mut chain, gap);
            assert!(!applied);
            assert!(bits.into_iter().all(|x| f32::from_bits(x) == 0.0));
            let current = sequence::<FRAME>(441_005, 0.030);
            assert_eq!(step(&mut chain, current), step(&mut fresh(), current));
        }
    }

    #[test]
    fn w53_m43h_sub_analysis_silence_retires_noise_floor_before_gate() {
        let train = || {
            let mut filters = DuplexFilters::default();
            let mut last_applied = false;
            for k in 0..12 {
                last_applied = filters.noise(&mut sequence(18_201 + 57 * k, 0.045));
            }
            assert!(last_applied, "stationary test background must be learned");
            filters
        };
        let first_voice = sequence::<FRAME>(341_005, 0.038);
        let tiny = sequence::<FRAME>(77_443, 1.0e-8);
        assert!(tiny.iter().any(|&sample| sample != 0.0));
        let gate = || {
            let mut input = InputProcessor::default();
            input.configure(InputProcessingConfig {
                noise_gate: NoiseGateLevel::Medium,
                auto_gain_control: false,
            });
            input
        };
        let mut expected = first_voice;
        assert!(!DuplexFilters::default().noise(&mut expected));
        gate().process(&mut expected, 1.0);
        assert!(expected[FRAME / 2..].iter().any(|&sample| sample != 0.0));

        // One quiet packet is not a new source. A real quiet run at the
        // existing analysis floor is, even without any exact digital zeros.
        for silence_frames in [1, 6] {
            let mut filters = train();
            for _ in 0..silence_frames {
                let mut silence = tiny;
                assert!(!filters.noise(&mut silence));
                assert_eq!(silence, tiny);
            }
            let mut actual = first_voice;
            let applied = filters.noise(&mut actual);
            gate().process(&mut actual, 1.0);
            if silence_frames == 1 {
                assert!(applied, "a short pause discarded the learned filter");
                assert_ne!(actual, expected);
            } else {
                assert!(!applied, "old floor still suppressed the first new frame");
                assert_eq!(actual, expected);
                let mut recovered = false;
                for k in 0..12 {
                    recovered |= filters.noise(&mut sequence(12_331 + 57 * k, 0.012));
                }
                assert!(recovered, "noise suppression did not re-prime");
            }
        }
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

    fn speech_like<const N: usize>(seed: u32, amplitude: f32, freqs: [f32; 3]) -> [f32; N] {
        let noise = sequence::<N>(seed, amplitude * 0.25);
        let phase = (seed % 997) as f32 / 997.0 * std::f32::consts::TAU;
        std::array::from_fn(|i| {
            let t = i as f32 / SAMPLE_RATE as f32;
            let env = 0.65 + 0.35 * (std::f32::consts::TAU * 37.0 * t + phase).sin();
            let tonal = 0.55 * (std::f32::consts::TAU * freqs[0] * t + phase).sin()
                + 0.30 * (std::f32::consts::TAU * freqs[1] * t + 1.7 * phase).sin()
                + 0.15 * (std::f32::consts::TAU * freqs[2] * t + 2.3 * phase).sin();
            (tonal * amplitude * env + noise[i]).clamp(-1.0, 1.0)
        })
    }

    fn echo_path(r: &[f32; PLAYED_WINDOW], g1: f32, d1: usize, g2: f32, d2: usize) -> [f32; FRAME] {
        std::array::from_fn(|i| {
            g1 * r[i + echo::TAPS - 1 - d1] + g2 * r[i + echo::TAPS - 1 - d2]
        })
    }

    #[test]
    fn w52_m27l_echo_freezes_on_quiet_and_midframe_double_talk_without_tap_drift() {
        let mut dsp = DuplexFilters::default();
        for k in 0..8 {
            let r = sequence(32_147 + 71 * k, 0.27);
            assert!(dsp.echo(&mut echo_of(&r), &r));
        }

        // Quiet local voice during loud far-end playback must stay intact
        // instead of entering NLMS adaptation and dragging the echo taps.
        let r = sequence(728_591, 0.27);
        let echo = echo_of(&r);
        let quiet_near = speech_like::<FRAME>(940_321, 0.05, [210.0, 430.0, 890.0]);
        let mut quiet_double = std::array::from_fn(|i| echo[i] + quiet_near[i]);
        assert!(dsp.echo(&mut quiet_double, &r));
        let quiet_snr = 10.0 * (pow(&quiet_near) / error(&quiet_double, &quiet_near)).log10();
        assert!(quiet_snr > 25.0, "quiet double-talk SNR {quiet_snr:.2} dB");

        // Late-frame local speech onset (final 100 samples = 2.08 ms of a 20 ms
        // frame) must freeze adaptation so neither onset nor next-frame ERLE degrades.
        let onset = 860;
        let tail_voice = speech_like::<FRAME>(940_777, 0.18, [210.0, 430.0, 890.0]);
        let late_near: [f32; FRAME] = std::array::from_fn(|i| if i >= onset { tail_voice[i] } else { 0.0 });
        let mut late_double = std::array::from_fn(|i| echo[i] + late_near[i]);
        assert!(dsp.echo(&mut late_double, &r));
        let onset_snr = 10.0 * (pow(&late_near[onset..]) / error(&late_double[onset..], &late_near[onset..])).log10();
        assert!(onset_snr > 25.0, "mid-frame onset double-talk SNR {onset_snr:.2} dB");

        // Verify taps did not drift on the immediately following frame.
        let r_next = sequence(828_591, 0.27);
        let bg = sequence::<FRAME>(73_412, 0.004);
        let mut next_echo = std::array::from_fn(|i| echo_of(&r_next)[i] + bg[i]);
        let before = pow(&next_echo);
        assert!(dsp.echo(&mut next_echo, &r_next));
        let next_erle = 10.0 * (before / pow(&next_echo)).log10();
        assert!(next_erle > 25.0, "post-double-talk ERLE {next_erle:.2} dB");
        assert!(next_echo.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
    }

    #[test]
    fn w52_m27l_echo_handles_far_end_sudden_stop_tail_and_never_corrupts_near_only() {
        let mut dsp = DuplexFilters::default();
        for k in 0..8 {
            let r = sequence(32_147 + 71 * k, 0.27);
            assert!(dsp.echo(&mut echo_of(&r), &r));
        }

        // Far-end suddenly stops mid-frame or right at the frame boundary (tail only).
        for stop_at in [95usize, 160, 320, 600] {
            let full = sequence::<PLAYED_WINDOW>(728_591, 0.27);
            let stopped: [f32; PLAYED_WINDOW] =
                std::array::from_fn(|i| if i < stop_at { full[i] } else { 0.0 });
            let echo = echo_of(&stopped);
            let bg = sequence::<FRAME>(73_412, 0.006);
            let mut tail_only = std::array::from_fn(|i| echo[i] + bg[i]);
            assert!(dsp.echo(&mut tail_only, &stopped));
            let tail_snr = 10.0 * (pow(&bg) / error(&tail_only, &bg)).log10();
            assert!(tail_snr > 25.0, "stop={stop_at} echo tail residual SNR {tail_snr:.2} dB");

            let near = speech_like::<FRAME>(940_321, 0.18, [210.0, 430.0, 890.0]);
            let mut double = std::array::from_fn(|i| echo[i] + near[i] + bg[i]);
            assert!(dsp.echo(&mut double, &stopped));
            let near_bg: [f32; FRAME] = std::array::from_fn(|i| near[i] + bg[i]);
            let dt_snr = 10.0 * (pow(&near_bg) / error(&double, &near_bg)).log10();
            assert!(dt_snr > 25.0, "stop={stop_at} double-talk SNR {dt_snr:.2} dB");
        }

        // Pure local speech with no echo must remain untouched byte-for-byte
        // during far-end stop tails and speech-like far-end playback.
        for k in 0..40u32 {
            let full = sequence::<PLAYED_WINDOW>(10_000 + 97 * k, 0.27);
            let tail_ref: [f32; PLAYED_WINDOW] =
                std::array::from_fn(|i| if i < 95 { full[i] } else { 0.0 });
            let near = speech_like::<FRAME>(50_000 + 131 * k, 0.20, [235.0, 470.0, 940.0]);
            let mut dry_tail = near;
            assert!(!dsp.echo(&mut dry_tail, &tail_ref), "tail false hit k={k}");
            assert_eq!(dry_tail, near);

            let far_speech = speech_like::<PLAYED_WINDOW>(10_000 + 97 * k, 0.25, [190.0, 380.0, 760.0]);
            let mut dry_speech = near;
            assert!(!dsp.echo(&mut dry_speech, &far_speech), "speech false hit k={k}");
            assert_eq!(dry_speech, near);
        }

        // Even a cold canceller must not mistake independent same-pitch local speech for echo.
        let mut cold = DuplexFilters::default();
        let far_same = speech_like::<PLAYED_WINDOW>(1_111, 0.25, [220.0, 440.0, 880.0]);
        let near_same = speech_like::<FRAME>(2_222, 0.20, [220.0, 440.0, 880.0]);
        let mut dry_same = near_same;
        assert!(!cold.echo(&mut dry_same, &far_same));
        assert_eq!(dry_same, near_same);
    }

    #[test]
    fn w52_m27l_echo_clears_stale_path_after_mute_or_stop_and_rebuilds_cleanly() {
        let mut dsp = DuplexFilters::default();
        for k in 0..8 {
            let r = sequence(32_147 + 71 * k, 0.27);
            assert!(dsp.echo(&mut echo_of(&r), &r));
        }
        for k in 0..12 {
            dsp.noise(&mut sequence(18_201 + 57 * k, 0.025));
        }

        // A 20 ms digital mute straddling a frame boundary resets both echo and noise.
        let r1 = sequence(77_701, 0.27);
        let mut tail_mute = echo_of(&r1);
        tail_mute[460..].fill(0.0);
        let _ = dsp.echo(&mut tail_mute, &r1);
        let _ = dsp.noise(&mut tail_mute);

        let r2 = sequence(77_702, 0.27);
        let voice = speech_like::<FRAME>(55_501, 0.18, [210.0, 430.0, 890.0]);
        let mut unmuted: [f32; FRAME] = std::array::from_fn(|i| {
            if i < 500 { 0.0 } else { (echo_of(&r2)[i] + voice[i]).clamp(-1.0, 1.0) }
        });
        let mut fresh_unmuted = unmuted;
        let mut fresh = DuplexFilters::default();
        assert_eq!(dsp.echo(&mut unmuted, &r2), fresh.echo(&mut fresh_unmuted, &r2));
        assert_eq!(unmuted, fresh_unmuted);
        assert_eq!(dsp.noise(&mut unmuted), fresh.noise(&mut fresh_unmuted));
        assert_eq!(unmuted, fresh_unmuted);

        // Retrain path A, then abruptly stop far-end for 1 frame and switch to path B:
        // stale path A taps must not inject an anti-echo burst on frame 0 of path B.
        for k in 0..8 {
            let r = sequence(32_147 + 71 * k, 0.27);
            assert!(dsp.echo(&mut echo_of(&r), &r));
        }
        let mut passthrough = voice;
        assert!(!dsp.echo(&mut passthrough, &[0.0; PLAYED_WINDOW]));
        assert_eq!(passthrough, voice);

        let r_b0 = sequence(99_999, 0.27);
        let mut m_b0 = echo_path(&r_b0, -0.50, 22, 0.10, 48);
        let in_peak = m_b0.iter().fold(0.0f32, |p, v| p.max(v.abs()));
        let in_pow = pow(&m_b0);
        assert!(dsp.echo(&mut m_b0, &r_b0));
        let out_peak = m_b0.iter().fold(0.0f32, |p, v| p.max(v.abs()));
        assert!(out_peak <= in_peak * 1.05, "path-switch transient peak {out_peak} > {in_peak}");
        assert!(pow(&m_b0) < in_pow);

        // Sustained far-end stop clears old taps and rebuilds cleanly when reference resumes.
        for k in 0..8u32 {
            let mut local = speech_like::<FRAME>(90_000 + k, 0.12, [215.0, 430.0, 860.0]);
            let dry = local;
            assert!(!dsp.echo(&mut local, &[0.0; PLAYED_WINDOW]));
            assert_eq!(local, dry);
        }
        for k in 0..5u32 {
            let r = sequence(101_000 + 73 * k, 0.27);
            let mut m = echo_path(&r, -0.50, 22, 0.10, 48);
            assert!(dsp.echo(&mut m, &r));
        }
        let r_check = sequence(105_001, 0.27);
        let bg = sequence::<FRAME>(73_412, 0.005);
        let mut rebuilt = std::array::from_fn(|i| echo_path(&r_check, -0.50, 22, 0.10, 48)[i] + bg[i]);
        let before = pow(&rebuilt);
        assert!(dsp.echo(&mut rebuilt, &r_check));
        let erle = 10.0 * (before / pow(&rebuilt)).log10();
        assert!(erle > 20.0, "rebuilt path ERLE {erle:.2} dB");

        // Full 48 kHz chain (Echo -> Noise -> InputProcessor) stays finite and bounded
        // under clipped double-talk and mute/unmute transitions.
        let mut input = InputProcessor::default();
        input.configure(InputProcessingConfig {
            noise_gate: NoiseGateLevel::Off,
            auto_gain_control: true,
        });
        let hot_ref = sequence(12_345, 0.95);
        let hot_echo = echo_path(&hot_ref, -0.50, 22, 0.10, 48);
        let hot_near = speech_like::<FRAME>(54_321, 0.85, [210.0, 430.0, 890.0]);
        let mut hot = std::array::from_fn(|i| (hot_echo[i] + hot_near[i]).clamp(-1.0, 1.0));
        let _ = dsp.echo(&mut hot, &hot_ref);
        let _ = dsp.noise(&mut hot);
        input.process(&mut hot, 1.0);
        assert!(hot.iter().all(|v| v.is_finite() && v.abs() <= 1.0));

        // Mute via manual gain 0.0 and unmute with high fader boost stays bounded.
        let mut muted = hot;
        input.process(&mut muted, 0.0);
        assert_eq!(muted, [0.0; FRAME]);
        dsp.clear_echo();
        let mut resumed = std::array::from_fn(|i| (hot_echo[i] + hot_near[i]).clamp(-1.0, 1.0));
        let _ = dsp.echo(&mut resumed, &hot_ref);
        let _ = dsp.noise(&mut resumed);
        input.process(&mut resumed, 4.0);
        assert!(resumed.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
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
    fn w53_agc_full_dropout_resets_gain_independently_of_packet_alignment() {
        let make = || processor(NoiseGateLevel::Off, true);
        for gap in [FRAME - 1, FRAME, FRAME + 1] {
            let mut p = make();
            let voice = [0.025; FRAME];
            for _ in 0..40 {
                render(&mut p, voice, 1.0);
            }
            let tail = FRAME / 2 + 19;
            let head = gap - tail;
            let mut first = voice;
            first[FRAME - tail..].fill(-0.0);
            render(&mut p, first, 1.0);
            let mut next = voice;
            next[..head].fill(-0.0);
            let actual = render(&mut p, next, 1.0);
            let fresh = render(&mut make(), next, 1.0);
            assert!(actual[..head].iter().all(|x| x.to_bits() == (-0.0_f32).to_bits()));
            if gap >= FRAME {
                assert_eq!(actual, fresh, "old gain survived {gap} silent samples");
            } else {
                assert!(actual[head] > 2.0 * fresh[head], "short pause lost the gain");
            }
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

    #[test]
    fn w53_m44r_sustained_subanalysis_gap_restarts_gain_without_inventing_samples() {
        // A strong old source trains attenuation (rather than boost, which
        // the preexisting floor cap already removes on a single quiet frame).
        let strong = std::array::from_fn(|i| if i % 2 == 0 { 0.48 } else { -0.48 });
        let quiet = std::array::from_fn(|i| if i % 2 == 0 { 1e-8 } else { -1e-8 });
        let current = std::array::from_fn(|i| if i % 2 == 0 { 0.025 } else { -0.025 });
        for gate in [NoiseGateLevel::Off, NoiseGateLevel::Low] {
            for count in [5, 6, 20] {
                let mut input = processor(gate, true);
                for _ in 0..30 {
                    render(&mut input, strong, 1.0);
                }
                assert!(input.auto_gain < 0.3);
                let mut noise = DuplexFilters::default();
                for i in 0..count {
                    let mut gap = quiet;
                    // Model switching optional upstream noise suppression and
                    // manual fader without opening a device or changing AGC.
                    if i % 2 == 0 {
                        assert!(!noise.noise(&mut gap));
                    }
                    let out = render(&mut input, gap, if i % 2 == 0 { 0.5 } else { 2.0 });
                    assert!(out.iter().zip(gap).all(|(&x, y)| x.abs() <= 2.0 * y.abs()));
                }
                let mut near = current;
                assert!(!noise.noise(&mut near));
                let actual = render(&mut input, near, 1.5);
                let fresh = render(&mut processor(gate, true), near, 1.5);
                if count == 5 {
                    assert!(rms(&actual) < 0.8 * rms(&fresh), "short pause reset gain");
                } else {
                    assert!(actual == fresh, "old gain survived {count} sub-analysis frames: {} vs {}", rms(&actual), rms(&fresh));
                }
                assert!(actual.iter().all(|x| x.is_finite() && x.abs() <= 0.960_001));
            }
        }
    }

    #[test]
    fn w53_m44r_gap_counter_clears_on_observed_input_and_processing_reset() {
        let mut input = processor(NoiseGateLevel::Off, true);
        let voice = [0.48; FRAME];
        let quiet = [1e-8; FRAME];
        let fresh_voice = [0.025; FRAME];
        let fresh = render(&mut processor(NoiseGateLevel::Off, true), fresh_voice, 1.0);
        let cfg = input.config;
        for _ in 0..30 {
            render(&mut input, voice, 1.0);
        }
        for _ in 0..5 {
            render(&mut input, quiet, 1.0);
        }
        // Above the analysis floor but below the AGC voice floor; this is
        // non-silent input and must break the *consecutive* quiet run.
        render(&mut input, [2e-6; FRAME], 1.0);
        render(&mut input, quiet, 1.0);
        assert!(rms(&render(&mut input, fresh_voice, 1.0)) < 0.85 * rms(&fresh));
        for _ in 0..5 {
            render(&mut input, quiet, 1.0);
        }
        assert_eq!(render(&mut input, fresh_voice, 0.0), [0.0; FRAME]);
        assert_eq!(render(&mut input, fresh_voice, 1.0), fresh);
        input.configure(InputProcessingConfig::default());
        assert_eq!(render(&mut input, fresh_voice, 1.0), fresh_voice);
        input.configure(cfg);
        assert_eq!(render(&mut input, fresh_voice, 1.0), fresh);
    }
}
