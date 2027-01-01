#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
use std::time::Duration;

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
pub(crate) const PASSIVE_HUD_SAMPLE: Duration = Duration::from_millis(250);

/// A bounded CPU paint-cost policy, not a frame-time/FPS measurement.
/// Back off only for substantial measured cost; two inexpensive samples
/// restore the normal cadence. Each target gets a fresh policy.
#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
#[derive(Default)]
pub(crate) struct PassiveHudCadence {
    backed_off: bool,
    cheap_samples: u8,
}

#[cfg(any(test, all(target_os = "linux", target_arch = "aarch64")))]
impl PassiveHudCadence {
    pub(crate) fn interval(&self) -> Duration {
        if self.backed_off { Duration::from_millis(500) } else { PASSIVE_HUD_SAMPLE }
    }

    pub(crate) fn observe(&mut self, paint_cost: Duration) {
        if paint_cost >= Duration::from_millis(16) {
            self.backed_off = true;
            self.cheap_samples = 0;
        } else if paint_cost <= Duration::from_millis(8) && self.backed_off {
            self.cheap_samples += 1;
            if self.cheap_samples >= 2 {
                self.backed_off = false;
                self.cheap_samples = 0;
            }
        } else {
            self.cheap_samples = 0;
        }
    }
}

#[cfg(test)]
#[test]
fn w52_passive_hud_measured_cost_backoff_recovers_and_resets_on_target_change() {
    let mut cadence = PassiveHudCadence::default();
    assert_eq!(cadence.interval(), PASSIVE_HUD_SAMPLE);
    cadence.observe(Duration::from_millis(15));
    assert_eq!(cadence.interval(), PASSIVE_HUD_SAMPLE);
    cadence.observe(Duration::from_millis(16));
    assert_eq!(cadence.interval(), Duration::from_millis(500));
    cadence.observe(Duration::from_millis(3));
    assert_eq!(cadence.interval(), Duration::from_millis(500));
    cadence.observe(Duration::from_millis(10));
    cadence.observe(Duration::from_millis(3));
    assert_eq!(cadence.interval(), Duration::from_millis(500));
    cadence.observe(Duration::from_millis(3));
    assert_eq!(cadence.interval(), PASSIVE_HUD_SAMPLE);
    cadence.observe(Duration::from_secs(10));
    assert_eq!(cadence.interval(), Duration::from_millis(500));
    cadence = PassiveHudCadence::default();
    assert_eq!(cadence.interval(), PASSIVE_HUD_SAMPLE);
}

#[cfg(test)]
#[test]
fn m42b_passive_hud_cost_hysteresis_observes_exact_duration_boundaries() {
    let us = Duration::from_micros;
    let mut cadence = PassiveHudCadence::default();
    for (observed, expected) in [
        (15_999, 250),
        (16_000, 500),
        (8_000, 500),
        (8_001, 500), // Not inexpensive: retire the partial recovery.
        (8_000, 500),
        (16_000, 500), // Repeated high cost also retires partial recovery.
        (8_000, 500),
        (8_000, 250),
        (8_000, 250),
        (15_999, 250),
    ] {
        cadence.observe(us(observed));
        assert_eq!(cadence.interval(), Duration::from_millis(expected),
            "observed CPU paint duration of {observed}us");
    }
}

/// SteamOS 5-state performance overlay level (0 = Off .. 4 = FullVertical).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub(crate) enum PerfOverlayLevel {
    #[default]
    Off = 0,
    FpsOnly = 1,
    HorizontalBar = 2,
    DetailVertical = 3,
    FullVertical = 4,
}

impl PerfOverlayLevel {
    #[cfg(test)]
    pub(crate) const ALL: [Self; 5] = [
        Self::Off,
        Self::FpsOnly,
        Self::HorizontalBar,
        Self::DetailVertical,
        Self::FullVertical,
    ];

    pub(crate) const fn is_visible(self) -> bool {
        !matches!(self, Self::Off)
    }
}
