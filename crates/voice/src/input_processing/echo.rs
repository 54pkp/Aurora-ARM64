// SPDX-License-Identifier: MIT
//! Bounded adaptive FIR at 48 kHz. Only the trusted presentation adapter can
//! provide the aligned post-fader reference, including the previous tap tail.
//! The filter keeps coefficients, never raw mic or playback samples.
use crate::codec::FRAME;

pub(crate) const TAPS: usize = 96;
pub(crate) const WINDOW: usize = FRAME + TAPS - 1;
const SILENT_REF_RESET: u8 = 6;
const SUBBLOCK: usize = 96;
const PREEMPH: f32 = 0.9;

pub(crate) struct Echo {
    taps: [f32; TAPS],
    learned: bool,
    silent_ref_frames: u8,
    trailing_mic_zeros: usize,
}
impl Default for Echo {
    fn default() -> Self {
        Self {
            taps: [0.0; TAPS],
            learned: false,
            silent_ref_frames: 0,
            trailing_mic_zeros: 0,
        }
    }
}
impl Echo {
    fn energy(s: &[f32]) -> f32 {
        s.iter().map(|v| v * v).sum()
    }

    fn prediction(taps: &[f32; TAPS], window: &[f32]) -> f32 {
        taps.iter().zip(window.iter().rev()).map(|(w, x)| w * x).sum()
    }

    fn max_lag_corr(
        signal: &[f32; FRAME],
        reference: &[f32; WINDOW],
        active: &[bool; FRAME],
        signal_energy: f32,
        require_consistent: bool,
    ) -> f32 {
        let ed: f32 = (0..FRAME)
            .step_by(4)
            .filter(|&i| active[i])
            .map(|i| signal[i] * signal[i])
            .sum();
        // A quarter-rate phase normally sees about one quarter of the active
        // energy. A short impulse train can fall between all sampled points;
        // use all phases only when the fast pass missed most of that energy.
        let (ed, stride) = if ed < 0.125 * signal_energy {
            (signal_energy, 1)
        } else {
            (ed, 4)
        };
        if ed < 1e-8 {
            return 0.0;
        }
        let mut strongest: f32 = 0.0;
        let mut best_lag = 0usize;
        for lag in 0..TAPS {
            let start = TAPS - 1 - lag;
            let (mut dx, mut xx, mut cnt) = (0.0f32, 0.0f32, 0usize);
            for i in (0..FRAME).step_by(stride) {
                if !active[i] {
                    continue;
                }
                let x = reference[start + i];
                if x != 0.0 {
                    cnt += 1;
                }
                dx += signal[i] * x;
                xx += x * x;
            }
            if xx < 1e-5 || cnt < 8 {
                continue;
            }
            let c = dx * dx / (ed * xx + 1e-12);
            if c > strongest {
                strongest = c;
                best_lag = lag;
            }
        }
        if !require_consistent || strongest < 0.62 {
            return strongest;
        }

        // Verify the winning lag across two equal-reference-energy halves and
        // in a pre-emphasized domain so independent same-pitch voices or brief
        // tail overlaps cannot masquerade as an acoustic echo path.
        let start = TAPS - 1 - best_lag;
        let total_xx: f32 = (0..FRAME)
            .step_by(stride)
            .filter(|&i| active[i])
            .map(|i| {
                let x = reference[start + i];
                x * x
            })
            .sum();
        let half_target = 0.5 * total_xx;
        let mut acc_xx = 0.0f32;
        let (mut dx1, mut xx1, mut ed1) = (0.0f32, 0.0f32, 0.0f32);
        let (mut dx2, mut xx2, mut ed2) = (0.0f32, 0.0f32, 0.0f32);
        let (mut dx_hp, mut xx_hp, mut ed_hp) = (0.0f32, 0.0f32, 0.0f32);
        for i in (0..FRAME).step_by(stride) {
            if !active[i] {
                continue;
            }
            let d = signal[i];
            let x = reference[start + i];
            if acc_xx < half_target {
                dx1 += d * x;
                xx1 += x * x;
                ed1 += d * d;
                acc_xx += x * x;
            } else {
                dx2 += d * x;
                xx2 += x * x;
                ed2 += d * d;
            }
            if i > 0 && active[i - 1] {
                let dh = d - PREEMPH * signal[i - 1];
                let xh = x - PREEMPH * reference[start + i - 1];
                dx_hp += dh * xh;
                xx_hp += xh * xh;
                ed_hp += dh * dh;
            }
        }
        if xx1 < 1e-6 || xx2 < 1e-6 {
            return 0.0;
        }
        let g1 = dx1 / xx1;
        let g2 = dx2 / xx2;
        if g1 * g2 <= 0.0 || !(0.45..=2.25).contains(&(g1 / g2)) {
            return 0.0;
        }
        let c1 = dx1 * dx1 / (ed1 * xx1 + 1e-12);
        let c2 = dx2 * dx2 / (ed2 * xx2 + 1e-12);
        if c1.min(c2) < 0.35 {
            return 0.0;
        }
        if ed_hp > 1e-8 && xx_hp > 1e-6 {
            let c_hp = dx_hp * dx_hp / (ed_hp * xx_hp + 1e-12);
            if dx_hp * (dx1 + dx2) <= 0.0 || c_hp < 0.40 {
                return 0.0;
            }
        }
        strongest
    }

    fn estimate_agrees(
        mic: &[f32; FRAME],
        estimate: &[f32; FRAME],
        active: &[bool; FRAME],
    ) -> Option<(f32, f32)> {
        let (mut ep, mut em_sup, mut dot, mut sup_count) = (0.0f32, 0.0f32, 0.0f32, 0usize);
        for i in 0..FRAME {
            let p = estimate[i];
            if active[i] && p.abs() > 1e-6 {
                ep += p * p;
                em_sup += mic[i] * mic[i];
                dot += mic[i] * p;
                sup_count += 1;
            }
        }
        if ep <= 1e-7 || dot <= 0.0 || sup_count < 8 {
            return None;
        }
        // Strictly require >0.5 so frozen subtraction always reduces energy.
        let ratio = dot / ep;
        if !(0.58..=1.50).contains(&ratio) {
            return None;
        }
        let loc_coh = dot * dot / (em_sup * ep + 1e-12);
        if loc_coh < 0.12 {
            return None;
        }

        // Split-half consistency across the active echo support rejects chance
        // correlations on pure near-end speech and short far-end stop tails.
        let half_target = 0.5 * ep;
        let (mut acc, mut ep1, mut dot1, mut ep2, mut dot2) =
            (0.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32);
        for i in 0..FRAME {
            let p = estimate[i];
            if active[i] && p.abs() > 1e-6 {
                let p2 = p * p;
                if acc < half_target {
                    ep1 += p2;
                    dot1 += mic[i] * p;
                    acc += p2;
                } else {
                    ep2 += p2;
                    dot2 += mic[i] * p;
                }
            }
        }
        if ep1 <= 1e-8 || ep2 <= 1e-8 {
            return None;
        }
        let (r1, r2) = (dot1 / ep1, dot2 / ep2);
        if !(0.25..=2.0).contains(&r1) || !(0.25..=2.0).contains(&r2) {
            return None;
        }

        let (mut ep_hp, mut em_hp, mut dot_hp) = (0.0f32, 0.0f32, 0.0f32);
        for i in 1..FRAME {
            if active[i]
                && active[i - 1]
                && (estimate[i].abs() > 1e-6 || estimate[i - 1].abs() > 1e-6)
            {
                let ph = estimate[i] - PREEMPH * estimate[i - 1];
                let mh = mic[i] - PREEMPH * mic[i - 1];
                ep_hp += ph * ph;
                em_hp += mh * mh;
                dot_hp += mh * ph;
            }
        }
        if ep_hp > 1e-7 {
            let rhp = dot_hp / ep_hp;
            let coh_hp = dot_hp * dot_hp / (em_hp * ep_hp + 1e-12);
            if !(0.45..=1.65).contains(&rhp) || coh_hp < 0.08 {
                return None;
            }
        }
        Some((ep, dot))
    }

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
        let leading_zeros = mic.iter().take_while(|&&v| v == 0.0).count();
        let trailing_zeros = mic.iter().rev().take_while(|&&v| v == 0.0).count();
        if self.trailing_mic_zeros.saturating_add(leading_zeros) >= FRAME {
            // A full frame of continuous digital silence across a frame edge
            // acts like mute/unmute: drop stale path taps before active audio.
            *self = Self::default();
        }

        let em = Self::energy(mic);
        if em < 1e-8 {
            *self = Self::default();
            return false;
        }
        self.trailing_mic_zeros = trailing_zeros;

        if Self::energy(reference) < 1e-5 {
            self.silent_ref_frames = self.silent_ref_frames.saturating_add(1);
            if self.silent_ref_frames >= SILENT_REF_RESET {
                self.taps.fill(0.0);
                self.learned = false;
            }
            return false;
        }
        self.silent_ref_frames = 0;

        // A mic dropout can be shorter than a hop or straddle two captures.
        // Preserve consecutive signed zeros; at either edge even one zero can
        // belong to the neighboring frame's dropout. No PCM history/lookahead
        // is needed, and isolated interior zero crossings remain eligible.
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
            if i - start > 1 || start == 0 || i == FRAME {
                active[start..i].fill(false);
            }
        }
        let mut estimate = [0.0; FRAME];
        if self.learned {
            for (i, p) in estimate.iter_mut().enumerate() {
                if active[i] {
                    *p = Self::prediction(&self.taps, &reference[i..i + TAPS]);
                }
            }
        }
        let agreed = if self.learned {
            Self::estimate_agrees(mic, &estimate, &active)
        } else {
            None
        };
        let coherent = agreed.is_some_and(|(ep, dot)| dot * dot > 0.89 * em * ep);

        // During double talk, weak near-end speech, late-frame local onset, or
        // already-converged tails, freeze coefficients and subtract only the
        // learned echo path when the residual is uncorrelated with reference.
        if let Some((ep, _)) = agreed {
            let mut residual = [0.0; FRAME];
            for i in 0..FRAME {
                if active[i] {
                    residual[i] = mic[i] - estimate[i];
                }
            }
            let er = Self::energy(&residual);
            let need_adapt = coherent
                && er > 1e-6 * ep
                && Self::max_lag_corr(&residual, reference, &active, er, false) >= 0.35;
            if !need_adapt {
                let mut out_e = 0.0f32;
                for i in 0..FRAME {
                    if active[i] {
                        let v = (mic[i] - estimate[i]).clamp(-1.0, 1.0);
                        out_e += v * v;
                    }
                }
                if out_e < em {
                    for i in 0..FRAME {
                        if active[i] {
                            mic[i] = (mic[i] - estimate[i]).clamp(-1.0, 1.0);
                        }
                    }
                    return true;
                }
                return false;
            }
        } else if Self::max_lag_corr(mic, reference, &active, em, true) < 0.62 {
            return false;
        }

        // Adapt on trial copies so diverging updates never corrupt taps or mic.
        // If learned taps disagreed (path change), start cleanly from zero
        // rather than emitting stale anti-echo transients into the new path.
        let was_learned = agreed.is_some();
        let mut next_taps = if was_learned { self.taps } else { [0.0; TAPS] };
        let mut trial = *mic;
        let mut changed = false;
        for blk in (0..FRAME).step_by(SUBBLOCK) {
            let end = (blk + SUBBLOCK).min(FRAME);
            let mut freeze_blk = false;
            if was_learned {
                let (mut bp, mut bdot, mut bm) = (0.0f32, 0.0f32, 0.0f32);
                for i in blk..end {
                    if active[i] {
                        let p = Self::prediction(&next_taps, &reference[i..i + TAPS]);
                        bp += p * p;
                        bdot += trial[i] * p;
                        bm += trial[i] * trial[i];
                    }
                }
                if bp > 1e-7 && bdot * bdot < 0.85 * bm * bp {
                    freeze_blk = true;
                }
            }
            for i in blk..end {
                if !active[i] {
                    continue;
                }
                let window = &reference[i..i + TAPS];
                let pred = Self::prediction(&next_taps, window);
                let err = trial[i] - pred;
                if !freeze_blk {
                    let ew = Self::energy(window);
                    if ew >= 1e-4 {
                        let rate = 0.36 * err / (0.005 + ew);
                        for (w, x) in next_taps.iter_mut().zip(window.iter().rev()) {
                            *w = (*w + rate * x).clamp(-1.75, 1.75);
                        }
                    }
                }
                changed |= pred.abs() > 1e-6;
                trial[i] = err.clamp(-1.0, 1.0);
            }
        }
        let tap_l2 = Self::energy(&next_taps);
        let trial_e = Self::energy(&trial);
        if !changed || !tap_l2.is_finite() || tap_l2 > 4.0 || !trial_e.is_finite() || trial_e >= em {
            return false;
        }
        self.taps = next_taps;
        self.learned = true;
        *mic = trial;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn noise(seed: u32, amplitude: f32) -> [f32; FRAME] {
        let mut state = seed;
        std::array::from_fn(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 8) as f32 / 8_388_608.0 - 1.0) * amplitude
        })
    }

    fn advance(reference: &mut [f32; WINDOW], played: &[f32; FRAME]) {
        reference.copy_within(FRAME..WINDOW, 0);
        reference[TAPS - 1..].copy_from_slice(played);
    }

    fn room(reference: &[f32; WINDOW], changed: bool) -> [f32; FRAME] {
        std::array::from_fn(|i| {
            let now = i + TAPS - 1;
            if changed {
                -0.43 * reference[now - 24] + 0.17 * reference[now - 51]
            } else {
                0.52 * reference[now - 11] - 0.12 * reference[now - 34]
            }
        })
    }

    #[test]
    fn w53_m43t_echo_reference_silence_is_dry_until_clean_reacquisition() {
        // The admitted-silent reference grace is six 20 ms hops (120 ms).
        assert_eq!(SILENT_REF_RESET, 6);
        let mut filter = Echo::default();
        let mut reference = [0.0; WINDOW];
        for hop in 0..8 {
            advance(&mut reference, &noise(32_147 + 71 * hop, 0.28));
            assert!(filter.process(&mut room(&reference, false), &reference));
        }

        let mut dry = noise(76_503, 0.20);
        dry[303] = -0.0;
        dry[304] = 0.0;
        let dry_bits = dry.map(f32::to_bits);
        let trained = filter.taps;

        // The first output-stop window still contains the admitted previous tail.
        let silence = [0.0; FRAME];
        advance(&mut reference, &silence);
        assert!(reference[..TAPS - 1].iter().any(|&x| x != 0.0));
        assert_eq!(&reference[TAPS - 1..], &silence);
        let mut local = dry;
        assert!(!filter.process(&mut local, &reference));
        assert_eq!(local.map(f32::to_bits), dry_bits);
        assert_eq!(filter.silent_ref_frames, 0);

        for hop in 1..SILENT_REF_RESET {
            advance(&mut reference, &silence);
            let mut local = dry;
            assert_eq!(reference, [0.0; WINDOW]);
            assert!(!filter.process(&mut local, &reference));
            assert_eq!(local.map(f32::to_bits), dry_bits);
            assert_eq!(filter.silent_ref_frames, hop);
            assert!(filter.learned);
            assert_eq!(filter.taps, trained);
        }

        // A brief qualified playback fragment breaks the silence run, but
        // independent near-end samples must not be attenuated.
        let mut fragment = noise(34_591, 0.25);
        fragment[170..].fill(0.0);
        advance(&mut reference, &fragment);
        let mut local = dry;
        assert!(!filter.process(&mut local, &reference));
        assert_eq!(local.map(f32::to_bits), dry_bits);
        assert_eq!(filter.silent_ref_frames, 0);
        assert_eq!(filter.taps, trained);

        for hop in 1..=SILENT_REF_RESET {
            advance(&mut reference, &silence);
            let mut local = dry;
            assert!(!filter.process(&mut local, &reference));
            assert_eq!(local.map(f32::to_bits), dry_bits);
            assert_eq!(filter.silent_ref_frames, hop);
            assert_eq!(filter.learned, hop < SILENT_REF_RESET);
        }
        assert_eq!(filter.taps, [0.0; TAPS]);

        // On qualified return the path has changed. Start identically to a
        // fresh filter; then require quantitative attenuation, not only true.
        advance(&mut reference, &noise(91_079, 0.28));
        let mut actual = room(&reference, true);
        let mut cold = actual;
        assert!(filter.process(&mut actual, &reference));
        assert!(Echo::default().process(&mut cold, &reference));
        assert_eq!(actual.map(f32::to_bits), cold.map(f32::to_bits));
        for hop in 0..7 {
            advance(&mut reference, &noise(101_000 + 73 * hop, 0.28));
            assert!(filter.process(&mut room(&reference, true), &reference));
        }
        advance(&mut reference, &noise(105_001, 0.28));
        let mut echo = room(&reference, true);
        let before = Echo::energy(&echo);
        assert!(filter.process(&mut echo, &reference));
        let after = Echo::energy(&echo);
        let attenuation = 10.0 * (before / after.max(f32::MIN_POSITIVE)).log10();
        assert!(attenuation > 25.0, "return attenuation {attenuation:.2} dB");
        println!("qualified return attenuation {attenuation:.2} dB");
    }

    #[test]
    fn w53_m46y_echo_first_return_keeps_only_pre_dropout_taps_under_one_frame() {
        for leading in [3, 87, 487] {
            for gap in [FRAME - 1, FRAME, FRAME + 1] {
                let mut filter = Echo::default();
                let mut reference = [0.0; WINDOW];
                for hop in 0..8 {
                    advance(&mut reference, &noise(32_147 + 71 * hop, 0.28));
                    assert!(filter.process(&mut room(&reference, false), &reference));
                }
                let trailing = gap - leading;
                advance(&mut reference, &noise(34_591, 0.25));
                let mut previous = room(&reference, false);
                previous[FRAME - trailing..].fill(-0.0);
                filter.process(&mut previous, &reference);
                assert!(
                    previous[FRAME - trailing..]
                        .iter()
                        .all(|x| x.is_sign_negative() && *x == 0.0)
                );

                let mut cold = Echo::default();
                for hop in 0..4 {
                    advance(&mut reference, &noise(91_079 + 31 * hop, 0.28));
                    // Same physical path is deliberate: otherwise new
                    // correlation could reject stale taps independently.
                    let mut raw = room(&reference, false);
                    if hop == 0 {
                        raw[..leading].fill(-0.0);
                    }
                    let (mut actual, mut expected) = (raw, raw);
                    assert!(filter.process(&mut actual, &reference));
                    assert!(cold.process(&mut expected, &reference));
                    if gap >= FRAME {
                        assert_eq!(
                            actual.map(f32::to_bits),
                            expected.map(f32::to_bits),
                            "leading {leading}, gap {gap}, hop {hop}"
                        );
                    } else if hop == 0 {
                        assert!(
                            Echo::energy(&actual) < 0.5 * Echo::energy(&expected),
                            "a sub-frame gap discarded the converged path: leading {leading}, gap {gap}"
                        );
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
    fn w53_m46y_echo_invalid_mic_at_either_edge_does_not_taint_first_valid_return() {
        for bad in [
            f32::from_bits(0x7fc0_0042),
            f32::INFINITY,
            f32::NEG_INFINITY,
            1.000_1,
            -1.000_1,
        ] {
            for pos in [0, FRAME - 1] {
                let mut filter = Echo::default();
                let mut reference = [0.0; WINDOW];
                for hop in 0..8 {
                    advance(&mut reference, &noise(32_147 + 71 * hop, 0.28));
                    assert!(filter.process(&mut room(&reference, false), &reference));
                }
                advance(&mut reference, &noise(34_591, 0.25));
                let mut damaged = room(&reference, false);
                damaged[pos] = bad;
                damaged[19] = -0.0;
                let dry = damaged.map(f32::to_bits);
                assert!(!filter.process(&mut damaged, &reference));
                assert_eq!(damaged.map(f32::to_bits), dry, "bad {bad:?} at {pos}");

                let mut cold = Echo::default();
                for hop in 0..4 {
                    advance(&mut reference, &noise(91_079 + 31 * hop, 0.28));
                    let mut raw = room(&reference, false);
                    if hop == 0 {
                        raw[71] = 1.0;
                        raw[221] = -1.0;
                    }
                    let (mut actual, mut expected) = (raw, raw);
                    let applied = filter.process(&mut actual, &reference);
                    assert_eq!(
                        applied,
                        cold.process(&mut expected, &reference),
                        "bad {bad:?} at {pos}, hop {hop}"
                    );
                    assert_eq!(actual.map(f32::to_bits), expected.map(f32::to_bits));
                    assert!(actual.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
                    if hop > 0 {
                        assert!(applied, "valid echo match did not recover on hop {hop}");
                    }
                }
            }
        }
    }

    // Deterministic numerical impulses, not recorded or played audio.
    fn sparse_pulses(seed: u32, phase: usize, end: usize) -> [f32; FRAME] {
        let amplitudes = noise(seed, 0.45);
        let mut frame = [0.0; FRAME];
        for i in (phase + 16..end).step_by(28) {
            frame[i] = amplitudes[i].signum() * (0.15 + amplitudes[i].abs());
        }
        frame
    }

    #[test]
    fn w53_m49g_sparse_echo_reacquires_each_sample_phase_after_mute() {
        use crate::input_processing::DuplexFilters;

        for phase in 0..4 {
            let mut filters = DuplexFilters::default();
            let mut reference = [0.0; WINDOW];
            // Warm a different path before the pause.
            for hop in 0..8 {
                advance(&mut reference, &noise(41_610 + 113 * hop, 0.30));
                assert!(filters.echo(&mut room(&reference, false), &reference));
            }
            advance(&mut reference, &[0.0; FRAME]);
            let mut muted = [-0.0; FRAME];
            assert!(!filters.echo(&mut muted, &reference));
            assert_eq!(muted.map(f32::to_bits), [(-0.0f32).to_bits(); FRAME]);

            for (hop, end) in [FRAME, 736, 517, FRAME].into_iter().enumerate() {
                advance(
                    &mut reference,
                    &sparse_pulses(81_293 + 79 * hop as u32, phase, end),
                );
                let background = noise(13_477 + 113 * hop as u32, 0.000_02);
                let mut mic =
                    std::array::from_fn(|i| 0.53 * reference[i + TAPS - 1] + background[i]);
                let before = Echo::energy(&mic);
                assert!(
                    filters.echo(&mut mic, &reference),
                    "phase {phase}, hop {hop}"
                );
                assert!(
                    Echo::energy(&mic) < 0.39 * before,
                    "insufficient attenuation, phase {phase}, hop {hop}"
                );
                assert!(mic.iter().all(|x| x.is_finite() && x.abs() <= 1.0));
            }
        }
    }

    #[test]
    fn w53_m49g_sparse_independent_input_stays_dry_across_output_pause() {
        use crate::input_processing::DuplexFilters;

        let mut filters = DuplexFilters::default();
        let mut reference = [0.0; WINDOW];
        // Train the same direct path as the controls' reference signal.
        for hop in 0..6 {
            advance(&mut reference, &noise(31_340 + 23 * hop, 0.30));
            let mut mic = std::array::from_fn(|i| 0.53 * reference[i + TAPS - 1]);
            assert!(filters.echo(&mut mic, &reference));
        }

        for (hop, (phase, end)) in [(3, FRAME), (1, 736), (0, 0), (0, 0), (2, 550), (1, FRAME)]
            .into_iter()
            .enumerate()
        {
            let seed = 83_213 + 181 * hop as u32;
            advance(&mut reference, &sparse_pulses(seed, phase, end));
            let local = sparse_pulses(401_837 + 131 * hop as u32, (phase + 1) % 4, FRAME);
            let mut mic = std::array::from_fn(|i| if local[i] == 0.0 { -0.0 } else { local[i] });
            let dry = mic.map(f32::to_bits);
            assert!(!filters.echo(&mut mic, &reference), "hop {hop}");
            assert_eq!(mic.map(f32::to_bits), dry, "hop {hop}");
        }
    }

    #[test]
    fn w53_m57f_echo_missing_or_bad_reference_tail_restarts_without_blanking() {
        use crate::input_processing::DuplexFilters;

        // None denotes a missing/timing-rejected presentation: the caller
        // clears Echo and passes the capture through without a reference.
        // Some models a damaged carried FIR tail, not another clock source.
        for damaged_tail in [
            None,
            Some((0, f32::NAN)),
            Some((TAPS - 2, f32::NEG_INFINITY)),
            Some((TAPS - 2, 1.01)),
        ] {
            let mut interrupted = DuplexFilters::default();
            let mut continuous = DuplexFilters::default();
            let mut reference = [0.0; WINDOW];
            for hop in 0..8 {
                advance(&mut reference, &noise(32_147 + 71 * hop, 0.28));
                assert!(interrupted.echo(&mut room(&reference, false), &reference));
                assert!(continuous.echo(&mut room(&reference, false), &reference));
            }

            // The last admitted stop tail has not elapsed. It is not valid
            // evidence to learn from in a missing or malformed receipt.
            advance(&mut reference, &[0.0; FRAME]);
            assert!(reference[..TAPS - 1].iter().any(|&x| x != 0.0));
            let mut independent = noise(76_503, 0.20);
            independent[..3].fill(-0.0);
            independent[FRAME - 2..].fill(0.0);
            let bits = independent.map(f32::to_bits);
            if let Some((pos, value)) = damaged_tail {
                let mut malformed = reference;
                malformed[pos] = value;
                assert!(
                    !interrupted.echo(&mut independent, &malformed),
                    "bad carried tap {pos} must retire the path"
                );
                assert_eq!(independent.map(f32::to_bits), bits);
            } else {
                interrupted.clear_echo();
            }
            assert!(!continuous.echo(&mut independent, &reference));
            assert_eq!(independent.map(f32::to_bits), bits);

            // Use the same path so the normal correlation gate cannot mask an
            // old-tap leak by rejecting a different route independently.
            let mut cold = DuplexFilters::default();
            for hop in 0..3 {
                advance(&mut reference, &noise(91_079 + 31 * hop, 0.28));
                let mut raw = room(&reference, false);
                raw[..3].fill(-0.0);
                let (mut actual, mut expected, mut retained) = (raw, raw, raw);
                assert!(interrupted.echo(&mut actual, &reference));
                assert!(cold.echo(&mut expected, &reference));
                assert_eq!(
                    actual.map(f32::to_bits),
                    expected.map(f32::to_bits),
                    "first qualified window must start cold: {damaged_tail:?}, hop {hop}"
                );
                assert!(actual[..3].iter().all(|x| x.to_bits() == (-0.0f32).to_bits()));
                let remaining = Echo::energy(&actual);
                assert!(remaining > 0.0 && remaining < Echo::energy(&raw));
                assert!(actual.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
                if hop == 0 {
                    assert!(continuous.echo(&mut retained, &reference));
                    assert!(
                        Echo::energy(&retained) < 0.5 * remaining,
                        "a fully admitted short pause must retain the converged path"
                    );
                }
            }
        }
    }
}
