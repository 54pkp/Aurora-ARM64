// SPDX-License-Identifier: MIT
//! Bounded adaptive FIR at 48 kHz. Only the trusted presentation adapter can
//! provide the aligned post-fader reference, including the previous tap tail.
//! The filter keeps coefficients, never raw mic or playback samples.
use crate::codec::FRAME;

pub(crate) const TAPS: usize = 96;
pub(crate) const WINDOW: usize = FRAME + TAPS - 1;
const SILENT_RUN: usize = 32;
pub(crate) struct Echo {
    taps: [f32; TAPS],
    learned: bool,
}
impl Default for Echo {
    fn default() -> Self {
        Self {
            taps: [0.0; TAPS],
            learned: false,
        }
    }
}
impl Echo {
    pub(super) fn process(&mut self, mic: &mut [f32; FRAME], reference: &[f32; WINDOW]) -> bool {
        // Reject the entire block, not just bad samples. The caller also
        // validates owner, permit, contiguous timing and output epoch.
        if !reference
            .iter()
            .chain(mic.iter())
            .all(|v| v.is_finite() && v.abs() <= 1.0)
        {
            *self = Self::default();
            return false;
        }
        let energy = |s: &[f32]| s.iter().map(|v| v * v).sum::<f32>();
        let em = energy(mic);
        if em < 1e-8 {
            *self = Self::default();
            return false;
        }
        if energy(reference) < 1e-5 {
            return false;
        }

        // An aligned reference can still contain a tail during a silent mic
        // run. Don't emit a negative copy or train on those samples, even if
        // the run doesn't align with a hop. Keep normal zero crossings eligible.
        let mut active = [true; FRAME];
        let mut i = 0;
        while i < FRAME {
            if mic[i] != 0.0 {
                i += 1;
                continue;
            }
            let start = i;
            while i < FRAME && mic[i] == 0.0 {
                i += 1;
            }
            if i - start >= SILENT_RUN {
                active[start..i].fill(false);
            }
        }
        let mut estimate = [0.0; FRAME];
        let prediction = |taps: &[f32; TAPS], window: &[f32]| {
            taps.iter()
                .zip(window.iter().rev())
                .map(|(w, x)| w * x)
                .sum::<f32>()
        };
        if self.learned {
            for (i, p) in estimate.iter_mut().enumerate() {
                if active[i] {
                    *p = prediction(&self.taps, &reference[i..i + TAPS]);
                }
            }
        }
        let ep = energy(&estimate);
        let dot = mic.iter().zip(&estimate).map(|(x, p)| x * p).sum::<f32>();
        let agrees = ep > 1e-7 && dot > 0.0 && (0.40..=1.65).contains(&(dot / ep));
        let coherent = agrees && dot * dot > 0.89 * em * ep;
        // During double talk subtract only the previously learned echo path.
        // Do not fit the independent local speaker. With no correlated
        // component at all, leave the near end byte-for-byte unchanged.
        if agrees && !coherent {
            for (d, p) in mic.iter_mut().zip(&estimate) {
                *d = (*d - *p).clamp(-1.0, 1.0);
            }
            return true;
        }
        if !coherent {
            // Even a cold filter has to see a strong signed lag correlation
            // before it can adapt. This avoids learning uncorrelated speech.
            let mut strongest: f32 = 0.0;
            let ed: f32 = mic.iter().step_by(4).map(|x| x * x).sum();
            for lag in 0..TAPS {
                let start = TAPS - 1 - lag;
                let (mut dx, mut xx) = (0.0, 0.0);
                for i in (0..FRAME).step_by(4) {
                    if !active[i] {
                        continue;
                    }
                    let x = reference[start + i];
                    dx += mic[i] * x;
                    xx += x * x;
                }
                strongest = strongest.max(dx * dx / (ed * xx + 1e-12));
            }
            if strongest < 0.62 {
                return false;
            }
        }
        let mut changed = false;
        for (i, d) in mic.iter_mut().enumerate() {
            if !active[i] {
                continue;
            }
            let window = &reference[i..i + TAPS];
            let pred = prediction(&self.taps, window);
            let err = *d - pred;
            let rate = 0.36 * err / (0.002 + energy(window));
            for (w, x) in self.taps.iter_mut().zip(window.iter().rev()) {
                *w = (*w + rate * x).clamp(-1.75, 1.75);
            }
            changed |= pred.abs() > 1e-6;
            *d = err.clamp(-1.0, 1.0);
        }
        self.learned = changed;
        changed
    }
}
