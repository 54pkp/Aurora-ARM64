//! One bounded method token for offline, native-primaries gamma-2.2 Auto HDR.
//! g22-auto:<neutral|soft-highlights>[:ev=N,mid=N,sat=N,shoulder=N]
//! Missing keys inherit the named preset. No paths, commands or ambient settings.
pub(super) const GAMMA: f64 = 2.2;
type Rgb = [f64; 3];

#[derive(Clone, Copy)]
pub(super) struct Curve {
    pub(super) sdr_range: f64,
    pub(super) hdr_range: f64,
}

impl Curve {
    pub(super) fn new(white: f64, peak: f64) -> Option<Self> {
        if !(1.0..=1000.0).contains(&white) || !(white..=10_000.0).contains(&peak) {
            return None;
        }
        let span = |nits: f64| 32.0 * (nits / 10_000.).powf(1.0 / 2.4);
        Some(Self {
            sdr_range: span(white),
            hdr_range: span(peak),
        })
    }

    // Invert the three segments of the neutral BT.2446 A compression.
    // The tabulated knots are rounded. Keep gaps at the join flat to
    // avoid a reversal near the shoulders of the curve.
    pub(super) fn expand(self, linear: f64) -> f64 {
        if linear <= 0.0 {
            return 0.;
        }
        if linear >= 1.0 {
            return 1.;
        }
        let c = (self.sdr_range * linear.powf(1.0 / 2.4)).ln_1p() / self.sdr_range.ln_1p();
        const LO: f64 = 0.7399;
        const HI: f64 = 0.9909;
        let code = if c <= 1.077 * LO {
            c / 1.077
        } else if c >= 0.5 * (1. + HI) {
            2. * c - 1.
        } else {
            let d = 2.7811_f64.powi(2) - 4. * 1.151 * (0.6302 + c);
            (2. * (0.6302 + c) / (2.7811 + d.sqrt())).clamp(LO, HI)
        };
        ((code * self.hdr_range.ln_1p()).exp_m1() / self.hdr_range).powf(2.4)
    }

    pub(super) fn channel(self, x: f64) -> f64 {
        self.expand(x.powf(GAMMA)).powf(GAMMA.recip())
    }

    pub(super) fn map(self, rgb: Rgb) -> Rgb {
        // One gain for all three linear components avoids introducing a
        // different hue for channels below the peak. Using the same gamma
        // on both ends allows that gain to be expressed in encoded space.
        let max = rgb.into_iter().fold(0.0, f64::max);
        if max == 0.0 {
            return [0.; 3];
        }
        // Divide first so every peak channel stays exactly one on the flat joins.
        let peak = self.channel(max);
        rgb.map(|x| (x / max).clamp(0., 1.) * peak)
    }

    pub(super) fn inverse(self, encoded: f64) -> f64 {
        if encoded == 0. || encoded == 1. {
            return encoded;
        }
        let (mut a, mut b) = (0., 1.);
        for _ in 0..48 {
            let mid = 0.5 * (a + b);
            if self.channel(mid) < encoded {
                a = mid;
            } else {
                b = mid;
            }
        }
        (a + b) * 0.5
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in super::super) struct Tuning {
    ev: f64,
    mid: f64,
    sat: f64,
    shoulder: f64,
}

impl Tuning {
    pub(super) const NEUTRAL: Self = Self { ev: 0., mid: 1., sat: 1., shoulder: 0. };
    pub(super) const SOFT: Self = Self { ev: -0.5, mid: 1., sat: 1., shoulder: 0.35 };
    pub(in super::super) const REVIEWED_STOCK_ID: &'static str = "g22-auto:neutral";
    pub(in super::super) const REVIEWED_SOFT_ID: &'static str = "g22-auto:soft-highlights";
    pub(in super::super) const REVIEWED_STOCK_DIGEST: &'static str =
        "43cbac736fbf0758ce8a1c9692dc3ea9db4b7369e789ef2304ba728dd5981db1";
    pub(in super::super) const REVIEWED_SOFT_DIGEST: &'static str =
        "9896fc19819afeffce55660b6ae3b11d9ac3b2638752d9b75f3d677d42b4b619";

    /// Phase 1 admits only the two reviewed built-in G22 tables; custom EV/mid/sat/shoulder
    /// vectors have no reviewed runtime table contract and remain strictly preview-only.
    pub(in super::super) fn reviewed_builtin_id(self) -> Option<&'static str> {
        if self == Self::NEUTRAL {
            Some(Self::REVIEWED_STOCK_ID)
        } else if self == Self::SOFT {
            Some(Self::REVIEWED_SOFT_ID)
        } else {
            None
        }
    }

    pub(in super::super) fn parse(method: &str) -> Result<Self, &'static str> {
        const BAD: &str = "expected g22-auto:<neutral|soft-highlights>[:ev=-2..2,mid=0.5..2,sat=0..1.5,shoulder=0..1]";
        if method.len() > 120 || !method.is_ascii() { return Err(BAD); }
        let rest = method.strip_prefix("g22-auto:").ok_or(BAD)?;
        let (preset, overrides) = rest.split_once(':').map_or((rest, None), |(p, o)| (p, Some(o)));
        let mut t = match preset {
            "neutral" => Self::NEUTRAL,
            "soft-highlights" => Self::SOFT,
            _ => return Err(BAD),
        };
        let mut seen = 0u8;
        if let Some(fields) = overrides {
            for field in fields.split(',') {
                let (key, raw) = field.split_once('=').ok_or(BAD)?;
                if raw.len() > 12 || !raw.bytes().all(|b| b.is_ascii_digit() || matches!(b, b'+' | b'-' | b'.')) {
                    return Err(BAD);
                }
                let n: f64 = raw.parse().map_err(|_| BAD)?;
                let (flag, lo, hi, dst) = match key {
                    "ev" => (1, -2., 2., &mut t.ev),
                    "mid" => (2, 0.5, 2., &mut t.mid),
                    "sat" => (4, 0., 1.5, &mut t.sat),
                    "shoulder" => (8, 0., 1., &mut t.shoulder),
                    _ => return Err(BAD),
                };
                if seen & flag != 0 || !n.is_finite() || !(lo..=hi).contains(&n) { return Err(BAD); }
                seen |= flag;
                *dst = n;
            }
        }
        Ok(t)
    }

    // Both the G22 cube builder and the read-only Settings swatches call this
    // function. Preview grid coordinates are exact fitted LUT knots, not RGB
    // screen captures, backlight settings or proof of an applied output.
    pub(super) fn map_source(self, curve: Curve, encoded: [f64; 3]) -> [f64; 3] {
        let original = curve.map(encoded);
        // The paired runtime Soft preset is derived from the actual stock
        // table's stored 16-bit knots. Use those same knots in both previews
        // and the offline export. Arbitrary draft combinations remain preview.
        if self == Self::SOFT {
            self.apply(original.map(|v| (v.clamp(0., 1.) * 65535.).round() / 65535.))
        } else {
            self.apply(original)
        }
    }

    pub(super) fn from_steps(indices: [usize; 4]) -> Option<Self> {
        let [ev, mid, sat, shoulder] = indices;
        if ev > 16 || mid > 6 || sat > 6 || shoulder > 20 { return None; }
        Some(Self { ev: ev as f64 / 4. - 2., mid: 0.5 + mid as f64 / 4.,
            sat: sat as f64 / 4., shoulder: shoulder as f64 / 20. })
    }

    pub(super) fn swatch(self, knot: [u8; 3]) -> [u8; 3] {
        let curve = Curve::new(100., 650.).expect("fixed G22 reference domain");
        let rgb = knot.map(|i| f64::from(i.min(16)) / 16.);
        self.map_source(curve, rgb).map(|v| {
            let word = (v.clamp(0., 1.) * 65535.).round() as u32;
            ((word + 128) / 257) as u8
        })
    }

    // Input is the existing uniform curve's *encoded* native RGB. Exposure
    // uses a rational shoulder with toe gain 2^EV and fixed black/white.
    // Midtone is a peak-luminance power; both use one gain for all channels.
    pub(super) fn apply(self, encoded: [f64; 3]) -> [f64; 3] {
        if self == Self::NEUTRAL { return encoded; } // byte-exact legacy path
        let linear = encoded.map(|v| v.powf(GAMMA));
        let peak = linear.into_iter().fold(0., f64::max);
        if peak == 0. { return [0.; 3]; }
        let gain = self.ev.exp2();
        let mapped = (peak * gain / (1. + (gain - 1.) * peak)).powf(self.mid.recip());
        if linear[0] == linear[1] && linear[1] == linear[2] {
            return [mapped.powf(GAMMA.recip()); 3];
        }
        let rgb = linear.map(|v| v / peak * mapped);
        // P3-D65 relative luminance, not a panel measurement. Compress along
        // the constant-Y ray, considering *both* the black and white walls.
        let y = 0.22897456406974875 * rgb[0] + 0.6917385218365064 * rgb[1] + 0.079286914093745 * rgb[2];
        let delta = rgb.map(|v| self.sat * (v - y));
        let wall = delta.into_iter().map(|v| {
            if v > 0. { v / (1. - y) } else if v < 0. { -v / y } else { 0. }
        }).fold(0., f64::max);
        let width = 0.5 * self.shoulder;
        let knee = 1. - width;
        let scale = if wall <= knee { 1. } else {
            let d = wall - knee;
            (knee + width * d / (width + d)) / wall
        };
        delta.map(|v| (y + scale * v).clamp(0., 1.).powf(GAMMA.recip()))
    }
}

#[cfg(test)]
mod tuning_return_tests {
    use super::{Curve, GAMMA, Tuning};

    #[test]
    fn m44r_return_to_soft_uses_reviewed_words_not_the_nearest_custom_vector() {
        // At this fitted knot the stored stock green value and the ideal
        // floating-point value fall on opposite sides of an 8-bit boundary
        // after Soft. Testing the preview against itself would miss it.
        let knot = [16, 10, 2];
        let steps = [6, 2, 4, 7];
        let soft = Tuning::parse(Tuning::REVIEWED_SOFT_ID).unwrap();
        let curve = Curve::new(100., 650.).unwrap();
        let words = |t: Tuning| {
            t.map_source(curve, knot.map(|n| f64::from(n) / 16.))
                .map(|v| (v * 65535.).round() as u16)
        };
        let limits = [
            (16, ["ev=-2", "ev=2"]),
            (6, ["mid=.5", "mid=2"]),
            (6, ["sat=0", "sat=1.5"]),
            (20, ["shoulder=0", "shoulder=1"]),
        ];
        for (axis, (last, fields)) in limits.into_iter().enumerate() {
            for (detour, field) in [0, last].into_iter().zip(fields) {
                let mut draft = steps;
                draft[axis] = detour;
                let custom = Tuning::from_steps(draft).unwrap();
                let token = format!("{}:{field}", Tuning::REVIEWED_SOFT_ID);
                assert_eq!(custom, Tuning::parse(&token).unwrap(), "{field}");
                // Exposure and midtone preserve peak white; an interior gray
                // distinguishes those axes. Saturation/shoulder need chroma.
                if axis < 2 {
                    let gray = custom.swatch([8; 3]);
                    assert_eq!(gray, [gray[0]; 3]);
                    assert_ne!(gray, soft.swatch([8; 3]), "{field}");
                    assert_eq!(custom.swatch([16; 3]), [255; 3]);
                } else {
                    assert_ne!(words(custom), words(soft), "{field}");
                }
                assert_eq!(custom.reviewed_builtin_id(), None);
                draft[axis] = last + 1;
                assert!(Tuning::from_steps(draft).is_none());
                draft[axis] = steps[axis];
                let returned = Tuning::from_steps(draft).unwrap();
                assert_eq!(returned, soft);
                assert_eq!(returned.reviewed_builtin_id(), Some(Tuning::REVIEWED_SOFT_ID));
                assert_eq!(words(returned), [64151, 41505, 16949]);
                assert_eq!(returned.swatch(knot), [250, 161, 66]);
            }
        }

        // Equal numeric parameters reached through the other named preset
        // select precisely the same math. A merely close custom token does
        // not acquire the reviewed identity or its 16-bit stock input path.
        let equal = Tuning::parse("g22-auto:neutral:sat=1,shoulder=.35,ev=-.5,mid=1").unwrap();
        let near = Tuning::parse("g22-auto:soft-highlights:shoulder=.3500000001").unwrap();
        assert_eq!(equal, soft);
        assert_eq!(words(equal), words(soft));
        assert_eq!(near.reviewed_builtin_id(), None);
        assert_eq!(near.swatch(knot), [250, 162, 66]);
    }

    #[test]
    fn m44r_inverse_brackets_both_rounded_plateaus_and_recovers_the_displayed_level() {
        let curve = Curve::new(100., 650.).unwrap();
        let source = |code: f64| {
            ((curve.sdr_range.ln_1p() * code).exp_m1() / curve.sdr_range).powf(2.4 / GAMMA)
        };
        // BT.2446 A's rounded pieces leave tiny gaps in the compressed
        // domain. A unique original inside either gap cannot be recovered;
        // accept any equivalent source, not a spurious unique midpoint.
        let middle = |y: f64| (-1.151 * y + 2.7811) * y - 0.6302;
        for (lo, hi) in [(1.077 * 0.7399, middle(0.7399)), (middle(0.9909), 0.5 * (1. + 0.9909))] {
            let width = hi - lo;
            let a = source(lo + width * 0.25);
            let b = source(lo + width * 0.75);
            let out = curve.channel(a);
            assert_eq!(out, curve.channel(b));
            let recovered = curve.inverse(out);
            assert!((source(lo) - 1e-12..=source(hi) + 1e-12).contains(&recovered));
            let below = out - 1. / 65535.;
            let above = out + 1. / 65535.;
            assert!(curve.inverse(below) < a && curve.inverse(above) > b);
            for y in [below, out, above] {
                assert!((curve.channel(curve.inverse(y)) - y).abs() < 1e-12);
            }
        }
        assert_eq!(curve.inverse(0.), 0.);
        assert_eq!(curve.inverse(1.), 1.);
    }
}
