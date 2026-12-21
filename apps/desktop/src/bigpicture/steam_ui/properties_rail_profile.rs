//! Logical metrics for the game Properties rail. No app, locale, screenshot or
//! frame number participates in choosing the presentation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RailProfile {
    Existing,
    OdinWide,
}

impl RailProfile {
    /// `interface` is present only on an uncovered, verified Odin detail route.
    /// Use the full screen for aspect, and the actual body for usable room.
    pub(crate) fn for_view(
        screen: [f32; 2], body: [f32; 2], scale: f32, ppp: f32, interface: Option<bool>,
    ) -> Self {
        let [w, h] = screen;
        let [bw, bh] = body;
        let valid = [w, h, bw, bh, scale, ppp].into_iter().all(|v| v.is_finite() && v > 0.0);
        if valid && interface == Some(false) && (1.6..=2.0).contains(&(w / h))
            && bw * ppp >= 960.0 && bh * ppp >= 450.0
            && bw >= 760.0 * scale && bh >= 330.0 * scale
        {
            Self::OdinWide
        } else {
            Self::Existing
        }
    }

    /// A fixed pitch keeps the same row under the same label even when the
    /// game exposes DLC/Workshop. Overflow is handled by the real rail scroller.
    pub(crate) fn row_height(self, available: f32, count: usize, s: f32, floor: f32) -> f32 {
        let preferred = (42.0 * s).max((48.0 * s).min(48.0)).max(floor);
        match self {
            Self::OdinWide => preferred,
            Self::Existing => (available / count.max(1) as f32).clamp(floor, preferred),
        }
    }

    /// Logical leading inset and em scale; selected type grows from its own
    /// leading edge, not about the center of the hit target.
    pub(crate) fn label(self, selected: bool, s: f32, existing_inset: f32) -> (f32, f32) {
        match (self, selected) {
            (Self::OdinWide, true) => (26.0 * s, 1.08),
            (Self::OdinWide, false) => (28.0 * s, 1.0),
            (Self::Existing, _) => (existing_inset, 1.0),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::RailProfile::{self, Existing, OdinWide};

    #[test]
    fn w194_gap13_gate_requires_verified_normal_interface_wide_screen_and_body_room() {
        let detect = |screen, body, s, ppp, interface| RailProfile::for_view(screen, body, s, ppp, interface);
        let screen = [1920.0, 1080.0];
        let body = [1920.0, 930.0];
        assert_eq!(detect(screen, body, 1.8, 1.0, Some(false)), OdinWide);
        assert_eq!(detect([960.0, 540.0], [960.0, 465.0], 1.0, 2.0, Some(false)), OdinWide);
        for interface in [None, Some(true)] {
            assert_eq!(detect(screen, body, 1.8, 1.0, interface), Existing);
        }
        for (screen, body, s, ppp) in [
            ([1080.0, 1920.0], body, 1.8, 1.0), ([2560.0, 1080.0], body, 1.8, 1.0),
            (screen, [900.0, 450.0], 1.0, 1.0), (screen, [1920.0, 480.0], 1.8, 1.0),
            (screen, body, f32::NAN, 1.0), (screen, body, 1.8, 0.0),
        ] {
            assert_eq!(detect(screen, body, s, ppp, Some(false)), Existing);
        }
    }

    #[test]
    fn w194_gap13_selection_scales_only_the_label_and_retains_existing_text_layout() {
        for s in [1.0, 1.5, 1.9] {
            let (base_inset, normal) = OdinWide.label(false, s, 20.0);
            let (inset, selected) = OdinWide.label(true, s, 20.0);
            assert!(inset < base_inset && selected > normal && selected < 1.15);
            assert_eq!(Existing.label(false, s, 20.0), Existing.label(true, s, 20.0));
            assert_eq!(Existing.label(true, s, 20.0), (20.0, 1.0));
        }
    }

    #[test]
    fn w194_gap13_optional_tabs_overflow_without_changing_pitch_or_minimum_hit_size() {
        let pitch = OdinWide.row_height(812.0, 9, 1.9, 44.0);
        assert!((pitch - 79.8).abs() < 0.001);
        assert_eq!(OdinWide.row_height(812.0, 11, 1.9, 44.0), pitch);
        assert!(pitch * 11.0 > 812.0);
        assert!(Existing.row_height(812.0, 11, 1.9, 44.0) < pitch);
        assert_eq!(Existing.row_height(125.0, 11, 1.9, 44.0), 44.0);
        assert_eq!(OdinWide.row_height(125.0, 11, 0.8, 44.0), 44.0);
    }
}
