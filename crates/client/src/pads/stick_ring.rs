//! Independent physical stick outer-ring command levels. No continuous-axis
//! routing, calibration mutation, or output authorization occurs here.
use super::NativeSource;

// Radial enter/exit on the calibrated physical pair (before output swapping,
// gain, gyro, or touch contributions). A retired gesture must really return
// toward center; an output that was zeroed by a menu is not a release.
const ENTER: f32 = 0.80;
const EXIT: f32 = 0.70;
const REARM: f32 = 0.20;

fn radius(pair: [i16; 2]) -> f32 {
    let axis = |v| (f32::from(v) / 32767.0).clamp(-1.0, 1.0);
    axis(pair[0]).hypot(axis(pair[1]))
}

#[derive(Default)]
pub(super) struct RingGate {
    armed: [bool; 2],
    down: [bool; 2],
    mapped: u32,
}

impl RingGate {
    pub(super) fn sample(
        &mut self,
        raw: [i16; 4],
        effective: [[i16; 2]; 2],
        mapped: u32,
        menu: u8,
        boundary: bool,
    ) -> (u32, u32) {
        let mut levels = 0;
        let mut blocked = 0;
        for (i, source) in NativeSource::RINGS.into_iter().enumerate() {
            let bit = source.bit();
            if boundary || (mapped ^ self.mapped) & bit != 0 || menu & (1 << i) != 0 {
                self.armed[i] = false;
                self.down[i] = false;
            }
            if mapped & bit == 0 {
                continue;
            }
            let physical = radius([raw[2 * i], raw[2 * i + 1]]);
            let distance = radius(effective[i]);
            if menu & (1 << i) != 0 || !self.armed[i] {
                // Do not treat suppression, tuning, or a newly acquired
                // deflection as a release. The neutral sample itself is inert.
                self.armed[i] = menu & (1 << i) == 0 && physical <= REARM && distance <= REARM;
                blocked |= bit;
                continue;
            }
            self.down[i] = if self.down[i] { distance >= EXIT } else { distance >= ENTER };
            if self.down[i] {
                levels |= bit;
            }
        }
        self.mapped = mapped;
        (levels, blocked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn w52_stick_ring_eight_directions_and_radial_hysteresis() {
        let left = NativeSource::LeftStickRing.bit();
        for [x, y] in [[30000,0],[21213,21213],[0,30000],[-21213,21213],
            [-30000,0],[-21213,-21213],[0,-30000],[21213,-21213]] {
            let mut g = RingGate::default();
            assert_eq!(g.sample([0;4], [[0;2];2], left, 0, true), (0,left));
            assert_eq!(g.sample([x,y,0,0], [[x,y],[0,0]], left, 0, false), (left,0));
            assert_eq!(g.sample([24500,0,0,0], [[24500,0],[0,0]], left, 0, false), (left,0));
            assert_eq!(g.sample([22500,0,0,0], [[22500,0],[0,0]], left, 0, false), (0,0));
            for v in [0, 100, -100, 24500, 24800, 25000] {
                assert_eq!(g.sample([v,0,0,0], [[v,0],[0,0]], left, 0, false), (0,0));
            }
            assert_eq!(g.sample([30000,0,0,0], [[30000,0],[0,0]], left, 0, false), (left,0));
        }
    }

    #[test]
    fn w52_stick_ring_dual_menu_retirement_requires_real_neutral() {
        let [left,right] = NativeSource::RINGS.map(NativeSource::bit);
        let both = left | right;
        let held = [30000,0,0,-30000];
        let levels = [[30000,0],[0,-30000]];
        let mut g = RingGate::default();
        assert_eq!(g.sample(held, levels, both, 0, true), (0,both));
        assert_eq!(g.sample(held, [[0;2];2], both, 0, false), (0,both));
        assert_eq!(g.sample([0;4], [[0;2];2], both, 0, false), (0,both));
        assert_eq!(g.sample(held, levels, both, 0, false), (both,0));
        assert_eq!(g.sample(held, levels, both, 1, false), (right,left));
        assert_eq!(g.sample(held, levels, both, 0, false), (right,left));
        assert_eq!(g.sample([0,0,0,-30000], [[0,0],levels[1]], both, 0, false), (right,left));
        assert_eq!(g.sample(held, levels, both, 0, false), (both,0));
        assert_eq!(g.sample(held, levels, right, 0, false), (right,0));
        assert_eq!(g.sample(held, levels, both, 0, false), (right,left));
        assert_eq!(g.sample(held, levels, both, 0, true), (0,both));
        assert_eq!(g.sample(held, levels, 0, 0, false), (0,0));
        assert_eq!(g.sample(held, levels, both, 0, false), (0,both));
    }
}
