//! Model-only color conversion to the ICNA3520's upstream reference profile.
//! Source encoding is an explicit contract, never inferred from a window or
//! from a 10-bit buffer. No display I/O or capability/activation change here.
//!
//! Target: P3-D65 primaries, Gamma 2.2, 650 cd/m² reference peak, black 0.
//! These are configuration values, NOT panel measurements. See
//! docs/archive/odin3-compositors.zh-CN.md:166–196 and Armada ICNA3520 profile.
//! Full-range RGB vectors only; YCbCr, HLG, scRGB, a different white point,
//! transfer function, range or mastering policy must not use these tables.
//!
//! Hardware order is the existing 257-point 1D IGC followed by a 17³
//! tetrahedral cube, with no output gamma operation after the cube. All
//! output values below are *encoded native panel RGB*, not PQ or linear RGB.
use super::{Curve, EDGE, Entry, GAMMA, IGC, Rgb, entry};

const PEAK: f64 = 650.;
const PQ_MAX: f64 = 10_000.;
// Ten intervals represent 0..650 nits in gamma-2.2 space. Six log-spaced
// intervals retain 650..10,000 nits until AFTER gamut conversion, not an
// independent pre-matrix channel clamp that could change highlight hue.
const SHAPER_KNEE: f64 = 10. / 16.;
// The finite 17³ cube cannot faithfully interpolate hard channel clipping
// at a gamut edge (gamma near zero is singular). A continuous, unit-slope
// shoulder at 80% of the negative-channel boundary applies a bounded
// chroma compression along the constant-Y neutral axis. This deliberately
// compresses near-boundary saturated colors too; it is NOT a normative
// BT.2390/BT.2446 HDR tone mapper nor an instrument-derived gamut map.
const CHROMA_KNEE: f64 = 0.8;

// Matrices derived from the CIE xy chromaticities, normalized XYZ D65
// (x=.3127,y=.3290), Y=1. BT.2020: (.708,.292),(.170,.797),(.131,.046);
// P3: (.680,.320),(.265,.690),(.150,.060);
// BT.709: (.640,.330),(.300,.600),(.150,.060).
const BT2020_TO_P3: [Rgb; 3] = [
    [1.3435782525843325, -0.28217967052613574, -0.061398582058196316],
    [-0.06529745278911947, 1.0757879158485737, -0.010490463059454929],
    [0.0028217872617010515, -0.01959849452449419, 1.0167767072627931],
];
const BT709_TO_P3: [Rgb; 3] = [
    [0.8224619687143624, 0.17753803128563772, 0.],
    [0.033194198850961636, 0.9668058011490384, 0.],
    [0.01708263072112004, 0.07239744066396339, 0.9105199286149166],
];
const P3_Y: Rgb = [0.22897456406974875, 0.6917385218365064, 0.079286914093745];

fn dot(row: Rgb, rgb: Rgb) -> f64 {
    row[0] * rgb[0] + row[1] * rgb[1] + row[2] * rgb[2]
}

fn neutral(rgb: Rgb) -> bool {
    rgb[0] == rgb[1] && rgb[1] == rgb[2]
}

// SMPTE ST 2084 / BT.2100 PQ EOTF: nonlinear full-range code -> absolute
// cd/m², from 0 to 10,000. No SDR inverse tone mapping is applied to PQ.
fn pq_nits(code: f64) -> f64 {
    const M1: f64 = 2610. / 16384.;
    const M2: f64 = 2523. / 32.;
    const C1: f64 = 3424. / 4096.;
    const C2: f64 = 2413. / 128.;
    const C3: f64 = 2392. / 128.;
    if code <= 0. { return 0.; }
    if code >= 1. { return PQ_MAX; }
    let p = code.powf(M2.recip());
    PQ_MAX * ((p - C1).max(0.) / (C2 - C3 * p)).powf(M1.recip())
}

// Shaper output is a dimensionless LUT coordinate, NOT panel code. The
// cube inverts it at each coordinate and performs the linear-light math.
fn pq_shaper(code: f64) -> f64 {
    let nits = pq_nits(code);
    if nits <= PEAK {
        SHAPER_KNEE * (nits / PEAK).powf(GAMMA.recip())
    } else {
        SHAPER_KNEE + (1. - SHAPER_KNEE) * (nits / PEAK).ln() / (PQ_MAX / PEAK).ln()
    }
}

fn pq_unshape(coordinate: f64) -> f64 {
    if coordinate <= SHAPER_KNEE {
        PEAK * (coordinate / SHAPER_KNEE).powf(GAMMA)
    } else {
        PEAK * ((PQ_MAX / PEAK).ln() * (coordinate - SHAPER_KNEE) / (1. - SHAPER_KNEE)).exp()
    }
}

fn pq_to_native(nits: Rgb) -> Rgb {
    // Exact D65 neutrals are invariant under a D65->D65 matrix. The target
    // cannot display above 650 cd/m². Do not lift black or expand HDR again.
    if neutral(nits) {
        return [(nits[0] / PEAK).min(1.).powf(GAMMA.recip()); 3];
    }
    let mut p3 = BT2020_TO_P3.map(|row| dot(row, nits));
    let y = dot(P3_Y, p3);
    let low = p3.into_iter().fold(f64::INFINITY, f64::min);
    if y > 0. {
        // With D65 neutral at [Y;3], the gamut's nonnegative side meets
        // the ray at (Y-min)/Y=1. Preserve luminance and the direction of
        // chroma from that neutral; use a rational shoulder approaching 1.
        let ratio = (y - low) / y;
        if ratio > CHROMA_KNEE {
            let width = 1. - CHROMA_KNEE;
            let d = ratio - CHROMA_KNEE;
            let compressed = CHROMA_KNEE + width * d / (width + d);
            let saturation = compressed / ratio;
            p3 = p3.map(|x| (y + saturation * (x - y)).max(0.));
        }
    }
    let high = p3.into_iter().fold(0., f64::max);
    // Absolute in-range light is retained (except explicit gamut
    // compression); over-peak highlights use one linear gain for all
    // components, preserving the post-gamut-map chromaticity. Neutral
    // above 650 clips to panel peak, not an invented higher luminance.
    // No mastering metadata is assumed; do not claim highlight detail
    // above the physical peak or content-adaptive tone mapping.
    let gain = if high <= PEAK { 1. } else { PEAK / high };
    p3.map(|x| (x.max(0.) * gain / PEAK).powf(GAMMA.recip()))
}

// IEC 61966-2-1 sRGB EOTF; do not treat sRGB encoded values as gamma 2.2.
fn srgb_linear(code: f64) -> f64 {
    if code <= 0.04045 {
        code / 12.92
    } else {
        ((code + 0.055) / 1.055).powf(2.4)
    }
}

// The SDR shapers convert to a common gamma-2.2 coordinate on [0,1].
// BT.709 and P3 are both D65; 709 fits P3. Transform in linear light
// BEFORE applying the existing native-gamut BT.2446 A inverse mapping.
// Ref-white 100, peak 650, gain 1; this is the explicit Auto HDR model,
// not the correct path for ordinary SDR when Auto HDR is disabled.
fn sdr709_to_native(g22: Rgb, curve: Curve) -> Rgb {
    if neutral(g22) {
        return curve.map(g22);
    }
    let linear = g22.map(|v| v.powf(GAMMA));
    let native = BT709_TO_P3.map(|row| dot(row, linear).clamp(0., 1.).powf(GAMMA.recip()));
    curve.map(native)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in super::super) enum Source {
    Pq2020,
    Srgb709,
    Gamma22_709,
}

impl Source {
    pub(in super::super) fn parse(method: &str) -> Option<Self> {
        match method {
            "pq2020-to-native" => Some(Self::Pq2020),
            "srgb-to-native" => Some(Self::Srgb709),
            "g22-709-to-native" => Some(Self::Gamma22_709),
            _ => None,
        }
    }

    fn shaper(self, code: f64) -> f64 {
        match self {
            Self::Pq2020 => pq_shaper(code),
            Self::Srgb709 => srgb_linear(code).powf(GAMMA.recip()),
            Self::Gamma22_709 => code,
        }
    }

    fn cube(self, coordinate: Rgb, curve: Curve) -> Rgb {
        match self {
            Self::Pq2020 => pq_to_native(coordinate.map(pq_unshape)),
            Self::Srgb709 | Self::Gamma22_709 => sdr709_to_native(coordinate, curve),
        }
    }

    #[cfg(test)]
    fn reference(self, rgb: Rgb) -> Option<Rgb> {
        if !rgb.into_iter().all(|x| x.is_finite() && (0.0..=1.0).contains(&x)) {
            return None;
        }
        let curve = Curve::new(100., PEAK)?;
        Some(match self {
            Self::Pq2020 => pq_to_native(rgb.map(pq_nits)),
            Self::Srgb709 | Self::Gamma22_709 => sdr709_to_native(rgb.map(|x| self.shaper(x)), curve),
        })
    }
}

struct NativeTables {
    shaper: Vec<Entry>,
    cube: Vec<Entry>,
}

impl NativeTables {
    fn build(source: Source) -> Self {
        let curve = Curve::new(100., PEAK).expect("fixed native profile");
        let shaper = (0..IGC)
            .map(|i| entry([source.shaper(i as f64 / (IGC - 1) as f64); 3]))
            .collect();
        let mut cube = Vec::with_capacity(EDGE.pow(3));
        // Red is innermost, green next, blue outermost (Linux DRM UAPI).
        for b in 0..EDGE {
            for g in 0..EDGE {
                for r in 0..EDGE {
                    let coordinate = [r, g, b].map(|v| v as f64 / (EDGE - 1) as f64);
                    cube.push(entry(source.cube(coordinate, curve)));
                }
            }
        }
        Self { shaper, cube }
    }

    fn bytes(&self) -> Vec<u8> {
        // The shared entry() preserves the existing 16-bit-expanded LE
        // drm_color_lut32 words and reserved word zero. No framing/header.
        self.shaper.iter().chain(&self.cube).flatten().flat_map(|v| v.to_le_bytes()).collect()
    }

    #[cfg(test)]
    fn evaluate(&self, rgb: Rgb) -> Rgb {
        // Hardware precision assumptions from the established model,
        // not measured panel depth. Linear IGC followed by tetrahedral LUT.
        use super::{quantized, split};
        let mut index = 0;
        let mut fractions = [(0., 0); 3];
        for (c, stride) in [1, EDGE, EDGE * EDGE].into_iter().enumerate() {
            let (i, t) = split(rgb[c], IGC);
            let a = quantized(self.shaper[i][c], 12);
            let b = quantized(self.shaper[i + 1][c], 12);
            let (cell, w) = split(a + t * (b - a), EDGE);
            index += stride * cell;
            fractions[c] = (w, stride);
        }
        fractions.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        let mut result = [0.; 3];
        let mut weight = 1.;
        for (next, stride) in fractions.into_iter().chain([(0., 0)]) {
            for (c, v) in result.iter_mut().enumerate() {
                *v += (weight - next) * quantized(self.cube[index][c], 10);
            }
            index += stride;
            weight = next;
        }
        result
    }
}

pub(in super::super) fn payload(source: Source) -> Vec<u8> {
    NativeTables::build(source).bytes()
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    fn delta(a: Rgb, b: Rgb) -> f64 {
        a.into_iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0., f64::max)
    }

    fn pq_code(nits: f64) -> f64 {
        if nits == 0. { return 0.; }
        let p = (nits / 10_000.).powf(2610. / 16384.);
        ((3424. / 4096. + (2413. / 128.) * p) / (1. + (2392. / 128.) * p)).powf(2523. / 32.)
    }

    #[test]
    fn native_export_names_and_wire_hashes_are_distinct_and_legacy_stays_exact() {
        let cases = [
            ("pq2020-to-native", Source::Pq2020, "775d1f2f49780f729fe8bd24985c120ae065d907b0f9bd0afe5b5cb885de9d4a"),
            ("srgb-to-native", Source::Srgb709, "448ac8086ca9110fb4d32b288d98a83e15a9ae86daf671920ac6c8e1ec74e727"),
            ("g22-709-to-native", Source::Gamma22_709, "be36f3559dec61e75ddef20e49060f85ae586124544f9d1aec6ec9bfc1563f4f"),
        ];
        for (name, source, sha) in cases {
            assert_eq!(Source::parse(name), Some(source));
            let t = NativeTables::build(source);
            let bytes = t.bytes();
            assert_eq!(bytes.len(), 82_720);
            assert_eq!(format!("{:x}", Sha256::digest(&bytes)), sha);
            assert!(t.shaper.iter().chain(&t.cube).all(|e| e[3] == 0));
            assert_eq!(t.shaper[0], [0; 4]);
            assert_eq!(t.shaper[IGC - 1], [u32::MAX, u32::MAX, u32::MAX, 0]);
            assert!(t.shaper.windows(2).all(|w| w[0][0] < w[1][0]));
            assert!(t.shaper.iter().all(|e| e[0] == e[1] && e[1] == e[2]));
            assert_eq!(t.cube[0], [0; 4]);
            assert_eq!(t.cube[EDGE.pow(3) - 1], [u32::MAX, u32::MAX, u32::MAX, 0]);
            for (index, axis) in [(16, 0), (16 * 17, 1), (16 * 17 * 17, 2)] {
                let e = t.cube[index];
                assert_eq!(e[axis], *e[..3].iter().max().unwrap());
                assert!(e[axis] > e[(axis+1)%3] && e[axis] > e[(axis+2)%3]);
            }
        }
        for wrong in ["uniform", "neutral", "dsi650-pq", "pq", "srgb", "bt709", "PQ2020-to-native", ""] {
            assert!(Source::parse(wrong).is_none());
        }
        let uniform = super::super::Tables::build(100., 650., super::super::Method::Uniform).unwrap();
        let neutral = super::super::Tables::build(100., 650., super::super::Method::Neutral).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(uniform.bytes())),
            "43cbac736fbf0758ce8a1c9692dc3ea9db4b7369e789ef2304ba728dd5981db1");
        assert_eq!(format!("{:x}", Sha256::digest(neutral.bytes())),
            "165de87e0bfe806cd2ce57fd385245a9ac03c3f6bae380f0400d8fc8d3721b97");
        let srgb = NativeTables::build(Source::Srgb709);
        let g22 = NativeTables::build(Source::Gamma22_709);
        assert_eq!(srgb.cube, g22.cube);
        assert_ne!(srgb.shaper, g22.shaper);
        assert_ne!(g22.cube, uniform.cube);
        let (pq_to_standard_igc, pq_to_standard_cube) = uniform.dsi650_pq_payloads().unwrap();
        assert_ne!(payload(Source::Pq2020), [pq_to_standard_igc, pq_to_standard_cube].concat());
    }

    #[test]
    fn pq_absolute_nits_neutral_color_and_over_peak_vectors() {
        let t = NativeTables::build(Source::Pq2020);
        let source = Source::Pq2020;
        assert_eq!(pq_nits(0.), 0.);
        assert_eq!(pq_nits(1.), 10_000.);
        assert!((pq_nits(0.5080784215) - 100.).abs() < 0.001);
        assert!((pq_nits(0.7518270962) - 1000.).abs() < 0.001);
        for nits in [0., 100., 203., 400., 650., 1000., 10_000.] {
            let code = pq_code(nits);
            assert!((pq_nits(code) - nits).abs() < 1e-7);
            let expected = [(nits / PEAK).min(1.).powf(GAMMA.recip()); 3];
            assert!(delta(source.reference([code; 3]).unwrap(), expected) < 1e-10);
            assert!(delta(t.evaluate([code; 3]), expected) < 0.0025, "{nits}");
        }
        let primary_y = [0.2627002120112671, 0.6779980715188708, 0.05930171646986196];
        for (i, expected) in [
            [0.44133835, 0.06556339, 0.12532933],
            [0.09087531, 0.41624724, 0.20989000],
            [0.02322866, 0.08124186, 0.31631113],
        ].into_iter().enumerate() {
            let mut nits = [0.; 3]; nits[i] = 100.;
            let ref_value = pq_to_native(nits);
            assert!(delta(ref_value, expected) < 1e-7);
            assert!((dot(P3_Y, ref_value.map(|v| v.powf(GAMMA) * PEAK)) - 100. * primary_y[i]).abs() < 1e-9);
            assert!(delta(t.evaluate(nits.map(pq_code)), ref_value) < 0.001);
        }
        let mixed = [400., 300., 100.];
        assert!(delta(pq_to_native(mixed), [0.84319519, 0.69892303, 0.42104851]) < 1e-7);
        let high = [1000., 500., 100.];
        let r = pq_to_native(high);
        assert!(delta(r, [1., 0.65716046, 0.32366599]) < 1e-7);
        assert!(delta(t.evaluate(high.map(pq_code)), r) < 0.0055);
        // Scaling a highlight without changing chromaticity cannot alter the
        // output when both are peak-limited.
        assert!(delta(pq_to_native(high.map(|v| 10. * v)), r) < 1e-10);
        for invalid in [[-0.01, 0., 0.], [1.01, 0., 0.], [f64::NAN, 0., 0.], [f64::INFINITY, 0., 0.]] {
            assert!(source.reference(invalid).is_none());
        }
    }

    #[test]
    fn native_709_srgb_eotf_and_matrix_before_existing_inverse_curve() {
        assert!((srgb_linear(0.04045) - 0.0031308049535603713).abs() < 1e-15);
        assert!((srgb_linear(0.5) - 0.21404114048223255).abs() < 1e-15);
        let srgb = NativeTables::build(Source::Srgb709);
        let gamma = NativeTables::build(Source::Gamma22_709);
        for (source, expected) in [(Source::Srgb709, 0.35725232), (Source::Gamma22_709, 0.36037795)] {
            let ref_value = source.reference([0.5; 3]).unwrap();
            assert!(delta(ref_value, [expected; 3]) < 1e-7);
        }
        assert!(delta(srgb.evaluate([0.04045; 3]), gamma.evaluate([0.04045; 3])) > 0.018);
        for (i, expected) in [
            [0.81860026, 0.19028788, 0.14069264],
            [0.44536472, 0.96223914, 0.29623705],
            [0., 0., 0.90238557],
        ].into_iter().enumerate() {
            let mut v = [0.; 3]; v[i] = 1.;
            for source in [Source::Srgb709, Source::Gamma22_709] {
                assert!(delta(source.reference(v).unwrap(), expected) < 1e-7);
            }
            assert!(delta(srgb.evaluate(v), expected) < 0.001);
            assert!(delta(gamma.evaluate(v), expected) < 0.001);
        }
        let v = [0.7, 0.4, 0.1];
        assert!(delta(Source::Srgb709.reference(v).unwrap(), [0.49138356, 0.31101684, 0.14414593]) < 1e-7);
        assert!(delta(Source::Gamma22_709.reference(v).unwrap(), [0.49618141, 0.31218056, 0.13613127]) < 1e-7);
    }

    #[test]
    fn native_1d_to_tetrahedral_3d_cpu_bounds_gray_and_color_grid() {
        for source in [Source::Pq2020, Source::Srgb709, Source::Gamma22_709] {
            let t = NativeTables::build(source);
            let (gray_limit, p99_limit, max_limit) = if source == Source::Pq2020 {
                (0.0025, 0.024, 0.04)
            } else {
                (0.0052, 0.005, 0.016)
            };
            let mut last = 0.;
            for i in 0..=4096 {
                let code = i as f64 / 4096.;
                let got = t.evaluate([code; 3]);
                assert_eq!(got, [got[0]; 3]);
                assert!(got[0] + 1e-12 >= last);
                assert!(delta(got, source.reference([code; 3]).unwrap()) < gray_limit);
                last = got[0];
            }
            let mut errors = Vec::with_capacity(25usize.pow(3));
            for r in 0..25 {
                for g in 0..25 {
                    for b in 0..25 {
                        let v = [r,g,b].map(|k| k as f64 / 24.);
                        let got = t.evaluate(v);
                        assert!(got.into_iter().all(|x| x.is_finite() && (-1e-12..=1. + 1e-12).contains(&x)));
                        errors.push(delta(got, source.reference(v).unwrap()));
                    }
                }
            }
            errors.sort_unstable_by(f64::total_cmp);
            assert_eq!(errors.len(), 15625);
            assert!(errors[(errors.len() * 99).div_ceil(100) - 1] < p99_limit);
            assert!(errors[errors.len() - 1] < max_limit);
        }
    }
}
