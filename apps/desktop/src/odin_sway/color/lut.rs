//! Offline SDR inverse tone mapping model for the Odin 3 ICNA3520.
//! No display I/O. Inputs already use the panel's native primaries with
//! Gamma 2.2, the default wide-gamut mapping. A different gamut, white
//! point, transfer function, or an HDR game needs a different transform.
//!
//! See ITU-R BT.2446-1, Method A, and the profile links in
//! docs/odin3-compositors.zh-CN.md. RGB values are normalized to the
//! output peak. The black level is not a request to lift digital black.

#[path = "native.rs"]
pub(super) mod native;
#[path = "tuning.rs"]
mod tuning_math;
use tuning_math::{Curve, GAMMA};

pub(super) mod tuning {
    pub(in super::super) use super::tuning_math::Tuning;

    #[cfg(test)]
    mod tests {
        use super::Tuning;
        use super::super::{Method, Tables};
        fn t(s: &str) -> Tuning { Tuning::parse(s).unwrap() }

        #[test]
        fn native_settings_swatch_matches_every_quantized_tuned_cube_knot() {
            for steps in [[8,2,4,0], [6,2,4,7], [10,4,6,19], [0,0,0,20]] {
                let t = Tuning::from_steps(steps).unwrap();
                let bytes = Tables::tuned_bytes(t).unwrap();
                for blue in 0..17u8 { for green in 0..17u8 { for red in 0..17u8 {
                    let pos = (257 + usize::from(red) + 17 * usize::from(green)
                               + 289 * usize::from(blue)) * 16;
                    let shown = t.swatch([red, green, blue]);
                    for c in 0..3 {
                        let at = pos + 4*c;
                        let channel = u32::from_le_bytes(bytes[at..at+4].try_into().unwrap());
                        assert_eq!(u32::from(shown[c]), ((channel / 65537) + 128) / 257);
                    }
                }}}
            }
        }

        #[test]
        fn tuned_g22_default_and_explicit_identity_are_exact_uniform_bytes() {
            let old = Tables::build(100., 650., Method::Uniform).unwrap().bytes();
            for id in ["g22-auto:neutral", "g22-auto:soft-highlights:sat=1,mid=1,shoulder=0,ev=0"] {
                assert_eq!(Tables::tuned_bytes(t(id)).unwrap(), old);
            }
            for arg in ["g22-auto:soft-highlights", "g22-auto:neutral:ev=1", "g22-auto:neutral:mid=.8",
                        "g22-auto:neutral:sat=0", "g22-auto:neutral:shoulder=0.7"] {
                let out = Tables::tuned_bytes(t(arg)).unwrap();
                assert_eq!(out.len(), 82_720);
                assert_eq!(out[..257*16], old[..257*16]);
                assert!(out.chunks_exact(16).all(|e| e[12..] == [0; 4]));
                assert_ne!(out, old, "{arg}");
            }
        }

        #[test]
        fn tuned_g22_token_limits_and_rejections() {
            for s in ["", "neutral:", "neutral:ev=2.001", "neutral:mid=0", "neutral:sat=1.51",
                      "neutral:shoulder=-.01", "neutral:ev=1,ev=0", "neutral:other=1", "neutral:sat=NaN",
                      "neutral:mid=inf", "neutral:ev=1e300", "neutral:ev=/tmp/a", "neutral:ev=1;cmd",
                      "neutral:sat=1,", "neutral:mid= 1", "neutral:ev=-2.001", "neutral:shoulder=1.01"] {
                assert!(Tuning::parse(&format!("g22-auto:{s}")).is_err(), "{s}");
            }
            assert!(Tuning::parse("uniform").is_err());
            assert!(Tuning::parse(&format!("g22-auto:neutral:ev={}", "0".repeat(122))).is_err());
            t("g22-auto:neutral:ev=-2,mid=.5,sat=1.5,shoulder=1");
            t("g22-auto:neutral:ev=2,mid=2,sat=0,shoulder=0");
        }

        #[test]
        fn tuned_g22_gray_monotonic_and_saturation_luma() {
            for arg in ["g22-auto:soft-highlights","g22-auto:neutral:ev=2,mid=2,sat=1.5,shoulder=1",
                        "g22-auto:neutral:ev=-2,mid=0.5,sat=0"] {
                let t = t(arg);
                let mut prev = 0.;
                for i in 0..=4096 {
                    let g = t.apply([i as f64 / 4096.; 3]);
                    assert!(g[0].is_finite() && g[0] >= prev && g[0] <= 1.);
                    assert_eq!(g,[g[0];3]);
                    prev = g[0];
                }
                assert_eq!(t.apply([0.;3]),[0.;3]);
                assert_eq!(prev,1.);
            }
            let rgb: [f64;3] = [0.8, 0.4, 0.1];
            let y = |a: [f64;3]| 0.22897456406974875*a[0].powf(2.2)
                + 0.6917385218365064*a[1].powf(2.2) + 0.079286914093745*a[2].powf(2.2);
            let gray = t("g22-auto:neutral:sat=0").apply(rgb);
            assert_eq!(gray, [gray[0]; 3]);
            assert!((y(gray)-y(rgb)).abs() < 1e-12);
            let high = t("g22-auto:neutral:sat=1.5,shoulder=1").apply(rgb);
            assert!(high.into_iter().all(|v| (0.0..=1.0).contains(&v)));
            assert!((y(high)-y(rgb)).abs() < 1e-12);
        }
    }
}
pub(super) const EDGE: usize = 17;
pub(super) const IGC: usize = 257;
type Rgb = [f64; 3];

#[derive(Clone, Copy, Debug)]
pub(super) enum Method {
    Uniform,
    Neutral,
}

// One Linux drm_color_lut32 element. The fourth word must be zero.
// Use a 16-bit intermediate for parity with the existing table upload.
type Entry = [u32; 4];
fn entry(rgb: Rgb) -> Entry {
    let [r, g, b] = rgb.map(|v| (v.clamp(0., 1.) * 65535.).round() as u32 * 0x10001);
    [r, g, b, 0]
}

pub(super) struct Tables {
    // Bind export eligibility to the exact inputs, not to a second powf evaluation.
    dsi650_uniform: bool,
    curve: Curve,
    shaper: Vec<Entry>,
    cube: Vec<Entry>,
}

impl Tables {
    pub(super) fn build(white: f64, peak: f64, method: Method) -> Option<Self> {
        Self::build_inner(white, peak, method, None)
    }

    pub(super) fn tuned_bytes(t: tuning::Tuning) -> Option<Vec<u8>> {
        Some(Self::build_inner(100., 650., Method::Uniform, Some(t))?.bytes())
    }

    fn build_inner(white: f64, peak: f64, method: Method, tune: Option<tuning::Tuning>) -> Option<Self> {
        let curve = Curve::new(white, peak)?;
        let shaper = (0..IGC)
            .map(|index| {
                let x = index as f64 / (IGC - 1) as f64;
                let code = match method {
                    Method::Uniform => x,
                    Method::Neutral => curve.channel(x),
                };
                entry([code; 3])
            })
            .collect();
        let knots: [f64; EDGE] = std::array::from_fn(|i| {
            let x = i as f64 / (EDGE - 1) as f64;
            match method {
                Method::Uniform => x,
                Method::Neutral => curve.inverse(x),
            }
        });
        let mut cube = Vec::with_capacity(EDGE.pow(3));
        // Linux UAPI order is red innermost, then green, then blue.
        for blue in knots {
            for green in knots {
                for red in knots {
                    let rgb = [red, green, blue];
                    cube.push(entry(tune.map_or_else(|| curve.map(rgb), |t| t.map_source(curve, rgb))));
                }
            }
        }
        Some(Self {
            dsi650_uniform: tune.is_none() && white == 100. && peak == 650. && matches!(method, Method::Uniform),
            curve, shaper, cube,
        })
    }

    /// Export only gamma-2.2/sRGB source -> PQ/BT.2020, 100-nit reference and
    /// 650-nit target. Never pass the legacy native-gamma LUT off as a PQ LUT.
    /// Caller constructs the uniform model: the shaper must be the identity.
    pub(super) fn dsi650_pq_payloads(&self) -> Option<(Vec<u8>, Vec<u8>)> {
        if !self.dsi650_uniform
            || self.shaper.len() != IGC || self.cube.len() != EDGE.pow(3)
            || !self.shaper.iter().enumerate().all(|(i, v)| *v == entry([i as f64 / (IGC - 1) as f64; 3]))
            || self.cube.iter().any(|v| v[3] != 0) {
            return None;
        }
        let serialize = |values: &[Entry]| values.iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
        // ITU-R BT.2087-0, D65 BT.709 -> BT.2020 (linear RGB).
        const MATRIX: [Rgb; 3] = [
            [0.627403896, 0.329283038, 0.043313066],
            [0.069097289, 0.919540395, 0.011362316],
            [0.016391439, 0.088013308, 0.895595253],
        ];
        let converted: Vec<Entry> = self.cube.iter().map(|v| {
            let rgb = [v[0], v[1], v[2]].map(|n| (f64::from(n) / f64::from(u32::MAX)).powf(GAMMA));
            entry(MATRIX.map(|row| {
                let light = row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2];
                pq_650(light)
            }))
        }).collect();
        Some((serialize(&self.shaper), serialize(&converted)))
    }

    pub(super) fn bytes(&self) -> Vec<u8> {
        self.shaper
            .iter()
            .chain(&self.cube)
            .flatten()
            .flat_map(|n| n.to_le_bytes())
            .collect()
    }
}

// ST 2084 OETF for normalized linear target light. Encode black exactly.
fn pq_650(light: f64) -> f64 {
    if light <= 0. { return 0.; }
    let y = (light.clamp(0., 1.) * 650. / 10_000.).powf(2610. / 16384.);
    ((3424. / 4096. + (2413. / 128.) * y) / (1. + (2392. / 128.) * y)).powf(2523. / 32.)
}

// These are arithmetic precision assumptions for the simulation. They
// say nothing about panel bit depth or the real output luminance.
fn quantized(v: u32, bits: u32) -> f64 {
    let mask = (1u64 << bits) - 1;
    let top = u64::from(u32::MAX);
    ((u64::from(v) * mask + top / 2) / top) as f64 / (mask as f64)
}

fn split(code: f64, n: usize) -> (usize, f64) {
    let scaled = code.clamp(0., 1.) * (n - 1) as f64;
    let i = (scaled as usize).min(n - 2);
    (i, scaled - i as f64)
}

impl Tables {
    fn evaluate(&self, rgb: Rgb) -> Rgb {
        let mut index = 0;
        let mut order = [(0., 0); 3];
        for (c, stride) in [1, EDGE, EDGE * EDGE].into_iter().enumerate() {
            let (i, t) = split(rgb[c], IGC);
            let low = quantized(self.shaper[i][c], 12);
            let high = quantized(self.shaper[i + 1][c], 12);
            let (cell, w) = split(low + t * (high - low), EDGE);
            index += stride * cell;
            order[c] = (w, stride);
        }
        // The sorted fractions determine the path from the little to the
        // opposite corner. The four non-negative weights sum to one.
        order.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        let mut result = [0.; 3];
        let mut weight = 1.;
        for (next, stride) in order.into_iter().chain([(0., 0)]) {
            for (c, v) in result.iter_mut().enumerate() {
                *v += (weight - next) * quantized(self.cube[index][c], 10);
            }
            index += stride;
            weight = next;
        }
        result
    }

    pub(super) fn stats(&self) -> Stats {
        let mut stats = Stats::default();
        let mut prev = 0.;
        for i in 0..=4096 {
            let x = i as f64 / 4096.;
            let got = self.evaluate([x; 3]);
            let expected = self.curve.channel(x);
            stats.gray = stats.gray.max((got[0] - expected).abs());
            stats.reversal += usize::from(got[0] + 1e-12 < prev);
            stats.tint = stats.tint.max((got[0] - got[1]).abs()).max((got[0] - got[2]).abs());
            prev = got[0];
        }
        // Use a grid offset from the actual LUT knots, including the
        // endpoints. The error unit is a fraction of encoded full scale.
        let mut errors = Vec::with_capacity(34usize.pow(3));
        for r in 0..34 {
            for g in 0..34 {
                for b in 0..34 {
                    let input = [r, g, b].map(|v| f64::from(v) / 33.);
                    let reference = self.curve.map(input);
                    let output = self.evaluate(input);
                    let err = output.iter().zip(reference).map(|(x, y)| (x - y).abs()).fold(0., f64::max);
                    errors.push(err);
                    if err > stats.max_rgb {
                        stats.max_rgb = err;
                        stats.worst = input;
                    }
                }
            }
        }
        errors.sort_unstable_by(f64::total_cmp);
        stats.colors = errors.len();
        stats.p99 = errors[(errors.len() * 99).div_ceil(100) - 1];
        stats
    }
}

#[derive(Debug, Default)]
pub(super) struct Stats {
    pub gray: f64,
    pub tint: f64,
    pub reversal: usize,
    pub colors: usize,
    pub max_rgb: f64,
    pub worst: Rgb,
    pub p99: f64,
}

/// Full RGB8 sweep for offline verification only. The model is symmetric
/// but exercise each channel permutation to catch ordering errors.
#[cfg(test)]
fn sweep_rgb8(table: &Tables) -> ([u64; 5], f64, [u8; 3]) {
    let color: [f64; 256] = std::array::from_fn(|i| i as f64 / 255.);
    let gain: [f64; 256] = std::array::from_fn(|i| {
        if i == 0 {
            0.
        } else {
            table.curve.channel(color[i]) / color[i]
        }
    });
    let mut bins = [0u64; 5];
    let mut largest = 0.0;
    let mut at = [0; 3];
    for r in 0..=255 {
        for g in 0..=255 {
            for b in 0..=255 {
                let input = [color[r], color[g], color[b]];
                let got = table.evaluate(input);
                let scale = gain[r.max(g).max(b)];
                let delta = got
                    .iter()
                    .zip(input)
                    .map(|(got, original)| (got - original * scale).abs())
                    .fold(0., f64::max);
                if delta > largest {
                    largest = delta;
                    at = [r as u8, g as u8, b as u8];
                }
                bins[((delta * 1023.) as usize).min(4)] += 1;
            }
        }
    }
    (bins, largest, at)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pq_export_rejects_wrong_model_dimensions_and_reserved_words() {
        let mut t = Tables::build(100., 650., Method::Uniform).unwrap();
        let (a, b) = t.dsi650_pq_payloads().unwrap();
        assert_eq!((a.len(), b.len()), (257 * 16, 17 * 17 * 17 * 16));
        assert!(a.chunks_exact(16).chain(b.chunks_exact(16)).all(|v| v[12..16] == [0; 4]));
        assert_eq!(&b[..16], &[0; 16]);
        let last = &b[b.len()-16..];
        let white = u32::from_le_bytes(last[..4].try_into().unwrap());
        assert!((f64::from(white) / f64::from(u32::MAX) - 0.70496927).abs() < 0.00002);
        assert_eq!(&last[0..4], &last[4..8]);
        assert_eq!(&last[0..4], &last[8..12]);
        assert!(b.chunks_exact(16).all(|v| (0..3).all(|i|
            u32::from_le_bytes(v[4*i..4*i+4].try_into().unwrap()) <= white)));
        t.cube[9][3] = 1;
        assert!(t.dsi650_pq_payloads().is_none());
        t.cube[9][3] = 0;
        t.shaper.pop();
        assert!(t.dsi650_pq_payloads().is_none());
        assert!(Tables::build(100., 650., Method::Neutral).unwrap().dsi650_pq_payloads().is_none());
        assert!(Tables::build(100., 1000., Method::Uniform).unwrap().dsi650_pq_payloads().is_none());
    }

    #[test]
    fn pq_export_binds_exact_input_profile_even_at_adjacent_floats() {
        let white = std::hint::black_box(100.0_f64);
        let peak = std::hint::black_box(650.0_f64);
        assert!(Tables::build(white, peak, Method::Uniform).unwrap().dsi650_pq_payloads().is_some());
        for (w, p) in [
            (f64::from_bits(white.to_bits() - 1), peak),
            (f64::from_bits(white.to_bits() + 1), peak),
            (white, f64::from_bits(peak.to_bits() - 1)),
            (white, f64::from_bits(peak.to_bits() + 1)),
        ] {
            assert!(Tables::build(w, p, Method::Uniform).unwrap().dsi650_pq_payloads().is_none());
        }
    }

    #[test]
    fn native_rgb_peak_preserves_ratios_and_no_gray_reversal() {
        for peak in [250., 650., 1000.] {
            let c = Curve::new(100., peak).unwrap();
            let mut last = 0.;
            for step in 0..=65536 {
                let v = step as f64 / 65536.;
                let out = c.map([v / 3., v, v * 0.75]);
                assert!((out[0] * 3. - out[1]).abs() < 1e-11);
                assert!((out[2] - out[1] * 0.75).abs() < 1e-11);
                assert!(
                    out[1].is_finite() && out[1] >= last && out[1] <= 1.,
                    "peak={peak} v={v} prior={last:.18} current={:.18}",
                    out[1]
                );
                last = out[1];
            }
            assert_eq!(last, 1.);
        }
        for (w, p) in [(0., 650.), (f64::NAN, 650.), (800., 200.), (100., f64::INFINITY)] {
            assert!(Curve::new(w, p).is_none());
        }
    }

    #[test]
    fn knots_endpoints_and_drm_order() {
        for method in [Method::Uniform, Method::Neutral] {
            let t = Tables::build(100., 650., method).unwrap();
            assert_eq!(t.bytes().len(), (IGC + EDGE.pow(3)) * 16);
            assert_eq!(t.shaper[0], [0; 4]);
            assert_eq!(t.shaper[256], [u32::MAX, u32::MAX, u32::MAX, 0]);
            assert!(t.shaper.windows(2).all(|p| p[0][0] <= p[1][0]));
            assert!(t.cube.iter().all(|p| p[3] == 0));
            for (i, stride) in [1, EDGE, EDGE * EDGE].into_iter().enumerate() {
                let mut single = [0; 4];
                single[i] = u32::MAX;
                assert_eq!(t.cube[stride * (EDGE - 1)], single);
            }
            let s = t.stats();
            assert_eq!(s.colors, 39304);
            assert_eq!((s.tint, s.reversal), (0.0, 0));
            assert!(s.max_rgb < 0.0052);
            if matches!(method, Method::Neutral) {
                assert!(s.gray < 0.0011 && s.max_rgb < 0.0017);
            }
        }
    }

    #[test]
    fn m26o_preset_switch_rebuilds_from_source_without_accumulating_saturation() {
        let original = Tables::build(100., 650., Method::Uniform).unwrap();
        let baseline = original.bytes();
        let tuning = tuning::Tuning::parse("g22-auto:neutral:sat=0.5").unwrap();
        let tuned = Tables::tuned_bytes(tuning).unwrap();
        let rgb = [3, 9, 14]; // interior, non-neutral swatch; red-fastest cube order
        let native = original.curve.map(rgb.map(|v| v as f64 / (EDGE - 1) as f64));
        let once = tuning.apply(native);
        let bytes: Vec<_> = entry(once).into_iter().flat_map(u32::to_le_bytes).collect();
        let offset = 16 * (IGC + rgb[0] + EDGE * rgb[1] + EDGE * EDGE * rgb[2]);
        assert_eq!(&tuned[offset..offset + 16], bytes.as_slice());
        assert_ne!(entry(tuning.apply(once)), entry(once), "swatch must expose double grading");

        // Rebuild lazily from the same source, not the last encoded cube.
        // A protected PQ export must leave the original memory table intact.
        let pq = original.dsi650_pq_payloads().unwrap();
        for _ in 0..2 {
            assert_eq!(Tables::tuned_bytes(tuning).unwrap(), tuned);
            assert_eq!(original.dsi650_pq_payloads().unwrap(), pq);
            let neutral = tuning::Tuning::parse("g22-auto:neutral").unwrap();
            assert_eq!(Tables::tuned_bytes(neutral).unwrap(), baseline);
            assert_eq!(original.bytes(), baseline);
        }
        assert!(Tables::build_inner(100., 650., Method::Uniform, Some(tuning))
            .unwrap().dsi650_pq_payloads().is_none());
    }

    #[test]
    fn m48y_pq_export_rejects_cube_sizes_and_nonidentity_shaper_without_mutation() {
        let mut table = Tables::build(100., 650., Method::Uniform).unwrap();
        let native = table.bytes();
        let pair = table.dsi650_pq_payloads().unwrap();
        assert_ne!(pair.1, native[16 * IGC..]);
        let last = table.cube.pop().unwrap();
        assert!(table.dsi650_pq_payloads().is_none(), "short cube");
        table.cube.push(last);
        table.cube.push(last);
        assert!(table.dsi650_pq_payloads().is_none(), "oversize cube");
        table.cube.pop();
        assert_eq!(table.dsi650_pq_payloads().unwrap(), pair);

        // Full length and all reserved words still zero: an altered
        // per-channel identity knot must not be labeled the reviewed PQ pair.
        let center = table.shaper[IGC / 2];
        table.shaper[IGC / 2][1] -= 0x10001;
        assert!(table.dsi650_pq_payloads().is_none(), "nonidentity shaper");
        table.shaper[IGC / 2] = center;
        assert_eq!(table.dsi650_pq_payloads().unwrap(), pair);
        assert_eq!(table.bytes(), native, "export must not grade stored native bytes");
    }

    #[test]
    fn m48y_simulated_gray_and_primary_edges_stay_finite_and_ordered() {
        let gray_inputs = [
            0., f64::from_bits(1), 1. / 4096., 1. / 256.,
            1. - 1. / 256., 1. - 1. / 4096., f64::from_bits(1.0_f64.to_bits() - 1), 1.,
        ];
        for (white, peak) in [(1., 1.), (100., 650.), (1000., 10_000.)] {
            for method in [Method::Uniform, Method::Neutral] {
                let table = Tables::build(white, peak, method).unwrap();
                assert_eq!(table.evaluate([0.; 3]), [0.; 3]);
                assert_eq!(table.evaluate([1.; 3]), [1.; 3]);
                let mut prev = [0.; 3];
                for code in gray_inputs {
                    let output = table.evaluate([code; 3]);
                    assert_eq!(output, [output[0]; 3], "gray at {code}, {method:?}");
                    assert!(output.iter().zip(prev).all(|(&v, p)|
                        v.is_finite() && (0.0..=1.0).contains(&v) && v + 1e-12 >= p
                    ));
                    prev = output;
                }
                for channel in 0..3 {
                    let mut previous = 0.;
                    for code in [0., 1. / 4096., 0.5, 1. - 1. / 4096., 1.] {
                        let mut input = [0.; 3];
                        input[channel] = code;
                        let mut output = table.evaluate(input);
                        let primary = output[channel];
                        output[channel] = 0.;
                        assert_eq!(output, [0.; 3], "primary {channel} crossed channels");
                        assert!(primary.is_finite() && (0.0..=1.0).contains(&primary));
                        assert!(primary + 1e-12 >= previous);
                        previous = primary;
                    }
                    assert_eq!(previous, 1.);
                }
            }
        }
    }

    #[test]
    fn reference_at_many_sdr_and_panel_levels() {
        // Check the analytic inverse against the forward BT.2446 curve.
        // The original ten-thousand-nit normalization uses a 2.4 gamma.
        for (white, peak) in [(80., 250.), (100., 650.), (203., 1000.), (500., 1200.)] {
            let c = Curve::new(white, peak).unwrap();
            for k in 0..4097 {
                let v = k as f64 / 4096.;
                let coded = (c.sdr_range * v.powf(1. / 2.4)).ln_1p() / c.sdr_range.ln_1p();
                let y = (c.hdr_range * c.expand(v).powf(1. / 2.4)).ln_1p() / c.hdr_range.ln_1p();
                let fwd = if y <= 0.7399 {
                    1.077 * y
                } else if y < 0.9909 {
                    (-1.151 * y + 2.7811) * y - 0.6302
                } else {
                    0.5 * y + 0.5
                };
                let at_join = (y - 0.7399).abs() < 1e-12 || (y - 0.9909).abs() < 1e-12;
                assert!((fwd - coded).abs() < if at_join { 0.00055 } else { 1e-10 });
            }
        }
    }

    #[test]
    #[cfg_attr(debug_assertions, ignore = "exhaustive sweep runs in release CI")]
    fn all_sdr_codes_on_reference_panel() {
        for method in [Method::Uniform, Method::Neutral] {
            let table = Tables::build(100., 650., method).unwrap();
            let (bins, largest, at) = sweep_rgb8(&table);
            println!("{method:?} worst {largest:.9} at {at:?} bins {bins:?}");
            assert_eq!(bins.iter().sum::<u64>(), 1 << 24);
            assert!(largest < 0.006);
            if matches!(method, Method::Neutral) {
                assert!(largest < 0.003);
            }
        }
    }
}


// Cover the fitted, quantized LUT rather than only the analytic transfer.
// These are CPU model checks; they do not admit custom tables at runtime.
#[cfg(test)]
mod m49x_transfer_tests {
    use super::*;

    #[test]
    fn adjusted_tables_keep_gray_on_the_diagonal_and_continuous_across_knots() {
        let variants = [
            [8, 2, 4, 0], // reviewed stock
            [6, 2, 4, 7], // reviewed Soft, quantized stock input
            [0, 0, 6, 20],
            [16, 6, 0, 0],
            [14, 5, 1, 16],
            [14, 5, 6, 0], // identical EV/mid, very different chroma
        ];
        let mut same_tone = None;
        for steps in variants {
            let tuning = tuning::Tuning::from_steps(steps).unwrap();
            let table = Tables::build_inner(100., 650., Method::Uniform, Some(tuning)).unwrap();
            let mut gray_words = Vec::new();
            for i in 0..EDGE {
                let diagonal = i * (1 + EDGE + EDGE * EDGE);
                let word = table.cube[diagonal];
                assert_eq!(word, [word[0], word[0], word[0], 0], "{steps:?} knot {i}");
                gray_words.push(word[0]);
            }
            assert_eq!(gray_words[0], 0);
            assert_eq!(gray_words[EDGE - 1], u32::MAX);
            assert!(gray_words.windows(2).all(|w| w[0] <= w[1]));
            let mut last = 0.;
            for i in 0..=4096 {
                let code = i as f64 / 4096.;
                let actual = table.evaluate([code; 3]);
                assert_eq!(actual, [actual[0]; 3], "{steps:?} input {code}");
                assert!(actual[0].is_finite() && actual[0] + 1e-12 >= last);
                assert!((0.0..=1.0).contains(&actual[0]));
                // Independently interpolate the two diagonal cube words
                // via the serialized identity shaper's quantized endpoints.
                let shaper_at = code * 256.;
                let low = (shaper_at.floor() as usize).min(255);
                let a = quantized(table.shaper[low][0], 12);
                let b = quantized(table.shaper[low + 1][0], 12);
                let at = 16. * (a + (shaper_at - low as f64) * (b - a));
                let j = (at.floor() as usize).min(15);
                let left = quantized(gray_words[j], 10);
                let right = quantized(gray_words[j + 1], 10);
                let expected = left + (at - j as f64) * (right - left);
                assert!((actual[0] - expected).abs() <= 1e-12, "{steps:?} {code}");
                last = actual[0];

                // At every shaper knot, the immediate neighbors must meet
                // the same interpolated value, including black and white.
                if i % 16 == 0 {
                    for near in [code.next_down().max(0.), code.next_up().min(1.)] {
                        let next = table.evaluate([near; 3]);
                        assert_eq!(next, [next[0]; 3]);
                        assert!((next[0] - actual[0]).abs() <= 1e-12);
                    }
                }
            }
            assert_eq!(table.evaluate([0.; 3]), [0.; 3]);
            assert_eq!(table.evaluate([1.; 3]), [1.; 3]);

            // Chroma parameters must not change a nontrivial gray transfer,
            // but must change the actual serialized non-neutral cube words.
            if steps == [14, 5, 1, 16] {
                same_tone = Some((gray_words, table.bytes()));
            } else if steps == [14, 5, 6, 0] {
                let (gray, bytes) = same_tone.take().unwrap();
                assert_eq!(gray_words, gray);
                assert_ne!(table.bytes(), bytes);
            }
        }
        assert!(same_tone.is_none());
    }

    #[test]
    fn repeated_preset_restore_rebuilds_exact_complete_payload_and_rejects_bad_tokens() {
        let stock = tuning::Tuning::parse("g22-auto:neutral").unwrap();
        let soft = tuning::Tuning::parse("g22-auto:soft-highlights").unwrap();
        let differently_named_stock =
            tuning::Tuning::parse("g22-auto:soft-highlights:ev=0,mid=1,sat=1,shoulder=0").unwrap();
        let differently_named_soft =
            tuning::Tuning::parse("g22-auto:neutral:ev=-.5,mid=1,sat=1,shoulder=.35").unwrap();
        assert_eq!(stock, differently_named_stock);
        assert_eq!(soft, differently_named_soft);
        let draft_a = tuning::Tuning::from_steps([1, 0, 6, 20]).unwrap();
        let draft_b = tuning::Tuning::from_steps([14, 5, 1, 16]).unwrap();
        let near_soft = tuning::Tuning::parse("g22-auto:soft-highlights:shoulder=.3500000001").unwrap();
        assert_eq!(near_soft.reviewed_builtin_id(), None);
        let stock_bytes = Tables::build(100., 650., Method::Uniform).unwrap().bytes();
        let soft_bytes = Tables::tuned_bytes(soft).unwrap();
        let a_bytes = Tables::tuned_bytes(draft_a).unwrap();
        let b_bytes = Tables::tuned_bytes(draft_b).unwrap();
        for (x, y) in [(&stock_bytes, &soft_bytes), (&a_bytes, &b_bytes),
                       (&a_bytes, &stock_bytes), (&b_bytes, &soft_bytes)] {
            assert_ne!(x, y);
        }
        let knot = (IGC + 16 + EDGE * 10 + EDGE * EDGE * 2) * 16;
        let reviewed_word = |v: u16| (u32::from(v) * 0x10001).to_le_bytes();
        let expected: Vec<u8> = [64151, 41505, 16949, 0].into_iter().flat_map(reviewed_word).collect();
        assert_eq!(&soft_bytes[knot..knot + 16], expected.as_slice());
        for _ in 0..3 {
            for (tune, bytes, reviewed) in [
                (draft_a, &a_bytes, None),
                (differently_named_soft, &soft_bytes, Some(tuning::Tuning::REVIEWED_SOFT_ID)),
                (draft_b, &b_bytes, None),
                (differently_named_stock, &stock_bytes, Some(tuning::Tuning::REVIEWED_STOCK_ID)),
                (soft, &soft_bytes, Some(tuning::Tuning::REVIEWED_SOFT_ID)),
                (stock, &stock_bytes, Some(tuning::Tuning::REVIEWED_STOCK_ID)),
            ] {
                assert_eq!(tune.reviewed_builtin_id(), reviewed);
                for malformed in [
                    "g22-auto:neutral:ev=+",
                    "g22-auto:soft-highlights:mid=.5,mid=2",
                    "g22-auto:neutral:sat=1.5000000001",
                    "g22-auto:soft-highlights:shoulder=-.000000001",
                    "g22-auto:neutral:ev=-2e0",
                    "g22-auto:soft-highlights:shoulder=.35,",
                ] {
                    assert!(tuning::Tuning::parse(malformed).is_err(), "{malformed}");
                }
                let table = Tables::build_inner(100., 650., Method::Uniform, Some(tune)).unwrap();
                assert_eq!(table.bytes().as_slice(), bytes.as_slice());
                assert_eq!(table.bytes()[..IGC * 16], stock_bytes[..IGC * 16]);
                // Retain the untuned-only PQ export gate.
                assert!(table.dsi650_pq_payloads().is_none());
            }
        }
    }
}
