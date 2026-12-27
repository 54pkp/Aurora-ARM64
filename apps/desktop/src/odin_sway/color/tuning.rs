//! One bounded method token for offline, native-primaries gamma-2.2 Auto HDR.
//! g22-auto:<neutral|soft-highlights>[:ev=N,mid=N,sat=N,shoulder=N]
//! Missing keys inherit the named preset. No paths, commands or ambient settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in super::super) struct Tuning {
    ev: f64,
    mid: f64,
    sat: f64,
    shoulder: f64,
}

impl Tuning {
    const NEUTRAL: Self = Self { ev: 0., mid: 1., sat: 1., shoulder: 0. };
    const SOFT: Self = Self { ev: -0.5, mid: 1., sat: 1., shoulder: 0.35 };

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

    // Input is the existing uniform curve's *encoded* native RGB. Exposure
    // uses a rational shoulder with toe gain 2^EV and fixed black/white.
    // Midtone is a peak-luminance power; both use one gain for all channels.
    pub(super) fn apply(self, encoded: [f64; 3]) -> [f64; 3] {
        if self == Self::NEUTRAL { return encoded; } // byte-exact legacy path
        let linear = encoded.map(|v| v.powf(super::GAMMA));
        let peak = linear.into_iter().fold(0., f64::max);
        if peak == 0. { return [0.; 3]; }
        let gain = self.ev.exp2();
        let mapped = (peak * gain / (1. + (gain - 1.) * peak)).powf(self.mid.recip());
        if linear[0] == linear[1] && linear[1] == linear[2] {
            return [mapped.powf(super::GAMMA.recip()); 3];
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
        delta.map(|v| (y + scale * v).clamp(0., 1.).powf(super::GAMMA.recip()))
    }
}

#[cfg(test)]
mod tests {
    use super::Tuning;
    use super::super::{Method, Tables};
    fn t(s: &str) -> Tuning { Tuning::parse(s).unwrap() }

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
