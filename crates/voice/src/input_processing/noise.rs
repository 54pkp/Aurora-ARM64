// SPDX-License-Identifier: MIT
//! Short-block cosine subbands: estimate the spectrum of stationary background
//! and shrink noisy bands. No sample gate, inter-frame PCM, allocations or delay.
use super::{sub_analysis_sample, sustained_quiet_edge, QUIET_FRAME_ENERGY, QUIET_RESET_FRAMES};
use crate::codec::FRAME;
use std::sync::OnceLock;

const N: usize = 32;
const EDGE_RAMP: usize = 3;
type Basis = [[f32; N]; N];
fn basis() -> &'static Basis {
    static TABLE: OnceLock<Basis> = OnceLock::new();
    TABLE.get_or_init(|| {
        std::array::from_fn(|k| {
            std::array::from_fn(|i| {
                let norm = if k == 0 {
                    (1.0 / N as f32).sqrt()
                } else {
                    (2.0 / N as f32).sqrt()
                };
                norm * (std::f32::consts::PI / N as f32 * (i as f32 + 0.5) * k as f32).cos()
            })
        })
    })
}
pub(crate) struct Noise {
    floor: [f32; N],
    gain: [f32; N],
    learned: bool,
    priming: u8,
    quiet_frames: u8,
    last_power: f32,
    trailing_zeros: usize,
    quiet_tail: usize,
}
impl Default for Noise {
    fn default() -> Self {
        Self {
            floor: [0.0; N],
            gain: [1.0; N],
            learned: false,
            priming: 0,
            quiet_frames: 0,
            last_power: 0.0,
            trailing_zeros: 0,
            quiet_tail: 0,
        }
    }
}
impl Noise {
    pub(super) fn prepare() {
        let _ = basis();
    }
    pub(super) fn process(&mut self, mic: &mut [f32; FRAME]) -> bool {
        if !mic.iter().all(|x| x.is_finite() && x.abs() <= 1.0) {
            *self = Self::default();
            return false;
        }
        // A full digital dropout is not a new noise measurement. Do not
        // attenuate the next source with the previous source's learned floor;
        // ordinary quiet, nonzero frames still use the existing thresholds.
        let leading_zeros = mic.iter().take_while(|&&x| x == 0.0).count();
        if leading_zeros == FRAME {
            *self = Self::default();
            return false;
        }
        let trailing_zeros = mic.iter().rev().take_while(|&&x| x == 0.0).count();
        let (sustained, quiet_tail) = sustained_quiet_edge(mic, self.quiet_tail);
        if self.trailing_zeros.saturating_add(leading_zeros) >= FRAME || sustained {
            *self = Self::default();
        }
        self.trailing_zeros = trailing_zeros;
        self.quiet_tail = quiet_tail;
        const _: () = assert!(FRAME % N == 0);
        let table = basis();
        let mut bands = [0.0; FRAME];
        let mut power = [0.0; N];
        let mut peak2 = 0f32;
        for (input, output) in mic.chunks_exact(N).zip(bands.chunks_exact_mut(N)) {
            for &v in input {
                peak2 = peak2.max(v * v);
            }
            for (k, row) in table.iter().enumerate() {
                let c: f32 = row.iter().zip(input).map(|(a, b)| a * b).sum();
                output[k] = c;
                power[k] += c * c;
            }
        }
        let total: f32 = power.iter().sum();
        if total <= QUIET_FRAME_ENERGY {
            // Repeated sub-analysis frames are an effective input gap, not
            // observations of the old background. Keep short pauses cheap
            // and dry, but after sustained silence start with a fresh floor.
            self.quiet_frames += 1;
            if self.quiet_frames == QUIET_RESET_FRAMES {
                *self = Self::default();
            } else {
                self.priming = 0;
                self.gain.fill(1.0);
            }
            return false;
        }
        self.quiet_frames = 0;
        // Isolated transients must survive; never use them to prime the floor.
        if peak2 * FRAME as f32 > 28.0 * total {
            self.priming = 0;
            return false;
        }
        let mean = total / N as f32;
        let widespread = power.iter().filter(|&&v| v > mean * 0.22).count() >= 3 * N / 4;
        let max_band = power.iter().copied().fold(0f32, f32::max);
        let broad = widespread && max_band < mean * 3.1;
        if !self.learned {
            if !broad {
                self.priming = 0;
                return false;
            }
            if self.priming != 0 && !(0.55..1.8).contains(&(total / self.last_power)) {
                self.priming = 0;
            }
            self.priming += 1;
            self.last_power = total;
            if self.priming < 4 {
                return false;
            }
        }
        let background = broad && (!self.learned || total < 2.5 * self.floor.iter().sum::<f32>());
        for k in 0..N {
            let p = power[k];
            if !self.learned {
                self.floor[k] = p;
            } else if background {
                let speed = if p < self.floor[k] { 0.12 } else { 0.028 };
                self.floor[k] += speed * (p - self.floor[k]);
            }
            let target = (1.0 - 1.20 * self.floor[k] / p.max(1e-10))
                .clamp(0.0784, 1.0)
                .sqrt();
            let step = if target > self.gain[k] { 0.88 } else { 0.58 };
            self.gain[k] += step * (target - self.gain[k]);
        }
        self.learned = true;
        let mut change = 0.0;
        for (out, coeffs) in mic.chunks_exact_mut(N).zip(bands.chunks_exact(N)) {
            let mut reconstruction = [0.0; N];
            for (k, row) in table.iter().enumerate() {
                let c = coeffs[k] * self.gain[k];
                for (v, b) in reconstruction.iter_mut().zip(row) {
                    *v += c * b;
                }
            }
            // Taper the correction to zero across independent transform
            // boundaries. Keep the original boundary samples so the filter
            // can't add a jump, without carrying PCM into the next hop/frame.
            for (i, (x, filtered)) in out.iter_mut().zip(reconstruction).enumerate() {
                let edge = i.min(N - 1 - i);
                // Reconstruction can spread neighbouring energy into an
                // otherwise silent run, shortening the gap seen by the
                // downstream AGC. Keep sub-analysis samples (including
                // signed zero) dry, even in a block with a loud neighbour.
                if edge != 0 && !sub_analysis_sample(*x) {
                    let wet = edge.min(EDGE_RAMP) as f32 / EDGE_RAMP as f32;
                    let corrected = (*x + wet * (filtered - *x)).clamp(-1.0, 1.0);
                    change += (*x - corrected) * (*x - corrected);
                    *x = corrected;
                }
            }
        }
        change > 1e-12
    }
}

// Test through the live block entry point; never seed the model by hand.
#[cfg(test)]
mod tests {
    use super::*;

    fn background(seed: u32, amplitude: f32) -> [f32; FRAME] {
        let mut state = seed;
        std::array::from_fn(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 8) as f32 / 8_388_608.0 - 1.0) * amplitude
        })
    }

    fn trained() -> Noise {
        let mut filter = Noise::default();
        for hop in 0..12 {
            let mut input = background(18_201 + 57 * hop, 0.045);
            let applied = filter.process(&mut input);
            if hop < 3 {
                assert!(!applied, "fresh floor primed on hop {hop}");
            }
            if hop == 11 {
                assert!(applied, "training signal did not establish a floor");
            }
        }
        filter
    }

    #[test]
    fn w53_m46y_noise_first_return_is_cold_at_the_split_dropout_boundary() {
        for leading in [3, 87, 487] {
            for gap in [FRAME - 1, FRAME, FRAME + 1] {
                let mut filter = trained();
                let trailing = gap - leading;
                let mut last = background(77_443, 0.040);
                last[FRAME - trailing..].fill(-0.0);
                filter.process(&mut last);
                assert!(
                    last[FRAME - trailing..]
                        .iter()
                        .all(|x| x.is_sign_negative() && *x == 0.0)
                );

                let mut cold = Noise::default();
                for hop in 0..5 {
                    let mut input = background(341_005 + 57 * hop, 0.030);
                    if hop == 0 {
                        input[..leading].fill(-0.0);
                    }
                    let (mut actual, mut expected) = (input, input);
                    let applied = filter.process(&mut actual);
                    let cold_applied = cold.process(&mut expected);
                    if gap >= FRAME {
                        assert_eq!(
                            applied, cold_applied,
                            "leading {leading}, gap {gap}, hop {hop}"
                        );
                        assert_eq!(
                            actual.map(f32::to_bits),
                            expected.map(f32::to_bits),
                            "leading {leading}, gap {gap}, hop {hop}"
                        );
                    } else if hop == 0 {
                        assert!(
                            applied && !cold_applied,
                            "short natural pause discarded the floor: leading {leading}, gap {gap}"
                        );
                        assert_ne!(actual, expected);
                        assert!(
                            actual[..leading]
                                .iter()
                                .all(|x| x.is_sign_negative() && *x == 0.0)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn w53_m46y_noise_rejects_the_whole_damaged_block_before_resuming() {
        for bad in [
            f32::from_bits(0x7fc0_0042),
            f32::INFINITY,
            f32::NEG_INFINITY,
            1.000_1,
            -1.000_1,
        ] {
            for pos in [0, 31, FRAME - 1] {
                let mut filter = trained();
                let mut damaged = background(341_005, 0.025);
                damaged[pos] = bad;
                let dry = damaged.map(f32::to_bits);
                assert!(!filter.process(&mut damaged));
                assert_eq!(damaged.map(f32::to_bits), dry, "bad {bad:?} at {pos}");

                let mut cold = Noise::default();
                let mut recovered = false;
                for hop in 0..12 {
                    let input = background(100_019 + 57 * hop, 0.025);
                    let (mut actual, mut expected) = (input, input);
                    let applied = filter.process(&mut actual);
                    assert_eq!(
                        applied,
                        cold.process(&mut expected),
                        "bad {bad:?} at {pos}, hop {hop}"
                    );
                    assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
                    assert!(actual.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
                    recovered |= applied;
                }
                assert!(recovered);
            }
        }
    }

    #[test]
    fn w53_m46y_noise_full_scale_impulse_is_dry_without_retiring_the_model() {
        for peak in [1.0, -1.0] {
            for pos in [0, 31, FRAME - 1] {
                let mut filter = trained();
                // Nonzero quiet backdrop avoids testing the dropout branch.
                let mut impulse = [0.001; FRAME];
                impulse[pos] = peak;
                let dry = impulse.map(f32::to_bits);
                assert!(!filter.process(&mut impulse));
                assert_eq!(impulse.map(f32::to_bits), dry);

                let mut resumed = background(341_005, 0.030);
                let dry = resumed;
                assert!(
                    filter.process(&mut resumed),
                    "valid peak {peak} at {pos} discarded the floor"
                );
                assert_ne!(resumed, dry);
            }
        }
    }
}
