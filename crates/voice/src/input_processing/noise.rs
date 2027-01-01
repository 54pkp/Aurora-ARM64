// SPDX-License-Identifier: MIT
//! Short-block cosine subbands: estimate the spectrum of stationary background
//! and shrink noisy bands. No sample gate, inter-frame PCM, allocations or delay.
use crate::codec::FRAME;
use std::sync::OnceLock;

const N: usize = 32;
const EDGE_RAMP: usize = 3;
const QUIET_RESET_FRAMES: u8 = 6; // 120 ms at the existing analysis floor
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
        if self.trailing_zeros.saturating_add(leading_zeros) >= FRAME {
            *self = Self::default();
        }
        self.trailing_zeros = trailing_zeros;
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
        if total <= 1e-9 {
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
                // Subband gains can spread neighboring energy into an exact
                // zero inside a partially silent hop. Retain the input zero,
                // including its sign, rather than inventing a mic sample.
                if edge != 0 && *x != 0.0 {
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
